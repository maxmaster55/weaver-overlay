//! The daemon's state machine: one [`State`], the [`Event`]s that move it and
//! the [`Effect`]s the host runs. [`reduce`] is pure, so every transition is
//! unit-tested without a display, a model or a socket.

use std::sync::Arc;

use resvg::tiny_skia::Pixmap;

/// A captured screen. Shared, because a conversation keeps its latest shot
/// while the view and the model request read it too.
pub type Shot = Arc<Pixmap>;

/// One turn of the on-screen conversation.
#[derive(Clone, Debug)]
pub enum Turn {
    /// What the user asked, with the screen as it was when they asked.
    /// Only the newest turn keeps its shot; it is the only one sent.
    User { text: String, shot: Option<Shot> },
    /// The model's whole reply (a UI document).
    Assistant { text: String },
}

/// Keys the overlay reacts to. Everything else stays with the focused app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Backspace,
    Enter,
    Escape,
}

/// How the overlay takes the keyboard while it is visible.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keyboard {
    /// The prompt is being typed: every key goes to the overlay.
    Exclusive,
    /// Only Escape (and typing once the user clicks the card) reaches the
    /// overlay; the desktop keeps the keyboard.
    OnDemand,
}

/// What to do once the screen is captured.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AfterCapture {
    /// Show the prompt input and wait for a question.
    Prompt,
    /// Ask this right away.
    Ask(String),
}

#[derive(Clone, Debug)]
pub enum State {
    /// Nothing on screen.
    Idle,
    /// The overlay is hidden and the screen is being captured.
    Capturing {
        turns: Vec<Turn>,
        then: AfterCapture,
    },
    /// The user is typing a question into the overlay's prompt. `shot` is
    /// `None` for a follow-up: the screen is captured when it is sent, so
    /// the model sees what changed since the last answer.
    Interacting {
        turns: Vec<Turn>,
        shot: Option<Shot>,
        input: String,
    },
    /// The request is sent; no token has arrived yet.
    Asking { turns: Vec<Turn> },
    /// Tokens are arriving and the UI builds itself from `reply`.
    Streaming { turns: Vec<Turn>, reply: String },
    /// The whole reply is on screen and can be pressed.
    Showing { turns: Vec<Turn> },
    /// The overlay is fading out.
    Dismissing,
    /// Something failed; the message stays on screen until Escape.
    Error { message: String },
}

#[derive(Clone, Debug)]
pub enum Event {
    /// The hotkey or `weaver-overlay ask`, with or without a question.
    Trigger {
        question: Option<String>,
    },
    Captured(Shot),
    CaptureFailed(String),
    Key(Key),
    /// A chunk of the model's reply.
    Token(String),
    /// The reply ended and parsed into a complete document.
    Done,
    AskFailed(String),
    /// A button or `@ToAssistant` action in the reply was pressed.
    Pressed {
        message: String,
    },
    FadedOut,
    /// Anything else went wrong (a backend call, a bad press): shown on
    /// screen from any state.
    Fail(String),
}

#[derive(Clone, Debug)]
pub enum Effect {
    /// Take the overlay off screen (so a capture doesn't see it).
    HideOverlay,
    Capture,
    ShowOverlay(Keyboard),
    /// Send the conversation; its last turn is the new question.
    Ask {
        turns: Vec<Turn>,
    },
    /// Drop the running request: its tokens must never reach the state.
    CancelAsk,
    FadeOut,
}

impl State {
    /// The turns so far, when the state is part of a conversation.
    pub fn turns(&self) -> &[Turn] {
        match self {
            State::Capturing { turns, .. }
            | State::Interacting { turns, .. }
            | State::Asking { turns }
            | State::Streaming { turns, .. }
            | State::Showing { turns } => turns,
            State::Idle | State::Dismissing | State::Error { .. } => &[],
        }
    }

    /// The reply being drawn: the streaming text, or the last answer.
    pub fn reply(&self) -> Option<&str> {
        match self {
            State::Streaming { reply, .. } => Some(reply),
            State::Showing { turns } | State::Interacting { turns, .. } => last_answer(turns),
            _ => None,
        }
    }

