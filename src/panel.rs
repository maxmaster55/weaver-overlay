//! The reply panel: OpenUI's components drawn in OpenUI's own dark look, as
//! SVG. A stand-in for OpenUI's React renderer on a desktop that has no
//! browser. Sizes, colours, radii and type come from react-ui's
//! `openui-defaults.scss` and `components/*/*.scss` (named per constant).
//! A component the panel can't draw shows a visible `unsupported: <Name>`.

use std::fmt::Write as _;

use serde_json::Value;

use crate::anchors::Rect;
use crate::openui::Element;
use crate::text::{fonts, Fonts, Weight, FAMILY, TRACKING_EM};

/// A colour token: hex plus alpha (OpenUI's dark tokens are mostly white
/// at some opacity).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color(pub &'static str, pub f64);

impl Color {
    pub fn fill_attr(self) -> String {
        format!(r#"fill="{}" fill-opacity="{}""#, self.0, self.1)
    }
    pub fn stroke_attr(self) -> String {
        format!(r#"stroke="{}" stroke-opacity="{}""#, self.0, self.1)
    }
}

/// OpenUI dark-theme tokens, converted from oklch.
pub mod tok {
    use super::Color;

    /// Max's pick for the accent, in place of `--openui-interactive-accent-default`.
    pub const ACCENT: Color = Color("#155dfc", 1.0);
    pub const BORDER_ACCENT: Color = Color("#155dfc", 0.2);
    /// `--openui-text-accent-primary`.
    pub const ON_ACCENT: Color = Color("#fdfdfd", 1.0);
    /// `--openui-foreground`: the card surface.
    pub const SURFACE: Color = Color("#171717", 1.0);
    pub const SUNK: Color = Color("#fdfdfd", 0.04);
    pub const ELEVATED: Color = Color("#fdfdfd", 0.08);
    pub const HIGHLIGHT_SUBTLE: Color = Color("#fdfdfd", 0.02);
    pub const BORDER: Color = Color("#fdfdfd", 0.06);
    pub const BORDER_INTERACTIVE: Color = Color("#fdfdfd", 0.12);
    pub const TEXT: Color = Color("#fafafa", 1.0);
    pub const TEXT_SECONDARY: Color = Color("#fafafa", 0.6);
    pub const DANGER: Color = Color("#dc2626", 1.0);
    pub const ALERT_EMPHASIS: Color = Color("#ca8a06", 1.0);
    pub const TEXT_ALERT: Color = Color("#fde046", 1.0);
}

// --openui-space-*
const SPACE_3XS: f64 = 2.0;
const SPACE_2XS: f64 = 4.0;
const SPACE_XS: f64 = 6.0;
const SPACE_S: f64 = 8.0;
const SPACE_S_M: f64 = 10.0;
const SPACE_M: f64 = 12.0;
const SPACE_L: f64 = 18.0;
const SPACE_XL: f64 = 24.0;
// --openui-radius-*
const RADIUS_M: f64 = 8.0;
const RADIUS_L: f64 = 10.0;
const RADIUS_3XL: f64 = 16.0;

/// Room around the card for its shadow.
pub const MARGIN: f64 = 16.0;

/// One OpenUI type style: size, line height, weight.
#[derive(Clone, Copy)]
struct Type(f64, f64, Weight);

const BODY: Type = Type(16.0, 1.5, Weight::Regular);
const BODY_HEAVY: Type = Type(16.0, 1.5, Weight::Medium);
const BODY_SM: Type = Type(14.0, 1.5, Weight::Regular);
const BODY_SM_HEAVY: Type = Type(14.0, 1.5, Weight::Medium);
const BODY_LG: Type = Type(18.0, 1.5, Weight::Regular);
const BODY_LG_HEAVY: Type = Type(18.0, 1.5, Weight::Medium);
const LABEL: Type = Type(16.0, 1.25, Weight::Regular);
const LABEL_SM: Type = Type(14.0, 1.25, Weight::Regular);
const LABEL_SM_HEAVY: Type = Type(14.0, 1.25, Weight::Medium);
const HEADING_SM: Type = Type(18.0, 1.25, Weight::SemiBold);

/// What pressing a button does.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// `continue_conversation`: send this as the next user turn.
    Send(String),
    /// An action the overlay can't run (`@OpenUrl`, `@Set`, …).
    Unsupported(String),
}

/// A laid-out panel: content SVG in panel coordinates, its height and the
/// buttons that take presses.
#[derive(Clone, Debug, PartialEq)]
pub struct Panel {
    body: String,
    width: f64,
    height: f64,
    hits: Vec<(Rect, Action)>,
}

impl Panel {
    /// Lay out `root` (normally a `Card`) at `width`.
    pub fn layout(root: &Element, width: f64) -> Result<Panel, String> {
        // The root keeps the floating-card look whatever its variant: a sunk
        // or clear card would vanish into the desktop behind it.
        choice(root, "variant", &["card", "sunk", "clear"])?;
        let mut l = Lay {
            f: fonts()?,
            out: String::new(),
            hits: Vec::new(),
        };
        let inner = width - 2.0 * SPACE_L;
        let kids = match root.type_name.as_str() {
            "Card" => root.elements("children")?,
            _ => vec![root.clone()],
        };
        let content = l.column(&kids, SPACE_L, SPACE_L, inner, SPACE_XL)?;
        Ok(Panel {
            body: l.out,
            width,
            height: content + 2.0 * SPACE_L,
            hits: l.hits,
        })
    }

