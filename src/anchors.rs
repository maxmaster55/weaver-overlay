//! Screen-anchored components: the OpenUI extension the model uses to point
//! at things on the screenshot, `Highlight(x, y, w, h, label?)`,
//! `Arrow(fromX, fromY, toX, toY)` and `Step(n, x, y, text)`. They sit in the
//! reply like any other component and are lifted out of it here; the rest of
//! the reply becomes the panel.

use openui_lang::value::{Element, Value};

use crate::library::{self, ARROW, HIGHLIGHT, STEP};

/// A point in screenshot pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

/// A rectangle in screenshot pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub fn right(&self) -> f64 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f64 {
        self.y + self.h
    }
    pub fn union(&self, o: &Rect) -> Rect {
        let x = self.x.min(o.x);
        let y = self.y.min(o.y);
        Rect {
            x,
            y,
            w: self.right().max(o.right()) - x,
            h: self.bottom().max(o.bottom()) - y,
        }
    }
    pub fn inflate(&self, by: f64) -> Rect {
        Rect {
            x: self.x - by,
            y: self.y - by,
            w: self.w + 2.0 * by,
            h: self.h + 2.0 * by,
        }
    }
    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x && y >= self.y && x < self.right() && y < self.bottom()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum AnchorShape {
    /// A box around something on screen, with an optional caption.
    Highlight { rect: Rect, label: Option<String> },
    /// An arrow pointing from one place to another.
    Arrow { from: Point, to: Point },
    /// A numbered marker with a short instruction next to it.
    Step { n: u32, at: Point, text: String },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Anchor {
    /// The element id, so a streamed anchor keeps its animation as it grows.
    pub id: String,
    pub shape: AnchorShape,
}

impl Anchor {
    /// The screen area the anchor covers (its caption included, roughly).
    pub fn bounds(&self) -> Rect {
        match &self.shape {
            AnchorShape::Highlight { rect, label } => {
                let cap = if label.is_some() { 30.0 } else { 0.0 };
                Rect {
                    x: rect.x,
                    y: rect.y - cap,
                    w: rect.w.max(160.0),
                    h: rect.h + cap,
                }
            }
            AnchorShape::Arrow { from, to } => {
                let x = from.x.min(to.x);
                let y = from.y.min(to.y);
                Rect {
                    x,
                    y,
                    w: (from.x - to.x).abs(),
                    h: (from.y - to.y).abs(),
                }
            }
            // The callout may sit on either side of the marker (it flips
            // near the right edge), so cover both.
            AnchorShape::Step { at, text, .. } => {
                let reach = 22.0 + text.chars().count() as f64 * 8.0 + 24.0;
                Rect {
                    x: at.x - reach,
                    y: at.y - 16.0,
                    w: 2.0 * reach,
                    h: 32.0,
                }
            }
        }
    }
}

fn num(el: &Element, id: &str, key: &str) -> Result<f64, String> {
    match el.prop(key) {
        Some(Value::Num(n)) => Ok(*n),
        other => Err(format!("{} `{id}`: `{key}` must be a number, got {other:?}", el.type_name)),
    }
}

fn text(el: &Element, key: &str) -> Option<String> {
    el.prop(key).and_then(Value::as_str).map(str::to_owned)
}

fn parse(el: &Element, id: &str) -> Result<Option<Anchor>, String> {
    let n = |key| num(el, id, key);
    let shape = match el.type_name.as_str() {
        HIGHLIGHT => AnchorShape::Highlight {
            rect: Rect { x: n("x")?, y: n("y")?, w: n("w")?, h: n("h")? },
            label: text(el, "label"),
        },
        ARROW => AnchorShape::Arrow {
            from: Point { x: n("fromX")?, y: n("fromY")? },
            to: Point { x: n("toX")?, y: n("toY")? },
        },
        STEP => AnchorShape::Step {
            n: n("n")?.max(0.0) as u32,
            at: Point { x: n("x")?, y: n("y")? },
            text: text(el, "text").ok_or_else(|| format!("{STEP} `{id}`: `text` is required"))?,
        },
        _ => return Ok(None),
    };
    Ok(Some(Anchor { id: id.to_owned(), shape }))
}

/// The statement id, else the path from the root, so a streamed anchor keeps
/// its animation as it grows.
fn id(el: &Element, path: &str) -> String {
    el.statement_id.clone().unwrap_or_else(|| path.to_owned())
}

/// Lift the anchors out of `root`, in tree order. Returns them and whether
/// anything is left for the panel.
///
/// `strict` is for the finished reply. While streaming, an anchor whose
/// numbers haven't arrived yet is left out instead of failing.
pub fn split(root: &Element, strict: bool) -> Result<(Vec<Anchor>, bool), String> {
    let mut anchors = Vec::new();
    if library::is_anchor(&root.type_name) {
        anchors.extend(parse_or_skip(root, &id(root, "root"), strict)?);
        return Ok((anchors, false));
    }
    let mut rest = false;
    for (k, v) in &root.props {
        rest |= take(v, &format!("{}.{k}", id(root, "root")), strict, &mut anchors)?;
    }
    Ok((anchors, rest || root.type_name != "Card"))
}

fn parse_or_skip(el: &Element, id: &str, strict: bool) -> Result<Option<Anchor>, String> {
    match parse(el, id) {
        Err(_) if !strict => Ok(None),
        other => other,
    }
}

/// Collects anchors under `value`; true when it holds a non-anchor component.
fn take(value: &Value, path: &str, strict: bool, out: &mut Vec<Anchor>) -> Result<bool, String> {
    match value {
        Value::Arr(items) => {
            let mut rest = false;
            for (i, item) in items.iter().enumerate() {
                rest |= take(item, &format!("{path}.{i}"), strict, out)?;
            }
            Ok(rest)
        }
        Value::Element(el) if library::is_anchor(&el.type_name) => {
            out.extend(parse_or_skip(el, &id(el, path), strict)?);
            Ok(false)
        }
        Value::Element(el) => {
            let at = id(el, path);
            for (k, p) in &el.props {
                take(p, &format!("{at}.{k}"), strict, out)?;
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openui_lang::parser::parse as parse_reply;
    use openui_lang::runtime::Runtime;

    fn tree(src: &str) -> Element {
        let lib = crate::library::library();
        Runtime::mount(parse_reply(src, lib), lib, &[], &mut openui_native::NoTools).tree().expect("a root")
    }

    #[test]
    fn anchors_are_lifted_out_in_order() {
        let root = tree(
            "root = Card([h1, t, col])\nh1 = Highlight(10, 20, 100, 40, \"Wi-Fi\")\nt = CardHeader(\"Turn on Wi-Fi\")\ncol = Stack([s1, a1])\ns1 = Step(1, 5, 6, \"Click here\")\na1 = Arrow(0, 0, 50, 60)",
        );
        let (anchors, panel) = split(&root, true).unwrap();
        let ids: Vec<_> = anchors.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, ["h1", "s1", "a1"]);
        assert_eq!(
            anchors[0].shape,
            AnchorShape::Highlight { rect: Rect { x: 10.0, y: 20.0, w: 100.0, h: 40.0 }, label: Some("Wi-Fi".into()) }
        );
        assert!(panel);
    }

    #[test]
    fn only_anchors_means_no_panel() {
        let (anchors, panel) = split(&tree("root = Card([Highlight(1, 2, 3, 4)])"), true).unwrap();
        assert_eq!(anchors.len(), 1);
        assert!(!panel);
    }

}
