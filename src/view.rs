//! What the overlay draws: anchors on top of the screen, the reply panel next
//! to them (or the prompt), all faded together. One [`View`] per overlay; it
//! owns every animation and produces a premultiplied RGBA frame plus the
//! rectangles that should take the pointer. The panel is an openui-native
//! [`Surface`], so the prompt, errors and replies all look like OpenUI.

use std::fmt::Write as _;

use openui_lang::parser::parse;
use openui_native::node::esc;
use openui_native::text::{fonts, Weight, FAMILY, TRACKING_EM};
use openui_native::theme as tok;
use openui_native::{paint_svg, NoTools, Surface};
use resvg::tiny_skia::{FilterQuality, IntRect, Pixmap, PixmapPaint, Transform};
use weaver_motion::{Animated, SpringConfig};

use crate::anchors::{self, Anchor, AnchorShape, Rect};
use crate::library::{library, ANCHORS};

/// Width of the reply panel, in screen pixels.
pub const CARD_W: f64 = 440.0;
/// Space between the panel and the screen edge or the anchors it sits next to.
const GAP: f64 = 24.0;
/// Seconds between one anchor appearing and the next.
const ANCHOR_STAGGER: f64 = 0.18;

/// Max's motion rule: things that move are springs of 150–400 ms; things
/// that show progress (an arrow tracing, a box closing in) are slower and
/// critically damped, so they never overshoot.
fn ui_spring() -> SpringConfig {
    SpringConfig::from_duration_bounce(0.3, 0.12).expect("constant spring is valid")
}
fn fade_spring() -> SpringConfig {
    SpringConfig::from_duration_bounce(0.2, 0.0).expect("constant spring is valid")
}
fn progress_spring() -> SpringConfig {
    SpringConfig::from_duration_bounce(0.75, 0.0).expect("constant spring is valid")
}

/// What the panel shows.
#[derive(Clone, Debug, PartialEq)]
pub enum Card {
    None,
    /// The question box.
    Prompt { input: String, question: Option<String> },
    /// Waiting for the first token.
    Thinking { question: String },
    /// A reply (streaming or complete), as OpenUI Lang.
    Reply(String),
    Error(String),
}

/// A string literal in OpenUI Lang (JSON's string syntax).
fn lit(s: &str) -> String {
    serde_json::Value::from(s).to_string()
}

impl Card {
    /// Every card is OpenUI Lang, so all of them look like OpenUI.
    fn source(&self) -> Option<String> {
        let hint = |t: &str| format!("TextContent({}, \"small\")", lit(t));
        match self {
            Card::None => None,
            Card::Reply(text) => Some(text.clone()),
            Card::Prompt { input, question } => {
                let sub = question.as_deref().map_or("null".into(), |q| lit(&format!("Follow-up to: {q}")));
                let value = if input.is_empty() { String::new() } else { format!("{input}▏") };
                Some(format!(
                    "root = Card([CardHeader(\"Ask about your screen\", {sub}), Input(\"question\", \"Where do I change the display scale?\", \"text\", null, {}), {}])",
                    lit(&value),
                    hint("Enter to ask · Esc to close")
                ))
            }
            Card::Thinking { question } => {
                Some(format!("root = Card([CardHeader({}), {}])", lit(question), hint("Looking at your screen…")))
            }
            Card::Error(message) => Some(format!(
                "root = Card([CardHeader(\"weaver-overlay\"), Callout(\"error\", \"Something went wrong\", {}), {}])",
                lit(message),
                hint("Esc to close")
            )),
        }
    }
}

/// An anchor and its entrance (0 → 1).
struct Drawn {
    anchor: Anchor,
    progress: Animated<f64>,
    delay: f64,
}

/// The overlay's picture. Feed it the card and anchors; call [`View::advance`]
/// each frame and [`View::frame`] to draw.
pub struct View {
    width: u32,
    height: u32,
    card: Card,
    panel: Option<Surface>,
    card_h: Animated<f64>,
    card_at: (f64, f64),
    card_alpha: Animated<f64>,
    anchors: Vec<Drawn>,
    opacity: Animated<f64>,
    clock: f64,
}

