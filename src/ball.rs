//! The smart ball: while the agent thinks or works on its own, the card
//! collapses into a small animated orb in the quietest screen corner, and
//! comes back as the card the moment the user is needed.
//!
//! Everything here is pure (no clock, no display): [`activity`] maps the
//! machine's state to what the ball should do, [`Ball`] decides when to
//! collapse (only after [`DELAY`], so quick answers never flash a ball), and
//! [`pick_corner`] scores the four corners.
//!
//! Keyboard: while the ball is up the overlay takes no keys at all, not even
//! Escape ([`crate::machine::Keyboard::Passive`]), so the user keeps
//! working undisturbed. Clicking the orb brings back the full card with the
//! current progress; Escape then stops the task as before.

use std::time::{Duration, Instant};

use resvg::tiny_skia::Pixmap;
pub use weaver_orbs::State as OrbState;

use crate::actions::PcAction;
use crate::anchors::Rect;
use crate::machine::State;

/// How long the agent must be busy before the card collapses.
pub const DELAY: Duration = Duration::from_millis(600);
/// Default orb size in px.
pub const SIZE: f64 = 56.0;
/// Distance of the ball's backdrop from the screen edges.
pub const INSET: f64 = 24.0;
/// Padding of the dark backdrop around the orb.
pub const PAD: f64 = 10.0;
/// Side of the square scored at each corner.
pub const REGION: f64 = 240.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Corner {
    /// Tie-break order: bottom-right is the default.
    pub const PREFERENCE: [Corner; 4] = [Corner::BottomRight, Corner::BottomLeft, Corner::TopRight, Corner::TopLeft];

    pub fn parse(s: &str) -> Result<Option<Corner>, String> {
        Ok(match s {
            "auto" => None,
            "tl" => Some(Corner::TopLeft),
            "tr" => Some(Corner::TopRight),
            "bl" => Some(Corner::BottomLeft),
            "br" => Some(Corner::BottomRight),
            other => return Err(format!("--ball-corner {other}: expected auto, tl, tr, bl or br")),
        })
    }

    fn right(self) -> bool {
        matches!(self, Corner::TopRight | Corner::BottomRight)
    }

    fn bottom(self) -> bool {
        matches!(self, Corner::BottomLeft | Corner::BottomRight)
    }

    /// The `side`-sized square in this corner of a `w`x`h` screen, `inset` from the edges.
    pub fn square(self, w: f64, h: f64, side: f64, inset: f64) -> Rect {
        let x = if self.right() { w - inset - side } else { inset };
        let y = if self.bottom() { h - inset - side } else { inset };
        Rect { x, y, w: side, h: side }
    }
}

/// Ball settings from the command line and environment.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BallOptions {
    pub enabled: bool,
    /// Orb size in px.
    pub size: f64,
    /// `None`: pick the least busy corner each time.
    pub corner: Option<Corner>,
}

impl Default for BallOptions {
    fn default() -> Self {
        BallOptions { enabled: true, size: SIZE, corner: None }
    }
}

impl BallOptions {
    /// `WEAVER_OVERLAY_BALL=0` (or `false`/`off`/`no`) turns the ball off
    /// whatever the flag says.
    pub fn with_env(mut self, env: Option<&str>) -> Self {
        if matches!(env.map(str::trim), Some("0" | "false" | "off" | "no")) {
            self.enabled = false;
        }
        self
    }

    /// The backdrop's diameter.
    pub fn diameter(&self) -> f64 {
        self.size + 2.0 * PAD
    }
}

/// What the agent is doing, as far as the ball cares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activity {
    /// Nothing on screen (or fading out): forget the ball.
    Hidden,
    /// The agent works on its own; the orb shows how.
    Busy(OrbState),
    /// A card needs the user: the ball returns as the card.
    NeedsUser,
}

