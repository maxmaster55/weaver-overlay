//! What the overlay draws: anchors on top of the screen, the reply panel next
//! to them (or the prompt), all faded together. One [`View`] per overlay; it
//! owns every animation and keeps a premultiplied RGBA frame, redrawn only
//! where something changed, plus the rectangles that should take the pointer. The panel is an openui-native
//! [`Surface`], so the prompt, errors and replies all look like OpenUI.

use std::cell::RefCell;
use std::fmt::Write as _;
use std::rc::Rc;

use openui_lang::parser::{parse, ParseResult};
use openui_lang::runtime::{Runtime, ToolProvider};
use openui_lang::value::Value;
use openui_native::text::{fonts, Weight, FAMILY, TRACKING_EM};
use openui_native::theme as tok;
use openui_native::{esc, motion, paint_svg, NoTools, Surface};
use resvg::tiny_skia::{self, BlendMode, FilterQuality, Paint, Pattern, Pixmap, PixmapMut, SpreadMode, Transform};
use weaver_motion::Animated;
use weaver_orbs::Orb;

use crate::actions::{self, PcAction};
use crate::anchors::{self, Anchor, AnchorShape, Rect};
use crate::ball::OrbState;
use crate::machine::Permit;
use crate::library::{library, ANCHORS};
use crate::machine::Shot;

/// Compact width of the panel (prompt, short answers, permits), in screen pixels.
pub const CARD_W: f64 = 440.0;
/// The widest a rich answer gets; never more than [`WIDE_SHARE`] of the screen.
const WIDE_MAX: f64 = 960.0;
const WIDE_SHARE: f64 = 0.55;
/// A card taller than this many times its width would rather be wider.
const TALL: f64 = 1.3;
/// Width steps tried when a card is too tall.
const WIDEN_STEP: f64 = 120.0;
/// Most of the screen height a card takes; the rest of it scrolls.
const HEIGHT_SHARE: f64 = 0.8;
/// Characters per line and lines shown of a command on the permission card.
const CODE_COLS: usize = 46;
const CODE_LINES: usize = 6;
/// Space between the panel and the screen edge or the anchors it sits next to.
const GAP: f64 = 24.0;
/// Seconds between one anchor appearing and the next.
const ANCHOR_STAGGER: f64 = 0.18;

/// What the panel shows.
#[derive(Clone, Debug, PartialEq)]
pub enum Card {
    None,
    /// The question box. `question` is the one being followed up;
    /// `selection` says the selected text goes along.
    Prompt { input: String, question: Option<String>, selection: bool },
    /// Waiting for the first token; `progress` is the running task's line.
    Thinking { question: String, progress: Option<String> },
    /// A reply (streaming or complete); its parse goes straight to the panel.
    Reply,
    /// Asking before a PC action runs: what will happen, in plain words.
    /// `detail` is the exact command or file (a label and a code block).
    Permit { action: String, detail: Option<(String, String)>, always: String },
    /// Something failed. `retry` is the question to ask again, if any.
    Error { message: String, retry: Option<String> },
}

impl Card {
    pub fn error(message: impl Into<String>) -> Card {
        Card::Error { message: message.into(), retry: None }
    }
}

/// Example questions on an empty prompt.
pub const EXAMPLES: &[&str] = &["What's the weather in Cairo?", "Make me a bouncing-ball animation", "Plan a weekend in Alexandria"];

/// What the prompt's empty input suggests.
pub const PLACEHOLDER: &str = "Weather in Cairo, make an animation, explain this error…";

/// A failure in words for the person using the overlay: a title and one
/// sentence. Technical details (parse issues, source text, JSON) stay in the
/// log, never on the card.
pub fn friendly(message: &str) -> (&'static str, String) {
    let drawing = ["OpenUI Lang", "mid-statement", "holds no UI", "not drawable", "Mutation(", "Query(", " = "];
    if drawing.iter().any(|d| message.contains(d)) {
        return ("Couldn't draw that answer", "The answer came back in a shape the overlay can't show. Trying again usually works.".into());
    }
    let line = message.lines().next().unwrap_or_default().trim();
    let codey = line.is_empty() || line.chars().any(|c| matches!(c, '{' | '}' | '[' | ']' | '`' | '<' | '>' | '\\'));
    if codey {
        return ("Something went wrong", "The request failed. The details are in the overlay's log.".into());
    }
    let mut text: String = line.chars().take(160).collect();
    if text.len() < line.len() {
        text.push('…');
    }
    if let Some(first) = text.get(..1) {
        text = first.to_uppercase() + &text[1..];
    }
    ("Something went wrong", text)
}

/// `code` hard-wrapped to `cols` characters (long URLs have no spaces to
/// break at) and cut to `lines` lines with an ellipsis, so it can never
/// overflow the card.
pub fn code_block(code: &str, cols: usize, lines: usize) -> String {
    let mut out: Vec<String> = Vec::new();
    for line in code.lines() {
        let chars: Vec<char> = line.chars().collect();
        if chars.is_empty() {
            out.push(String::new());
        }
        let mut rest = &chars[..];
        while !rest.is_empty() {
            let mut cut = rest.len().min(cols);
            if cut < rest.len() {
                // Prefer a space or a separator near the end of the line.
                if let Some(b) = rest[..cut].iter().rposition(|c| matches!(c, ' ' | '/' | '&' | '?' | '|' | ';')).filter(|&b| b > cols / 2) {
                    cut = b + 1;
                }
            }
            out.push(rest[..cut].iter().collect::<String>().trim_end().to_owned());
            rest = &rest[cut..];
        }
    }
    if out.len() > lines {
        out.truncate(lines);
        let last = out.last_mut().expect("lines > 0");
        let keep: String = last.chars().take(cols.saturating_sub(2)).collect();
        *last = format!("{keep} …");
    }
    out.join("\n")
}

/// The width a rich reply needs at least, from what it holds: rows, tables
/// and charts read badly when squeezed.
fn rich_width(v: &Value) -> f64 {
    match v {
        Value::Arr(items) => items.iter().map(rich_width).fold(0.0, f64::max),
        Value::Element(e) => {
            let count = |k: &str| match e.prop(k) {
                Some(Value::Arr(a)) => a.len(),
                _ => 0,
            };
            let own = match e.type_name.as_str() {
                "Stack" if e.prop("direction") == Some(&Value::Str("row".into())) => 190.0 * count("children") as f64,
                "Table" => 150.0 * count("columns") as f64 + 48.0,
                "BarChart" | "LineChart" | "PieChart" => 620.0,
                "Buttons" if count("buttons") > 3 => 600.0,
                _ => 0.0,
            };
            e.props.iter().map(|(_, p)| rich_width(p)).fold(own, f64::max)
        }
        _ => 0.0,
    }
}

