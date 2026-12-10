//! The model: an OpenAI-compatible streaming chat endpoint with vision.

use std::io::{BufRead, BufReader};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use base64::Engine as _;
use serde_json::{json, Value};

use crate::library;
use crate::machine::Turn;

/// Endpoint settings, from the environment.
#[derive(Clone, Debug)]
pub struct ModelConfig {
    pub base_url: String,
    pub model: String,
    /// Name of the env var that holds the key (so the key itself is never
    /// in a config file or a process list).
    pub key_var: String,
    pub key: String,
}

pub const DEFAULT_BASE_URL: &str = "https://api.studio.nebius.com/v1";
pub const DEFAULT_MODEL: &str = "Qwen/Qwen2.5-VL-72B-Instruct";
pub const DEFAULT_KEY_VAR: &str = "NEBIUS_API_KEY";

impl ModelConfig {
    /// Read `WEAVER_OVERLAY_BASE_URL`, `WEAVER_OVERLAY_MODEL` and
    /// `WEAVER_OVERLAY_KEY_VAR` (the name of the variable holding the key).
    pub fn from_env() -> Result<ModelConfig, String> {
        let var = |k: &str, d: &str| std::env::var(k).unwrap_or_else(|_| d.to_owned());
        let key_var = var("WEAVER_OVERLAY_KEY_VAR", DEFAULT_KEY_VAR);
        let key = std::env::var(&key_var).map_err(|_| {
            format!(
                "no API key: set {key_var} (or point WEAVER_OVERLAY_KEY_VAR at the variable that holds your key)"
            )
        })?;
        Ok(ModelConfig {
            base_url: var("WEAVER_OVERLAY_BASE_URL", DEFAULT_BASE_URL)
                .trim_end_matches('/')
                .to_owned(),
            model: var("WEAVER_OVERLAY_MODEL", DEFAULT_MODEL),
            key_var,
            key,
        })
    }
}

/// The system prompt: OpenUI Lang, the components the overlay draws (the
/// screen anchors among them) and the screen.
pub fn system_prompt(width: u32, height: u32) -> String {
    format!(
        "You are an assistant that lives on top of the user's Linux desktop. Each user turn comes with a \
screenshot of their whole screen ({width}x{height} pixels). Answer by drawing UI over the screen.\n\n\
Reply in OpenUI Lang and nothing else: one statement per line, `name = Component(args...)`, arguments \
by position in the order shown below, strings in double quotes. The first statement is \
`root = Card([...])`; children can be written inline or as references to statements defined later, \
which lets the UI appear while you are still writing.\n\n\
Components:\n{signatures}\n\n\
Highlight, Arrow and Step are screen anchors: coordinates are pixels in the screenshot, origin top-left. \
They are drawn on the screen itself, not in the card. Put them first in root's children so they appear \
before the text. Everything else becomes a card that floats next to the anchors, so keep it short: \
a CardHeader, a line or two of TextContent, maybe Steps or a Callout, and at most a few Buttons.\n\n\
Buttons continue the conversation: `Button(\"I did it, what next?\", @ToAssistant(\"I did it, what next?\"))`. \
The next turn brings a fresh screenshot, so a button like that lets you check the screen and draw the next step.\n\n\
You can also act on the PC, but only through these tools, each a statement `name = Mutation(\"tool\", {{args}})`:\n\
- paste_text {{text: string, terminal?: boolean}}: types text into the focused window (clipboard + Ctrl+V; terminal: true uses Ctrl+Shift+V)\n\
- press_keys {{keys: string}}: a key chord like \"ctrl+s\", \"enter\", \"alt+tab\", \"ctrl+shift+t\"\n\
- click {{x: number, y: number, button?: \"left\" | \"right\", double?: boolean}}: screenshot pixels\n\
- scroll {{x: number, y: number, dy: number}}: dy notches, positive scrolls down\n\
- open_url {{url: string}}: http(s) only\n\
There is no shell. The user is asked for permission before every action, and the overlay hides itself first, \
so input goes to the window that had focus before the overlay opened.\n\
Two ways to use them:\n\
1. A button the user may press: `p = Mutation(\"paste_text\", {{text: \"hello\"}})` and \
`Button(\"Paste it\", Action([@Run(p)]))`.\n\
2. To do a task yourself, name ONE action `next`, with literal arguments: \
`next = Mutation(\"click\", {{x: 812, y: 440}})`. It runs as soon as your reply ends (after permission); \
then you get a fresh screenshot and plan the following step. Show what you are doing in the card \
(and mark a click target with a Highlight). Reply without `next` when the task is done, or to ask the user something. \
Only act when the user asked you to do something, not when they asked how.\n\n\
Be precise: only point at things you can actually see in the screenshot. If you can't find it, say so in \
the card and draw no anchors.\n\n\
Example:\n\
root = Card([hl, step, head, body, actions])\n\
hl = Highlight(1650, 8, 40, 32, \"Network\")\n\
step = Step(1, 1670, 60, \"Click the network icon\")\n\
head = CardHeader(\"Connect to Wi-Fi\", \"Two clicks\")\n\
body = TextContent(\"Open the network menu in the top bar, then pick your network.\")\n\
actions = Buttons([Button(\"Done, what next?\", @ToAssistant(\"I opened it, what next?\"))])",
        signatures = library::signatures(),
    )
}

