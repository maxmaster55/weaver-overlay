//! The component library the overlay understands: OpenUI's own components
//! that the panel draws, plus the screen anchors. One table feeds the parser
//! (positional arguments → props), the panel (what it can draw) and the
//! model prompt (the signatures), so they cannot drift apart.

pub struct Component {
    pub name: &'static str,
    /// Prop names in argument order.
    pub params: &'static [&'static str],
    /// The signature in OpenUI Lang prompt notation, with a short purpose.
    pub signature: &'static str,
    pub kind: Kind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Drawn in the floating panel.
    Panel,
    /// Lifted out of the panel and drawn on the screen itself.
    Anchor,
}

pub const HIGHLIGHT: &str = "Highlight";
pub const ARROW: &str = "Arrow";
pub const STEP: &str = "Step";

pub const COMPONENTS: &[Component] = &[
    Component {
        name: "Card",
        params: &["children", "variant"],
        signature: "Card(children: (CardHeader | TextContent | Callout | Steps | Buttons | Input | Stack | Highlight | Arrow | Step)[], variant?: \"card\" | \"sunk\" | \"clear\") — the root; one per reply",
        kind: Kind::Panel,
    },
    Component {
        name: "CardHeader",
        params: &["title", "subtitle"],
        signature: "CardHeader(title?: string, subtitle?: string)",
        kind: Kind::Panel,
    },
    Component {
        name: "TextContent",
        params: &["text", "size"],
        signature: "TextContent(text: string, size?: \"small\" | \"default\" | \"large\" | \"small-heavy\" | \"large-heavy\")",
        kind: Kind::Panel,
    },
    Component {
        name: "Callout",
        params: &["variant", "title", "description"],
        signature: "Callout(variant: \"info\" | \"warning\" | \"error\" | \"success\" | \"neutral\", title: string, description: string)",
        kind: Kind::Panel,
    },
    Component {
        name: "Steps",
        params: &["items"],
        signature: "Steps(items: StepsItem[]) — a step-by-step guide",
        kind: Kind::Panel,
    },
    Component {
        name: "StepsItem",
        params: &["title", "details"],
        signature: "StepsItem(title: string, details: string)",
        kind: Kind::Panel,
    },
    Component {
        name: "Buttons",
        params: &["buttons", "direction"],
        signature: "Buttons(buttons: Button[], direction?: \"row\" | \"column\")",
        kind: Kind::Panel,
    },
    Component {
        name: "Button",
        params: &["label", "action", "variant", "type", "size"],
        signature: "Button(label: string, action?: ActionExpression, variant?: \"primary\" | \"secondary\" | \"tertiary\", type?: \"normal\" | \"destructive\")",
        kind: Kind::Panel,
    },
    Component {
        name: "Input",
        params: &["name", "placeholder", "type", "rules", "value"],
        signature: "Input(name: string, placeholder?: string, type?: \"text\" | \"email\" | \"password\" | \"number\" | \"url\")",
        kind: Kind::Panel,
    },
    Component {
        name: "Stack",
        params: &["children", "direction", "gap", "align", "justify", "wrap"],
        signature: "Stack(children: any[], direction?: \"row\" | \"column\", gap?: \"none\" | \"xs\" | \"s\" | \"m\" | \"l\" | \"xl\" | \"2xl\")",
        kind: Kind::Panel,
    },
    Component {
        name: HIGHLIGHT,
        params: &["x", "y", "w", "h", "label"],
        signature: "Highlight(x: number, y: number, w: number, h: number, label?: string) — a box around something on screen",
        kind: Kind::Anchor,
    },
    Component {
        name: ARROW,
        params: &["fromX", "fromY", "toX", "toY"],
        signature: "Arrow(fromX: number, fromY: number, toX: number, toY: number) — an arrow pointing at something",
        kind: Kind::Anchor,
    },
    Component {
        name: STEP,
        params: &["n", "x", "y", "text"],
        signature: "Step(n: number, x: number, y: number, text: string) — a numbered marker at (x, y) with a one-line instruction",
        kind: Kind::Anchor,
    },
];

pub fn component(name: &str) -> Option<&'static Component> {
    COMPONENTS.iter().find(|c| c.name == name)
}

pub fn is_anchor(name: &str) -> bool {
    component(name).is_some_and(|c| c.kind == Kind::Anchor)
}

/// Every signature, one per line, for the system prompt.
pub fn signatures() -> String {
    COMPONENTS
        .iter()
        .map(|c| c.signature)
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_unique_and_anchors_are_marked() {
        let mut names: Vec<_> = COMPONENTS.iter().map(|c| c.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), COMPONENTS.len());
        assert!(is_anchor(STEP) && !is_anchor("Card") && !is_anchor("Nope"));
        assert!(signatures().contains("Highlight(x: number"));
    }
}
