//! `weaver-overlay render`: play a reply over a screenshot without a
//! display, writing the frames the live overlay would show.

use std::path::{Path, PathBuf};

use resvg::tiny_skia::{Pixmap, PixmapPaint, Transform};

use crate::source::{Format, UiSource};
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
}

pub fn load_png(path: &Path) -> Result<Pixmap, String> {
    Pixmap::load_png(path).map_err(|e| format!("{}: not a readable PNG: {e}", path.display()))
}

/// Render every frame; returns how many were written.
pub fn render(opts: &RenderOptions) -> Result<usize, String> {
    let shot = load_png(&opts.screenshot)?;
    let reply = std::fs::read_to_string(&opts.reply).map_err(|e| format!("{}: {e}", opts.reply.display()))?;
    let mut source: Box<dyn UiSource> = Format::from_path(&opts.reply)?.source()?;
    std::fs::create_dir_all(&opts.out).map_err(|e| format!("{}: {e}", opts.out.display()))?;

    let mut view = View::new(shot.width(), shot.height());
    let dt = 1.0 / opts.fps as f64;
    let mut n = 0;
    let mut write = |view: &View| -> Result<(), String> {
        let mut frame = shot.clone();
        view.draw(&mut frame)?;
        let path = opts.out.join(format!("frame-{n:04}.png"));
        frame.save_png(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        n += 1;
        Ok(())
    };

    // The thinking card, as the live overlay shows before the first token.
    view.set(Card::Thinking { question: opts.question.clone() }, vec![]);
    for _ in 0..(opts.fps / 2) {
        view.advance(dt);
        write(&view)?;
    }
    let chars: Vec<char> = reply.chars().collect();
    for chunk in chars.chunks(opts.chars_per_frame.max(1)) {
        if let Some(doc) = source.push(&chunk.iter().collect::<String>()) {
            view.show_reply(&doc)?;
        }
        view.advance(dt);
        write(&view)?;
    }
    let doc = source.finish()?;
    view.show_reply(&doc)?;
    let mut settle = 0;
    while view.advance(dt) && settle < opts.fps * 5 {
        write(&view)?;
        settle += 1;
    }
    for _ in 0..(opts.hold * opts.fps as f64) as u32 {
        view.advance(dt);
        write(&view)?;
    }
    Ok(n)
}

/// Composite a transparent overlay frame onto a screenshot (used by tests
/// and by `snap` to show what the overlay drew).
pub fn composite(base: &Pixmap, overlay: &Pixmap) -> Pixmap {
    let mut out = base.clone();
    out.draw_pixmap(0, 0, overlay.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
    out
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
        let reply = dir.join("reply.json");
        std::fs::write(
            &reply,
            r#"{"version":"1.0","document_id":"r","revision":1,"root":{"id":"page","type":"page","children":[
              {"id":"h","type":"highlight","props":{"x":40,"y":60,"w":120,"h":40,"label":"Here"}},
              {"id":"s","type":"step","props":{"n":1,"x":60,"y":200,"text":"Click it"}},
              {"id":"t","type":"header","props":{"title":"Do this"}}]}}"#,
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
        })
        .unwrap();
        assert!(n > 10);
        let last = load_png(&out.join(format!("frame-{:04}.png", n - 1))).unwrap();
        let bg = last.pixel(5, 480).unwrap();
        assert_eq!((bg.red(), bg.green(), bg.blue()), (40, 60, 90), "untouched screen stays as captured");
        let hl = last.pixel(40 - 4, 80).unwrap();
        assert_ne!((hl.red(), hl.green(), hl.blue()), (40, 60, 90), "highlight stroke is drawn");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