impl View {
    pub fn new(width: u32, height: u32) -> Self {
        View {
            width,
            height,
            card: Card::None,
            panel: None,
            card_h: Animated::resting(0.0, ui_spring()),
            card_at: (0.0, 0.0),
            card_alpha: Animated::resting(0.0, fade_spring()),
            anchors: Vec::new(),
            opacity: Animated::resting(1.0, fade_spring()),
            clock: 0.0,
        }
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Show `card` with `anchors`. Anchors already on screen keep their
    /// animation; new ones enter one after another.
    pub fn set(&mut self, card: Card, anchors: Vec<Anchor>) -> Result<(), String> {
        self.opacity.set_target(1.0);
        let mut next = Vec::with_capacity(anchors.len());
        let mut fresh = 0.0;
        for anchor in anchors {
            match self.anchors.iter().position(|d| d.anchor.id == anchor.id) {
                Some(i) => {
                    let mut d = self.anchors.swap_remove(i);
                    d.anchor = anchor;
                    next.push(d);
                }
                None => {
                    next.push(Drawn { anchor, progress: Animated::new(0.0, 1.0, progress_spring()), delay: self.clock + fresh });
                    fresh += ANCHOR_STAGGER;
                }
            }
        }
        self.anchors = next;

        if card != self.card {
            self.load(&card)?;
            self.card = card;
        }
        self.card_at = self.place_card();
        Ok(())
    }

    /// Point the panel at `card`'s source. A reply that grows keeps its
    /// surface, so what is already shown keeps its springs and user input.
    fn load(&mut self, card: &Card) -> Result<(), String> {
        let Some(text) = card.source() else {
            self.card_alpha.set_target(0.0);
            return Ok(());
        };
        let result = parse(&text, library());
        match (&mut self.panel, matches!((&self.card, card), (Card::Reply(_), Card::Reply(_)))) {
            (Some(panel), true) => panel.update(result),
            _ => {
                // Only replies stream in; the overlay's own cards appear whole.
                let animate = matches!(card, Card::Reply(_));
                let mut panel = Surface::new(library(), result, CARD_W, Box::new(NoTools), animate)?;
                panel.hosting(ANCHORS);
                self.panel = Some(panel);
            }
        }
        self.retarget_height();
        Ok(())
    }

    fn retarget_height(&mut self) {
        let Some(panel) = &self.panel else { return };
        let h = panel.height().min(f64::from(self.height) - 2.0 * GAP);
        if self.card_alpha.target() == 0.0 {
            self.card_h = Animated::resting(h, ui_spring());
        }
        self.card_h.set_target(h);
        self.card_alpha.set_target(1.0);
    }

    /// Show a reply in OpenUI Lang. `complete` is for the finished reply:
    /// partial anchors are errors then, instead of waiting for more text.
    pub fn show_reply(&mut self, text: &str, complete: bool) -> Result<(), String> {
        let lib = library();
        let tree = openui_lang::runtime::Runtime::mount(parse(text, lib), lib, &[], &mut NoTools).tree();
        let (anchors, panel) = match &tree {
            Some(root) => anchors::split(root, complete)?,
            None => (Vec::new(), false),
        };
        let card = if panel { Card::Reply(text.to_owned()) } else { Card::None };
        self.set(card, anchors)
    }

    /// Fade everything out (Escape).
    pub fn fade_out(&mut self) {
        self.opacity.set_target(0.0);
    }

    /// True once a fade-out has finished.
    pub fn faded_out(&self) -> bool {
        self.opacity.target() == 0.0 && self.opacity.value() <= 0.01
    }

    /// Jump every animation to its end (headless stills, reduced motion).
    pub fn settle(&mut self) {
        for a in [&mut self.card_h, &mut self.card_alpha, &mut self.opacity] {
            *a = Animated::resting(a.target(), a.config());
        }
        for d in &mut self.anchors {
            d.progress = Animated::resting(1.0, progress_spring());
            d.delay = 0.0;
        }
        if let Some(p) = &mut self.panel {
            p.settle();
        }
    }

    /// Step all animations by `dt` seconds. True while anything moves.
    pub fn advance(&mut self, dt: f64) -> bool {
        self.clock += dt;
        let mut moving = self.panel.as_mut().is_some_and(|p| p.advance(dt));
        if moving {
            self.retarget_height();
        }
        moving |= self.card_h.advance(dt);
        moving |= self.card_alpha.advance(dt);
        moving |= self.opacity.advance(dt);
        for d in &mut self.anchors {
            if self.clock >= d.delay {
                moving |= d.progress.advance(dt);
            } else {
                moving = true;
            }
        }
        moving
    }

    /// Where the panel goes: beside the anchors when they leave room, else at
    /// the right edge, vertically next to them.
    fn place_card(&self) -> (f64, f64) {
        let (sw, sh) = (f64::from(self.width), f64::from(self.height));
        let h = self.card_h.target();
        let bounds = self.anchors.iter().map(|d| d.anchor.bounds()).reduce(|a, b| a.union(&b));
        let Some(b) = bounds else {
            // Nothing to point at: centred, a third of the way down, like a
            // launcher.
            return ((sw - CARD_W) / 2.0, (sh / 3.0 - h / 2.0).max(GAP));
        };
        let y = (b.y).clamp(GAP, (sh - h - GAP).max(GAP));
        if b.right() + GAP + CARD_W + GAP <= sw {
            (b.right() + GAP, y)
        } else if b.x - GAP - CARD_W >= GAP {
            (b.x - GAP - CARD_W, y)
        } else {
            (sw - CARD_W - GAP, y)
        }
    }

    /// The panel's rectangle on screen, if it is visible.
    pub fn card_rect(&self) -> Option<Rect> {
        (self.card_alpha.target() > 0.0 && self.panel.is_some()).then(|| Rect {
            x: self.card_at.0,
            y: self.card_at.1,
            w: CARD_W,
            h: self.card_h.value().max(1.0),
        })
    }

    /// Screen rectangles that take the pointer. Only the panel: anchors point
    /// at things the user should be able to click through them.
    pub fn input_rects(&self) -> Vec<Rect> {
        self.card_rect().into_iter().collect()
    }

    /// Everything drawn this frame, for damage tracking.
    pub fn bounds(&self) -> Option<Rect> {
        let anchors = self.anchors.iter().map(|d| d.anchor.bounds().inflate(40.0));
        self.card_rect().map(|r| r.inflate(12.0)).into_iter().chain(anchors).reduce(|a, b| a.union(&b))
    }

    pub fn anchor_count(&self) -> usize {
        self.anchors.len()
    }

    /// The panel is showing `unsupported:` or parse-issue notes.
    pub fn panel_issues(&self) -> bool {
        self.panel.as_ref().is_some_and(Surface::has_issues)
    }

    /// Press the panel at screen point `(x, y)`.
    pub fn press_at(&mut self, x: f64, y: f64) -> Result<Press, String> {
        let (Some(card), Some(panel)) = (self.card_rect().filter(|r| r.contains(x, y)), &mut self.panel) else {
            return Ok(Press::Outside);
        };
        let events = panel.press(x - card.x, y - card.y);
        self.retarget_height();
        match events.into_iter().next() {
            None => Ok(Press::Card),
            Some(e) if e.kind == "continue_conversation" && e.message.is_empty() => {
                Err("that button's message hasn't arrived yet".into())
            }
            Some(e) if e.kind == "continue_conversation" => Ok(Press::ToAssistant(e.message)),
            Some(e) => Err(format!("the button runs `{}`; the overlay only runs @ToAssistant", e.kind)),
        }
    }

    /// Draw the frame: transparent except for what the overlay shows.
    pub fn frame(&self) -> Result<Pixmap, String> {
        let mut out = Pixmap::new(self.width, self.height).expect("screen size is non-zero");
        self.draw(&mut out)?;
        Ok(out)
    }

    /// Draw onto `target` (a transparent frame, or a screenshot when headless).
    pub fn draw(&self, target: &mut Pixmap) -> Result<(), String> {
        let opacity = self.opacity.value().clamp(0.0, 1.0) as f32;
        if opacity <= 0.0 {
            return Ok(());
        }
        let mut layer = Pixmap::new(self.width, self.height).expect("screen size is non-zero");
        let svg = self.anchor_svg()?;
        if !svg.is_empty() {
            paint_svg(&svg, &mut layer, 0.0, 0.0)?;
        }
        if let (Some(rect), Some(panel)) = (self.card_rect(), &self.panel) {
            let alpha = self.card_alpha.value().clamp(0.0, 1.0) as f32;
            let full = panel.frame(None)?;
            // The panel grows with a spring; show only what has opened so far.
            let shown = IntRect::from_xywh(0, 0, full.width(), (rect.h.ceil() as u32).clamp(1, full.height()))
                .and_then(|r| full.clone_rect(r))
                .ok_or("the panel has no area")?;
            // Rises 8px into place as it fades in.
            let rise = f64::from((1.0 - alpha) * 8.0);
            layer.draw_pixmap(
                rect.x as i32,
                (rect.y + rise) as i32,
                shown.as_ref(),
                &PixmapPaint { opacity: alpha, ..PixmapPaint::default() },
                Transform::identity(),
                None,
            );
        }
        target.draw_pixmap(
            0,
            0,
            layer.as_ref(),
            &PixmapPaint { opacity, quality: FilterQuality::Nearest, ..PixmapPaint::default() },
            Transform::identity(),
            None,
        );
        Ok(())
    }

    /// The anchors as one SVG over the whole screen, in OpenUI's tokens: the
    /// accent for what is pointed at, the panel surface for captions.
    fn anchor_svg(&self) -> Result<String, String> {
        let visible: Vec<_> = self
            .anchors
            .iter()
            .filter(|d| d.progress.value() > 0.001)
            .collect();
        if visible.is_empty() {
            return Ok(String::new());
        }
        let f = fonts()?;
        let accent = tok::ACCENT.0;
        let on = tok::ON_ACCENT.0;
        let surface = tok::SURFACE.0;
        let mut s = String::new();
        let _ = write!(
            s,
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" font-family="{FAMILY}"><defs><marker id="tip" viewBox="0 0 10 10" refX="7" refY="5" markerWidth="4" markerHeight="4" orient="auto-start-reverse"><path d="M0 0 L10 5 L0 10 z" fill="{accent}"/></marker></defs>"#,
            w = self.width,
            h = self.height,
        );
        let label_w = |t: &str, px: f64| f.width(t, px, Weight::Medium);
        for d in visible {
            // Critically damped, so `p` only climbs to 1.
            let p = d.progress.value().clamp(0.0, 1.0);
            match &d.anchor.shape {
                AnchorShape::Highlight { rect, label } => {
                    // Closes in from 12px larger onto its box.
                    let r = rect.inflate(4.0 + (1.0 - p) * 12.0);
                    let _ = write!(
                        s,
                        r#"<rect x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}" rx="10" fill="{accent}" fill-opacity="{:.3}" stroke="{accent}" stroke-width="2" stroke-opacity="{p:.3}"/>"#,
                        r.x,
                        r.y,
                        r.w,
                        r.h,
                        0.08 * p,
                    );
                    if let Some(label) = label {
                        let w = label_w(label, 14.0) + 20.0;
                        let (lx, ly) = (r.x, (r.y - 32.0).max(2.0));
                        let _ = write!(
                            s,
                            r#"<g opacity="{p:.3}"><rect x="{lx:.1}" y="{ly:.1}" width="{w:.1}" height="26" rx="8" fill="{accent}"/><text x="{:.1}" y="{:.1}" font-size="14" font-weight="500" letter-spacing="{:.2}" fill="{on}">{}</text></g>"#,
                            lx + 10.0,
                            ly + 17.5,
                            TRACKING_EM * 14.0,
                            esc(label),
                        );
                    }
                }
                AnchorShape::Arrow { from, to } => {
                    // The shaft traces itself from the tail.
                    let (ex, ey) = (from.x + (to.x - from.x) * p, from.y + (to.y - from.y) * p);
                    let _ = write!(
                        s,
                        r#"<line x1="{:.1}" y1="{:.1}" x2="{ex:.1}" y2="{ey:.1}" stroke="{surface}" stroke-opacity="0.6" stroke-width="6" stroke-linecap="round"/><line x1="{:.1}" y1="{:.1}" x2="{ex:.1}" y2="{ey:.1}" stroke="{accent}" stroke-width="3" stroke-linecap="round" marker-end="url(#tip)"/>"#,
                        from.x, from.y, from.x, from.y,
                    );
                }
                AnchorShape::Step { n, at, text } => {
                    let tw = label_w(text, 14.0) + 24.0;
                    // Captions near the right edge go on the marker's left so
                    // they stay readable.
                    let left = at.x + 22.0 + tw > self.width as f64 - 8.0;
                    let bx = if left { at.x - 22.0 - tw } else { at.x + 22.0 };
                    let _ = write!(
                        s,
                        r#"<g opacity="{p:.3}"><rect x="{:.1}" y="{:.1}" width="{tw:.1}" height="30" rx="10" fill="{surface}" fill-opacity="0.96" {}/><text x="{:.1}" y="{:.1}" font-size="14" font-weight="500" letter-spacing="{:.2}" {}>{}</text></g><g transform="translate({:.1} {:.1}) scale({p:.3})"><circle r="14" fill="{accent}"/><text y="5" text-anchor="middle" font-size="14" font-weight="600" fill="{on}">{n}</text></g>"#,
                        bx,
                        at.y - 15.0,
                        tok::BORDER_INTERACTIVE.stroke_attr(),
                        bx + 12.0,
                        at.y + 5.0,
                        TRACKING_EM * 14.0,
                        tok::TEXT.fill_attr(),
                        esc(text),
                        at.x,
                        at.y,
                    );
                }
            }
        }
        s.push_str("</svg>");
        Ok(s)
    }
}

/// What a press on the overlay did.
#[derive(Clone, Debug, PartialEq)]
pub enum Press {
    /// Not on the panel.
    Outside,
    /// On the panel, but not on a button.
    Card,
    /// Send this to the model as the next user turn.
    ToAssistant(String),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anchors::Point;

