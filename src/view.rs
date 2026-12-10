//! What the overlay draws: anchors on top of the screen, the reply card next
//! to them (or the prompt), all faded together. One [`View`] per overlay; it
//! owns every animation and produces a premultiplied RGBA frame plus the
//! rectangles that should take the pointer.

use std::fmt::Write as _;
use std::sync::OnceLock;

use resvg::tiny_skia::{
    FillRule, FilterQuality, IntSize, Mask, Paint, PathBuilder, Pixmap, PixmapPaint, Shader, Transform,
};
use resvg::usvg;
use weaver_genui::render::{Scene, SvgRenderer, Theme};
use weaver_genui::layout::DocumentLayout;
use weaver_genui::{Activation, Document, Json, Node};
use weaver_motion::{Animated, MotionToken, SpringConfig};

use crate::anchors::{self, Anchor, AnchorShape, Rect};

/// Width of the reply card, in screen pixels.
pub const CARD_W: f64 = 440.0;
/// Space between the card and the screen edge or the anchors it sits next to.
const GAP: f64 = 24.0;
/// Seconds between one anchor appearing and the next.
const ANCHOR_STAGGER: f64 = 0.18;
/// Command id that sends a message back to the model (the weaver_ui JSON
/// spelling of OpenUI's `@ToAssistant`).
pub const TO_ASSISTANT: &str = "to_assistant";

fn spring(token: MotionToken) -> SpringConfig {
    token.spring_config().expect("spatial tokens are springs")
}

/// The overlay theme: Rune's shapes on a dark surface, so it reads on top of
/// any desktop.
pub fn theme() -> Theme {
    Theme { accent: "#4bc6e9".into(), on_accent: "#081218".into(), ..Theme::dark() }
}

fn fonts() -> &'static usvg::FontdbResolver {
    // Loading system fonts takes ~100 ms; do it once per process, not per frame.
    static FONTS: OnceLock<usvg::FontdbResolver> = OnceLock::new();
    FONTS.get_or_init(|| {
        usvg::FontdbResolver::new(|| {
            let mut db = usvg::fontdb::Database::new();
            db.load_system_fonts();
            // Rune asks for Inter / Geist Mono; on machines without them this
            // is the fallback, instead of whatever font sorts first.
            db.set_sans_serif_family("DejaVu Sans");
            db.set_monospace_family("DejaVu Sans Mono");
            db
        })
    })
}

/// Rasterise `svg` into `target` at `(x, y)`.
pub fn paint_svg(svg: &str, target: &mut Pixmap, x: f32, y: f32) -> Result<(), String> {
    let resolvers = usvg::Resolvers { font: fonts(), ..usvg::Resolvers::default() };
    let tree = usvg::Tree::from_str(svg, &usvg::Options::default(), &resolvers)
        .map_err(|e| format!("weaver_ui produced invalid SVG: {e}"))?;
    resvg::render(&tree, Transform::from_translate(x, y), &mut target.as_mut());
    Ok(())
}

/// What the card shows.
#[derive(Clone, Debug, PartialEq)]
pub enum Card {
    None,
    /// The question box.
    Prompt { input: String, question: Option<String> },
    /// Waiting for the first token.
    Thinking { question: String },
    /// A reply (streaming or complete).
    Reply(Box<Document>),
    Error(String),
}

fn page(children: Vec<Node>) -> Document {
    Document::new("overlay", Node::new("page", "page").children(children))
}