/// The orb for a PC action.
pub fn orb_for(action: &PcAction) -> OrbState {
    match action {
        PcAction::Click { .. } | PcAction::Scroll { .. } | PcAction::Keys(_) | PcAction::Paste { .. } => {
            OrbState::Weaving
        }
        PcAction::OpenUrl(_) => OrbState::Searching,
        PcAction::Run { cmd, .. } if fetches(cmd) => OrbState::Searching,
        PcAction::Run { .. } | PcAction::WriteFile { .. } => OrbState::Working,
        PcAction::LookAtScreen => OrbState::Listening,
    }
}

/// A command that reads the web.
fn fetches(cmd: &str) -> bool {
    cmd.split(|c: char| c.is_whitespace() || c == '|' || c == ';' || c == '&')
        .any(|w| matches!(w, "curl" | "wget" | "xh" | "http" | "lynx" | "w3m") || w.starts_with("http://") || w.starts_with("https://"))
}

/// What the ball should do in `state`. `reply_drawn`: the streaming reply
/// already shows something (a panel or anchors). Within a task, replies are
/// steps and keep the ball; a plain answer brings the card back as soon as
/// it starts to render.
pub fn activity(state: &State, reply_drawn: bool) -> Activity {
    match state {
        State::Idle { .. } | State::Dismissing { .. } => Activity::Hidden,
        State::Interacting { .. } | State::Showing { .. } | State::Permitting { .. } | State::Error { .. } => {
            Activity::NeedsUser
        }
        State::Capturing { .. } => Activity::Busy(OrbState::Listening),
        State::Asking { task: Some(_), .. } => Activity::Busy(OrbState::Solving),
        State::Asking { task: None, .. } => Activity::Busy(OrbState::Breathing),
        State::Streaming { task: Some(_), .. } => Activity::Busy(OrbState::Composing),
        State::Streaming { task: None, .. } if !reply_drawn => Activity::Busy(OrbState::Composing),
        State::Streaming { .. } => Activity::NeedsUser,
        State::Acting { action, .. } | State::Running { action, .. } => Activity::Busy(orb_for(action)),
    }
}

/// The ball's timing: collapse once busy for [`DELAY`], return at once
/// when the user is needed, stay a card once the user opened it.
#[derive(Clone, Debug, Default)]
pub struct Ball {
    busy_since: Option<Instant>,
    collapsed: bool,
    /// The user clicked the orb: show the card for the rest of this stretch.
    opened: bool,
    orb: OrbState,
}

impl Ball {
    /// Feed the current activity; true when the ball is (now) collapsed.
    pub fn update(&mut self, activity: Activity, now: Instant) -> bool {
        match activity {
            Activity::Hidden | Activity::NeedsUser => *self = Ball { orb: self.orb, ..Ball::default() },
            Activity::Busy(orb) => {
                self.orb = orb;
                let since = *self.busy_since.get_or_insert(now);
                if !self.opened && now.saturating_duration_since(since) >= DELAY {
                    self.collapsed = true;
                }
            }
        }
        self.collapsed
    }

    pub fn collapsed(&self) -> bool {
        self.collapsed
    }

    pub fn orb(&self) -> OrbState {
        self.orb
    }

    /// The user clicked the orb: back to the card until the agent next needs them.
    pub fn open(&mut self) {
        self.opened = true;
        self.collapsed = false;
    }

    /// When the ball will collapse if nothing changes (to wake the loop then).
    pub fn deadline(&self) -> Option<Instant> {
        match (self.busy_since, self.collapsed || self.opened) {
            (Some(since), false) => Some(since + DELAY),
            _ => None,
        }
    }
}

/// What is known about the screen when the ball needs a corner. Nothing
/// here is captured for the ball: `shot` is the latest capture the agent
/// already took, if any.
#[derive(Clone, Copy, Debug, Default)]
pub struct Scene<'a> {
    pub width: f64,
    pub height: f64,
    pub shot: Option<&'a Pixmap>,
    /// Top-level windows (X11 `_NET_CLIENT_LIST`), in screen coordinates.
    pub windows: &'a [Rect],
    pub pointer: Option<(f64, f64)>,
    /// The active window, whose title-bar controls sit at its top right.
    pub active: Option<Rect>,
}

