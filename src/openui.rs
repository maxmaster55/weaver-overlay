//! OpenUI component trees, in the shape OpenUI's own parser produces
//! (lang-core `ElementNode`: `{"type": "element", "typeName", "props",
//! "partial"}`, child elements nested inside `props`). Keeping that shape
//! means the Rust parser in crates/openui-lang can feed the overlay without a
//! translation layer (NOTES.md#openui).

use serde_json::{Map, Value};

/// One component call: `Card([...])`, `Button("Ok")`, `Highlight(1, 2, 3, 4)`.
#[derive(Clone, Debug, PartialEq)]
pub struct Element {
    /// `componentId`, else `statementId`, else the path from the root, so
    /// animations can follow an element while the reply streams.
    pub id: String,
    pub type_name: String,
    pub props: Map<String, Value>,
    /// The parser had not seen the whole call yet.
    pub partial: bool,
}

pub fn is_element(v: &Value) -> bool {
    v.get("type").and_then(Value::as_str) == Some("element")
}

impl Element {
    pub fn new(type_name: &str, id: &str) -> Self {
        Element {
            id: id.into(),
            type_name: type_name.into(),
            props: Map::new(),
            partial: false,
        }
    }

    pub fn prop(mut self, key: &str, value: impl Into<Value>) -> Self {
        self.props.insert(key.into(), value.into());
        self
    }

    /// Children are stored as element values, as in OpenUI's tree.
    pub fn children(self, key: &str, kids: Vec<Element>) -> Self {
        let v = Value::Array(kids.iter().map(Element::to_value).collect());
        self.prop(key, v)
    }

    pub fn from_value(v: &Value, path: &str) -> Result<Element, String> {
        let o = v
            .as_object()
            .ok_or_else(|| format!("{path}: expected an OpenUI element, got {v}"))?;
        if !is_element(v) {
            return Err(format!(
                "{path}: not an OpenUI element (`type` must be \"element\")"
            ));
        }
        let type_name = o
            .get("typeName")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{path}: element without `typeName`"))?
            .to_owned();
        let id = o
            .get("componentId")
            .or_else(|| o.get("statementId"))
            .and_then(Value::as_str)
            .map_or_else(|| path.to_owned(), str::to_owned);
        let props = match o.get("props") {
            None => Map::new(),
            Some(Value::Object(m)) => m.clone(),
            Some(other) => {
                return Err(format!(
                    "{path} ({type_name}): `props` must be an object, got {other}"
                ))
            }
        };
        let partial = o.get("partial").and_then(Value::as_bool).unwrap_or(false);
        Ok(Element {
            id,
            type_name,
            props,
            partial,
        })
    }

    pub fn to_value(&self) -> Value {
        serde_json::json!({
            "type": "element",
            "typeName": self.type_name,
            "componentId": self.id,
            "props": self.props,
            "partial": self.partial,
        })
    }

    pub fn str(&self, key: &str) -> Option<&str> {
        self.props.get(key).and_then(Value::as_str)
    }

    pub fn num(&self, key: &str) -> Option<f64> {
        self.props.get(key).and_then(Value::as_f64)
    }

    /// The elements under `key`: one element or an array of them. Non-element
    /// array items are an error: the stand-in panel can't draw them.
    pub fn elements(&self, key: &str) -> Result<Vec<Element>, String> {
        let at = |i: usize| format!("{}.{key}.{i}", self.id);
        match self.props.get(key) {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(Value::Array(items)) => items
                .iter()
                .enumerate()
                .map(|(i, v)| Element::from_value(v, &at(i)))
                .collect(),
            Some(v) if is_element(v) => Ok(vec![Element::from_value(v, &at(0))?]),
            Some(other) => Err(format!(
                "{} ({}): `{key}` must hold elements, got {other}",
                self.id, self.type_name
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_lang_core_element_nodes() {
        let v = json!({"type": "element", "typeName": "Card", "statementId": "root", "partial": true,
            "props": {"children": [{"type": "element", "typeName": "TextContent", "props": {"text": "hi"}}]}});
        let card = Element::from_value(&v, "root").unwrap();
        assert_eq!(
            (card.id.as_str(), card.type_name.as_str(), card.partial),
            ("root", "Card", true)
        );
        let kids = card.elements("children").unwrap();
        assert_eq!(kids[0].id, "root.children.0");
        assert_eq!(kids[0].str("text"), Some("hi"));
        assert_eq!(Element::from_value(&card.to_value(), "x").unwrap(), card);
    }

    #[test]
    fn malformed_elements_fail_loudly() {
        assert!(Element::from_value(&json!({"typeName": "Card"}), "r")
            .unwrap_err()
            .contains("not an OpenUI element"));
        assert!(Element::from_value(&json!({"type": "element"}), "r")
            .unwrap_err()
            .contains("typeName"));
        let card = Element::new("Card", "c").prop("children", json!([1]));
        assert!(card.elements("children").is_err());
    }
}
