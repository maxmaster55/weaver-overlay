//! `weaver-overlay render`: play a reply over a screenshot without a
//! display, writing the frames the live overlay would show.

use std::path::{Path, PathBuf};

use resvg::tiny_skia::Pixmap;

use crate::ball::{self, OrbState};
use crate::source::UiSource;
use crate::view::{Card, View};

pub struct RenderOptions {
    pub screenshot: PathBuf,
    pub reply: PathBuf,
    pub out: PathBuf,
    pub fps: u32,
    /// Reply characters that arrive per frame (a rough token rate).
    pub chars_per_frame: usize,
    /// The question shown while waiting for the first token.
    pub question: String,
    /// Seconds to hold the finished overlay.
    pub hold: f64,
    /// Show one of the overlay's own cards instead of playing a reply:
    /// `prompt`, `permit` (the reply file is the command) or `error` (the
    /// reply file is the failure message); or `ball`: the thinking card
    /// collapses into the smart ball, flies to the least busy corner of the
    /// screenshot and comes back as the permission card (reply file = the
    /// command).
    pub card: Option<String>,
}

/// The overlay's own card `kind`, with `text` from the reply file.
fn own_card(kind: &str, text: &str, question: &str) -> Result<Card, String> {
    let text = text.trim();
    Ok(match kind {
        "prompt" => Card::Prompt { input: String::new(), question: None, selection: false },
        "permit" => {
            let action = crate::actions::PcAction::Run { cmd: text.to_owned(), cwd: None, why: None };
            Card::Permit { action: action.describe(), detail: action.detail(), always: action.always_label().into() }
        }
        "error" => Card::Error { message: text.to_owned(), retry: Some(question.to_owned()) },
        other => return Err(format!("--card {other}: expected prompt, permit, error or ball")),
    })
}

pub fn load_png(path: &Path) -> Result<Pixmap, String> {
    Pixmap::load_png(path).map_err(|e| format!("{}: not a readable PNG: {e}", path.display()))
}

/// Render every frame; returns how many were written.
pub fn render(opts: &RenderOptions) -> Result<usize, String> {
    let shot = load_png(&opts.screenshot)?;
    let reply = std::fs::read_to_string(&opts.reply)
        .map_err(|e| format!("{}: {e}", opts.reply.display()))?;
    let mut source = UiSource::default();
    std::fs::create_dir_all(&opts.out).map_err(|e| format!("{}: {e}", opts.out.display()))?;

    let mut view = View::new(shot.width(), shot.height());
    view.backdrop(std::sync::Arc::new(shot.clone()));
    let dt = 1.0 / opts.fps as f64;
    let mut n = 0;
    let mut frame = shot.clone();
    let mut write = |view: &mut View| -> Result<(), String> {
        frame.data_mut().copy_from_slice(shot.data());
        view.draw(&mut frame.as_mut())?;
        let path = opts.out.join(format!("frame-{n:04}.png"));
        frame
            .save_png(&path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        n += 1;
        Ok(())
    };

    if opts.card.as_deref() == Some("ball") {
        let frames = |s: f64| (s * opts.fps as f64).round() as u32;
        view.set(Card::Thinking { question: opts.question.clone(), progress: Some("Step 2 · Running the tests".into()) }, vec![])?;
        for _ in 0..frames(0.5) {
            view.advance(dt);
            write(&mut view)?;
        }
        let (w, h) = (f64::from(shot.width()), f64::from(shot.height()));
        let corner = ball::pick_corner(&ball::Scene { width: w, height: h, shot: Some(&shot), ..ball::Scene::default() });
        let size = ball::SIZE;
        let to = corner.square(w, h, size + 2.0 * ball::PAD, ball::INSET);
        view.collapse(to, OrbState::Working, size, true);
        for i in 0..frames(1.6) {
            if i == frames(0.9) {
                view.ball_state(OrbState::Searching);
            }
            view.advance(dt);
            write(&mut view)?;
        }
        // The agent needs the user: back as the permission card.
        view.set(own_card("permit", &reply, &opts.question)?, vec![])?;
        view.expand();
        for _ in 0..frames(0.6 + opts.hold) {
            view.advance(dt);
            write(&mut view)?;
        }
        return Ok(n);
    }
    if let Some(kind) = &opts.card {
        view.set(own_card(kind, &reply, &opts.question)?, vec![])?;
        for _ in 0..((opts.hold + 0.5) * opts.fps as f64) as u32 {
            view.advance(dt);
            write(&mut view)?;
        }
        return Ok(n);
    }
    // The thinking card, as the live overlay shows before the first token.
    view.set(
        Card::Thinking {
            question: opts.question.clone(),
            progress: None,
        },
        vec![],
    )?;
    for _ in 0..(opts.fps / 2) {
        view.advance(dt);
        write(&mut view)?;
    }
    let chars: Vec<char> = reply.chars().collect();
    for chunk in chars.chunks(opts.chars_per_frame.max(1)) {
        source.push(&chunk.iter().collect::<String>());
        if let Some(reply) = source.take() {
            view.show_reply(reply, false)?;
        }
        view.advance(dt);
        write(&mut view)?;
    }
    // As live: a reply that cannot be drawn becomes the plain error card.
    match source.finish() {
        Ok(result) => view.show_reply(result, true)?,
        Err(e) => {
            eprintln!("weaver-overlay: {e}");
            view.set(Card::Error { message: format!("the model's reply is not valid OpenUI Lang: {e}"), retry: Some(opts.question.clone()) }, vec![])?
        }
    }
    let mut settle = 0;
    while view.advance(dt) && settle < opts.fps * 5 {
        write(&mut view)?;
        settle += 1;
    }
    for _ in 0..(opts.hold * opts.fps as f64) as u32 {
        view.advance(dt);
        write(&mut view)?;
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_frames_of_a_reply_over_a_screenshot() {
        let dir = std::env::temp_dir().join(format!("weaver-overlay-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let shot = dir.join("shot.png");
        let mut px = Pixmap::new(800, 500).unwrap();
        px.fill(resvg::tiny_skia::Color::from_rgba8(40, 60, 90, 255));
        px.save_png(&shot).unwrap();
        let reply = dir.join("reply.oui");
        std::fs::write(
            &reply,
            "root = Card([h, s, CardHeader(\"Do this\")])\nh = Highlight(40, 60, 120, 40, \"Here\")\ns = Step(1, 60, 200, \"Click it\")\n",
        )
        .unwrap();
        let out = dir.join("frames");
        let n = render(&RenderOptions {
            screenshot: shot,
            reply,
            out: out.clone(),
            fps: 20,
            chars_per_frame: 40,
            question: "q".into(),
            hold: 0.2,
            card: None,
        })
        .unwrap();
        assert!(n > 10);
        let last = load_png(&out.join(format!("frame-{:04}.png", n - 1))).unwrap();
        let bg = last.pixel(5, 480).unwrap();
        assert_eq!(
            (bg.red(), bg.green(), bg.blue()),
            (40, 60, 90),
            "untouched screen stays as captured"
        );
        let hl = last.pixel(40 - 4, 80).unwrap();
        assert_ne!(
            (hl.red(), hl.green(), hl.blue()),
            (40, 60, 90),
            "highlight stroke is drawn"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