    pub fn height(&self) -> f64 {
        self.height
    }

    /// The button at panel point `(x, y)`.
    pub fn hit(&self, x: f64, y: f64) -> Option<&Action> {
        self.hits
            .iter()
            .find(|(r, _)| r.contains(x, y))
            .map(|(_, a)| a)
    }

    /// The card at `visible` height (it animates), with its shadow, offset
    /// by [`MARGIN`] so the shadow fits.
    pub fn svg(&self, visible: f64) -> String {
        let (w, h) = (self.width, visible.max(1.0));
        // --openui-shadow-m, deepened: the card floats over arbitrary desktops.
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="{sw}" height="{sh}" font-family="{FAMILY}"><defs><filter id="sh" x="-20%" y="-20%" width="140%" height="140%"><feDropShadow dx="0" dy="4" stdDeviation="6" flood-color="#000" flood-opacity="0.45"/><feDropShadow dx="0" dy="1" stdDeviation="1" flood-color="#000" flood-opacity="0.3"/></filter><clipPath id="clip"><rect width="{w}" height="{h}" rx="{RADIUS_3XL}"/></clipPath></defs><g transform="translate({MARGIN} {MARGIN})"><rect width="{w}" height="{h}" rx="{RADIUS_3XL}" {surface} filter="url(#sh)"/><g clip-path="url(#clip)">{body}</g><rect x="0.5" y="0.5" width="{bw}" height="{bh}" rx="{RADIUS_3XL}" fill="none" {border}/></g></svg>"##,
            sw = (w + 2.0 * MARGIN).ceil(),
            sh = (h + 2.0 * MARGIN).ceil(),
            surface = tok::SURFACE.fill_attr(),
            body = self.body,
            bw = w - 1.0,
            bh = h - 1.0,
            border = tok::BORDER.stroke_attr(),
        )
    }
}

struct Lay<'a> {
    f: &'a Fonts,
    out: String,
    hits: Vec<(Rect, Action)>,
}