impl Card {
    fn document(&self) -> Option<Document> {
        match self {
            Card::None => None,
            Card::Reply(doc) => Some((**doc).clone()),
            Card::Prompt { input, question } => {
                let mut kids = Vec::new();
                if let Some(q) = question {
                    kids.push(Node::new("asked", "text").prop("text", format!("Follow-up to: {q}")));
                }
                kids.push(Node::new("title", "header").prop("title", "Ask about your screen"));
                kids.push(
                    Node::new("prompt", "input")
                        .prop("label", "Question")
                        .prop("placeholder", "Where do I change the display scale?")
                        .prop("value", format!("{input}▏")),
                );
                kids.push(Node::new("hint", "text").prop("text", "Enter to ask · Esc to close"));
                Some(page(kids))
            }
            Card::Thinking { question } => Some(page(vec![
                Node::new("q", "header").prop("title", question.clone()),
                Node::new("wait", "loading").prop("message", "Looking at your screen…"),
            ])),
            Card::Error(message) => Some(page(vec![
                Node::new("title", "header").prop("title", "weaver-overlay"),
                Node::new("err", "error").prop("message", message.clone()),
                Node::new("hint", "text").prop("text", "Esc to close"),
            ])),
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
    scene: Scene,
    card: Card,
    doc: Option<Document>,
    layout: DocumentLayout,
    card_h: Animated<f64>,
    card_at: (f64, f64),
    card_alpha: Animated<f64>,
    anchors: Vec<Drawn>,
    opacity: Animated<f64>,
    clock: f64,
}

impl View {
    pub fn new(width: u32, height: u32) -> Self {
        let max_h = (height as f64 - 2.0 * GAP).max(120.0);
        View {
            width,
            height,
            scene: Scene::new(SvgRenderer::new(CARD_W, max_h).theme(theme())),
            card: Card::None,
            doc: None,
            layout: DocumentLayout::new(),
            card_h: Animated::resting(0.0, spring(MotionToken::DefaultSpatial)),
            card_at: (0.0, 0.0),
            card_alpha: Animated::resting(0.0, spring(MotionToken::GentleSpatial)),
            anchors: Vec::new(),
            opacity: Animated::resting(1.0, spring(MotionToken::GentleSpatial)),
            clock: 0.0,
        }
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Show `card` with `anchors`. Anchors already on screen keep their
    /// animation; new ones enter one after another.
    pub fn set(&mut self, card: Card, anchors: Vec<Anchor>) {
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
                    next.push(Drawn {
                        anchor,
                        progress: Animated::new(0.0, 1.0, spring(MotionToken::ExpressiveSpatial)),
                        delay: self.clock + fresh,
                    });
                    fresh += ANCHOR_STAGGER;
                }
            }
        }
        self.anchors = next;

        if card != self.card {
            self.card = card;
            self.doc = self.card.document();
            if let Some(doc) = &self.doc {
                self.scene.show(doc);
                let max_h = self.height as f64 - 2.0 * GAP;
                self.layout = doc.layout(CARD_W, max_h);
                let h = content_height(doc, &self.layout).min(max_h);
                if self.card_alpha.target() == 0.0 {
                    self.card_h.snap(h);
                }
                self.card_h.set_target(h);
                self.card_alpha.set_target(1.0);
            } else {
                self.card_alpha.set_target(0.0);
            }
        }
        self.card_at = self.place_card();
    }

    /// Show a complete reply document.
    pub fn show_reply(&mut self, doc: &Document) -> Result<(), String> {
        let (anchors, card) = anchors::split(doc)?;
        let card = card.map_or(Card::None, |d| Card::Reply(Box::new(d)));
        self.set(card, anchors);
        Ok(())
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
        self.scene.settle();
        self.card_h.settle();
        self.card_alpha.settle();
        self.opacity.settle();
        for d in &mut self.anchors {
            d.progress.settle();
        }
    }