/// The least busy corner. With a screenshot, busyness is the edge density
/// of each corner's [`REGION`]; without one, how much of it windows cover
/// and how many window edges cross it. The pointer's corner and the corner
/// with the active window's controls are avoided. Ties (and a screen we
/// know nothing about) go to bottom-right.
pub fn pick_corner(scene: &Scene<'_>) -> Corner {
    let side = REGION.min(scene.width / 2.0).min(scene.height / 2.0).max(1.0);
    let score = |c: Corner| {
        let r = c.square(scene.width, scene.height, side, 0.0);
        let mut s = match scene.shot {
            Some(shot) => edge_density(shot, r),
            None => window_clutter(scene.windows, r),
        };
        let near = r.inflate(side * 0.25);
        if scene.pointer.is_some_and(|(x, y)| near.contains(x, y)) {
            s += 10.0;
        }
        if let Some(a) = scene.active {
            // Close/maximise buttons: the right end of the title bar.
            let controls = Rect { x: a.right() - 160.0, y: a.y, w: 160.0, h: 48.0 };
            if overlap(controls, r) > 0.0 {
                s += 5.0;
            }
        }
        s
    };
    let mut best = (Corner::BottomRight, f64::INFINITY);
    for c in Corner::PREFERENCE {
        let s = score(c);
        // Small differences are noise: keep the preferred corner.
        if s < best.1 - 1e-3 {
            best = (c, s);
        }
    }
    best.0
}

fn overlap(a: Rect, b: Rect) -> f64 {
    let w = (a.right().min(b.right()) - a.x.max(b.x)).max(0.0);
    let h = ((a.y + a.h).min(b.y + b.h) - a.y.max(b.y)).max(0.0);
    w * h
}

/// Share of the region covered by windows (stacked windows add up, capped
/// at 1) plus 0.25 per window edge that runs through it.
fn window_clutter(windows: &[Rect], r: Rect) -> f64 {
    let area = r.w * r.h;
    let covered: f64 = windows.iter().map(|w| overlap(*w, r)).sum::<f64>() / area;
    let edges = windows
        .iter()
        .map(|w| {
            let xs = [w.x, w.right()].iter().filter(|&&x| x > r.x && x < r.right() && w.y < r.y + r.h && w.y + w.h > r.y).count();
            let ys = [w.y, w.y + w.h].iter().filter(|&&y| y > r.y && y < r.y + r.h && w.x < r.right() && w.right() > r.x).count();
            xs + ys
        })
        .sum::<usize>();
    covered.min(1.0) + 0.25 * edges as f64
}