impl Lay<'_> {
    fn column(
        &mut self,
        kids: &[Element],
        x: f64,
        y: f64,
        w: f64,
        gap: f64,
    ) -> Result<f64, String> {
        let mut at = y;
        for (i, k) in kids.iter().enumerate() {
            if i > 0 {
                at += gap;
            }
            at += self.element(k, x, at, w)?;
        }
        Ok(at - y)
    }

    /// Draw `e` with its top-left at `(x, y)`, `w` wide; returns its height.
    fn element(&mut self, e: &Element, x: f64, y: f64, w: f64) -> Result<f64, String> {
        match e.type_name.as_str() {
            "Card" => self.card(e, x, y, w),
            "CardHeader" => self.header(e, x, y, w),
            "TextContent" => {
                let ty = match choice(
                    e,
                    "size",
                    &["default", "small", "large", "small-heavy", "large-heavy"],
                )? {
                    Some("small") => BODY_SM,
                    Some("large") => BODY_LG,
                    Some("small-heavy") => BODY_SM_HEAVY,
                    Some("large-heavy") => BODY_LG_HEAVY,
                    _ => BODY,
                };
                Ok(self.text(need(e, "text")?, x, y, w, ty, tok::TEXT))
            }
            "Callout" => self.callout(e, x, y, w),
            "Steps" => self.steps(e, x, y, w),
            "Buttons" => self.buttons(e, x, y, w),
            "Button" => Ok(self.button(e, x, y)?.1),
            "Input" => self.input(e, x, y, w),
            "Stack" => self.stack(e, x, y, w),
            other => Ok(self.unsupported(other, x, y, w)),
        }
    }

    /// A nested card: OpenUI's `sunk` look, so it reads inside the panel.
    fn card(&mut self, e: &Element, x: f64, y: f64, w: f64) -> Result<f64, String> {
        let mark = self.out.len();
        let h = self.column(
            &e.elements("children")?,
            x + SPACE_L,
            y + SPACE_L,
            w - 2.0 * SPACE_L,
            SPACE_XL,
        )? + 2.0 * SPACE_L;
        let frame = format!(
            r#"<rect x="{x}" y="{y}" width="{w}" height="{h}" rx="{RADIUS_3XL}" {} {}/>"#,
            tok::SUNK.fill_attr(),
            tok::BORDER.stroke_attr()
        );
        self.out.insert_str(mark, &frame);
        Ok(h)
    }

    fn header(&mut self, e: &Element, x: f64, y: f64, w: f64) -> Result<f64, String> {
        let mut h = 0.0;
        if let Some(t) = e.str("title") {
            h += self.text(t, x, y, w, HEADING_SM, tok::TEXT);
        }
        if let Some(s) = e.str("subtitle") {
            if h > 0.0 {
                h += SPACE_XS;
            }
            h += self.text(s, x, y + h, w, BODY, tok::TEXT_SECONDARY);
        }
        Ok(h)
    }

    fn callout(&mut self, e: &Element, x: f64, y: f64, w: f64) -> Result<f64, String> {
        // components/Callout/callout.scss: border-*-emphasis, text-*-primary.
        let (bar, ink) = match choice(
            e,
            "variant",
            &["info", "success", "warning", "error", "neutral"],
        )? {
            Some("info") => (tok::ACCENT, Color("#93c5fd", 1.0)),
            Some("success") => (Color("#16a34a", 1.0), Color("#86efac", 1.0)),
            Some("warning") => (tok::ALERT_EMPHASIS, tok::TEXT_ALERT),
            Some("error") => (tok::DANGER, Color("#fca5a5", 1.0)),
            _ => (tok::TEXT, tok::TEXT),
        };
        let pad = SPACE_M + 2.0;
        let mut h = self.text(need(e, "title")?, x + pad, y, w - pad, BODY_HEAVY, ink);
        if let Some(d) = e.str("description") {
            h += SPACE_3XS + self.text(d, x + pad, y + h + SPACE_3XS, w - pad, BODY, tok::TEXT);
        }
        let _ = write!(
            self.out,
            r#"<rect x="{x}" y="{y}" width="2" height="{h}" {}/>"#,
            bar.fill_attr()
        );
        Ok(h)
    }

    fn steps(&mut self, e: &Element, x: f64, y: f64, w: f64) -> Result<f64, String> {
        let items = e.elements("items")?;
        let dot = 24.0;
        let left = dot + SPACE_M;
        let mut at = y;
        for (i, item) in items.iter().enumerate() {
            if item.type_name != "StepsItem" {
                at += self.unsupported(&format!("{} in Steps", item.type_name), x, at, w);
                continue;
            }
            let top = at;
            let mut h = SPACE_2XS
                + self.text(
                    need(item, "title")?,
                    x + left,
                    at + SPACE_2XS,
                    w - left,
                    BODY_HEAVY,
                    tok::TEXT_SECONDARY,
                );
            if let Some(d) = item.str("details") {
                h += SPACE_3XS
                    + self.text(d, x + left, at + h + SPACE_3XS, w - left, BODY, tok::TEXT);
            }
            let (cx, cy) = (x + dot / 2.0, top + SPACE_2XS + dot / 2.0);
            let last = i + 1 == items.len();
            if !last {
                let _ = write!(
                    self.out,
                    r#"<rect x="{:.1}" y="{:.1}" width="1" height="{:.1}" {}/>"#,
                    cx - 0.5,
                    cy + dot / 2.0 + SPACE_2XS,
                    (h + SPACE_M + 2.0 - dot - 2.0 * SPACE_2XS).max(0.0),
                    tok::ELEVATED.fill_attr()
                );
            }
            let _ = write!(
                self.out,
                r#"<circle cx="{cx}" cy="{cy}" r="{:.1}" {} {}/>"#,
                dot / 2.0 - 0.5,
                tok::ELEVATED.fill_attr(),
                tok::BORDER.stroke_attr()
            );
            self.centred(&(i + 1).to_string(), cx, cy, LABEL_SM, tok::TEXT_SECONDARY);
            at += h.max(dot + SPACE_2XS) + if last { 0.0 } else { SPACE_M + 2.0 };
        }
        Ok(at - y)
    }

    fn buttons(&mut self, e: &Element, x: f64, y: f64, w: f64) -> Result<f64, String> {
        let column = choice(e, "direction", &["row", "column"])? == Some("column");
        let (mut cx, mut cy, mut row_h) = (x, y, 0.0_f64);
        for b in e.elements("buttons")? {
            if b.type_name != "Button" {
                cy += self.unsupported(&format!("{} in Buttons", b.type_name), x, cy, w) + SPACE_M;
                continue;
            }
            let bw = self.button_width(&b)?;
            if cx > x && (column || cx + bw > x + w) {
                cx = x;
                cy += row_h + SPACE_M;
                row_h = 0.0;
            }
            let (bw, bh) = self.button(&b, cx, cy)?;
            cx += bw + SPACE_M;
            row_h = row_h.max(bh);
        }
        Ok(cy + row_h - y)
    }

    fn button_width(&self, b: &Element) -> Result<f64, String> {
        Ok(self.f.width(need(b, "label")?, LABEL.0, LABEL.2) + 2.0 * SPACE_S_M + 2.0)
    }

    /// components/Button/button.scss, size medium: padding `space-s - 1px`
    /// by `space-s-m`, radius-l, label type. Returns (width, height).
    fn button(&mut self, b: &Element, x: f64, y: f64) -> Result<(f64, f64), String> {
        let label = need(b, "label")?;
        let w = self.button_width(b)?;
        let h = LABEL.0 * LABEL.1 + 2.0 * (SPACE_S - 1.0) + 2.0;
        let destructive = choice(b, "type", &["normal", "destructive"])? == Some("destructive");
        let clear = Color("#000000", 0.0);
        let ink = if destructive { tok::DANGER } else { tok::TEXT };
        let (bg, border, ink) = match (
            choice(b, "variant", &["primary", "secondary", "tertiary"])?,
            destructive,
        ) {
            (Some("secondary"), _) => (clear, tok::BORDER_INTERACTIVE, ink),
            (Some("tertiary"), _) => (clear, clear, ink),
            (_, false) => (tok::ACCENT, tok::BORDER_ACCENT, tok::ON_ACCENT),
            (_, true) => (tok::DANGER, tok::BORDER, tok::ON_ACCENT),
        };
        let _ = write!(
            self.out,
            r#"<rect x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}" rx="{RADIUS_L}" {} {}/>"#,
            x + 0.5,
            y + 0.5,
            w - 1.0,
            h - 1.0,
            bg.fill_attr(),
            border.stroke_attr()
        );
        self.centred(label, x + w / 2.0, y + h / 2.0, LABEL, ink);
        let rect = Rect { x, y, w, h };
        self.hits.push((rect, action(b, label)?));
        Ok((w, h))
    }

    /// components/Input/input.scss, medium.
    fn input(&mut self, e: &Element, x: f64, y: f64, w: f64) -> Result<f64, String> {
        let h = BODY.0 * BODY.1 + 2.0 * (SPACE_XS - 1.0) + 2.0;
        let _ = write!(
            self.out,
            r#"<rect x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}" rx="{RADIUS_M}" {} {}/>"#,
            x + 0.5,
            y + 0.5,
            w - 1.0,
            h - 1.0,
            tok::HIGHLIGHT_SUBTLE.fill_attr(),
            tok::BORDER_INTERACTIVE.stroke_attr()
        );
        let value = e.str("value").filter(|v| !v.is_empty());
        let (shown, ink) = match (value, e.str("type")) {
            (Some(v), Some("password")) => ("•".repeat(v.chars().count()), tok::TEXT),
            (Some(v), _) => (v.to_owned(), tok::TEXT),
            (None, _) => (
                e.str("placeholder").unwrap_or_default().to_owned(),
                tok::TEXT_SECONDARY,
            ),
        };
        let pad = SPACE_M - 1.0;
        // One line: when the value is wider than the box, show its end, where
        // the typing is.
        let mut chars: Vec<char> = shown.chars().collect();
        while chars.len() > 1
            && self
                .f
                .width(&chars.iter().collect::<String>(), BODY.0, BODY.2)
                > w - 2.0 * pad
        {
            chars.remove(0);
        }
        let line: String = chars.into_iter().collect();
        self.line(&line, x + pad, y + SPACE_XS, BODY, ink, "start");
        Ok(h)
    }

    fn stack(&mut self, e: &Element, x: f64, y: f64, w: f64) -> Result<f64, String> {
        let gap = match choice(e, "gap", &["none", "xs", "s", "m", "l", "xl", "2xl"])? {
            Some("none") => 0.0,
            Some("xs") => SPACE_XS,
            Some("s") => SPACE_S,
            Some("l") => SPACE_L,
            Some("xl") => SPACE_XL,
            Some("2xl") => 36.0,
            _ => SPACE_M,
        };
        let kids = e.elements("children")?;
        if choice(e, "direction", &["row", "column"])? != Some("row") {
            return self.column(&kids, x, y, w, gap);
        }
        let n = kids.len().max(1) as f64;
        let cw = (w - gap * (n - 1.0)) / n;
        let mut h = 0.0_f64;
        for (i, k) in kids.iter().enumerate() {
            h = h.max(self.element(k, x + i as f64 * (cw + gap), y, cw)?);
        }
        Ok(h)
    }

    /// A component the stand-in panel can't draw: say so, on screen.
    fn unsupported(&mut self, name: &str, x: f64, y: f64, w: f64) -> f64 {
        let pad = SPACE_S;
        let th = self
            .f
            .wrap(
                &format!("unsupported: {name}"),
                LABEL_SM_HEAVY.0,
                LABEL_SM_HEAVY.2,
                w - 2.0 * SPACE_M,
            )
            .len() as f64
            * LABEL_SM_HEAVY.0
            * LABEL_SM_HEAVY.1;
        let h = th + 2.0 * pad;
        let _ = write!(
            self.out,
            r#"<rect x="{:.1}" y="{:.1}" width="{:.1}" height="{h:.1}" rx="{RADIUS_M}" fill="none" stroke-dasharray="4 3" {}/>"#,
            x + 0.5,
            y + 0.5,
            w - 1.0,
            tok::ALERT_EMPHASIS.stroke_attr()
        );
        self.text(
            &format!("unsupported: {name}"),
            x + SPACE_M,
            y + pad,
            w - 2.0 * SPACE_M,
            LABEL_SM_HEAVY,
            tok::TEXT_ALERT,
        );
        h
    }

    /// Wrapped text, top at `y`; returns its height.
    fn text(&mut self, s: &str, x: f64, y: f64, w: f64, ty: Type, ink: Color) -> f64 {
        let lines = self.f.wrap(s, ty.0, ty.2, w);
        let lh = ty.0 * ty.1;
        for (i, l) in lines.iter().enumerate() {
            self.line(l, x, y + i as f64 * lh, ty, ink, "start");
        }
        lines.len() as f64 * lh
    }

    fn centred(&mut self, s: &str, cx: f64, cy: f64, ty: Type, ink: Color) {
        self.line(s, cx, cy - ty.0 * ty.1 / 2.0, ty, ink, "middle");
    }

    /// One line in a line box of `ty`'s height, top at `y`. Inter's ascent
    /// and descent are 0.969 and 0.242 em; the leading splits evenly.
    fn line(&mut self, s: &str, x: f64, y: f64, ty: Type, ink: Color, anchor: &str) {
        if s.is_empty() {
            return;
        }
        let Type(px, lh, weight) = ty;
        let baseline = y + (px * lh - 1.211 * px) / 2.0 + 0.969 * px;
        let _ = write!(
            self.out,
            r#"<text x="{x:.1}" y="{baseline:.1}" font-size="{px}" font-weight="{}" letter-spacing="{:.2}" text-anchor="{anchor}" {}>{}</text>"#,
            weight.css(),
            TRACKING_EM * px,
            ink.fill_attr(),
            esc(s)
        );
    }
}

