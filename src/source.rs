//! The model's reply, as it streams in, turned into OpenUI element trees.

use crate::lang;
use crate::openui::Element;

/// Reply text in, element trees out.
#[derive(Default)]
pub struct UiSource {
    text: String,
    last: Option<Element>,
}

impl UiSource {
    /// Feed the next chunk. Returns the tree so far when it changed. A
    /// prefix that can't be read yet is not an error until [`finish`].
    ///
    /// [`finish`]: UiSource::finish
    pub fn push(&mut self, chunk: &str) -> Option<Element> {
        self.text.push_str(chunk);
        let tree = lang::parse(&self.text, false).ok().flatten()?;
        if self.last.as_ref() == Some(&tree) {
            return None;
        }
        self.last = Some(tree.clone());
        Some(tree)
    }

    /// The reply is complete: the final tree, strictly checked.
    pub fn finish(self) -> Result<Element, String> {
        lang::parse(&self.text, true)?.ok_or_else(|| "the reply holds no UI".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grows_in_steps_and_finishes() {
        let reply = "```openui\nroot = Card([CardHeader(\"Hi\"), Highlight(1, 2, 3, 4), TextContent(\"Done\")])\n```";
        let mut src = UiSource::default();
        let mut seen = 0;
        for chunk in reply.as_bytes().chunks(9) {
            if src.push(std::str::from_utf8(chunk).unwrap()).is_some() {
                seen += 1;
            }
        }
        assert!(seen >= 3, "the tree should grow in steps, saw {seen}");
        let root = src.finish().unwrap();
        assert!(!root.partial);
        assert_eq!(root.elements("children").unwrap().len(), 3);
    }

    #[test]
    fn truncated_reply_fails_on_finish() {
        let mut src = UiSource::default();
        src.push("root = Card([CardHeader(\"Hi");
        assert!(src.finish().is_err());
    }

    #[test]
    fn example_replies_stream_and_draw() {
        for path in ["examples/wifi-mint.oui", "examples/sway-terminal.oui"] {
            let text = std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(path),
            )
            .unwrap();
            let mut src = UiSource::default();
            // Every prefix the view would see has to draw, not just the end.
            for chunk in text.as_bytes().chunks(3) {
                if let Some(tree) = src.push(std::str::from_utf8(chunk).unwrap()) {
                    if let (_, Some(panel)) = crate::anchors::split(&tree, false).unwrap() {
                        crate::panel::Panel::layout(&panel, crate::view::CARD_W).unwrap();
                    }
                }
            }
            let root = src.finish().unwrap();
            let (anchors, panel) = crate::anchors::split(&root, true).unwrap();
            assert!(anchors.len() >= 3, "{path}");
            let panel = crate::panel::Panel::layout(&panel.unwrap(), crate::view::CARD_W).unwrap();
            assert!(!panel.svg(panel.height()).contains("unsupported"), "{path}");
        }
    }
}