/// Share of sampled pixels in `r` with a strong luminance step to their
/// right or lower sample (0 for a flat area, up to 1).
fn edge_density(shot: &Pixmap, r: Rect) -> f64 {
    let (w, h) = (shot.width() as i64, shot.height() as i64);
    let x0 = (r.x.max(0.0) as i64).min(w - 1);
    let y0 = (r.y.max(0.0) as i64).min(h - 1);
    let x1 = (r.right() as i64).min(w - 1);
    let y1 = ((r.y + r.h) as i64).min(h - 1);
    let data = shot.data();
    let lum = |x: i64, y: i64| {
        let i = ((y * w + x) * 4) as usize;
        0.2126 * f64::from(data[i]) + 0.7152 * f64::from(data[i + 1]) + 0.0722 * f64::from(data[i + 2])
    };
    let (mut edges, mut n) = (0u32, 0u32);
    // Every other pixel, compared with the next sample: thin lines still show.
    let step = 2;
    let mut y = y0;
    while y + step <= y1 {
        let mut x = x0;
        while x + step <= x1 {
            let l = lum(x, y);
            if (l - lum(x + step, y)).abs() > 24.0 || (l - lum(x, y + step)).abs() > 24.0 {
                edges += 1;
            }
            n += 1;
            x += step;
        }
        y += step;
    }
    if n == 0 {
        0.0
    } else {
        f64::from(edges) / f64::from(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::{Consent, Task, Turn};
    use resvg::tiny_skia::{Color, Paint, Transform};

    const W: f64 = 1920.0;
    const H: f64 = 1080.0;

    fn scene() -> Scene<'static> {
        Scene { width: W, height: H, ..Scene::default() }
    }

    fn task() -> Task {
        Task { steps: 1, consent: Consent::PerAction, doing: String::new() }
    }

    fn run(cmd: &str) -> PcAction {
        PcAction::Run { cmd: cmd.into(), cwd: None, why: None }
    }

    #[test]
    fn nothing_known_means_bottom_right() {
        assert_eq!(pick_corner(&scene()), Corner::BottomRight);
    }

    #[test]
    fn avoids_the_pointer_corner() {
        let s = Scene { pointer: Some((W - 30.0, H - 30.0)), ..scene() };
        assert_eq!(pick_corner(&s), Corner::BottomLeft);
    }

    #[test]
    fn avoids_windows_and_the_active_windows_controls() {
        // A window over the bottom-left and bottom-right; a maximised-looking
        // active window puts its controls top-right.
        let windows = [Rect { x: 0.0, y: 600.0, w: W, h: 480.0 }];
        let active = Rect { x: 0.0, y: 0.0, w: W, h: H };
        let s = Scene { windows: &windows, active: Some(active), ..scene() };
        assert_eq!(pick_corner(&s), Corner::TopLeft);
    }

    #[test]
    fn a_screenshot_picks_the_flattest_corner() {
        let mut shot = Pixmap::new(W as u32, H as u32).unwrap();
        shot.fill(Color::WHITE);
        // Stripes (text-like edges) in every corner but the top-left.
        let mut paint = Paint::default();
        paint.set_color(Color::BLACK);
        for c in [Corner::TopRight, Corner::BottomLeft, Corner::BottomRight] {
            let r = c.square(W, H, REGION, 0.0);
            for i in (0..REGION as i32).step_by(6) {
                let line = resvg::tiny_skia::Rect::from_xywh(r.x as f32, r.y as f32 + i as f32, REGION as f32, 2.0).unwrap();
                shot.fill_rect(line, &paint, Transform::identity(), None);
            }
        }
        let s = Scene { shot: Some(&shot), ..scene() };
        assert_eq!(pick_corner(&s), Corner::TopLeft);
        // The screenshot wins over window geometry.
        let windows = [Rect { x: 0.0, y: 0.0, w: 300.0, h: 300.0 }];
        assert_eq!(pick_corner(&Scene { windows: &windows, ..s }), Corner::TopLeft);
    }

    #[test]
    fn corner_squares_are_inset() {
        let r = Corner::BottomRight.square(W, H, 76.0, INSET);
        assert_eq!((r.x, r.y), (W - 24.0 - 76.0, H - 24.0 - 76.0));
        assert_eq!(Corner::TopLeft.square(W, H, 76.0, INSET).x, 24.0);
        assert_eq!(Corner::parse("tr"), Ok(Some(Corner::TopRight)));
        assert_eq!(Corner::parse("auto"), Ok(None));
        assert!(Corner::parse("middle").is_err());
    }

    #[test]
    fn collapses_only_after_the_delay() {
        let t0 = Instant::now();
        let mut b = Ball::default();
        assert!(!b.update(Activity::Busy(OrbState::Breathing), t0));
        assert_eq!(b.deadline(), Some(t0 + DELAY));
        assert!(!b.update(Activity::Busy(OrbState::Breathing), t0 + Duration::from_millis(599)));
        assert!(b.update(Activity::Busy(OrbState::Composing), t0 + DELAY));
        assert_eq!(b.orb(), OrbState::Composing);
        assert_eq!(b.deadline(), None);
    }

    #[test]
    fn a_quick_reply_never_flashes_a_ball() {
        let t0 = Instant::now();
        let mut b = Ball::default();
        b.update(Activity::Busy(OrbState::Breathing), t0);
        assert!(!b.update(Activity::NeedsUser, t0 + Duration::from_millis(400)));
        // The next busy stretch starts its own delay.
        assert!(!b.update(Activity::Busy(OrbState::Breathing), t0 + Duration::from_millis(900)));
        assert!(b.update(Activity::Busy(OrbState::Breathing), t0 + Duration::from_millis(1500)));
    }

    #[test]
    fn returns_when_a_permit_is_needed_and_stays_out_across_hidden_steps() {
        let t0 = Instant::now();
        let mut b = Ball::default();
        b.update(Activity::Busy(OrbState::Solving), t0);
        assert!(b.update(Activity::Busy(OrbState::Solving), t0 + DELAY));
        // Acting hides the overlay but the task goes on: still a ball after.
        let acting = activity(&State::Acting { turns: vec![], action: PcAction::Keys("ctrl+s".into()), task: task() }, false);
        assert_eq!(acting, Activity::Busy(OrbState::Weaving));
        assert!(b.update(acting, t0 + DELAY * 2));
        let permit = activity(&State::Permitting { turns: vec![], action: run("ls"), task: task() }, false);
        assert_eq!(permit, Activity::NeedsUser);
        assert!(!b.update(permit, t0 + DELAY * 3));
    }

    #[test]
    fn clicking_the_orb_keeps_the_card_for_the_stretch() {
        let t0 = Instant::now();
        let mut b = Ball::default();
        b.update(Activity::Busy(OrbState::Working), t0);
        assert!(b.update(Activity::Busy(OrbState::Working), t0 + DELAY));
        b.open();
        assert!(!b.update(Activity::Busy(OrbState::Working), t0 + DELAY * 4));
        assert_eq!(b.deadline(), None);
        b.update(Activity::NeedsUser, t0 + DELAY * 5);
        b.update(Activity::Busy(OrbState::Working), t0 + DELAY * 6);
        assert!(b.update(Activity::Busy(OrbState::Working), t0 + DELAY * 7), "a new stretch collapses again");
    }

    #[test]
    fn states_map_to_orbs() {
        let turns: Vec<Turn> = vec![];
        let a = |s: State| activity(&s, false);
        assert_eq!(a(State::Asking { turns: turns.clone(), task: None }), Activity::Busy(OrbState::Breathing));
        assert_eq!(a(State::Asking { turns: turns.clone(), task: Some(task()) }), Activity::Busy(OrbState::Solving));
        assert_eq!(a(State::Streaming { turns: turns.clone(), reply: String::new(), task: None }), Activity::Busy(OrbState::Composing));
        assert_eq!(
            activity(&State::Streaming { turns: turns.clone(), reply: "x".into(), task: None }, true),
            Activity::NeedsUser,
            "a plain answer brings the card back once it renders"
        );
        assert_eq!(
            activity(&State::Streaming { turns: turns.clone(), reply: "x".into(), task: Some(task()) }, true),
            Activity::Busy(OrbState::Composing)
        );
        assert_eq!(a(State::Running { turns: turns.clone(), action: run("cargo build"), task: task() }), Activity::Busy(OrbState::Working));
        assert_eq!(
            a(State::Running { turns: turns.clone(), action: run("curl -s https://wttr.in/Cairo"), task: task() }),
            Activity::Busy(OrbState::Searching)
        );
        assert_eq!(orb_for(&PcAction::OpenUrl("https://example.com".into())), OrbState::Searching);
        assert_eq!(orb_for(&PcAction::LookAtScreen), OrbState::Listening);
        assert_eq!(orb_for(&PcAction::Paste { text: "hi".into(), terminal: false }), OrbState::Weaving);
        assert_eq!(a(State::Showing { turns: turns.clone() }), Activity::NeedsUser);
        assert_eq!(a(State::Error { message: "x".into(), turns: turns.clone() }), Activity::NeedsUser);
        assert_eq!(a(State::idle()), Activity::Hidden);
    }

    #[test]
    fn env_turns_the_ball_off() {
        assert!(!BallOptions::default().with_env(Some("0")).enabled);
        assert!(BallOptions::default().with_env(Some("1")).enabled);
        assert!(BallOptions::default().with_env(None).enabled);
    }
}