/// The most turns sent per request.
pub const MAX_TURNS: usize = 8;

fn with_selection(text: &str, selection: Option<&str>) -> String {
    match selection {
        Some(sel) => format!("{text}\n\nThe text I have selected:\n\"\"\"\n{sel}\n\"\"\""),
        None => text.to_owned(),
    }
}

/// The chat request body for `turns`.
pub fn request_body(
    config: &ModelConfig,
    turns: &[Turn],
    width: u32,
    height: u32,
) -> Result<Value, String> {
    let mut messages = vec![json!({"role": "system", "content": system_prompt(width, height)})];
    // Keep requests small: the newest turns, starting at a question.
    let recent = &turns[turns.len().saturating_sub(MAX_TURNS)..];
    let start = recent.iter().position(|t| matches!(t, Turn::User { .. })).unwrap_or(recent.len());
    for turn in &recent[start..] {
        match turn {
            // Only the newest turn has a screenshot: older ones cost tokens
            // and describe a screen that no longer exists.
            Turn::User { text, shot: Some(shot), selection } => {
                let text = with_selection(text, selection.as_deref());
                let png = shot
                    .encode_png()
                    .map_err(|e| format!("encoding the screenshot failed: {e}"))?;
                let url = format!(
                    "data:image/png;base64,{}",
                    base64::engine::general_purpose::STANDARD.encode(png)
                );
                messages.push(json!({"role": "user", "content": [
                    {"type": "text", "text": text},
                    {"type": "image_url", "image_url": {"url": url}},
                ]}));
            }
            Turn::User { text, selection, .. } => {
                messages.push(json!({"role": "user", "content": with_selection(text, selection.as_deref())}))
            }
            Turn::Assistant { text } => {
                messages.push(json!({"role": "assistant", "content": text}))
            }
        }
    }
    Ok(json!({"model": config.model, "stream": true, "temperature": 0.2, "messages": messages}))
}

/// One parsed server-sent-events line.
#[derive(Debug, PartialEq)]
pub enum Sse {
    Token(String),
    Done,
    Skip,
}

pub fn parse_sse_line(line: &str) -> Result<Sse, String> {
    let Some(data) = line.strip_prefix("data:").map(str::trim) else {
        return Ok(Sse::Skip);
    };
    if data == "[DONE]" {
        return Ok(Sse::Done);
    }
    let v: Value = serde_json::from_str(data)
        .map_err(|e| format!("bad stream chunk from the model: {e}: {data}"))?;
    if let Some(err) = v.get("error") {
        return Err(format!("the model returned an error: {err}"));
    }
    match v
        .pointer("/choices/0/delta/content")
        .and_then(Value::as_str)
    {
        Some(t) if !t.is_empty() => Ok(Sse::Token(t.to_owned())),
        _ => Ok(Sse::Skip),
    }
}