    /// The question currently being answered.
    /// Whether the overlay is mapped in this state. Every transition into a
    /// state where this is false emits `HideOverlay`, and every one out of it
    /// `ShowOverlay`.
    pub fn on_screen(&self) -> bool {
        !matches!(self, State::Idle | State::Capturing { .. })
    }

    pub fn question(&self) -> Option<&str> {
        self.turns().iter().rev().find_map(|t| match t {
            Turn::User { text, .. } => Some(text.as_str()),
            Turn::Assistant { .. } => None,
        })
    }
}

fn last_answer(turns: &[Turn]) -> Option<&str> {
    match turns.last() {
        Some(Turn::Assistant { text }) => Some(text),
        _ => None,
    }
}

/// Start over from any state: a new trigger always wins.
fn restart(question: Option<String>, was_asking: bool) -> (State, Vec<Effect>) {
    let then = match question {
        Some(q) if !q.trim().is_empty() => AfterCapture::Ask(q),
        _ => AfterCapture::Prompt,
    };
    let mut effects = Vec::new();
    if was_asking {
        effects.push(Effect::CancelAsk);
    }
    effects.extend([Effect::HideOverlay, Effect::Capture]);
    (
        State::Capturing {
            turns: Vec::new(),
            then,
        },
        effects,
    )
}

fn ask(mut turns: Vec<Turn>, text: String, shot: Shot) -> (State, Vec<Effect>) {
    for turn in &mut turns {
        if let Turn::User { shot, .. } = turn {
            *shot = None;
        }
    }
    turns.push(Turn::User { text, shot: Some(shot) });
    let effects = vec![
        Effect::ShowOverlay(Keyboard::OnDemand),
        Effect::Ask {
            turns: turns.clone(),
        },
    ];
    (State::Asking { turns }, effects)
}

fn dismiss(was_asking: bool) -> (State, Vec<Effect>) {
    let mut effects = Vec::new();
    if was_asking {
        effects.push(Effect::CancelAsk);
    }
    effects.push(Effect::FadeOut);
    (State::Dismissing, effects)
}