    fn alpha_at(p: &Pixmap, x: u32, y: u32) -> u8 {
        p.pixel(x, y).unwrap().alpha()
    }

    #[test]
    fn empty_view_is_fully_transparent_and_takes_no_input() {
        let v = View::new(320, 200);
        let f = v.frame().unwrap();
        assert!(f.pixels().iter().all(|p| p.alpha() == 0));
        assert!(v.input_rects().is_empty());
    }

    #[test]
    fn prompt_card_is_centred_and_is_the_only_input() {
        let mut v = View::new(1280, 720);
        v.set(
            Card::Prompt {
                input: "hi".into(),
                question: None,
            },
            vec![],
        )
        .unwrap();
        v.settle();
        let r = v.card_rect().unwrap();
        assert!((r.x + r.w / 2.0 - 640.0).abs() < 1.0, "{r:?}");
        assert_eq!(v.input_rects(), vec![r]);
        let f = v.frame().unwrap();
        assert_eq!(alpha_at(&f, (r.x + 40.0) as u32, (r.y + 40.0) as u32), 255);
        assert_eq!(alpha_at(&f, 5, 5), 0);
    }

    #[test]
    fn card_sits_beside_the_anchors_and_anchors_are_click_through() {
        let mut v = View::new(1920, 1080);
        let hl = Anchor {
            id: "h".into(),
            shape: AnchorShape::Highlight {
                rect: Rect {
                    x: 100.0,
                    y: 300.0,
                    w: 200.0,
                    h: 50.0,
                },
                label: None,
            },
        };
        v.set(Card::Error("x".into()), vec![hl]).unwrap();
        v.settle();
        let card = v.card_rect().unwrap();
        assert!(
            card.x >= 300.0,
            "card should be right of the highlight: {card:?}"
        );
        let f = v.frame().unwrap();
        // The highlight's stroke is drawn…
        assert!(alpha_at(&f, 100 - 4, 325) > 0);
        // …but only the card takes input.
        assert!(v.input_rects().iter().all(|r| !r.contains(150.0, 325.0)));
    }

