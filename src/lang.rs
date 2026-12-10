//! OpenUI Lang text → [`Element`] tree, on crates/openui-lang's front end
//! (preprocess, lexer, statement split, expression parser).
//!
//! openui-lang has no evaluator yet, so this is the overlay's own small one:
//! literals, references, component calls and actions. State, queries and
//! arithmetic are outside what a screen-help reply needs and fail loudly.
//! Actions keep the shape of the spec's `expected.json`:
//! `{"actions": [{"action": "ToAssistant", "args": ["…"]}]}`.

use std::collections::HashMap;

use openui_lang::ast::{CallSyntax, Expr};
use openui_lang::builtins::{builtin_kind, CallKind};
use openui_lang::lexer::{tokenize_spanned, Tok};
use openui_lang::preprocess::preprocess;
use openui_lang::statements::{auto_close, split, Lhs};
use serde_json::{json, Map, Value};

use crate::library;
use crate::openui::Element;

/// The library's root component: the fallback entry when there is no `root`.
const ROOT: &str = "Card";
/// Guards reference cycles (`a = b`, `b = a`).
const MAX_DEPTH: usize = 64;

/// Parse a whole program, or the prefix of one that is still streaming.
///
/// Streaming (`complete == false`): the unfinished tail is closed, its
/// elements are marked partial, references to statements that haven't
/// arrived are left out and a missing entry is `Ok(None)`. Complete: all of
/// those are errors.
pub fn parse(text: &str, complete: bool) -> Result<Option<Element>, String> {
    let clean = preprocess(text);
    let (closed, was_open) = auto_close(&clean);
    if complete && was_open {
        return Err("the reply ends inside an unclosed string or bracket".into());
    }
    let stmts = split(&tokenize_spanned(&closed));
    let last = stmts.last().map(|s| s.id.clone());
    let mut defs: HashMap<String, (Expr, bool)> = HashMap::new();
    let mut order = Vec::new();
    for s in stmts {
        if s.lhs == Lhs::State {
            return Err(format!(
                "`${}`: state is not supported in overlay replies",
                s.id
            ));
        }
        let tokens: Vec<Tok> = s.tokens;
        let partial = was_open && Some(&s.id) == last.as_ref();
        order.push(s.id.clone());
        defs.insert(
            s.id,
            (openui_lang::expr::parse_expression(&tokens), partial),
        );
    }
    let entry = if defs.contains_key("root") {
        Some("root".to_owned())
    } else {
        order
            .into_iter()
            .find(|id| matches!(&defs[id].0, Expr::Call { name, .. } if name == ROOT))
    };
    let Some(entry) = entry else {
        return if complete {
            Err("no `root = Card([...])` statement in the reply".into())
        } else {
            Ok(None)
        };
    };
    let eval = Eval {
        defs: &defs,
        complete,
    };
    let (expr, partial) = &defs[&entry];
    match eval.expr(expr, &entry, *partial, 0)? {
        Some(v) => Element::from_value(&v, &entry).map(Some),
        None if complete => Err(format!("`{entry}` is empty")),
        None => Ok(None),
    }
}

struct Eval<'a> {
    defs: &'a HashMap<String, (Expr, bool)>,
    complete: bool,
}

impl Eval<'_> {
    /// `None` means "not here yet" and only happens while streaming.
    fn expr(
        &self,
        e: &Expr,
        path: &str,
        partial: bool,
        depth: usize,
    ) -> Result<Option<Value>, String> {
        if depth > MAX_DEPTH {
            return Err(format!(
                "{path}: references nest deeper than {MAX_DEPTH} (a cycle?)"
            ));
        }
        Ok(Some(match e {
            Expr::Str(s) => Value::String(s.clone()),
            Expr::Num(n) => json!(n),
            Expr::Bool(b) => Value::Bool(*b),
            Expr::Null => Value::Null,
            Expr::Arr(items) => {
                let mut out = Vec::with_capacity(items.len());
                for (i, item) in items.iter().enumerate() {
                    if let Some(v) = self.expr(item, &format!("{path}.{i}"), partial, depth + 1)? {
                        out.push(v);
                    }
                }
                Value::Array(out)
            }
            Expr::Obj(fields) => {
                let mut out = Map::new();
                for (k, v) in fields {
                    if let Some(v) = self.expr(v, &format!("{path}.{k}"), partial, depth + 1)? {
                        out.insert(k.clone(), v);
                    }
                }
                Value::Object(out)
            }
            Expr::Ref(id) => match self.defs.get(id) {
                Some((e, p)) => {
                    return self
                        .expr(e, id, *p, depth + 1)
                        .map(|v| v.map(|v| with_id(v, id)))
                }
                None if self.complete => return Err(format!("{path}: `{id}` is never defined")),
                None => return Ok(None),
            },
            Expr::Call { name, syntax, args } => {
                return self.call(name, *syntax, args, path, partial, depth)
            }
            other => {
                return Err(format!(
                    "{path}: unsupported expression in an overlay reply: {other:?}"
                ))
            }
        }))
    }

    fn call(
        &self,
        name: &str,
        syntax: CallSyntax,
        args: &[Expr],
        path: &str,
        partial: bool,
        depth: usize,
    ) -> Result<Option<Value>, String> {
        let mut vals = Vec::with_capacity(args.len());
        for (i, a) in args.iter().enumerate() {
            vals.push(self.expr(a, &format!("{path}.{i}"), partial, depth + 1)?);
        }
        match (builtin_kind(name), syntax) {
            (Some(CallKind::Action), _) => return action(name, vals, path).map(Some),
            (Some(CallKind::Function), _) => {
                return Err(format!(
                    "{path}: `{name}` is a data function; overlay replies hold no data"
                ))
            }
            (None, CallSyntax::At) => {
                return Err(format!("{path}: `@{name}` is not an OpenUI action"))
            }
            (None, CallSyntax::Plain) => {}
        }
        let mut props = Map::new();
        match library::component(name) {
            Some(c) => {
                if vals.len() > c.params.len() {
                    return Err(format!(
                        "{path}: {name} takes {} arguments, got {}",
                        c.params.len(),
                        vals.len()
                    ));
                }
                for (param, v) in c.params.iter().zip(vals) {
                    props.insert((*param).to_owned(), v.unwrap_or(Value::Null));
                }
            }
            // Kept, so the panel can say it can't draw it instead of dropping it.
            None => {
                props.insert(
                    "args".into(),
                    Value::Array(vals.into_iter().flatten().collect()),
                );
            }
        }
        Ok(Some(
            json!({"type": "element", "typeName": name, "componentId": path, "props": props, "partial": partial}),
        ))
    }
}