/// The enum prop `key`, checked against `options`. While the element
/// streams its last value may be cut short (`"seco"`); that draws as the
/// default until the rest arrives.
fn choice<'e>(e: &'e Element, key: &str, options: &[&str]) -> Result<Option<&'e str>, String> {
    match e.props.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(v)) if options.contains(&v.as_str()) => Ok(Some(v)),
        Some(_) if e.partial => Ok(None),
        Some(v) => Err(format!(
            "{} `{}`: unknown {key} {v}; expected one of {}",
            e.type_name,
            e.id,
            options.join(", ")
        )),
    }
}

/// The required string prop `key`; empty while the element still streams.
fn need<'e>(e: &'e Element, key: &str) -> Result<&'e str, String> {
    match e.props.get(key) {
        Some(Value::String(s)) => Ok(s),
        None | Some(Value::Null) if e.partial => Ok(""),
        other => Err(format!(
            "{} `{}`: `{key}` must be a string, got {other:?}",
            e.type_name, e.id
        )),
    }
}

/// What the button's `action` prop asks for. No action means OpenUI's
/// default: continue the conversation with the label.
fn action(b: &Element, label: &str) -> Result<Action, String> {
    let steps = match b.props.get("action") {
        None | Some(Value::Null) => return Ok(Action::Send(label.to_owned())),
        Some(plan) => plan
            .get("actions")
            .and_then(Value::as_array)
            .ok_or_else(|| format!("Button `{}`: `action` must be an action, got {plan}", b.id))?,
    };
    match steps.as_slice() {
        [step] if step["action"] == "ToAssistant" => match step["args"].get(0) {
            Some(Value::String(m)) => Ok(Action::Send(m.clone())),
            None if b.partial => Ok(Action::Send(String::new())),
            other => Err(format!(
                "Button `{}`: @ToAssistant needs a message, got {other:?}",
                b.id
            )),
        },
        _ => {
            let names: Vec<_> = steps.iter().filter_map(|s| s["action"].as_str()).collect();
            Ok(Action::Unsupported(names.join(", ")))
        }
    }
}

