//! Screen-anchored components: the extension the model uses to point at
//! things on the screenshot. They live in the reply like any other node and
//! are lifted out of it here; the rest of the reply becomes the card.

use std::sync::Arc;

use weaver_genui::{Catalog, Component, Document, Json, Node};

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
        Rect { x, y, w: self.right().max(o.right()) - x, h: self.bottom().max(o.bottom()) - y }
    }
    pub fn inflate(&self, by: f64) -> Rect {
        Rect { x: self.x - by, y: self.y - by, w: self.w + 2.0 * by, h: self.h + 2.0 * by }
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
    /// The node id, so a streamed anchor keeps its animation as it grows.
    pub id: String,
    pub shape: AnchorShape,
}

impl Anchor {
    /// The screen area the anchor covers (its caption included, roughly).
    pub fn bounds(&self) -> Rect {
        match &self.shape {
            AnchorShape::Highlight { rect, label } => {
                let cap = if label.is_some() { 30.0 } else { 0.0 };
                Rect { x: rect.x, y: rect.y - cap, w: rect.w.max(160.0), h: rect.h + cap }
            }
            AnchorShape::Arrow { from, to } => {
                let x = from.x.min(to.x);
                let y = from.y.min(to.y);
                Rect { x, y, w: (from.x - to.x).abs(), h: (from.y - to.y).abs() }
            }
            // The callout may sit on either side of the marker (it flips
            // near the right edge), so cover both.
            AnchorShape::Step { at, text, .. } => {
                let reach = 22.0 + text.chars().count() as f64 * 8.0 + 24.0;
                Rect { x: at.x - reach, y: at.y - 16.0, w: 2.0 * reach, h: 32.0 }
            }
        }
    }
}

pub const HIGHLIGHT: &str = "highlight";
pub const ARROW: &str = "arrow";
pub const STEP: &str = "step";

/// The desktop catalog plus the anchor components.
pub fn catalog() -> Arc<Catalog> {
    Arc::new(
        Catalog::desktop()
            .with(Component::leaf(HIGHLIGHT).requires(["x", "y", "w", "h"]))
            .with(Component::leaf(ARROW).requires(["from_x", "from_y", "to_x", "to_y"]))
            .with(Component::leaf(STEP).requires(["n", "x", "y", "text"])),
    )
}

fn num(node: &Node, key: &str) -> Result<f64, String> {
    match node.get(key) {
        Some(Json::Num(n)) => Ok(*n),
        other => Err(format!("{} `{}`: `{key}` must be a number, got {other:?}", node.type_id, node.id)),
    }
}

fn text(node: &Node, key: &str) -> Option<String> {
    node.str_prop(key).map(str::to_owned)
}

fn parse(node: &Node) -> Result<Option<Anchor>, String> {
    let shape = match node.type_id.as_str() {
        HIGHLIGHT => AnchorShape::Highlight {
            rect: Rect { x: num(node, "x")?, y: num(node, "y")?, w: num(node, "w")?, h: num(node, "h")? },
            label: text(node, "label"),
        },
        ARROW => AnchorShape::Arrow {
            from: Point { x: num(node, "from_x")?, y: num(node, "from_y")? },
            to: Point { x: num(node, "to_x")?, y: num(node, "to_y")? },
        },
        STEP => AnchorShape::Step {
            n: num(node, "n")?.max(0.0) as u32,
            at: Point { x: num(node, "x")?, y: num(node, "y")? },
            text: text(node, "text").unwrap_or_default(),
        },
        _ => return Ok(None),
    };
    Ok(Some(Anchor { id: node.id.clone(), shape }))
}

/// Lift the anchors out of `doc`. Returns them in document order, and the
/// card: the document without them, or `None` when nothing else is left.
pub fn split(doc: &Document) -> Result<(Vec<Anchor>, Option<Document>), String> {
    let mut anchors = Vec::new();
    let mut card = doc.clone();
    take(&mut card.root, &mut anchors)?;
    if let Some(a) = parse(&card.root)? {
        anchors.push(a);
        return Ok((anchors, None));
    }
    let empty = card.root.children.is_empty() && is_container(&card, &card.root);
    Ok((anchors, (!empty).then_some(card)))
}

fn is_container(doc: &Document, node: &Node) -> bool {
    doc.kind_of(node).is_container()
}

fn take(node: &mut Node, out: &mut Vec<Anchor>) -> Result<(), String> {
    let mut kept = Vec::with_capacity(node.children.len());
    for mut child in std::mem::take(&mut node.children) {
        match parse(&child)? {
            Some(anchor) => out.push(anchor),
            None => {
                take(&mut child, out)?;
                kept.push(child);
            }
        }
    }
    node.children = kept;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPLY: &str = r#"{"version":"1.0","document_id":"r","revision":1,"root":{"id":"page","type":"page","children":[
      {"id":"h1","type":"highlight","props":{"x":10,"y":20,"w":100,"h":40,"label":"Wi-Fi"}},
      {"id":"t","type":"header","props":{"title":"Turn on Wi-Fi"}},
      {"id":"col","type":"column","children":[
        {"id":"s1","type":"step","props":{"n":1,"x":5,"y":6,"text":"Click here"}},
        {"id":"a1","type":"arrow","props":{"from_x":0,"from_y":0,"to_x":50,"to_y":60}}]}]}}"#;

    #[test]
    fn anchors_are_lifted_out_in_order() {
        let doc = Document::from_json_with(REPLY, catalog()).unwrap();
        doc.validate().unwrap();
        let (anchors, card) = split(&doc).unwrap();
        let ids: Vec<_> = anchors.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, ["h1", "s1", "a1"]);
        assert_eq!(
            anchors[0].shape,
            AnchorShape::Highlight { rect: Rect { x: 10.0, y: 20.0, w: 100.0, h: 40.0 }, label: Some("Wi-Fi".into()) }
        );
        let card = card.unwrap();
        assert!(card.node("t").is_some() && card.node("h1").is_none() && card.node("col").is_some());
    }

    #[test]
    fn only_anchors_means_no_card() {
        let json = r#"{"version":"1.0","document_id":"r","revision":1,"root":{"id":"page","type":"page","children":[
          {"id":"h1","type":"highlight","props":{"x":1,"y":2,"w":3,"h":4}}]}}"#;
        let (anchors, card) = split(&Document::from_json_with(json, catalog()).unwrap()).unwrap();
        assert_eq!(anchors.len(), 1);
        assert!(card.is_none());
    }

    #[test]
    fn non_numeric_coordinates_fail_loudly() {
        let json = r#"{"version":"1.0","document_id":"r","revision":1,"root":{"id":"page","type":"page","children":[
          {"id":"h1","type":"highlight","props":{"x":"left","y":2,"w":3,"h":4}}]}}"#;
        let err = split(&Document::from_json_with(json, catalog()).unwrap()).unwrap_err();
        assert!(err.contains("`x` must be a number"), "{err}");
    }
}
