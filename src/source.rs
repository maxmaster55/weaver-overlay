//! Where documents come from: a [`UiSource`] turns the model's reply, as it
//! streams in, into weaver_ui documents.
//!
//! Today the reply is a weaver_ui JSON document ([`JsonSource`]). OpenUI Lang
//! replies arrive with the `openui` feature once crates/openui-lang and
//! crates/openui-weaver merge (NOTES.md#openui).

use weaver_genui::{Document, DocumentStream};

use crate::anchors;

#[cfg(feature = "openui")]
compile_error!(
    "the `openui` feature needs crates/openui-lang and crates/openui-weaver (branch feat/openui-lang); see NOTES.md#openui"
);

/// Reply text in, documents out.
pub trait UiSource {
    /// Feed the next chunk. Returns the document so far when it changed.
    fn push(&mut self, chunk: &str) -> Option<Document>;
    /// The reply is complete: the final, strictly validated document.
    fn finish(self: Box<Self>) -> Result<Document, String>;
}

/// The reply format, picked by the caller (by file extension in the
/// headless renderer, by build feature in the daemon).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// A weaver_ui JSON document.
    WeaverJson,
    /// OpenUI Lang (NOTES.md#openui).
    OpenUi,
}

impl Format {
    pub fn from_path(path: &std::path::Path) -> Result<Format, String> {
        match path.extension().and_then(|e| e.to_str()) {
            Some("json") => Ok(Format::WeaverJson),
            Some("oui") => Ok(Format::OpenUi),
            _ => Err(format!("{}: reply must end in .json (weaver_ui) or .oui (OpenUI Lang)", path.display())),
        }
    }

    pub fn source(self) -> Result<Box<dyn UiSource>, String> {
        match self {
            Format::WeaverJson => Ok(Box::new(JsonSource::new())),
            Format::OpenUi => Err("OpenUI Lang replies need the `openui` feature, which waits for crates/openui-lang \
                 (NOTES.md#openui); use a .json weaver_ui reply for now"
                .into()),
        }
    }
}

/// weaver_ui JSON via [`DocumentStream`], checked against the overlay catalog.
pub struct JsonSource {
    stream: DocumentStream,
}

impl JsonSource {
    pub fn new() -> Self {
        JsonSource { stream: DocumentStream::with_catalog(anchors::catalog()) }
    }
}

impl Default for JsonSource {
    fn default() -> Self {
        Self::new()
    }
}

impl UiSource for JsonSource {
    fn push(&mut self, chunk: &str) -> Option<Document> {
        self.stream.push(chunk).cloned()
    }

    fn finish(self: Box<Self>) -> Result<Document, String> {
        self.stream.finish().map_err(|e| format!("the reply is not a valid UI document: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_source_grows_and_finishes() {
        let reply = "Here you go:\n```json\n{\"version\":\"1.0\",\"document_id\":\"d\",\"revision\":1,\"root\":{\"id\":\"p\",\"type\":\"page\",\"children\":[{\"id\":\"t\",\"type\":\"header\",\"props\":{\"title\":\"Hi\"}},{\"id\":\"h\",\"type\":\"highlight\",\"props\":{\"x\":1,\"y\":2,\"w\":3,\"h\":4}}]}}\n```";
        let mut src: Box<dyn UiSource> = Format::WeaverJson.source().unwrap();
        let mut seen = 0;
        for chunk in reply.as_bytes().chunks(9) {
            if let Some(doc) = src.push(std::str::from_utf8(chunk).unwrap()) {
                seen += 1;
                assert!(doc.validate().is_ok());
            }
        }
        assert!(seen >= 2, "the document should grow in steps, saw {seen}");
        let doc = src.finish().unwrap();
        assert!(doc.node("h").is_some());
    }

    #[test]
    fn truncated_reply_fails_on_finish() {
        let mut src = Format::WeaverJson.source().unwrap();
        src.push("{\"version\":\"1.0\",\"document_id\":\"d\",\"revision\":1,\"root\":{\"id\":\"p\",\"type\":\"page\"");
        assert!(src.finish().is_err());
    }

    #[test]
    fn openui_format_fails_loudly_without_the_feature() {
        let err = Format::OpenUi.source().err().unwrap();
        assert!(err.contains("NOTES.md#openui"));
        assert_eq!(Format::from_path("a/reply.oui".as_ref()), Ok(Format::OpenUi));
        assert!(Format::from_path("a/reply.txt".as_ref()).is_err());
    }
}
