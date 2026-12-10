//! The component library the overlay understands: openui-native's OpenUI
//! components plus the screen anchors. One table feeds the parser, the
//! renderer and the model prompt (the signatures), so they cannot drift apart.

use std::sync::OnceLock;

use openui_lang::library::Library;
use openui_native::library::{library_json, Component, Param, Ty, COMPONENTS};

pub const HIGHLIGHT: &str = "Highlight";
pub const ARROW: &str = "Arrow";
pub const STEP: &str = "Step";
/// Lifted out of the reply and drawn on the screen itself, not in the panel.
pub const ANCHORS: &[&str] = &[HIGHLIGHT, ARROW, STEP];

const fn num(name: &'static str) -> Param {
    Param { name, ty: Ty::Num, required: true }
}

const ANCHOR_COMPONENTS: &[Component] = &[
    Component {
        name: HIGHLIGHT,
        params: &[num("x"), num("y"), num("w"), num("h"), Param { name: "label", ty: Ty::Str, required: false }],
        description: "a box around something on screen",
    },
    Component {
        name: ARROW,
        params: &[num("fromX"), num("fromY"), num("toX"), num("toY")],
        description: "an arrow pointing at something",
    },
    Component {
        name: STEP,
        params: &[num("n"), num("x"), num("y"), Param { name: "text", ty: Ty::Str, required: true }],
        description: "a numbered marker at (x, y) with a one-line instruction",
    },
];

fn all() -> impl Iterator<Item = &'static Component> {
    COMPONENTS.iter().chain(ANCHOR_COMPONENTS)
}

/// Replies are rooted at a `Card`: the panel.
pub fn library() -> &'static Library {
    static LIB: OnceLock<Library> = OnceLock::new();
    LIB.get_or_init(|| {
        let components: Vec<Component> = all().copied().collect();
        Library::from_json(&library_json("Card", &components)).expect("the component tables form a valid library")
    })
}

pub fn is_anchor(name: &str) -> bool {
    ANCHORS.contains(&name)
}

/// Every signature, one per line, for the system prompt.
pub fn signatures() -> String {
    all()
        .map(|c| match c.description {
            "" => c.signature(),
            d => format!("{} — {d}", c.signature()),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_unique_and_anchors_are_marked() {
        let mut names: Vec<_> = all().map(|c| c.name).collect();
        let n = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), n);
        assert!(is_anchor(STEP) && !is_anchor("Card") && !is_anchor("Nope"));
        assert!(signatures().contains("Highlight(x: number"));
        assert!(library().components.iter().any(|c| c.name == "Table"));
    }
}
