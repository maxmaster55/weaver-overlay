//! The model's reply as it streams in: the OpenUI Lang text so far, with the
//! Markdown code fence models like to wrap it in taken off.

use openui_lang::parser::{parse, IssueCode};

/// Reply text in, OpenUI Lang out.
#[derive(Default)]
pub struct UiSource {
    text: String,
}

impl UiSource {
    /// Feed the next chunk; returns the reply so far.
    pub fn push(&mut self, chunk: &str) -> Option<String> {
        self.text.push_str(chunk);
        let body = self.body();
        (!body.trim().is_empty()).then(|| body.to_owned())
    }

    /// The reply is complete: the final text, strictly checked.
    pub fn finish(self) -> Result<String, String> {
        let body = self.body().to_owned();
        let result = parse(&body, crate::library::library());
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
            (Some(_), true) => Ok(body),
        }
    }

    fn body(&self) -> &str {
        let t = self.text.trim_start();
        let Some(fenced) = t.strip_prefix("```") else { return t };
        let after = fenced.split_once('\n').map_or("", |(_, rest)| rest);
        after.split("```").next().unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_the_fence_and_finishes() {
        let reply = "```openui\nroot = Card([CardHeader(\"Hi\"), Highlight(1, 2, 3, 4), TextContent(\"Done\")])\n```";
        let mut src = UiSource::default();
        let mut last = None;
        for chunk in reply.as_bytes().chunks(9) {
            last = src.push(std::str::from_utf8(chunk).unwrap()).or(last);
        }
        assert!(!last.unwrap().contains("```"));
        assert!(src.finish().unwrap().starts_with("root = Card("));
    }

    #[test]
    fn truncated_reply_fails_on_finish() {
        let mut src = UiSource::default();
        src.push("root = Card([CardHeader(\"Hi\"");
        assert!(src.finish().is_err());
    }

    #[test]
    fn non_numeric_anchor_coordinates_fail_loudly() {
        let mut src = UiSource::default();
        src.push("root = Card([Highlight(\"left\", 2, 3, 4)])");
        let err = src.finish().unwrap_err();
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
                if let Some(reply) = src.push(std::str::from_utf8(chunk).unwrap()) {
                    view.show_reply(&reply, false).unwrap();
                }
            }
            let reply = src.finish().unwrap();
            view.show_reply(&reply, true).unwrap();
            assert!(view.anchor_count() >= 3, "{path}");
            assert!(!view.panel_issues(), "{path} draws without unsupported notes");
        }
    }
}