/// The one transition function. Pairs not listed leave the state alone:
/// they are races (a token after Escape, a key while capturing) whose
/// right handling is to ignore them.
pub fn reduce(state: State, event: Event) -> (State, Vec<Effect>) {
    use State as S;
    let asking = matches!(state, S::Asking { .. } | S::Streaming { .. });
    match (state, event) {
        (_, Event::Trigger { question }) => restart(question, asking),
        (_, Event::Fail(message)) => {
            let mut effects = Vec::new();
            if asking {
                effects.push(Effect::CancelAsk);
            }
            effects.push(Effect::ShowOverlay(Keyboard::OnDemand));
            (S::Error { message }, effects)
        }

        (S::Capturing { turns, then }, Event::Captured(shot)) => match then {
            AfterCapture::Prompt => (
                S::Interacting {
                    turns,
                    shot: Some(shot),
                    input: String::new(),
                },
                vec![Effect::ShowOverlay(Keyboard::Exclusive)],
            ),
            AfterCapture::Ask(question) => ask(turns, question, shot),
        },
        (S::Capturing { .. }, Event::CaptureFailed(message)) => (
            S::Error { message },
            vec![Effect::ShowOverlay(Keyboard::OnDemand)],
        ),

        (
            S::Interacting {
                turns,
                shot,
                mut input,
            },
            Event::Key(key),
        ) => match key {
            Key::Char(c) => {
                input.push(c);
                (S::Interacting { turns, shot, input }, vec![])
            }
            Key::Backspace => {
                input.pop();
                (S::Interacting { turns, shot, input }, vec![])
            }
            Key::Enter if input.trim().is_empty() => {
                (S::Interacting { turns, shot, input }, vec![])
            }
            Key::Enter => match shot {
                Some(shot) => ask(turns, input, shot),
                None => (
                    S::Capturing {
                        turns,
                        then: AfterCapture::Ask(input),
                    },
                    vec![Effect::HideOverlay, Effect::Capture],
                ),
            },
            Key::Escape => dismiss(false),
        },

        (S::Asking { turns }, Event::Token(t)) => (S::Streaming { turns, reply: t }, vec![]),
        (S::Streaming { turns, mut reply }, Event::Token(t)) => {
            reply.push_str(&t);
            (S::Streaming { turns, reply }, vec![])
        }
        (S::Streaming { mut turns, reply }, Event::Done) => {
            turns.push(Turn::Assistant { text: reply });
            (S::Showing { turns }, vec![])
        }
        (S::Asking { .. }, Event::Done) => (
            S::Error {
                message: "the model returned an empty reply".into(),
            },
            vec![],
        ),
        (S::Asking { .. } | S::Streaming { .. }, Event::AskFailed(message)) => {
            (S::Error { message }, vec![])
        }
        (S::Asking { .. } | S::Streaming { .. }, Event::Key(Key::Escape)) => dismiss(true),

        (S::Showing { turns }, Event::Pressed { message }) => (
            S::Capturing {
                turns,
                then: AfterCapture::Ask(message),
            },
            vec![Effect::HideOverlay, Effect::Capture],
        ),
        (S::Showing { turns }, Event::Key(Key::Char(c))) => (
            S::Interacting {
                turns,
                shot: None,
                input: c.to_string(),
            },
            vec![Effect::ShowOverlay(Keyboard::Exclusive)],
        ),
        (S::Showing { .. } | S::Error { .. }, Event::Key(Key::Escape)) => dismiss(false),

        (S::Dismissing, Event::FadedOut) => (S::Idle, vec![Effect::HideOverlay]),

        (state, _) => (state, vec![]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shot() -> Shot {
        Arc::new(Pixmap::new(4, 4).unwrap())
    }

    fn run(mut state: State, events: Vec<Event>) -> (State, Vec<Effect>) {
        let mut all = Vec::new();
        for e in events {
            let (s, fx) = reduce(state, e);
            state = s;
            all.extend(fx);
        }
        (state, all)
    }

    fn trigger(q: Option<&str>) -> Event {
        Event::Trigger {
            question: q.map(str::to_owned),
        }
    }

    #[test]
    fn trigger_with_question_captures_then_asks() {
        let (s, fx) = reduce(State::Idle, trigger(Some("where is wifi?")));
        assert!(
            matches!(&s, State::Capturing { then: AfterCapture::Ask(q), .. } if q == "where is wifi?")
        );
        assert!(matches!(fx[..], [Effect::HideOverlay, Effect::Capture]));
        let (s, fx) = reduce(s, Event::Captured(shot()));
        assert!(matches!(&s, State::Asking { turns } if turns.len() == 1));
        assert!(
            matches!(&fx[..], [Effect::ShowOverlay(Keyboard::OnDemand), Effect::Ask { turns }] if turns.len() == 1)
        );
        assert_eq!(s.question(), Some("where is wifi?"));
    }

    #[test]
    fn blank_question_opens_the_prompt() {
        let (s, _) = run(
            State::Idle,
            vec![trigger(Some("  ")), Event::Captured(shot())],
        );
        assert!(
            matches!(s, State::Interacting { shot: Some(_), ref input, .. } if input.is_empty())
        );
    }

    #[test]
    fn typing_and_enter_asks_with_the_captured_shot() {
        let (s, fx) = run(
            State::Idle,
            vec![
                trigger(None),
                Event::Captured(shot()),
                Event::Key(Key::Char('h')),
                Event::Key(Key::Char('x')),
                Event::Key(Key::Backspace),
                Event::Key(Key::Char('i')),
                Event::Key(Key::Enter),
            ],
        );
        assert_eq!(s.question(), Some("hi"));
        assert!(matches!(s, State::Asking { .. }));
        assert!(fx
            .iter()
            .any(|e| matches!(e, Effect::ShowOverlay(Keyboard::Exclusive))));
        assert_eq!(
            fx.iter().filter(|e| matches!(e, Effect::Capture)).count(),
            1
        );
    }

    #[test]
    fn enter_on_empty_prompt_does_nothing() {
        let (s, _) = run(State::Idle, vec![trigger(None), Event::Captured(shot())]);
        let (s, fx) = reduce(s, Event::Key(Key::Enter));
        assert!(matches!(s, State::Interacting { .. }));
        assert!(fx.is_empty());
    }

    #[test]
    fn tokens_stream_then_show() {
        let (s, _) = run(
            State::Idle,
            vec![
                trigger(Some("q")),
                Event::Captured(shot()),
                Event::Token("root = Text".into()),
                Event::Token("Content(\"a\")".into()),
            ],
        );
        assert_eq!(s.reply(), Some("root = TextContent(\"a\")"));
        let (s, _) = reduce(s, Event::Done);
        assert!(matches!(&s, State::Showing { turns } if turns.len() == 2));
        assert_eq!(s.reply(), Some("root = TextContent(\"a\")"));
    }

    #[test]
    fn done_without_tokens_is_an_error() {
        let (s, _) = run(
            State::Idle,
            vec![trigger(Some("q")), Event::Captured(shot()), Event::Done],
        );
        assert!(matches!(s, State::Error { .. }));
    }

    #[test]
    fn press_continues_with_a_fresh_capture() {
        let (s, _) = run(
            State::Idle,
            vec![
                trigger(Some("q")),
                Event::Captured(shot()),
                Event::Token("x".into()),
                Event::Done,
            ],
        );
        let (s, fx) = reduce(
            s,
            Event::Pressed {
                message: "next step".into(),
            },
        );
        assert!(matches!(fx[..], [Effect::HideOverlay, Effect::Capture]));
        let (s, fx) = reduce(s, Event::Captured(shot()));
        // question, answer, follow-up
        assert!(matches!(&fx[1], Effect::Ask { turns } if turns.len() == 3));
        assert_eq!(s.question(), Some("next step"));
    }

    #[test]
    fn typing_while_showing_starts_a_follow_up_that_recaptures() {
        let (s, _) = run(
            State::Idle,
            vec![
                trigger(Some("q")),
                Event::Captured(shot()),
                Event::Token("x".into()),
                Event::Done,
            ],
        );
        let (s, fx) = reduce(s, Event::Key(Key::Char('w')));
        assert!(matches!(&s, State::Interacting { shot: None, input, .. } if input == "w"));
        assert!(matches!(fx[..], [Effect::ShowOverlay(Keyboard::Exclusive)]));
        assert_eq!(
            s.reply(),
            Some("x"),
            "the last answer stays on screen while typing"
        );
        let (s, fx) = reduce(s, Event::Key(Key::Enter));
        assert!(matches!(
            s,
            State::Capturing {
                then: AfterCapture::Ask(_),
                ..
            }
        ));
        assert!(matches!(fx[..], [Effect::HideOverlay, Effect::Capture]));
    }

    #[test]
    fn escape_while_streaming_cancels_and_fades() {
        let (s, _) = run(
            State::Idle,
            vec![
                trigger(Some("q")),
                Event::Captured(shot()),
                Event::Token("x".into()),
            ],
        );
        let (s, fx) = reduce(s, Event::Key(Key::Escape));
        assert!(matches!(s, State::Dismissing));
        assert!(matches!(fx[..], [Effect::CancelAsk, Effect::FadeOut]));
        let (s, fx) = reduce(s, Event::FadedOut);
        assert!(matches!(s, State::Idle));
        assert!(matches!(fx[..], [Effect::HideOverlay]));
    }

    #[test]
    fn late_tokens_after_dismiss_are_ignored() {
        for state in [
            State::Idle,
            State::Dismissing,
            State::Error {
                message: "x".into(),
            },
        ] {
            let (s, fx) = reduce(state.clone(), Event::Token("late".into()));
            assert_eq!(format!("{s:?}"), format!("{state:?}"));
            assert!(fx.is_empty());
        }
    }

    #[test]
    fn retrigger_while_streaming_cancels_and_restarts_fresh() {
        let (s, _) = run(
            State::Idle,
            vec![
                trigger(Some("q")),
                Event::Captured(shot()),
                Event::Token("x".into()),
            ],
        );
        let (s, fx) = reduce(s, trigger(Some("other")));
        assert!(matches!(
            fx[..],
            [Effect::CancelAsk, Effect::HideOverlay, Effect::Capture]
        ));
        assert!(
            s.turns().is_empty(),
            "a new trigger starts a new conversation"
        );
    }

    #[test]
    fn capture_failure_is_shown_until_escape() {
        let (s, fx) = run(
            State::Idle,
            vec![trigger(None), Event::CaptureFailed("no screencopy".into())],
        );
        assert!(matches!(&s, State::Error { message } if message == "no screencopy"));
        assert!(fx.iter().any(|e| matches!(e, Effect::ShowOverlay(_))));
        let (s, _) = reduce(s, Event::Key(Key::Escape));
        assert!(matches!(s, State::Dismissing));
    }

    #[test]
    fn ask_failure_while_streaming_is_an_error() {
        let (s, _) = run(
            State::Idle,
            vec![
                trigger(Some("q")),
                Event::Captured(shot()),
                Event::Token("x".into()),
                Event::AskFailed("503".into()),
            ],
        );
        assert!(matches!(&s, State::Error { message } if message == "503"));
    }

    #[test]
    fn keys_while_capturing_or_asking_are_ignored() {
        let (s, _) = reduce(State::Idle, trigger(None));
        let (s, fx) = reduce(s, Event::Key(Key::Char('a')));
        assert!(matches!(s, State::Capturing { .. }) && fx.is_empty());
        let (s, _) = run(
            State::Idle,
            vec![trigger(Some("q")), Event::Captured(shot())],
        );
        let (s, fx) = reduce(s, Event::Key(Key::Char('a')));
        assert!(matches!(s, State::Asking { .. }) && fx.is_empty());
    }

    #[test]
    fn fail_from_anywhere_shows_the_error() {
        let (s, _) = run(
            State::Idle,
            vec![
                trigger(Some("q")),
                Event::Captured(shot()),
                Event::Token("x".into()),
            ],
        );
        let (s, fx) = reduce(s, Event::Fail("bad press".into()));
        assert!(matches!(&s, State::Error { message } if message == "bad press"));
        assert!(matches!(
            fx[..],
            [Effect::CancelAsk, Effect::ShowOverlay(Keyboard::OnDemand)]
        ));
    }

    /// Invariant: only states that draw something ask for the overlay, and
    /// every capture is preceded by hiding it.
    #[test]
    fn every_capture_follows_a_hide() {
        let scripts = vec![
            vec![
                trigger(Some("q")),
                Event::Captured(shot()),
                Event::Token("x".into()),
                Event::Done,
                Event::Pressed {
                    message: "m".into(),
                },
            ],
            vec![
                trigger(None),
                Event::Captured(shot()),
                Event::Key(Key::Char('a')),
                Event::Key(Key::Enter),
                Event::Token("x".into()),
                Event::Done,
                Event::Key(Key::Char('b')),
                Event::Key(Key::Enter),
            ],
        ];
        for script in scripts {
            let mut s = State::Idle;
            for e in script.clone() {
                let shown = s.on_screen();
                let (next, fx) = reduce(s, e);
                if shown && !next.on_screen() {
                    assert!(fx.iter().any(|f| matches!(f, Effect::HideOverlay)), "{fx:?}");
                }
                if !shown && next.on_screen() {
                    assert!(fx.iter().any(|f| matches!(f, Effect::ShowOverlay(_))), "{fx:?}");
                }
                s = next;
            }
            let (_, fx) = run(State::Idle, script);
            for (i, e) in fx.iter().enumerate() {
                if matches!(e, Effect::Capture) {
                    assert!(i > 0 && matches!(fx[i - 1], Effect::HideOverlay), "{fx:?}");
                }
            }
        }
    }
}
