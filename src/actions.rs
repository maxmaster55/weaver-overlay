//! PC actions: what the model may ask the overlay to do on the desktop. The
//! model writes them as OpenUI `Mutation` statements; they are parsed here
//! into [`PcAction`]s that the user must allow before a backend runs them.

use openui_lang::ast::Expr;
use openui_lang::parser::ParseResult;
use openui_lang::value::Value;

/// The tools the model can name in `Mutation(tool, args)`.
pub const TOOLS: &[&str] = &["paste_text", "press_keys", "click", "scroll", "open_url"];

/// The overlay's own controls (permission and prompt cards). Never accepted
/// from a model reply.
pub const ALLOW_ONCE: &str = "allow_once";
pub const ALLOW_TASK: &str = "allow_task";
pub const DENY: &str = "deny";
pub const NEW_CHAT: &str = "new_chat";
pub const INTERNAL: &[&str] = &[ALLOW_ONCE, ALLOW_TASK, DENY, NEW_CHAT];

/// The statement name a reply uses for the next step of a task.
pub const NEXT: &str = "next";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PcAction {
    /// Put `text` on the clipboard and paste it (Ctrl+V, or Ctrl+Shift+V in a terminal).
    Paste { text: String, terminal: bool },
    /// A chord like `ctrl+s`, already checked against [`keysym_of`].
    Keys(String),
    /// Screen pixels (the screenshot's coordinates).
    Click { x: i32, y: i32, button: MouseButton, double: bool },
    /// `dy` notches; positive scrolls down.
    Scroll { x: i32, y: i32, dy: i32 },
    OpenUrl(String),
}

fn field<'a>(args: &'a Value, key: &str) -> Option<&'a Value> {
    args.get(key).filter(|v| !v.is_null())
}

fn num(tool: &str, args: &Value, key: &str) -> Result<f64, String> {
    match field(args, key) {
        Some(Value::Num(n)) if n.is_finite() => Ok(*n),
        other => Err(format!("{tool}: `{key}` must be a number, got {other:?}")),
    }
}

fn text(tool: &str, args: &Value, key: &str) -> Result<String, String> {
    match field(args, key) {
        Some(Value::Str(s)) if !s.is_empty() => Ok(s.clone()),
        other => Err(format!("{tool}: `{key}` must be a non-empty string, got {other:?}")),
    }
}

fn flag(tool: &str, args: &Value, key: &str) -> Result<bool, String> {
    match field(args, key) {
        None => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(other) => Err(format!("{tool}: `{key}` must be true or false, got {other:?}")),
    }
}

impl PcAction {
    /// The action a `Mutation(tool, args)` asks for; errors name what is wrong.
    pub fn from_tool(tool: &str, args: &Value) -> Result<PcAction, String> {
        let at = |k: &str| num(tool, args, k).map(|n| n.round() as i32);
        match tool {
            "paste_text" => Ok(PcAction::Paste { text: text(tool, args, "text")?, terminal: flag(tool, args, "terminal")? }),
            "press_keys" => {
                let keys = text(tool, args, "keys")?;
                chord(&keys)?;
                Ok(PcAction::Keys(keys))
            }
            "click" => Ok(PcAction::Click {
                x: at("x")?,
                y: at("y")?,
                button: match field(args, "button").map(|b| b.as_str()) {
                    None | Some(Some("left")) => MouseButton::Left,
                    Some(Some("right")) => MouseButton::Right,
                    Some(other) => return Err(format!("click: `button` must be \"left\" or \"right\", got {other:?}")),
                },
                double: flag(tool, args, "double")?,
            }),
            "scroll" => Ok(PcAction::Scroll { x: at("x")?, y: at("y")?, dy: at("dy")? }),
            "open_url" => {
                let url = text(tool, args, "url")?;
                if !(url.starts_with("http://") || url.starts_with("https://")) {
                    return Err(format!("open_url: only http(s) links can be opened, not `{url}`"));
                }
                Ok(PcAction::OpenUrl(url))
            }
            other => Err(format!("unknown PC action `{other}` (the tools are {})", TOOLS.join(", "))),
        }
    }

    /// What will happen, in plain words, for the permission card.
    pub fn describe(&self) -> String {
        match self {
            PcAction::Paste { text, .. } => {
                let short: String = text.chars().take(80).collect();
                let more = if short.len() < text.len() { "…" } else { "" };
                format!("Type \"{short}{more}\" into the focused window")
            }
            PcAction::Keys(keys) => format!("Press {keys}"),
            PcAction::Click { x, y, button, double } => {
                let kind = match (button, double) {
                    (MouseButton::Left, false) => "Click",
                    (MouseButton::Left, true) => "Double-click",
                    (MouseButton::Right, false) => "Right-click",
                    (MouseButton::Right, true) => "Double right-click",
                };
                format!("{kind} at ({x}, {y})")
            }
            PcAction::Scroll { x, y, dy } => {
                let dir = if *dy < 0 { "up" } else { "down" };
                format!("Scroll {dir} {} at ({x}, {y})", dy.abs())
            }
            PcAction::OpenUrl(url) => format!("Open {url} in your browser"),
        }
    }

    /// The screen point the action touches, to mark it on screen.
    pub fn point(&self) -> Option<(i32, i32)> {
        match self {
            PcAction::Click { x, y, .. } | PcAction::Scroll { x, y, .. } => Some((*x, *y)),
            _ => None,
        }
    }
}

