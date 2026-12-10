//! Screen-anchored components: the OpenUI extension the model uses to point
//! at things on the screenshot, `Highlight(x, y, w, h, label?)`,
//! `Arrow(fromX, fromY, toX, toY)` and `Step(n, x, y, text)`. They sit in the
//! reply like any other component and are lifted out of it here; the rest of
//! the reply becomes the panel.

use serde_json::Value;

use crate::library::{self, ARROW, HIGHLIGHT, STEP};
use crate::openui::{is_element, Element};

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

fn num(el: &Element, key: &str) -> Result<f64, String> {
    el.num(key).ok_or_else(|| {
        format!(
            "{} `{}`: `{key}` must be a number, got {:?}",
            el.type_name,
            el.id,
            el.props.get(key)
        )
    })
}

fn parse(el: &Element) -> Result<Option<Anchor>, String> {
    let shape = match el.type_name.as_str() {
        HIGHLIGHT => AnchorShape::Highlight {
            rect: Rect {
                x: num(el, "x")?,
                y: num(el, "y")?,
                w: num(el, "w")?,
                h: num(el, "h")?,
            },
            label: el.str("label").map(str::to_owned),
        },
        ARROW => AnchorShape::Arrow {
            from: Point {
                x: num(el, "fromX")?,
                y: num(el, "fromY")?,
            },
            to: Point {
                x: num(el, "toX")?,
                y: num(el, "toY")?,
            },
        },
        STEP => AnchorShape::Step {
            n: num(el, "n")?.max(0.0) as u32,
            at: Point {
                x: num(el, "x")?,
                y: num(el, "y")?,
            },
            text: el.str("text").unwrap_or_default().to_owned(),
        },
        _ => return Ok(None),
    };
    Ok(Some(Anchor {
        id: el.id.clone(),
        shape,
    }))
}

/// Lift the anchors out of `root`. Returns them in tree order, and the panel:
/// the tree without them, or `None` when nothing else is left.
///
/// `strict` is for the finished reply. While streaming, an anchor whose
/// numbers haven't arrived yet is left out instead of failing.
pub fn split(root: &Element, strict: bool) -> Result<(Vec<Anchor>, Option<Element>), String> {
    let mut anchors = Vec::new();
    if let Some(a) = parse_or_skip(root, strict)? {
        anchors.push(a);
        return Ok((anchors, None));
    }
    if library::is_anchor(&root.type_name) {
        return Ok((anchors, None));
    }
    let mut panel = root.clone();
    for value in panel.props.values_mut() {
        take(value, &root.id, strict, &mut anchors)?;
    }
    let empty = panel.type_name == "Card" && panel.elements("children").is_ok_and(|k| k.is_empty());
    Ok((anchors, (!empty).then_some(panel)))
}

fn parse_or_skip(el: &Element, strict: bool) -> Result<Option<Anchor>, String> {
    match parse(el) {
        Err(_) if !strict => Ok(None),
        other => other,
    }
}

fn is_anchor(v: &Value) -> bool {
    is_element(v)
        && v.get("typeName")
            .and_then(Value::as_str)
            .is_some_and(library::is_anchor)
}

fn take(value: &mut Value, path: &str, strict: bool, out: &mut Vec<Anchor>) -> Result<(), String> {
    match value {
        Value::Array(items) => {
            let mut kept = Vec::with_capacity(items.len());
            for (i, mut item) in std::mem::take(items).into_iter().enumerate() {
                let at = format!("{path}.{i}");
                if is_anchor(&item) {
                    if let Some(a) = parse_or_skip(&Element::from_value(&item, &at)?, strict)? {
                        out.push(a);
                    }
                } else {
                    take(&mut item, &at, strict, out)?;
                    kept.push(item);
                }
            }
            *items = kept;
        }
        v if is_anchor(v) => {
            if let Some(a) = parse_or_skip(&Element::from_value(v, path)?, strict)? {
                out.push(a);
            }
            *v = Value::Null;
        }
        v if is_element(v) => {
            let id = Element::from_value(v, path)?.id;
            if let Some(Value::Object(props)) = v.get_mut("props") {
                for (k, p) in props.iter_mut() {
                    take(p, &format!("{id}.{k}"), strict, out)?;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn el(v: Value) -> Element {
        Element::from_value(&v, "root").unwrap()
    }

    fn reply() -> Element {
        el(
            json!({"type": "element", "typeName": "Card", "statementId": "root", "props": {"children": [
            {"type": "element", "typeName": "Highlight", "statementId": "h1", "props": {"x": 10, "y": 20, "w": 100, "h": 40, "label": "Wi-Fi"}},
            {"type": "element", "typeName": "CardHeader", "statementId": "t", "props": {"title": "Turn on Wi-Fi"}},
            {"type": "element", "typeName": "Stack", "statementId": "col", "props": {"children": [
                {"type": "element", "typeName": "Step", "statementId": "s1", "props": {"n": 1, "x": 5, "y": 6, "text": "Click here"}},
                {"type": "element", "typeName": "Arrow", "statementId": "a1", "props": {"fromX": 0, "fromY": 0, "toX": 50, "toY": 60}}]}}]}}),
        )
    }

    #[test]
    fn anchors_are_lifted_out_in_order() {
        let (anchors, panel) = split(&reply(), true).unwrap();
        let ids: Vec<_> = anchors.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, ["h1", "s1", "a1"]);
        assert_eq!(
            anchors[0].shape,
            AnchorShape::Highlight {
                rect: Rect {
                    x: 10.0,
                    y: 20.0,
                    w: 100.0,
                    h: 40.0
                },
                label: Some("Wi-Fi".into())
            }
        );
        let kids = panel.unwrap().elements("children").unwrap();
        let names: Vec<_> = kids.iter().map(|k| k.type_name.as_str()).collect();
        assert_eq!(names, ["CardHeader", "Stack"]);
        assert!(kids[1].elements("children").unwrap().is_empty());
    }

    #[test]
    fn only_anchors_means_no_panel() {
        let root = el(
            json!({"type": "element", "typeName": "Card", "props": {"children": [
            {"type": "element", "typeName": "Highlight", "props": {"x": 1, "y": 2, "w": 3, "h": 4}}]}}),
        );
        let (anchors, panel) = split(&root, true).unwrap();
        assert_eq!(anchors.len(), 1);
        assert!(panel.is_none());
    }

    #[test]
    fn non_numeric_coordinates_fail_loudly_but_wait_while_streaming() {
        let root = el(
            json!({"type": "element", "typeName": "Card", "props": {"children": [
            {"type": "element", "typeName": "Highlight", "props": {"x": "left", "y": 2, "w": 3, "h": 4}}]}}),
        );
        let err = split(&root, true).unwrap_err();
        assert!(err.contains("`x` must be a number"), "{err}");
        assert!(split(&root, false).unwrap().0.is_empty());
    }
}
