//! The model's reply as it streams in, parsed incrementally. Tokens are only
//! collected on arrival; the parser runs once per frame over what arrived
//! since the last one. The parser also takes off the Markdown code fence
//! models like to wrap the reply in.

use openui_lang::parser::{IssueCode, ParseResult, StreamParser};

/// Reply text in, parse results out.
pub struct UiSource {
    parser: StreamParser<'static>,
    /// Tokens since the last parse.
    pending: String,
}

impl Default for UiSource {
    fn default() -> Self {
        UiSource { parser: StreamParser::new(crate::library::library()), pending: String::new() }
    }
}

impl UiSource {
    /// Queue the next chunk; nothing is parsed yet.
    pub fn push(&mut self, chunk: &str) {
        self.pending.push_str(chunk);
    }

    /// The reply so far, when chunks arrived since the last call and it holds
    /// a statement.
    pub fn take(&mut self) -> Option<ParseResult> {
        if self.pending.is_empty() {
            return None;
        }
        let result = self.parser.push(&self.pending, false);
        self.pending.clear();
        (result.statement_count > 0).then_some(result)
    }

    /// The reply is complete: the final parse, strictly checked.
    pub fn finish(mut self) -> Result<ParseResult, String> {
        let result = self.parser.push(&self.pending, true);
        // Unknown components still draw, as a visible `unsupported:` note.
        let issues: Vec<String> = result
            .errors
            .iter()
            .filter(|i| i.code != IssueCode::UnknownComponent)
            .map(|i| format!("{} {} in `{}`", i.component, i.code.as_str(), i.statement_id.as_deref().unwrap_or("reply")))
            .collect();
        match (&result.root, issues.is_empty()) {
            _ if result.incomplete => Err("the reply stops mid-statement".into()),
            (_, false) => Err(issues.join("; ")),
            (None, true) => Err("the reply holds no UI".into()),
            (Some(_), true) => Ok(result),
        }
    }
}

/// Parse a whole reply at once, as streaming it would.
#[cfg(test)]
pub fn whole(text: &str) -> Result<ParseResult, String> {
    let mut src = UiSource::default();
    src.push(text);
    src.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_the_fence_and_finishes() {
        let reply = "```openui\nroot = Card([CardHeader(\"Hi\"), Highlight(1, 2, 3, 4), TextContent(\"Done\")])\n```";
        let mut src = UiSource::default();
        let mut parsed = 0;
        for chunk in reply.as_bytes().chunks(9) {
            src.push(std::str::from_utf8(chunk).unwrap());
            parsed += usize::from(src.take().is_some());
        }
        assert!(parsed > 0);
        assert!(src.take().is_none(), "nothing new, nothing parsed");
        assert!(src.finish().unwrap().root.is_some());
    }

    #[test]
    fn truncated_reply_fails_on_finish() {
        let mut src = UiSource::default();
        src.push("root = Card([CardHeader(\"Hi\"");
        assert!(src.finish().is_err());
    }

    #[test]
    fn non_numeric_anchor_coordinates_fail_loudly() {
        let err = whole("root = Card([Highlight(\"left\", 2, 3, 4)])").unwrap_err();
        assert!(err.contains("Highlight"), "{err}");
    }

    #[test]
    fn example_replies_stream_and_draw() {
        for path in ["examples/wifi-mint.oui", "examples/sway-terminal.oui"] {
            let text = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(path)).unwrap();
            let mut src = UiSource::default();
            let mut view = crate::view::View::new(1280, 800);
            // Every prefix the view would see has to draw, not just the end.
            for chunk in text.as_bytes().chunks(24) {
                src.push(std::str::from_utf8(chunk).unwrap());
                if let Some(reply) = src.take() {
                    view.show_reply(reply, false).unwrap();
                }
            }
            view.show_reply(src.finish().unwrap(), true).unwrap();
            assert!(view.anchor_count() >= 3, "{path}");
            assert!(!view.panel_issues(), "{path} draws without unsupported notes");
        }
    }
}