pub fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lang;

    fn panel(src: &str) -> Panel {
        Panel::layout(&lang::parse(src, true).unwrap().unwrap(), 480.0).unwrap()
    }

    #[test]
    fn draws_the_supported_components_in_openui_tokens() {
        let p = panel(
            "root = Card([CardHeader(\"Wi-Fi\", \"Turn it on\"), TextContent(\"Open the menu.\"), \
             Callout(\"info\", \"Tip\", \"It remembers networks\"), Steps([StepsItem(\"Open\", \"Top right\"), StepsItem(\"Pick\", \"Your network\")]), \
             Input(\"pw\", \"Password\"), Buttons([Button(\"Done\"), Button(\"Next\", @ToAssistant(\"what next?\"), \"secondary\")])])",
        );
        let svg = p.svg(p.height());
        for needle in [
            "#155dfc",
            "#171717",
            "Turn it on",
            "Password",
            ">2<",
            "font-family=\"Inter\"",
        ] {
            assert!(svg.contains(needle), "missing {needle}");
        }
        assert!(!svg.contains("unsupported"));
        assert!(p.height() > 300.0, "{}", p.height());
        let usvg_ok = resvg::usvg::Tree::from_str(&svg, &Default::default(), &Default::default());
        assert!(usvg_ok.is_ok());
    }

    #[test]
    fn buttons_carry_their_actions() {
        let p = panel(
            "root = Card([Buttons([Button(\"Done\"), Button(\"Next\", @ToAssistant(\"what next?\")), Button(\"Docs\", @OpenUrl(\"https://x\"))])])",
        );
        let actions: Vec<_> = p.hits.iter().map(|(_, a)| a.clone()).collect();
        assert_eq!(
            actions,
            [
                Action::Send("Done".into()),
                Action::Send("what next?".into()),
                Action::Unsupported("OpenUrl".into())
            ]
        );
        let (r, _) = &p.hits[1];
        assert_eq!(
            p.hit(r.x + 2.0, r.y + 2.0),
            Some(&Action::Send("what next?".into()))
        );
        assert_eq!(p.hit(1.0, 1.0), None);
    }

    #[test]
    fn unknown_components_are_shown_not_dropped() {
        let svg = panel("root = Card([BarChart([1, 2])])").svg(100.0);
        assert!(svg.contains("unsupported: BarChart"));
    }

    #[test]
    fn bad_props_fail_loudly() {
        let root = lang::parse("root = Card([Callout(\"loud\", \"a\", \"b\")])", true)
            .unwrap()
            .unwrap();
        assert!(Panel::layout(&root, 480.0)
            .unwrap_err()
            .contains("unknown variant"));
    }
}