    #[test]
    fn anchors_enter_one_after_another_without_overshoot() {
        let mut v = View::new(800, 600);
        let step = |id: &str, n| Anchor {
            id: id.into(),
            shape: AnchorShape::Step {
                n,
                at: Point {
                    x: 100.0,
                    y: 100.0 * n as f64,
                },
                text: "t".into(),
            },
        };
        v.set(Card::None, vec![step("a", 1), step("b", 2)]).unwrap();
        v.advance(0.1);
        assert!(v.anchors[0].progress.value() > 0.0);
        assert_eq!(
            v.anchors[1].progress.value(),
            0.0,
            "second step waits its turn"
        );
        let mut t = 0.1;
        while v.advance(1.0 / 60.0) {
            t += 1.0 / 60.0;
            assert!(
                v.anchors.iter().all(|d| d.progress.value() <= 1.0 + 1e-6),
                "progress overshot"
            );
        }
        assert!(v
            .anchors
            .iter()
            .all(|d| (d.progress.value() - 1.0).abs() < 0.01));
        assert!((0.6..2.0).contains(&t), "progress took {t}s");
    }

    #[test]
    fn fade_out_ends_transparent() {
        let mut v = View::new(640, 480);
        v.set(Card::Error("boom".into()), vec![]).unwrap();
        v.settle();
        v.fade_out();
        let mut frames = 0;
        while !v.faded_out() {
            v.advance(1.0 / 60.0);
            frames += 1;
            assert!(frames < 600, "fade never finished");
        }
        assert!(v.frame().unwrap().pixels().iter().all(|p| p.alpha() <= 3));
    }

    #[test]
    fn to_assistant_button_returns_its_message() {
        let reply = "root = Card([TextContent(\"Wi-Fi is off.\"), Buttons([Button(\"Next step\", Action([@ToAssistant(\"show me the next step\")]))])])";
        let mut v = View::new(1280, 720);
        v.show_reply(reply, true).unwrap();
        v.settle();
        let card = v.card_rect().unwrap();
        // The button row sits under the text, at the panel's left padding.
        let hit = (0..card.h as i32)
            .map(|dy| v.press_at(card.x + 30.0, card.y + dy as f64).unwrap())
            .find(|p| *p != Press::Card);
        assert_eq!(
            hit,
            Some(Press::ToAssistant("show me the next step".into()))
        );
        assert_eq!(v.press_at(1.0, 1.0).unwrap(), Press::Outside);
    }
}