/// Elements defined by their own statement are named after it.
fn with_id(mut v: Value, id: &str) -> Value {
    if crate::openui::is_element(&v) {
        v["componentId"] = Value::String(id.to_owned());
    }
    v
}

fn action(name: &str, vals: Vec<Option<Value>>, path: &str) -> Result<Value, String> {
    let args: Vec<Value> = vals.into_iter().flatten().collect();
    if name != "Action" {
        return Ok(json!({"actions": [{"action": name, "args": args}]}));
    }
    // `Action([a, b])` flattens its one-action plans into one plan.
    let steps = match args.as_slice() {
        [Value::Array(items)] => items
            .iter()
            .map(|p| match p.get("actions").and_then(Value::as_array) {
                Some(a) => Ok(a.clone()),
                None => Err(format!("{path}: Action([...]) holds actions, got {p}")),
            })
            .collect::<Result<Vec<_>, _>>()?
            .concat(),
        _ => return Err(format!("{path}: Action takes one list of actions")),
    };
    Ok(json!({"actions": steps}))
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPLY: &str = "Here is how:\n```openui\nroot = Card([head, hl, Button(\"Next\", @ToAssistant(\"next step\"))])\nhead = CardHeader(\"Wi-Fi\", \"Turn it on\")\nhl = Highlight(10, 20, 30, 40, \"here\")\n```";

    #[test]
    fn parses_references_components_and_actions() {
        let root = parse(REPLY, true).unwrap().unwrap();
        assert_eq!(
            (root.type_name.as_str(), root.id.as_str()),
            ("Card", "root")
        );
        let kids = root.elements("children").unwrap();
        assert_eq!(kids[0].id, "head");
        assert_eq!(kids[0].str("subtitle"), Some("Turn it on"));
        assert_eq!(kids[1].num("h"), Some(40.0));
        assert_eq!(
            kids[2].props["action"],
            json!({"actions": [{"action": "ToAssistant", "args": ["next step"]}]})
        );
    }

    #[test]
    fn streaming_prefixes_parse_and_mark_the_tail_partial() {
        let cut = REPLY.find("Highlight(10, 2").unwrap() + 14;
        let root = parse(&REPLY[..cut], false).unwrap().unwrap();
        let kids = root.elements("children").unwrap();
        let hl = kids.iter().find(|k| k.type_name == "Highlight").unwrap();
        assert!(hl.partial && !kids[0].partial);
        assert!(parse(&REPLY[..cut], true).is_err());
        assert_eq!(parse("Sure, one moment", false).unwrap(), None);
    }

    #[test]
    fn mistakes_fail_loudly() {
        assert!(parse("root = Card([missing])", true)
            .unwrap_err()
            .contains("never defined"));
        assert!(parse("root = Card([a])\na = b\nb = a", true)
            .unwrap_err()
            .contains("cycle"));
        assert!(parse("Nothing here", true).unwrap_err().contains("root"));
        assert!(parse("$x = 1\nroot = Card([])", true)
            .unwrap_err()
            .contains("state"));
        let unknown = parse("root = Card([Chart(\"x\")])", true).unwrap().unwrap();
        assert_eq!(unknown.elements("children").unwrap()[0].type_name, "Chart");
    }
}