/// A literal argument (`{x: 1, text: "hi"}`): the planned `next` step is read
/// before anything is mounted, so it may not use state or references.
fn literal(e: &Expr) -> Result<Value, String> {
    Ok(match e {
        Expr::Str(s) => Value::Str(s.clone()),
        Expr::Num(n) => Value::Num(*n),
        Expr::Bool(b) => Value::Bool(*b),
        Expr::Null => Value::Null,
        Expr::Arr(items) => Value::Arr(items.iter().map(literal).collect::<Result<_, _>>()?),
        Expr::Obj(fields) => {
            Value::Obj(fields.iter().map(|(k, v)| Ok((k.clone(), literal(v)?))).collect::<Result<_, String>>()?)
        }
        other => return Err(format!("`{NEXT}` must use literal arguments, not {other:?}")),
    })
}

/// The task step a finished reply plans: its `next = Mutation(...)` statement.
pub fn planned(result: &ParseResult) -> Result<Option<PcAction>, String> {
    let Some(stmt) = result.mutations.iter().find(|m| m.id == NEXT) else {
        return Ok(None);
    };
    let tool = match stmt.args.first() {
        Some(Expr::Str(name)) => name.as_str(),
        other => return Err(format!("`{NEXT}` names its tool with {other:?}, not a string")),
    };
    let args = stmt.args.get(1).map_or(Ok(Value::Obj(Vec::new())), literal)?;
    PcAction::from_tool(tool, &args).map(Some)
}

/// X11 keysym for one key name in a chord (`ctrl`, `enter`, `f5`, `a`).
pub fn keysym_of(name: &str) -> Option<u32> {
    let lower = name.to_ascii_lowercase();
    Some(match lower.as_str() {
        "ctrl" | "control" => 0xffe3,
        "shift" => 0xffe1,
        "alt" => 0xffe9,
        "super" | "win" | "meta" => 0xffeb,
        "enter" | "return" => 0xff0d,
        "tab" => 0xff09,
        "esc" | "escape" => 0xff1b,
        "backspace" => 0xff08,
        "delete" | "del" => 0xffff,
        "home" => 0xff50,
        "left" => 0xff51,
        "up" => 0xff52,
        "right" => 0xff53,
        "down" => 0xff54,
        "pageup" => 0xff55,
        "pagedown" => 0xff56,
        "end" => 0xff57,
        "insert" => 0xff63,
        "space" => 0x20,
        "plus" => 0x2b,
        "minus" => 0x2d,
        k if k.len() > 1 && k.starts_with('f') && k[1..].parse::<u32>().is_ok_and(|n| (1..=24).contains(&n)) => {
            0xffbe + k[1..].parse::<u32>().expect("checked") - 1
        }
        k if k.chars().count() == 1 => {
            let c = k.chars().next().expect("one char");
            match c as u32 {
                0x20..=0x7e | 0xa0..=0xff => c as u32,
                _ => 0x0100_0000 + c as u32,
            }
        }
        _ => return None,
    })
}

/// The keysyms of a chord like `ctrl+shift+t`, modifiers first.
pub fn chord(keys: &str) -> Result<Vec<u32>, String> {
    let parts: Vec<&str> = keys.split('+').map(str::trim).collect();
    if parts.iter().any(|p| p.is_empty()) {
        return Err(format!("press_keys: `{keys}` is not a chord like \"ctrl+s\""));
    }
    parts.iter().map(|p| keysym_of(p).ok_or_else(|| format!("press_keys: unknown key `{p}` in `{keys}`"))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::library;
    use openui_lang::parser::parse;

    fn obj(fields: &[(&str, Value)]) -> Value {
        Value::Obj(fields.iter().map(|(k, v)| (k.to_string(), v.clone())).collect())
    }

    #[test]
    fn tools_parse_and_describe_themselves() {
        let paste = PcAction::from_tool("paste_text", &obj(&[("text", Value::Str("hello world".into()))])).unwrap();
        assert_eq!(paste, PcAction::Paste { text: "hello world".into(), terminal: false });
        assert_eq!(paste.describe(), "Type \"hello world\" into the focused window");
        let click = PcAction::from_tool("click", &obj(&[("x", Value::Num(812.0)), ("y", Value::Num(440.4))])).unwrap();
        assert_eq!(click.describe(), "Click at (812, 440)");
        assert_eq!(click.point(), Some((812, 440)));
        let keys = PcAction::from_tool("press_keys", &obj(&[("keys", Value::Str("ctrl+s".into()))])).unwrap();
        assert_eq!(keys.describe(), "Press ctrl+s");
        assert!(PcAction::from_tool("press_keys", &obj(&[("keys", Value::Str("ctrl+nope".into()))])).is_err());
        assert!(PcAction::from_tool("run_shell", &obj(&[])).is_err());
        assert!(PcAction::from_tool("open_url", &obj(&[("url", Value::Str("file:///etc/passwd".into()))])).is_err());
        assert!(PcAction::from_tool("click", &obj(&[("x", Value::Num(1.0))])).is_err());
    }

    #[test]
    fn chords_map_to_keysyms() {
        assert_eq!(chord("ctrl+shift+v").unwrap(), vec![0xffe3, 0xffe1, 0x76]);
        assert_eq!(chord("F23").unwrap(), vec![0xffd4]);
        assert!(chord("ctrl+").is_err());
    }

    #[test]
    fn a_reply_plans_its_next_step() {
        let reply = "root = Card([TextContent(\"Saving\")])\nnext = Mutation(\"press_keys\", {keys: \"ctrl+s\"})";
        assert_eq!(planned(&parse(reply, library())).unwrap(), Some(PcAction::Keys("ctrl+s".into())));
        let button = "root = Card([Buttons([Button(\"Paste\", Action([@Run(p)]))])])\np = Mutation(\"paste_text\", {text: \"hi\"})";
        assert_eq!(planned(&parse(button, library())).unwrap(), None, "only `next` runs by itself");
    }
}