/// The card width for content whose height at a width is `height_at`:
/// from `min`, wider in steps while the card is taller than [`TALL`] times
/// its width and widening still makes it shorter, up to `max`.
pub fn choose_width(mut height_at: impl FnMut(f64) -> f64, min: f64, max: f64) -> f64 {
    let max = max.max(min);
    let mut w = min;
    let mut h = height_at(w);
    while h > TALL * w && w < max {
        let next = (w + WIDEN_STEP).min(max);
        let nh = height_at(next);
        if nh > h * 0.95 {
            break;
        }
        (w, h) = (next, nh);
    }
    w.round()
}

/// A string literal in OpenUI Lang (JSON's string syntax).
fn lit(s: &str) -> String {
    serde_json::Value::from(s).to_string()
}

/// A button that runs one of the overlay's own controls.
fn control(id: &str, label: &str, variant: &str) -> String {
    format!("Button({}, Action([@Run({id})]), {})", lit(label), lit(variant))
}

/// The statement behind [`control`].
fn control_stmt(id: &str, tool: &str) -> String {
    format!("\n{id} = Mutation({}, {{}})", lit(tool))
}

impl Card {
    /// The overlay's own cards are OpenUI Lang too, so all of them look like
    /// OpenUI. Replies arrive already parsed.
    fn source(&self) -> Option<String> {
        let hint = |t: &str| format!("TextContent({}, \"small\")", lit(t));
        match self {
            Card::None | Card::Reply => None,
            Card::Prompt { input, question, selection } => {
                let sub = question.as_deref().map_or("null".into(), |q| lit(&format!("Follow-up to: {q}")));
                let value = if input.is_empty() { String::new() } else { format!("{input}▏") };
                let mut items = vec![format!("CardHeader(\"Ask anything\", {sub})")];
                if *selection {
                    items.push(hint("Using your selected text"));
                }
                items.push(format!(
                    "Input(\"question\", {}, \"text\", null, {})",
                    lit(PLACEHOLDER),
                    lit(&value)
                ));
                let mut buttons: Vec<String> = Vec::new();
                if input.is_empty() && question.is_none() {
                    buttons.extend(EXAMPLES.iter().map(|e| {
                        format!("Button({}, Action([@ToAssistant({})]), \"tertiary\")", lit(e), lit(e))
                    }));
                }
                if question.is_some() {
                    buttons.push(control("fresh", "New chat", "tertiary"));
                }
                if !buttons.is_empty() {
                    items.push(format!("Buttons([{}])", buttons.join(", ")));
                }
                let keys = if question.is_some() { "Enter to ask · Ctrl+N new chat · Esc to close" } else { "Enter to ask · Esc to close" };
                items.push(hint(keys));
                let fresh = if question.is_some() { control_stmt("fresh", actions::NEW_CHAT) } else { String::new() };
                Some(format!("root = Card([{}]){fresh}", items.join(", ")))
            }
            Card::Thinking { question, progress } => Some(format!(
                "root = Card([CardHeader({}), {}])",
                lit(question),
                hint(progress.as_deref().unwrap_or("Thinking…"))
            )),
            Card::Permit { action, detail, always } => Some(format!(
                "root = Card([CardHeader({}, {}), {}Buttons([{}, {}, {}, {}]), {}]){}{}{}{}",
                lit(action),
                lit(if detail.is_some() { "Allow this?" } else { "Allow this action on your PC?" }),
                match detail {
                    Some((label, code)) => format!(
                        "Card([TextContent({}, \"small\")], \"sunk\"), {}, ",
                        lit(&code_block(code, CODE_COLS, CODE_LINES)),
                        hint(label)
                    ),
                    None => String::new(),
                },
                control("once", "Allow once", "primary"),
                control("task", "Allow for this task", "secondary"),
                control("always", always, "secondary"),
                control("deny", "Deny", "tertiary"),
                hint("Enter to allow once · Esc to deny"),
                control_stmt("once", actions::ALLOW_ONCE),
                control_stmt("task", actions::ALLOW_TASK),
                control_stmt("always", actions::ALLOW_ALWAYS),
                control_stmt("deny", actions::DENY),
            )),
            Card::Error { message, retry } => {
                let (title, body) = friendly(message);
                let retry = retry.as_deref().filter(|q| !q.trim().is_empty());
                let button = retry.map_or(String::new(), |q| {
                    format!("Buttons([Button(\"Retry\", Action([@ToAssistant({})]), \"primary\")]), ", lit(q))
                });
                let keys = if retry.is_some() { "Esc to close" } else { "Type to ask again · Esc to close" };
                Some(format!("root = Card([Callout(\"error\", {}, {}), {button}{}])", lit(title), lit(&body), hint(keys)))
            }
        }
    }
}

/// Records the tools a pressed button runs; the overlay decides what to do
/// with them (asking permission first) instead of running them in place.
#[derive(Clone, Default)]
struct Recorder(Rc<RefCell<Vec<(String, Value)>>>);

impl ToolProvider for Recorder {
    fn call(&mut self, tool: &str, args: &Value) -> Option<Value> {
        self.0.borrow_mut().push((tool.to_owned(), args.clone()));
        Some(Value::Null)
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
    /// What the panel's buttons asked to run.
    calls: Recorder,
    card_h: Animated<f64>,
    /// Adapts to the content: compact for short cards, wider for rich ones.
    card_w: Animated<f64>,
    /// How far a card taller than the screen allows is scrolled.
    scroll: f64,
    card_at: (f64, f64),
    card_alpha: Animated<f64>,
    /// Dark (0) to light (1) tokens, cross-faded when the scheme changes.
    light: Animated<f64>,
    /// The newest capture, until the card it sits behind picks a scheme.
    backdrop: Option<Shot>,
    anchors: Vec<Drawn>,
    opacity: Animated<f64>,
    clock: f64,
    /// The overlay's own frame, kept between presents.
    frame: Pixmap,
    /// What `frame` shows outside transparency, to clear next time.
    drawn: Option<Rect>,
    /// The smart ball, once the card has collapsed into it (or is coming back).
    ball: Option<BallView>,
}

/// The card collapsed into an orb on a dark backdrop. One `motion::ui`
/// spring drives the morph: the shape shrinks to a circle where the card is
/// (cross-fading with it), then flies to the corner; on the way back it
/// flies first and opens into the card last.
struct BallView {
    orb: Orb,
    /// 0: the card, 1: the ball in its corner.
    morph: Animated<f64>,
    /// The backdrop's square in its corner.
    to: Rect,
    /// Where the card was (or would be) when it collapsed.
    from: Rect,
    /// Scratch for the orb's pixels.
    px: Pixmap,
}

/// The ball's backdrop: dark and translucent, readable on any wallpaper.
const BALL_FILL: (u8, u8, u8, f32) = (16, 18, 24, 0.78);
/// A hairline that keeps the dark backdrop visible on a dark wallpaper.
const BALL_EDGE: (u8, u8, u8, f32) = (255, 255, 255, 0.22);
/// The share of the morph spent changing shape in place.
const SHRINK: f64 = 0.4;
/// The share of the shape change spent cross-fading the card and backdrop.
const FADE: f64 = 0.35;
/// The card's corner radius as the ball starts from it.
const CARD_RADIUS: f64 = 16.0;

fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

impl BallView {
    /// How far the shape has shrunk to a circle (the first 40% of the
    /// morph) and how far it has flown (the rest).
    fn phases(&self) -> (f64, f64) {
        let m = self.morph.value().clamp(0.0, 1.0);
        ((m / SHRINK).min(1.0), ((m - SHRINK) / (1.0 - SHRINK)).max(0.0))
    }