/// Stream a reply, calling `on_token` per chunk. Returns when the stream
/// ends, fails, or `cancel` is set (then `Ok(false)`).
pub fn stream(
    config: &ModelConfig,
    body: &Value,
    cancel: &Arc<AtomicBool>,
    mut on_token: impl FnMut(String),
) -> Result<bool, String> {
    let url = format!("{}/chat/completions", config.base_url);
    let response = ureq::post(&url)
        .header("Authorization", &format!("Bearer {}", config.key))
        .header("Accept", "text/event-stream")
        .config()
        .http_status_as_error(false)
        .build()
        .send_json(body)
        .map_err(|e| format!("{url}: {e}"))?;
    let status = response.status();
    let reader = BufReader::new(response.into_body().into_reader());
    if !status.is_success() {
        let text: String = reader
            .lines()
            .map_while(Result::ok)
            .collect::<Vec<_>>()
            .join("\n");
        return Err(format!(
            "{url}: HTTP {status}: {}",
            text.chars().take(600).collect::<String>()
        ));
    }
    for line in reader.lines() {
        if cancel.load(Ordering::Relaxed) {
            return Ok(false);
        }
        let line = line.map_err(|e| format!("reading the model stream failed: {e}"))?;
        match parse_sse_line(&line)? {
            Sse::Token(t) => on_token(t),
            Sse::Done => return Ok(true),
            Sse::Skip => {}
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use resvg::tiny_skia::Pixmap;

    #[test]
    fn sse_lines() {
        assert_eq!(
            parse_sse_line(r#"data: {"choices":[{"delta":{"content":"{\"v"}}]}"#),
            Ok(Sse::Token("{\"v".into()))
        );
        assert_eq!(parse_sse_line("data: [DONE]"), Ok(Sse::Done));
        assert_eq!(parse_sse_line(": keep-alive"), Ok(Sse::Skip));
        assert_eq!(
            parse_sse_line(r#"data: {"choices":[{"delta":{"role":"assistant"}}]}"#),
            Ok(Sse::Skip)
        );
        assert!(parse_sse_line(r#"data: {"error":{"message":"quota"}}"#)
            .unwrap_err()
            .contains("quota"));
        assert!(parse_sse_line("data: {nope").is_err());
    }

    #[test]
    fn only_the_latest_screenshot_is_sent() {
        let shot = Arc::new(Pixmap::new(2, 2).unwrap());
        let turns = vec![
            Turn::User { text: "a".into(), shot: None, selection: None },
            Turn::Assistant { text: "root = TextContent(\"hi\")".into() },
            Turn::User { text: "b".into(), shot: Some(shot), selection: Some("sel".into()) },
        ];
        let cfg = ModelConfig {
            base_url: "x".into(),
            model: "m".into(),
            key_var: "K".into(),
            key: "k".into(),
        };
        let body = request_body(&cfg, &turns, 1920, 1080).unwrap();
        let msgs = body["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 4);
        assert_eq!(msgs[1]["content"], "a");
        assert!(msgs[3]["content"][0]["text"].as_str().unwrap().contains("selected:\n\"\"\"\nsel"));
        assert!(msgs[3]["content"][1]["image_url"]["url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,"));
        assert!(msgs[0]["content"].as_str().unwrap().contains("1920x1080"));
        assert!(msgs[0]["content"]
            .as_str()
            .unwrap()
            .contains("Highlight(x: number, y: number"));
    }

    #[test]
    fn history_is_capped_and_starts_at_a_question() {
        let mut turns = Vec::new();
        for i in 0..10 {
            turns.push(Turn::User { text: format!("q{i}"), shot: None, selection: None });
            turns.push(Turn::Assistant { text: format!("a{i}") });
        }
        let cfg = ModelConfig { base_url: "x".into(), model: "m".into(), key_var: "K".into(), key: "k".into() };
        let body = request_body(&cfg, &turns, 10, 10).unwrap();
        let msgs = body["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 1 + MAX_TURNS);
        assert_eq!(msgs[1]["content"], "q6");
        assert!(system_prompt(10, 10).contains("paste_text {text: string"));
    }

    #[test]
    fn the_prompt_example_is_a_valid_reply() {
        let prompt = system_prompt(1920, 1080);
        let example = prompt.split("Example:\n").nth(1).unwrap();
        let mut view = crate::view::View::new(1920, 1080);
        view.show_reply(crate::source::whole(example).unwrap(), true).unwrap();
        assert_eq!(view.anchor_count(), 2);
        assert!(view.card_rect().is_some() && !view.panel_issues());
    }
}