    /// Step all animations by `dt` seconds. True while anything moves.
    pub fn advance(&mut self, dt: f64) -> bool {
        self.clock += dt;
        let mut moving = self.scene.advance(dt);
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

    /// Where the card goes: beside the anchors when they leave room, else at
    /// the right edge, vertically next to them.
    fn place_card(&self) -> (f64, f64) {
        let (sw, sh) = (self.width as f64, self.height as f64);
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

    /// The card's rectangle on screen, if it is visible.
    pub fn card_rect(&self) -> Option<Rect> {
        (self.card_alpha.target() > 0.0 && self.doc.is_some()).then(|| Rect {
            x: self.card_at.0,
            y: self.card_at.1,
            w: CARD_W,
            h: self.card_h.value().max(1.0),
        })
    }

    /// Screen rectangles that take the pointer. Only the card: anchors point
    /// at things the user should be able to click through them.
    pub fn input_rects(&self) -> Vec<Rect> {
        self.card_rect().into_iter().collect()
    }

    /// Everything drawn this frame, for damage tracking.
    pub fn bounds(&self) -> Option<Rect> {
        let anchors = self.anchors.iter().map(|d| d.anchor.bounds().inflate(40.0));
        self.card_rect()
            .map(|r| r.inflate(24.0))
            .into_iter()
            .chain(anchors)
            .reduce(|a, b| a.union(&b))
    }

    /// Press the card at screen point `(x, y)`.
    pub fn press_at(&mut self, x: f64, y: f64) -> Result<Press, String> {
        let Some(card) = self.card_rect().filter(|r| r.contains(x, y)) else {
            return Ok(Press::Outside);
        };
        let Some(doc) = self.doc.as_mut() else {
            return Ok(Press::Outside);
        };
        let act = doc
            .press_at(&self.layout, x - card.x, y - card.y)
            .map_err(|e| format!("pressing the card failed: {e}"))?;
        match act {
            Activation::None => Ok(Press::Card),
            Activation::Changed => {
                let doc = doc.clone();
                self.scene.show(&doc);
                Ok(Press::Card)
            }
            Activation::Command { command_id, args } if command_id == TO_ASSISTANT => {
                match args.as_ref().and_then(|a| a.get("message")) {
                    Some(Json::Str(m)) => Ok(Press::ToAssistant(m.clone())),
                    _ => Err(format!("`{TO_ASSISTANT}` needs args {{\"message\": \"...\"}}, got {args:?}")),
                }
            }
            Activation::Command { command_id, .. } => {
                Err(format!("the reply used command `{command_id}`; the overlay only runs `{TO_ASSISTANT}`"))
            }
            Activation::Emit { node_id, event, .. } => {
                Err(format!("the reply emitted `{event}` from `{node_id}`; the overlay only runs `{TO_ASSISTANT}`"))
            }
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
        let svg = self.anchor_svg();
        if !svg.is_empty() {
            paint_svg(&svg, &mut layer, 0.0, 0.0)?;
        }
        if let Some(rect) = self.card_rect() {
            self.draw_card(&mut layer, rect)?;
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

    fn draw_card(&self, layer: &mut Pixmap, rect: Rect) -> Result<(), String> {
        let alpha = self.card_alpha.value().clamp(0.0, 1.0) as f32;
        let (w, h) = (rect.w.ceil() as u32, rect.h.ceil() as u32);
        let Some(mut card) = Pixmap::new(w, h) else { return Ok(()) };
        paint_svg(&self.scene.svg(), &mut card, 0.0, 0.0)?;

        // Shadow first, then the card clipped to a rounded rectangle.
        let r = theme().radius as f32 + 4.0;
        let (x, y) = (rect.x as f32, rect.y as f32);
        for (spread, a) in [(18.0, 0.10), (8.0, 0.16)] {
            if let Some(path) = rounded(x - spread / 2.0, y - spread / 4.0, w as f32 + spread, h as f32 + spread, r + spread)
            {
                let mut paint = Paint::default();
                paint.set_color_rgba8(0, 0, 0, (255.0 * a * alpha) as u8);
                paint.anti_alias = true;
                layer.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
            }
        }
        let size = IntSize::from_wh(w, h).expect("card is non-empty");
        let mut mask = Mask::new(size.width(), size.height()).expect("card is non-empty");
        if let Some(path) = rounded(0.0, 0.0, w as f32, h as f32, r) {
            mask.fill_path(&path, FillRule::Winding, true, Transform::identity());
        }
        card.apply_mask(&mask);
        let rise = (1.0 - alpha) * 12.0;
        layer.draw_pixmap(
            x as i32,
            (y + rise) as i32,
            card.as_ref(),
            &PixmapPaint { opacity: alpha, ..PixmapPaint::default() },
            Transform::identity(),
            None,
        );
        if let Some(path) = rounded(x + 0.5, y + rise + 0.5, w as f32 - 1.0, h as f32 - 1.0, r) {
            let mut paint = Paint { shader: Shader::SolidColor(resvg::tiny_skia::Color::from_rgba8(75, 198, 233, (90.0 * alpha) as u8)), ..Paint::default() };
            paint.anti_alias = true;
            layer.stroke_path(&path, &paint, &resvg::tiny_skia::Stroke { width: 1.0, ..Default::default() }, Transform::identity(), None);
        }
        Ok(())
    }

    /// The anchors as one SVG over the whole screen.
    fn anchor_svg(&self) -> String {
        let visible: Vec<_> = self.anchors.iter().filter(|d| d.progress.value() > 0.001).collect();
        if visible.is_empty() {
            return String::new();
        }
        let t = theme();
        let accent = &t.accent;
        let mut s = String::new();
        let _ = write!(
            s,
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" font-family="Inter, DejaVu Sans, sans-serif"><defs><marker id="tip" viewBox="0 0 10 10" refX="7" refY="5" markerWidth="5" markerHeight="5" orient="auto-start-reverse"><path d="M0 0 L10 5 L0 10 z" fill="{accent}"/></marker></defs>"#,
            w = self.width,
            h = self.height,
        );
        for d in visible {
            let p = d.progress.value();
            let fade = p.clamp(0.0, 1.0);
            match &d.anchor.shape {
                AnchorShape::Highlight { rect, label } => {
                    // Grows from 12px larger to its box: draws the eye in.
                    let grow = (1.0 - p) * 12.0;
                    let r = rect.inflate(4.0 + grow);
                    let _ = write!(
                        s,
                        r#"<rect x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}" rx="10" fill="{accent}" fill-opacity="{:.3}" stroke="{accent}" stroke-width="3" stroke-opacity="{fade:.3}"/>"#,
                        r.x, r.y, r.w, r.h, 0.10 * fade,
                    );
                    if let Some(label) = label {
                        let w = label.chars().count() as f64 * 7.6 + 20.0;
                        let (lx, ly) = (r.x, (r.y - 30.0).max(2.0));
                        let _ = write!(
                            s,
                            r#"<g opacity="{fade:.3}"><rect x="{lx:.1}" y="{ly:.1}" width="{w:.1}" height="24" rx="12" fill="{accent}"/><text x="{:.1}" y="{:.1}" font-size="13" font-weight="600" fill="{on}">{}</text></g>"#,
                            lx + 10.0,
                            ly + 16.5,
                            esc(label),
                            on = t.on_accent,
                        );
                    }
                }
                AnchorShape::Arrow { from, to } => {
                    // The shaft draws itself from the tail.
                    let (dx, dy) = (to.x - from.x, to.y - from.y);
                    let (ex, ey) = (from.x + dx * fade, from.y + dy * fade);
                    let _ = write!(
                        s,
                        r##"<line x1="{:.1}" y1="{:.1}" x2="{ex:.1}" y2="{ey:.1}" stroke="#081218" stroke-opacity="0.45" stroke-width="7" stroke-linecap="round"/><line x1="{:.1}" y1="{:.1}" x2="{ex:.1}" y2="{ey:.1}" stroke="{accent}" stroke-width="4" stroke-linecap="round" marker-end="url(#tip)"/>"##,
                        from.x, from.y, from.x, from.y,
                    );
                }
                AnchorShape::Step { n, at, text } => {
                    let scale = p.max(0.0);
                    let tw = text.chars().count() as f64 * 7.8 + 24.0;
                    // Callouts near the right edge go on the marker's left so
                    // they stay readable.
                    let left = at.x + 22.0 + tw > self.width as f64 - 8.0;
                    let bx = if left { at.x - 22.0 - tw } else { at.x + 22.0 };
                    let _ = write!(
                        s,
                        r##"<g opacity="{fade:.3}"><rect x="{:.1}" y="{:.1}" width="{tw:.1}" height="28" rx="8" fill="#10161c" fill-opacity="0.92" stroke="{accent}" stroke-opacity="0.5"/><text x="{:.1}" y="{:.1}" font-size="14" font-weight="500" fill="#e8eef2">{}</text></g><g transform="translate({:.1} {:.1}) scale({scale:.3})"><circle r="15" fill="{accent}" stroke="#081218" stroke-opacity="0.5" stroke-width="2"/><text y="5" text-anchor="middle" font-size="15" font-weight="700" fill="{on}">{n}</text></g>"##,
                        bx,
                        at.y - 14.0,
                        bx + 12.0,
                        at.y + 5.0,
                        esc(text),
                        at.x,
                        at.y,
                        on = t.on_accent,
                    );
                }
            }
        }
        s.push_str("</svg>");
        s
    }
}

/// What a press on the overlay did.
#[derive(Clone, Debug, PartialEq)]
pub enum Press {
    /// Not on the card.
    Outside,
    /// On the card, handled locally (or nothing to press).
    Card,
    /// Send this to the model as the next user turn.
    ToAssistant(String),
}

fn content_height(doc: &Document, layout: &DocumentLayout) -> f64 {
    let root = &doc.root.id;
    let bottom = doc
        .root
        .children
        .iter()
        .filter_map(|c| layout.get(&c.id))
        .map(|r| r.y + r.height)
        .fold(0.0, f64::max);
    let pad = layout.get(root).map_or(0.0, |r| r.y);
    // The page's bottom padding matches its top (24px, layout.rs).
    (bottom + 24.0 + pad).max(64.0)
}

fn rounded(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<resvg::tiny_skia::Path> {
    let r = r.min(w / 2.0).min(h / 2.0);
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.quad_to(x + w, y, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.quad_to(x + w, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.quad_to(x, y + h, x, y + h - r);
    pb.line_to(x, y + r);
    pb.quad_to(x, y, x + r, y);
    pb.close();
    pb.finish()
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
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
        v.set(Card::Prompt { input: "hi".into(), question: None }, vec![]);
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
            shape: AnchorShape::Highlight { rect: Rect { x: 100.0, y: 300.0, w: 200.0, h: 50.0 }, label: None },
        };
        v.set(Card::Error("x".into()), vec![hl]);
        v.settle();
        let card = v.card_rect().unwrap();
        assert!(card.x >= 300.0, "card should be right of the highlight: {card:?}");
        let f = v.frame().unwrap();
        // The highlight's stroke is drawn…
        assert!(alpha_at(&f, 100 - 4, 325) > 0);
        // …but only the card takes input.
        assert!(v.input_rects().iter().all(|r| !r.contains(150.0, 325.0)));
    }

    #[test]
    fn anchors_enter_one_after_another() {
        let mut v = View::new(800, 600);
        let step = |id: &str, n| Anchor {
            id: id.into(),
            shape: AnchorShape::Step { n, at: Point { x: 100.0, y: 100.0 * n as f64 }, text: "t".into() },
        };
        v.set(Card::None, vec![step("a", 1), step("b", 2)]);
        v.advance(0.1);
        assert!(v.anchors[0].progress.value() > 0.0);
        assert_eq!(v.anchors[1].progress.value(), 0.0, "second step waits its turn");
        while v.advance(1.0 / 60.0) {}
        assert!(v.anchors.iter().all(|d| (d.progress.value() - 1.0).abs() < 0.01));
    }

    #[test]
    fn fade_out_ends_transparent() {
        let mut v = View::new(640, 480);
        v.set(Card::Error("boom".into()), vec![]);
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
        let json = r#"{"version":"1.0","document_id":"r","revision":1,"root":{"id":"page","type":"page","children":[
          {"id":"next","type":"button","props":{"label":"Next step"},
           "actions":[{"on":"press","action":{"kind":"invoke_registered_command","command_id":"to_assistant","args":{"message":"show me the next step"}}}]}]}}"#;
        let doc = Document::from_json_with(json, anchors::catalog()).unwrap();
        let mut v = View::new(1280, 720);
        v.show_reply(&doc).unwrap();
        v.settle();
        let card = v.card_rect().unwrap();
        let b = v.layout["next"];
        let press = v.press_at(card.x + b.x + 5.0, card.y + b.y + 5.0).unwrap();
        assert_eq!(press, Press::ToAssistant("show me the next step".into()));
        assert_eq!(v.press_at(1.0, 1.0).unwrap(), Press::Outside);
    }
}