    /// How far the card has faded into the backdrop: this happens first, at
    /// the card's own bounds, so the two never show different shapes.
    fn fade(&self) -> f64 {
        (self.phases().0 / FADE).min(1.0)
    }

    /// The backdrop's rectangle and corner radius this frame.
    fn shape(&self) -> (Rect, f64) {
        let (shrink, fly) = self.phases();
        let shrink = ((shrink - FADE) / (1.0 - FADE)).max(0.0);
        let (f, t) = (self.from, self.to);
        let w = lerp(f.w, t.w, shrink);
        let h = lerp(f.h, t.h, shrink);
        let cx = lerp(f.x + f.w / 2.0, t.x + t.w / 2.0, fly);
        let cy = lerp(f.y + f.h / 2.0, t.y + t.h / 2.0, fly);
        let r = lerp(CARD_RADIUS, t.w / 2.0, shrink).min(w.min(h) / 2.0);
        (Rect { x: cx - w / 2.0, y: cy - h / 2.0, w, h }, r)
    }

    /// Fully a ball (or heading to be one).
    fn up(&self) -> bool {
        self.morph.target() >= 1.0
    }
}

impl View {
    pub fn new(width: u32, height: u32) -> Self {
        View {
            width,
            height,
            card: Card::None,
            panel: None,
            calls: Recorder::default(),
            card_h: Animated::resting(0.0, motion::ui()),
            card_w: Animated::resting(CARD_W, motion::ui()),
            scroll: 0.0,
            card_at: (0.0, 0.0),
            card_alpha: Animated::resting(0.0, motion::ui()),
            light: Animated::resting(0.0, motion::ui()),
            backdrop: None,
            anchors: Vec::new(),
            opacity: Animated::resting(1.0, motion::ui()),
            clock: 0.0,
            frame: Pixmap::new(width, height).expect("screen size is non-zero"),
            drawn: None,
            ball: None,
        }
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn card(&self) -> &Card {
        &self.card
    }

    /// The screen as just captured: the next card shown picks light or dark
    /// tokens from what is behind it.
    pub fn backdrop(&mut self, shot: Shot) {
        self.backdrop = Some(shot);
    }

    /// Once per capture: the scheme for the screen under the card (the
    /// whole screen when there is no card). A visible card cross-fades.
    fn pick_scheme(&mut self) {
        let Some(shot) = self.backdrop.take() else { return };
        let light = tok::Scheme::behind(luminance(&shot, self.card_rect())).light();
        if self.card_alpha.value() <= 0.0 {
            self.light = Animated::resting(light, motion::ui());
        } else {
            self.light.set_target(light);
        }
        if let Some(panel) = &mut self.panel {
            panel.set_light(self.light.value());
        }
    }

    /// Show one of the overlay's own cards (not a reply) with `anchors`.
    pub fn set(&mut self, card: Card, anchors: Vec<Anchor>) -> Result<(), String> {
        let result = card.source().map(|text| parse(&text, library()));
        self.show(card, result, anchors)
    }

    /// Show a reply's newest parse. `complete` is for the finished reply:
    /// partial anchors are errors then, instead of waiting for more text.
    pub fn show_reply(&mut self, result: ParseResult, complete: bool) -> Result<(), String> {
        let lib = library();
        let tree = Runtime::mount(result.clone(), lib, &[], &mut NoTools).tree();
        let (anchors, panel) = match &tree {
            Some(root) => anchors::split(root, complete)?,
            None => (Vec::new(), false),
        };
        match panel {
            true => self.show(Card::Reply, Some(result), anchors),
            false => self.show(Card::None, None, anchors),
        }
    }

    /// Anchors already on screen keep their animation; new ones enter one
    /// after another.
    fn show(&mut self, card: Card, result: Option<ParseResult>, anchors: Vec<Anchor>) -> Result<(), String> {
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
                    next.push(Drawn { anchor, progress: Animated::new(0.0, 1.0, motion::progress()), delay: self.clock + fresh });
                    fresh += ANCHOR_STAGGER;
                }
            }
        }
        self.anchors = next;
        // A growing reply updates its panel; the overlay's own cards only change when they differ.
        if card == Card::Reply || card != self.card {
            self.load(&card, result)?;
            self.card = card;
        }
        self.card_at = self.place_card();
        self.pick_scheme();
        Ok(())
    }

    /// Point the panel at `result`. A reply that grows keeps its surface, so
    /// what is already shown keeps its springs and user input.
    fn load(&mut self, card: &Card, result: Option<ParseResult>) -> Result<(), String> {
        let Some(result) = result else {
            self.card_alpha.set_target(0.0);
            return Ok(());
        };
        match (&mut self.panel, (&self.card, card)) {
            (Some(panel), (Card::Reply, Card::Reply)) => panel.update(result),
            _ => {
                // Only replies stream in; the overlay's own cards appear whole.
                let animate = *card == Card::Reply;
                let mut panel = Surface::new(library(), result, CARD_W, Box::new(self.calls.clone()), animate)?;
                panel.hosting(ANCHORS);
                panel.quiet();
                panel.set_light(self.light.value());
                self.panel = Some(panel);
                self.scroll = 0.0;
            }
        }
        let growing = self.card == Card::Reply && *card == Card::Reply;
        self.fit_width(*card == Card::Reply, growing);
        self.retarget_height();
        Ok(())
    }

    /// The widest a card may get on this screen.
    // Not `clamp`: on a screen narrower than the card, the screen wins.
    #[allow(clippy::manual_clamp)]
    fn widest(&self) -> f64 {
        let share = (f64::from(self.width) * WIDE_SHARE).min(WIDE_MAX);
        share.max(CARD_W).min(f64::from(self.width) - 2.0 * GAP)
    }

    /// Pick the panel's width for what it shows now. The overlay's own cards
    /// stay compact; replies widen when rich or tall. A reply that is still
    /// streaming never narrows, so it does not jitter.
    fn fit_width(&mut self, reply: bool, growing: bool) {
        let widest = self.widest();
        let Some(panel) = &mut self.panel else { return };
        let target = if !reply {
            CARD_W.min(widest)
        } else {
            let floor = if growing { self.card_w.target() } else { CARD_W };
            let rich = panel.runtime().tree().map_or(0.0, |root| rich_width(&Value::Element(Box::new(root))));
            let min = rich.max(floor).clamp(CARD_W.min(widest), widest);
            panel.resize(min);
            let h = panel.height();
            // Most updates of a streaming reply change nothing here.
            if h <= TALL * min || min >= widest {
                min.round()
            } else {
                choose_width(|w| {
                    panel.resize(w);
                    panel.height()
                }, min, widest)
            }
        };
        if self.card_alpha.target() == 0.0 {
            // A card appearing starts at its width; a visible one eases there.
            self.card_w = Animated::resting(target, motion::ui());
        }
        self.card_w.set_target(target);
        panel.resize(self.card_w.value().round());
    }

    fn max_height(&self) -> f64 {
        (f64::from(self.height) * HEIGHT_SHARE).min(f64::from(self.height) - 2.0 * GAP)
    }

    fn retarget_height(&mut self) {
        let cap = self.max_height();
        let Some(panel) = &self.panel else { return };
        let h = panel.height().min(cap);
        if self.card_alpha.target() == 0.0 {
            self.card_h = Animated::resting(h, motion::ui());
        }
        self.card_h.set_target(h);
        self.card_alpha.set_target(1.0);
        self.scroll = self.scroll.clamp(0.0, (panel.height() - h).max(0.0));
    }

    /// Scroll a card taller than the screen allows by `dy` pixels (wheel
    /// down is positive). True when it moved.
    pub fn scroll_by(&mut self, dy: f64) -> bool {
        let Some(panel) = &self.panel else { return false };
        let room = (panel.height() - self.card_h.target()).max(0.0);
        let next = (self.scroll + dy).clamp(0.0, room);
        let moved = next != self.scroll;
        self.scroll = next;
        moved
    }

    /// The panel's current width in screen pixels (its target while it animates).
    pub fn card_width(&self) -> f64 {
        self.card_w.target()
    }

    /// Collapse the card into the smart ball, flying to `to` (the backdrop's
    /// square). `animate: false` puts it there at once (the overlay was
    /// hidden, or motion is reduced).
    pub fn collapse(&mut self, to: Rect, state: OrbState, size: f64, animate: bool) {
        let from = self.card_rect().unwrap_or_else(|| self.card_home(to.w));
        let mut orb = Orb::new(state).size(size as f32).dark(true).glow(None);
        orb.set_state(state);
        let side = (size + 8.0).ceil() as u32;
        let morph = Animated::resting(if animate { 0.0 } else { 1.0 }, motion::ui());
        let mut b = BallView { orb, morph, to, from, px: Pixmap::new(side, side).expect("orb size is non-zero") };
        b.morph.set_target(1.0);
        self.ball = Some(b);
    }

    /// The orb shows what the agent does now (cross-morphs).
    pub fn ball_state(&mut self, state: OrbState) {
        if let Some(b) = &mut self.ball {
            if b.orb.state() != state {
                b.orb.set_state(state);
            }
        }
    }

    /// Fly the ball back and open it into the card.
    pub fn expand(&mut self) {
        if let Some(b) = &mut self.ball {
            b.morph.set_target(0.0);
        }
    }

    /// Forget the ball at once (the overlay went away).
    pub fn drop_ball(&mut self) {
        self.ball = None;
    }

    /// The ball is up, or on its way there.
    pub fn ball_up(&self) -> bool {
        self.ball.as_ref().is_some_and(BallView::up)
    }

    /// The ball's backdrop on screen this frame.
    pub fn ball_rect(&self) -> Option<Rect> {
        self.ball.as_ref().map(|b| b.shape().0)
    }

    /// Where a card would sit when there is none yet: a `side` square
    /// where cards open.
    fn card_home(&self, side: f64) -> Rect {
        let (sw, sh) = (f64::from(self.width), f64::from(self.height));
        Rect { x: (sw - side) / 2.0, y: (sh / 3.0 - side / 2.0).max(GAP), w: side, h: side }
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
        for a in [&mut self.card_h, &mut self.card_w, &mut self.card_alpha, &mut self.light, &mut self.opacity] {
            *a = Animated::resting(a.target(), a.config());
        }
        for d in &mut self.anchors {
            d.progress = Animated::resting(1.0, motion::progress());
            d.delay = 0.0;
        }
        if let Some(p) = &mut self.panel {
            p.resize(self.card_w.target());
            p.set_light(self.light.value());
            p.settle();
        }
        self.retarget_height();
        self.card_h = Animated::resting(self.card_h.target(), motion::ui());
        self.card_at = self.place_card();
        if let Some(b) = &mut self.ball {
            b.morph = Animated::resting(b.morph.target(), motion::ui());
        }
        if self.ball.as_ref().is_some_and(|b| !b.up()) {
            self.ball = None;
        }
    }

    /// Step all animations by `dt` seconds. True while anything moves.
    pub fn advance(&mut self, dt: f64) -> bool {
        self.clock += dt;
        let mut moving = false;
        if self.card_w.advance(dt) {
            moving = true;
            // The panel lays out at the width the card has this frame.
            let w = self.card_w.value().round();
            if let Some(p) = &mut self.panel {
                p.resize(w);
            }
            self.retarget_height();
            self.card_at = self.place_card();
        }
        if self.panel.as_mut().is_some_and(|p| p.advance(dt)) {
            moving = true;
            self.retarget_height();
        }
        moving |= self.card_h.advance(dt);
        moving |= self.card_alpha.advance(dt);
        if self.light.advance(dt) {
            moving = true;
            if let Some(p) = &mut self.panel {
                p.set_light(self.light.value());
            }
        }
        moving |= self.opacity.advance(dt);
        for d in &mut self.anchors {
            if self.clock >= d.delay {
                moving |= d.progress.advance(dt);
            } else {
                moving = true;
            }
        }
        let home = self.card_rect().unwrap_or_else(|| self.card_home(self.ball.as_ref().map_or(0.0, |b| b.to.w)));
        if let Some(b) = &mut self.ball {
            if !b.up() {
                // Coming back: aim at the card as it is now.
                b.from = home;
            }
            moving |= b.morph.advance(dt);
            if b.up() {
                // The orb is alive while it is up.
                moving = true;
            } else if b.morph.value() <= 0.001 {
                self.ball = None;
            }
        }
        moving
    }

    /// Where the panel goes: beside the anchors when they leave room, else at
    /// the right edge, vertically next to them.
    /// The side is picked for the width the card is heading to; the position
    /// follows the width it has now, so a centred card stays centred.
    fn place_card(&self) -> (f64, f64) {
        let (sw, sh) = (f64::from(self.width), f64::from(self.height));
        let h = self.card_h.target();
        let (goal, w) = (self.card_w.target(), self.card_w.value());
        let bounds = self.anchors.iter().map(|d| d.anchor.bounds()).reduce(|a, b| a.union(&b));
        let Some(b) = bounds else {
            // Nothing to point at: centred, a third of the way down, like a
            // launcher (lower when tall, never off the bottom).
            let y = (sh / 3.0 - h / 2.0).max(GAP).min((sh - h - GAP).max(GAP));
            return (((sw - w) / 2.0).round(), y);
        };
        let y = (b.y).clamp(GAP, (sh - h - GAP).max(GAP));
        if b.right() + GAP + goal + GAP <= sw {
            (b.right() + GAP, y)
        } else if b.x - GAP - goal >= GAP {
            (b.x - GAP - w, y)
        } else {
            ((sw - w - GAP).max(GAP), y)
        }
    }

    /// The panel's rectangle on screen, if it is visible.
    pub fn card_rect(&self) -> Option<Rect> {
        (self.card_alpha.target() > 0.0 && self.panel.is_some()).then(|| Rect {
            x: self.card_at.0,
            y: self.card_at.1,
            w: self.card_w.value().round(),
            h: self.card_h.value().max(1.0),
        })
    }

    /// Screen rectangles that take the pointer. Only the panel: anchors point
    /// at things the user should be able to click through them.
    /// While the ball is up, only the ball: the rest of the screen is the user's.
    pub fn input_rects(&self) -> Vec<Rect> {
        match &self.ball {
            Some(b) if b.up() => vec![b.to],
            _ => self.card_rect().into_iter().collect(),
        }
    }

    /// Everything drawn this frame, for damage tracking.
    pub fn bounds(&self) -> Option<Rect> {
        // A ball at rest in its corner hides the card and the anchors.
        let card_shows = self.ball.as_ref().is_none_or(|b| b.morph.value() < 1.0 || !b.up());
        let anchors = self.anchors.iter().filter(|_| card_shows).map(|d| d.anchor.bounds().inflate(40.0));
        let card = self.card_rect().filter(|_| card_shows).map(|r| r.inflate(12.0));
        let ball = self.ball_rect().map(|r| r.inflate(4.0));
        card.into_iter().chain(ball).chain(anchors).reduce(|a, b| a.union(&b))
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
        if let Some(b) = self.ball.as_ref().filter(|b| b.up()) {
            return Ok(if b.to.contains(x, y) { Press::Ball } else { Press::Outside });
        }
        let (Some(card), Some(panel)) = (self.card_rect().filter(|r| r.contains(x, y)), &mut self.panel) else {
            return Ok(Press::Outside);
        };
        self.calls.0.borrow_mut().clear();
        let events = panel.press(x - card.x, y - card.y + self.scroll);
        self.retarget_height();
        let call = self.calls.0.borrow_mut().drain(..).next();
        if let Some((tool, args)) = call {
            let ours = self.card != Card::Reply;
            return match tool.as_str() {
                actions::ALLOW_ONCE if ours => Ok(Press::Permit(Permit::Once)),
                actions::ALLOW_TASK if ours => Ok(Press::Permit(Permit::WholeTask)),
                actions::ALLOW_ALWAYS if ours => Ok(Press::Permit(Permit::Always)),
                actions::DENY if ours => Ok(Press::Permit(Permit::Deny)),
                actions::NEW_CHAT if ours => Ok(Press::NewChat),
                t if actions::INTERNAL.contains(&t) => Err(format!("a reply may not run the overlay's own `{t}`")),
                t => PcAction::from_tool(t, &args).map(Press::Act),
            };
        }
        match events.into_iter().next() {
            None => Ok(Press::Card),
            Some(e) if e.kind == "continue_conversation" && e.message.is_empty() => {
                Err("that button's message hasn't arrived yet".into())
            }
            Some(e) if e.kind == "continue_conversation" => Ok(Press::ToAssistant(e.message)),
            Some(e) => Err(format!("the button runs `{}`; the overlay runs @ToAssistant and @Run of a PC action", e.kind)),
        }
    }

    /// The overlay's frame (transparent except for what it shows) and the
    /// screen area that changed since the last call. Only that area is
    /// cleared and drawn; the rest of the frame is kept.
    pub fn frame(&mut self) -> Result<(&Pixmap, Option<Rect>), String> {
        let now = self.bounds().filter(|_| self.opacity.value() > 0.0);
        let damage = match (self.drawn, now) {
            (Some(a), Some(b)) => Some(a.union(&b)),
            (a, b) => a.or(b),
        };
        let mut frame = std::mem::replace(&mut self.frame, Pixmap::new(1, 1).expect("1x1"));
        if let Some(old) = self.drawn.and_then(|r| skia_rect(r.inflate(1.0))) {
            let clear = Paint { blend_mode: BlendMode::Clear, ..Paint::default() };
            frame.fill_rect(old, &clear, Transform::identity(), None);
        }
        let drawn = self.draw(&mut frame.as_mut());
        self.frame = frame;
        drawn?;
        self.drawn = now;
        Ok((&self.frame, damage))
    }

    /// The frame no longer reaches the screen (the overlay was hidden): start
    /// the next one from transparent.
    pub fn forget_frame(&mut self) {
        self.frame.fill(tiny_skia::Color::TRANSPARENT);
        self.drawn = None;
    }

    /// Draw onto `target` (the frame, or a screenshot when headless). Every
    /// element carries the overall opacity itself, so no screen-sized layer
    /// is needed.
    pub fn draw(&mut self, target: &mut PixmapMut<'_>) -> Result<(), String> {
        let opacity = self.opacity.value().clamp(0.0, 1.0) as f32;
        if opacity <= 0.0 {
            return Ok(());
        }
        // The card (and what it points at) fades out as it shrinks into the ball.
        let card_left = self.ball.as_ref().map_or(1.0, |b| 1.0 - b.fade()) as f32;
        let svg = if card_left > 0.0 { tok::with_light(self.light.value(), || self.anchor_svg(opacity * card_left))? } else { String::new() };
        if !svg.is_empty() {
            paint_svg(&svg, target, Transform::identity())?;
        }
        if let Some(b) = &mut self.ball {
            draw_ball(b, self.clock, opacity, target)?;
        }
        if let (Some(rect), Some(panel)) = (self.card_rect().filter(|_| card_left > 0.0), &mut self.panel) {
            let alpha = self.card_alpha.value().clamp(0.0, 1.0) as f32 * card_left;
            let full = panel.raster()?;
            // Rises 8px into place as it fades in, on whole pixels so text stays sharp.
            let (x, y) = (rect.x.trunc() as f32, (rect.y + f64::from((1.0 - alpha) * 8.0)).trunc() as f32);
            // The panel grows with a spring; show only what has opened so far
            // (and, on a card taller than the screen allows, the scrolled part).
            let shown = (rect.h.ceil() as f32).clamp(1.0, full.height() as f32);
            let scroll = self.scroll.round() as f32;
            let area = tiny_skia::Rect::from_xywh(x, y, full.width() as f32, shown).ok_or("the panel has no area")?;
            let paint = Paint {
                shader: Pattern::new(full.as_ref(), SpreadMode::Pad, FilterQuality::Nearest, alpha * opacity, Transform::from_translate(x, y - scroll)),
                ..Paint::default()
            };
            target.fill_rect(area, &paint, Transform::identity(), None);
        }
        Ok(())
    }

    /// The anchors as one SVG over the whole screen, in OpenUI's tokens: the
    /// accent for what is pointed at, the panel surface for captions.
    fn anchor_svg(&self, opacity: f32) -> Result<String, String> {
        let visible: Vec<_> = self
            .anchors
            .iter()
            .filter(|d| d.progress.value() > 0.001)
            .collect();
        if visible.is_empty() {
            return Ok(String::new());
        }
        let f = fonts()?;
        let accent = tok::ACCENT.hex();
        let on = tok::ON_ACCENT.hex();
        let surface = tok::SURFACE.hex();
        let mut s = String::new();
        write!(
            s,
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" font-family="{FAMILY}"><defs><marker id="tip" viewBox="0 0 10 10" refX="7" refY="5" markerWidth="4" markerHeight="4" orient="auto-start-reverse"><path d="M0 0 L10 5 L0 10 z" fill="{accent}"/></marker></defs><g opacity="{opacity:.3}">"#,
            w = self.width,
            h = self.height,
        ).expect("writing to a String cannot fail");
        let label_w = |t: &str, px: f64| f.width(t, px, Weight::Medium);
        for d in visible {
            // Critically damped, so `p` only climbs to 1.
            let p = d.progress.value().clamp(0.0, 1.0);
            match &d.anchor.shape {
                AnchorShape::Highlight { rect, label } => {
                    // Closes in from 12px larger onto its box.
                    let r = rect.inflate(4.0 + (1.0 - p) * 12.0);
                    write!(
                        s,
                        r#"<rect x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}" rx="10" fill="{accent}" fill-opacity="{:.3}" stroke="{accent}" stroke-width="2" stroke-opacity="{p:.3}"/>"#,
                        r.x,
                        r.y,
                        r.w,
                        r.h,
                        0.08 * p,
                    ).expect("writing to a String cannot fail");
                    if let Some(label) = label {
                        let w = label_w(label, 14.0) + 20.0;
                        let (lx, ly) = (r.x, (r.y - 32.0).max(2.0));
                        write!(
                            s,
                            r#"<g opacity="{p:.3}"><rect x="{lx:.1}" y="{ly:.1}" width="{w:.1}" height="26" rx="8" fill="{accent}"/><text x="{:.1}" y="{:.1}" font-size="14" font-weight="500" letter-spacing="{:.2}" fill="{on}">{}</text></g>"#,
                            lx + 10.0,
                            ly + 17.5,
                            TRACKING_EM * 14.0,
                            esc(label),
                        ).expect("writing to a String cannot fail");
                    }
                }
                AnchorShape::Arrow { from, to } => {
                    // The shaft traces itself from the tail.
                    let (ex, ey) = (from.x + (to.x - from.x) * p, from.y + (to.y - from.y) * p);
                    write!(
                        s,
                        r#"<line x1="{:.1}" y1="{:.1}" x2="{ex:.1}" y2="{ey:.1}" stroke="{surface}" stroke-opacity="0.6" stroke-width="6" stroke-linecap="round"/><line x1="{:.1}" y1="{:.1}" x2="{ex:.1}" y2="{ey:.1}" stroke="{accent}" stroke-width="3" stroke-linecap="round" marker-end="url(#tip)"/>"#,
                        from.x, from.y, from.x, from.y,
                    ).expect("writing to a String cannot fail");
                }
                AnchorShape::Step { n, at, text } => {
                    let tw = label_w(text, 14.0) + 24.0;
                    // Captions near the right edge go on the marker's left so
                    // they stay readable.
                    let left = at.x + 22.0 + tw > self.width as f64 - 8.0;
                    let bx = if left { at.x - 22.0 - tw } else { at.x + 22.0 };
                    write!(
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
                    ).expect("writing to a String cannot fail");
                }
            }
        }
        s.push_str("</g></svg>");
        Ok(s)
    }
}

/// Average WCAG relative luminance of `shot` inside `rect` (all of it when
/// `rect` is `None` or off screen). Samples a grid, not every pixel.
fn luminance(shot: &Pixmap, rect: Option<Rect>) -> f64 {
    let (w, h) = (shot.width(), shot.height());
    let clamp = |v: f64, max: u32| (v.max(0.0) as u32).min(max);
    let (x0, y0, x1, y1) = match rect {
        Some(r) if clamp(r.x, w) < clamp(r.right(), w) && clamp(r.y, h) < clamp(r.y + r.h, h) => {
            (clamp(r.x, w), clamp(r.y, h), clamp(r.right(), w), clamp(r.y + r.h, h))
        }
        _ => (0, 0, w, h),
    };
    let step = ((x1 - x0).max(y1 - y0) / 64).max(1) as usize;
    let (mut sum, mut n) = (0.0, 0u32);
    for y in (y0..y1).step_by(step) {
        for x in (x0..x1).step_by(step) {
            let p = shot.pixel(x, y).expect("inside the shot").demultiply();
            sum += tok::relative_luminance([p.red(), p.green(), p.blue()]);
            n += 1;
        }
    }
    sum / f64::from(n.max(1))
}

/// The ball's dark backdrop, then the orb once the shape is nearly round.
fn draw_ball(b: &mut BallView, clock: f64, opacity: f32, target: &mut PixmapMut<'_>) -> Result<(), String> {
    let (shrink, _) = b.phases();
    let (rect, radius) = b.shape();
    // The backdrop takes over from the card's own surface as it shrinks.
    let fill = b.fade() as f32 * opacity;
    if let Some(path) = rounded_rect(rect, radius) {
        let mut paint = Paint { anti_alias: true, ..Paint::default() };
        let (r, g, bl, a) = BALL_FILL;
        paint.set_color_rgba8(r, g, bl, (a * fill * 255.0) as u8);
        target.fill_path(&path, &paint, tiny_skia::FillRule::Winding, Transform::identity(), None);
        let (r, g, bl, a) = BALL_EDGE;
        paint.set_color_rgba8(r, g, bl, (a * fill * 255.0) as u8);
        let stroke = tiny_skia::Stroke { width: 1.0, ..tiny_skia::Stroke::default() };
        if let Some(inner) = rounded_rect(rect.inflate(-0.5), (radius - 0.5).max(0.0)) {
            target.stroke_path(&inner, &paint, &stroke, Transform::identity(), None);
        }
    }
    let orb_alpha = ((shrink - 0.6) / 0.4).clamp(0.0, 1.0) as f32 * opacity;
    if orb_alpha <= 0.0 {
        return Ok(());
    }
    let (w, h) = (b.px.width() as usize, b.px.height() as usize);
    b.orb.render_rgba(clock, b.px.data_mut(), w, h, w * 4).map_err(|e| format!("drawing the orb: {e:?}"))?;
    let x = rect.x + rect.w / 2.0 - w as f64 / 2.0;
    let y = rect.y + rect.h / 2.0 - h as f64 / 2.0;
    let paint = tiny_skia::PixmapPaint { opacity: orb_alpha, quality: FilterQuality::Bilinear, ..tiny_skia::PixmapPaint::default() };
    target.draw_pixmap(0, 0, b.px.as_ref(), &paint, Transform::from_translate(x as f32, y as f32), None);
    Ok(())
}

/// A rectangle with round corners (a circle when `radius` is half the side).
fn rounded_rect(r: Rect, radius: f64) -> Option<tiny_skia::Path> {
    let (x, y, w, h) = (r.x as f32, r.y as f32, r.w as f32, r.h as f32);
    let rad = (radius as f32).min(w / 2.0).min(h / 2.0).max(0.0);
    // Cubic Bézier handle length for a quarter circle.
    let k = rad * 0.552_284_8;
    let mut p = tiny_skia::PathBuilder::new();
    p.move_to(x + rad, y);
    p.line_to(x + w - rad, y);
    p.cubic_to(x + w - rad + k, y, x + w, y + rad - k, x + w, y + rad);
    p.line_to(x + w, y + h - rad);
    p.cubic_to(x + w, y + h - rad + k, x + w - rad + k, y + h, x + w - rad, y + h);
    p.line_to(x + rad, y + h);
    p.cubic_to(x + rad - k, y + h, x, y + h - rad + k, x, y + h - rad);
    p.line_to(x, y + rad);
    p.cubic_to(x, y + rad - k, x + rad - k, y, x + rad, y);
    p.close();
    p.finish()
}

fn skia_rect(r: Rect) -> Option<tiny_skia::Rect> {
    tiny_skia::Rect::from_xywh(r.x as f32, r.y as f32, r.w as f32, r.h as f32)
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
    /// A button asked for a PC action (to be permitted first).
    Act(PcAction),
    /// An answer on the permission card.
    Permit(Permit),
    /// "New chat" on the prompt.
    NewChat,
    /// The smart ball: open it back into the card.
    Ball,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anchors::Point;

    fn alpha_at(p: &Pixmap, x: u32, y: u32) -> u8 {
        p.pixel(x, y).unwrap().alpha()
    }

    #[test]
    fn the_ball_takes_input_only_on_itself_and_opens_on_click() {
        let mut v = View::new(1920, 1080);
        v.set(Card::Thinking { question: "q".into(), progress: None }, vec![]).unwrap();
        v.settle();
        let to = Rect { x: 1820.0, y: 980.0, w: 76.0, h: 76.0 };
        v.collapse(to, OrbState::Working, 56.0, true);
        assert!(v.ball_up());
        assert_eq!(v.input_rects(), vec![to], "only the ball catches clicks");
        for _ in 0..60 {
            v.advance(1.0 / 60.0);
        }
        let (frame, _) = v.frame().unwrap();
        // Round: the backdrop's centre is drawn, its bounding-box corner is not.
        assert!(alpha_at(frame, 1858, 1018) > 200);
        assert_eq!(alpha_at(frame, 1821, 981), 0);
        assert_eq!(v.press_at(1858.0, 1018.0).unwrap(), Press::Ball);
        assert_eq!(v.press_at(600.0, 300.0).unwrap(), Press::Outside);
        v.expand();
        assert!(!v.ball_up());
        for _ in 0..90 {
            v.advance(1.0 / 60.0);
        }
        assert!(v.ball_rect().is_none(), "back as the card");
        assert_eq!(v.input_rects(), v.card_rect().into_iter().collect::<Vec<_>>());
    }

    #[test]
    fn empty_view_is_fully_transparent_and_takes_no_input() {
        let mut v = View::new(320, 200);
        let (f, damage) = v.frame().unwrap();
        assert!(f.pixels().iter().all(|p| p.alpha() == 0));
        assert_eq!(damage, None);
        assert!(v.input_rects().is_empty());
    }

    #[test]
    fn prompt_card_is_centred_and_is_the_only_input() {
        let mut v = View::new(1280, 720);
        v.set(
            Card::Prompt { input: "hi".into(), question: None, selection: false },
            vec![],
        )
        .unwrap();
        v.settle();
        let r = v.card_rect().unwrap();
        assert!((r.x + r.w / 2.0 - 640.0).abs() < 1.0, "{r:?}");
        assert_eq!(v.input_rects(), vec![r]);
        let (f, _) = v.frame().unwrap();
        assert!(alpha_at(f, (r.x + 40.0) as u32, (r.y + 40.0) as u32) >= 229);
        assert_eq!(alpha_at(f, 5, 5), 0);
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
        v.set(Card::error("x"), vec![hl]).unwrap();
        v.settle();
        let card = v.card_rect().unwrap();
        assert!(
            card.x >= 300.0,
            "card should be right of the highlight: {card:?}"
        );
        let (f, _) = v.frame().unwrap();
        // The highlight's stroke is drawn…
        assert!(alpha_at(f, 100 - 4, 325) > 0);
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
        v.set(Card::error("boom"), vec![]).unwrap();
        v.settle();
        let (_, shown) = v.frame().unwrap();
        let shown = shown.expect("the card is damage");
        v.fade_out();
        let mut frames = 0;
        while !v.faded_out() {
            v.advance(1.0 / 60.0);
            frames += 1;
            assert!(frames < 600, "fade never finished");
        }
        // The kept frame is cleared where the card was, and that is the damage.
        let (f, damage) = v.frame().unwrap();
        assert!(f.pixels().iter().all(|p| p.alpha() <= 3));
        assert_eq!(damage, Some(shown));
    }

    #[test]
    fn to_assistant_button_returns_its_message() {
        let reply = "root = Card([TextContent(\"Wi-Fi is off.\"), Buttons([Button(\"Next step\", Action([@ToAssistant(\"show me the next step\")]))])])";
        let mut v = View::new(1280, 720);
        v.show_reply(parse(reply, library()), true).unwrap();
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

    #[test]
    fn permit_card_and_example_chips_parse() {
        let mut v = View::new(1280, 720);
        v.set(Card::Permit { action: "Click at (812, 440)".into(), detail: None, always: "Always allow clicks".into() }, vec![]).unwrap();
        v.settle();
        assert!(v.card_rect().is_some());
        v.set(
            Card::Prompt { input: String::new(), question: None, selection: true },
            vec![],
        )
        .unwrap();
        v.settle();
        let src = Card::Prompt { input: String::new(), question: None, selection: true }.source().unwrap();
        for e in EXAMPLES {
            assert!(src.contains(e), "{src}");
        }
        assert!(src.contains("Using your selected text"));
    }

    fn screen(w: u32, h: u32, rgb: [u8; 3]) -> Shot {
        let mut px = Pixmap::new(w, h).unwrap();
        px.fill(tiny_skia::Color::from_rgba8(rgb[0], rgb[1], rgb[2], 255));
        std::sync::Arc::new(px)
    }

    /// The card's own surface colour and alpha, in its top-left padding.
    fn surface_px(v: &mut View) -> tiny_skia::ColorU8 {
        let r = v.card_rect().unwrap();
        let (f, _) = v.frame().unwrap();
        f.pixel((r.x + 12.0) as u32, (r.y + 12.0) as u32).unwrap().demultiply()
    }

    #[test]
    fn card_is_translucent_and_follows_the_screen_behind_it() {
        let mut v = View::new(800, 600);
        v.backdrop(screen(800, 600, [250, 250, 250]));
        v.set(Card::error("x"), vec![]).unwrap();
        v.settle();
        let light = surface_px(&mut v);
        assert!(light.alpha() < 255 && light.alpha() >= 220, "{light:?}");
        assert!(light.red() > 240, "light screen gets the light surface: {light:?}");

        let mut v = View::new(800, 600);
        v.backdrop(screen(800, 600, [20, 24, 30]));
        v.set(Card::error("x"), vec![]).unwrap();
        v.settle();
        let dark = surface_px(&mut v);
        assert!(dark.alpha() < 255 && dark.alpha() >= 220, "{dark:?}");
        assert!(dark.red() < 40, "dark screen keeps the dark surface: {dark:?}");
    }

    #[test]
    fn only_the_screen_under_the_card_decides() {
        // Bright where the centred card sits, black elsewhere.
        let mut px = Pixmap::new(800, 600).unwrap();
        px.fill(tiny_skia::Color::BLACK);
        let white = Paint { shader: tiny_skia::Shader::SolidColor(tiny_skia::Color::WHITE), ..Paint::default() };
        px.fill_rect(tiny_skia::Rect::from_xywh(150.0, 0.0, 500.0, 400.0).unwrap(), &white, Transform::identity(), None);
        assert_eq!(tok::Scheme::behind(luminance(&px, None)), tok::Scheme::Dark);
        let mut v = View::new(800, 600);
        v.backdrop(std::sync::Arc::new(px));
        v.set(Card::error("x"), vec![]).unwrap();
        v.settle();
        assert_eq!(v.light.value(), 1.0);
    }

    #[test]
    fn a_scheme_change_between_turns_cross_fades_without_overshoot() {
        let mut v = View::new(800, 600);
        v.backdrop(screen(800, 600, [10, 10, 10]));
        v.set(Card::error("x"), vec![]).unwrap();
        v.settle();
        assert_eq!(v.light.value(), 0.0, "first card: no fade");
        // Next turn's capture is bright.
        v.backdrop(screen(800, 600, [255, 255, 255]));
        v.set(Card::Thinking { question: "q".into(), progress: None }, vec![]).unwrap();
        assert_eq!(v.light.value(), 0.0, "a visible card does not jump");
        let mut t = 0.0;
        while v.light.value() < 0.99 {
            v.advance(1.0 / 60.0);
            t += 1.0 / 60.0;
            assert!(v.light.value() <= 1.0 + 1e-6, "cross-fade overshot");
            assert!(t < 1.0, "cross-fade never finished");
        }
        assert!((0.15..0.6).contains(&t), "cross-fade took {t}s");
    }

    #[test]
    fn width_stays_compact_for_short_cards_and_widens_tall_ones() {
        // Text reflowing: height ~ area / width.
        assert_eq!(choose_width(|_| 200.0, CARD_W, 960.0), CARD_W);
        let tall = choose_width(|w| 400_000.0 / w, CARD_W, 960.0);
        assert!(tall > CARD_W && 400_000.0 / tall <= TALL * tall + 1.0, "{tall}");
        assert!(choose_width(|w| 4_000_000.0 / w, CARD_W, 960.0) <= 960.0);
        // Content that does not get shorter when wider stays compact.
        assert_eq!(choose_width(|_| 2000.0, CARD_W, 960.0), CARD_W);
    }

    #[test]
    fn a_reply_that_cannot_be_parsed_never_shows_its_source() {
        let message = "the model's reply is not valid OpenUI Lang: Mutation run_command in `next = Mutation(\"run_command\", {cmd: \"ls\"})`";
        let card = Card::Error { message: message.into(), retry: Some("weather?".into()) };
        let src = card.source().expect("error card has source");
        assert!(src.contains("Couldn't draw that answer"), "{src}");
        assert!(src.contains("@ToAssistant(\"weather?\")"), "{src}");
        for raw in ["Mutation", "run_command", "cmd:", "OpenUI Lang"] {
            assert!(!src.contains(raw), "{raw} leaked: {src}");
        }
        let (_, json) = friendly(r#"{"error":{"message":"rate limited"}}"#);
        assert!(!json.contains('{'), "{json}");
    }

    #[test]
    fn long_commands_wrap_and_stop_at_six_lines() {
        let cmd = "curl -s 'https://api.example.com/v1/forecast?latitude=30.04&longitude=31.23&hourly=temperature_2m,wind&daily=sunrise,sunset' | jq . ".repeat(4);
        let block = code_block(&cmd, CODE_COLS, CODE_LINES);
        assert_eq!(block.lines().count(), CODE_LINES);
        assert!(block.lines().all(|l| l.chars().count() <= CODE_COLS));
        assert!(block.ends_with('…'));
    }
}
