//! The running overlay: owns the backend, the [`View`] and the state, and
//! turns [`Effect`]s into backend calls, captures and model requests.
//!
//! One thread waits on the display, the control socket and a wake pipe. Model
//! requests run on their own thread and report back through a channel.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustix::event::{poll, PollFd, PollFlags, Timespec};

use openui_lang::parser::ParseResult;

use crate::actions::{self, PcAction};
use crate::anchors::{Anchor, AnchorShape, Point, Rect};
use crate::backend::{self, Backend, Input, Trigger};
use crate::ball::{self, Activity, Ball, BallOptions, Scene};
use crate::machine::{reduce, Effect, Event, Key, Keyboard, Shot, State, Turn};
use crate::model::{self, ModelConfig};
use crate::source::UiSource;
use crate::view::{Card, Press, View};

/// Where `ask` finds the daemon.
pub fn socket_path(explicit: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(p) = explicit {
        return Ok(p.to_owned());
    }
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .ok_or("XDG_RUNTIME_DIR is not set; pass --socket to choose where the daemon listens")?;
    Ok(PathBuf::from(dir).join("weaver-overlay.sock"))
}

/// A request on the control socket (one line each way).
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    /// Capture and ask; no question opens the prompt.
    Ask(Option<String>),
    Dismiss,
    Quit,
}

impl Request {
    pub fn encode(&self) -> String {
        match self {
            Request::Ask(None) => "ask".into(),
            Request::Ask(Some(q)) => format!("ask {}", q.replace('\n', " ")),
            Request::Dismiss => "dismiss".into(),
            Request::Quit => "quit".into(),
        }
    }

    pub fn decode(line: &str) -> Result<Request, String> {
        let line = line.trim_end_matches(['\r', '\n']);
        match line.split_once(' ') {
            _ if line == "ask" => Ok(Request::Ask(None)),
            Some(("ask", q)) => Ok(Request::Ask(
                Some(q.to_owned()).filter(|q| !q.trim().is_empty()),
            )),
            _ if line == "dismiss" => Ok(Request::Dismiss),
            _ if line == "quit" => Ok(Request::Quit),
            _ => Err(format!("unknown request `{line}`")),
        }
    }
}

/// Send `req` to a running daemon and wait for its answer.
pub fn send(socket: &Path, req: &Request) -> Result<(), String> {
    let mut s = UnixStream::connect(socket).map_err(|e| {
        format!(
            "no weaver-overlay daemon at {} ({e}); start one with `weaver-overlay daemon`",
            socket.display()
        )
    })?;
    writeln!(s, "{}", req.encode()).map_err(|e| format!("{}: {e}", socket.display()))?;
    let mut answer = String::new();
    BufReader::new(s)
        .read_line(&mut answer)
        .map_err(|e| format!("{}: {e}", socket.display()))?;
    match answer.trim_end() {
        "ok" => Ok(()),
        other => Err(format!(
            "daemon: {}",
            other.strip_prefix("error: ").unwrap_or(other)
        )),
    }
}

/// Where replies come from.
pub enum Replies {
    Model(ModelConfig),
    /// Stream a canned reply file at `chars_per_sec`: for trying the overlay
    /// without a model (and for live tests).
    Canned {
        path: PathBuf,
        chars_per_sec: usize,
    },
}

pub struct DaemonOptions {
    pub backend: backend::Kind,
    pub hotkey: Option<String>,
    pub capture_cmd: Option<String>,
    pub socket: PathBuf,
    pub replies: Replies,
    /// Kinds of PC action allowed for good ("Always allow").
    pub permissions: crate::permissions::Permissions,
    /// The smart ball (`--ball`, `--ball-size`, `--ball-corner`).
    pub ball: BallOptions,
}

enum ModelMsg {
    Token(String),
    Done,
    Failed(String),
    /// A command or file write finished, with its report.
    Ran(String),
}

struct Request2 {
    generation: u64,
    cancel: Arc<AtomicBool>,
}

pub struct Daemon {
    backend: Box<dyn Backend>,
    view: View,
    state: State,
    source: Option<UiSource>,
    request: Option<Request2>,
    /// The running command or file write, so Escape can kill it.
    running: Option<Request2>,
    generation: u64,
    tx: Sender<(u64, ModelMsg)>,
    rx: Receiver<(u64, ModelMsg)>,
    wake_tx: UnixStream,
    wake_rx: UnixStream,
    listener: UnixListener,
    socket: PathBuf,
    opts: DaemonOptions,
    dirty: bool,
    quit: bool,
    /// The finished reply, waiting to be drawn once.
    finished: Option<ParseResult>,
    /// Last drawn reply, so denying permission can restore it.
    shown_reply: Option<ParseResult>,
    /// When the card collapses into the smart ball.
    ball: Ball,
    /// The keyboard the state machine last asked for (the ball overrides it).
    keyboard: Keyboard,
    /// The latest capture this conversation took, to place the ball by.
    last_shot: Option<Shot>,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_file(&self.socket) {
            eprintln!("weaver-overlay: removing {}: {e}", self.socket.display());
        }
    }
}

impl Daemon {
    pub fn start(opts: DaemonOptions) -> Result<Daemon, String> {
        if UnixStream::connect(&opts.socket).is_ok() {
            return Err(format!(
                "a weaver-overlay daemon is already listening on {}",
                opts.socket.display()
            ));
        }
        // A socket file nobody answers on is left over from a crash.
        match std::fs::remove_file(&opts.socket) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(format!("cannot remove the stale socket {}: {e}", opts.socket.display()))
            }
            _ => {}
        }
        let listener = UnixListener::bind(&opts.socket)
            .map_err(|e| format!("cannot listen on {}: {e}", opts.socket.display()))?;
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let backend = backend::open(
            opts.backend,
            opts.hotkey.as_deref(),
            opts.capture_cmd.is_some(),
        )?;
        let (w, h) = backend.size();
        let (tx, rx) = channel();
        let (wake_tx, wake_rx) = UnixStream::pair().map_err(|e| e.to_string())?;
        wake_rx.set_nonblocking(true).map_err(|e| e.to_string())?;
        Ok(Daemon {
            view: View::new(w, h),
            backend,
            state: State::idle(),
            source: None,
            request: None,
            running: None,
            generation: 0,
            tx,
            rx,
            wake_tx,
            wake_rx,
            listener,
            socket: opts.socket.clone(),
            opts,
            dirty: false,
            quit: false,
            finished: None,
            shown_reply: None,
            ball: Ball::default(),
            keyboard: Keyboard::OnDemand,
            last_shot: None,
        })
    }

    pub fn describe(&self) -> String {
        let (w, h) = self.backend.size();
        let trigger = match self.backend.trigger() {
            Trigger::Hotkey(k) => format!("hotkey {k} or `weaver-overlay ask`"),
            Trigger::External => "`weaver-overlay ask` (bind it in your compositor)".into(),
        };
        format!(
            "weaver-overlay: {} backend, {w}x{h}, socket {}, trigger: {trigger}",
            self.backend.name(),
            self.socket.display()
        )
    }

    pub fn run(&mut self) -> Result<(), String> {
        let frame = Duration::from_micros(16_667);
        let mut last = Instant::now();
        while !self.quit {
            self.backend.flush()?;
            // Busy and not yet a ball: wake to collapse it on time.
            let animating = self.state.on_screen() && (self.dirty || self.ball.deadline().is_some());
            let timeout = animating.then_some(Timespec {
                tv_sec: 0,
                tv_nsec: frame.as_nanos() as i64,
            });
            let mut fds = [
                PollFd::from_borrowed_fd(self.backend.fd(), PollFlags::IN),
                PollFd::new(&self.listener, PollFlags::IN),
                PollFd::new(&self.wake_rx, PollFlags::IN),
            ];
            match poll(&mut fds, timeout.as_ref()) {
                Ok(_) | Err(rustix::io::Errno::INTR) => {}
                Err(e) => return Err(format!("poll: {e}")),
            }
            for input in self.backend.dispatch()? {
                self.on_input(input)?;
            }
            self.accept()?;
            self.drain_wake();
            while let Ok((generation, msg)) = self.rx.try_recv() {
                self.on_model(generation, msg)?;
            }
            let now = Instant::now();
            let dt = (now - last).as_secs_f64().min(0.1);
            last = now;
            self.tick(dt)?;
        }
        Ok(())
    }

    fn drain_wake(&mut self) {
        let mut buf = [0u8; 64];
        while matches!(self.wake_rx.read(&mut buf), Ok(n) if n > 0) {}
    }

    fn accept(&mut self) -> Result<(), String> {
        loop {
            let (stream, _) = match self.listener.accept() {
                Ok(c) => c,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(()),
                Err(e) => return Err(format!("control socket: {e}")),
            };
            // Clients write one short line right away; don't let a stuck one
            // freeze the overlay.
            stream
                .set_read_timeout(Some(Duration::from_millis(500)))
                .map_err(|e| e.to_string())?;
            let mut line = String::new();
            let mut reader = BufReader::new(&stream);
            let answer = match reader
                .read_line(&mut line)
                .map_err(|e| e.to_string())
                .and_then(|_| Request::decode(&line))
            {
                Ok(req) => {
                    self.on_request(req)?;
                    "ok".to_owned()
                }
                Err(e) => format!("error: {e}"),
            };
            if let Err(e) = writeln!(&stream, "{answer}") {
                eprintln!("weaver-overlay: answering a client: {e}");
            }
        }
    }

    fn on_request(&mut self, req: Request) -> Result<(), String> {
        match req {
            Request::Ask(question) => self.event(Event::Trigger {
                question,
                now: Instant::now(),
            }),
            Request::Dismiss => self.event(Event::Key(Key::Escape)),
            Request::Quit => {
                self.quit = true;
                Ok(())
            }
        }
    }

    fn on_input(&mut self, input: Input) -> Result<(), String> {
        match input {
            Input::Hotkey => self.event(Event::Trigger {
                question: None,
                now: Instant::now(),
            }),
            Input::Key(k) => self.event(Event::Key(k)),
            Input::Scroll { dy } => {
                if self.view.scroll_by(dy) {
                    self.dirty = true;
                }
                Ok(())
            }
            Input::Press { x, y } => match self.view.press_at(x, y) {
                Ok(Press::ToAssistant(message)) => self.event(Event::Pressed { message }),
                Ok(Press::Act(action)) => self.event(Event::Requested(action)),
                Ok(Press::Permit(p)) => self.event(Event::Permit(p)),
                Ok(Press::NewChat) => self.event(Event::NewChat),
                Ok(Press::Ball) => {
                    // Back to the card with the current progress; Escape stops again.
                    self.ball.open();
                    self.view.expand();
                    self.backend.show(self.keyboard)?;
                    self.dirty = true;
                    Ok(())
                }
                Ok(Press::Card | Press::Outside) => {
                    self.dirty = true;
                    Ok(())
                }
                Err(e) => self.event(Event::Fail(e)),
            },
        }
    }

    fn on_model(&mut self, generation: u64, msg: ModelMsg) -> Result<(), String> {
        if let ModelMsg::Ran(report) = msg {
            if self.running.as_ref().map(|r| r.generation) != Some(generation) {
                return Ok(());
            }
            self.running = None;
            return self.event(Event::Ran(report));
        }
        // A cancelled request may still deliver what it had already read.
        if self.request.as_ref().map(|r| r.generation) != Some(generation) {
            return Ok(());
        }
        match msg {
            ModelMsg::Token(t) => self.event(Event::Token(t)),
            ModelMsg::Done => {
                self.request = None;
                match self.finish_reply() {
                    Ok(action) => self.event(Event::Done { action }),
                    Err(e) => self.event(Event::AskFailed(e)),
                }
            }
            ModelMsg::Failed(e) => {
                self.request = None;
                self.event(Event::AskFailed(e))
            }
            ModelMsg::Ran(_) => Ok(()),
        }
    }

    fn finish_reply(&mut self) -> Result<Option<PcAction>, String> {
        let Some(source) = self.source.take() else {
            return Ok(None);
        };
        let result = source
            .finish()
            .map_err(|e| format!("the model's reply is not valid OpenUI Lang: {e}"))?;
        let action = actions::planned(&result)?;
        self.finished = Some(result);
        Ok(action)
    }

    /// Feed an event through `reduce` and run what it asks for.
    fn event(&mut self, event: Event) -> Result<(), String> {
        let mut queue = vec![event];
        while let Some(event) = queue.pop() {
            // "Always allow": remember this kind of action before acting.
            if let (Event::Permit(crate::machine::Permit::Always), State::Permitting { action, .. }) = (&event, &self.state) {
                if let Err(e) = self.opts.permissions.allow(action) {
                    eprintln!("weaver-overlay: {e}");
                }
            }
            let token = match &event {
                Event::Token(t) => Some(t.clone()),
                _ => None,
            };
            let state = std::mem::replace(&mut self.state, State::idle());
            let was_shown = state.on_screen();
            let (state, mut effects) = reduce(state, event);
            self.state = state;
            // Already allowed for good: skip the card and act at once.
            let auto = matches!(&self.state, State::Permitting { action, .. } if self.opts.permissions.allows(action));
            if auto {
                effects.retain(|e| !matches!(e, Effect::ShowOverlay(_)));
            }
            if let Some(t) = token {
                self.on_token(&t);
            }
            for effect in effects {
                if let Some(next) = self.run_effect(effect, was_shown)? {
                    queue.push(next);
                }
            }
            if auto {
                queue.push(Event::Permit(crate::machine::Permit::Once));
                continue;
            }
            self.sync_view()?;
        }
        Ok(())
    }

    fn on_token(&mut self, t: &str) {
        if !matches!(self.state, State::Streaming { .. }) {
            return;
        }
        if let Some(source) = self.source.as_mut() {
            source.push(t);
            self.dirty = true;
        }
    }

    /// Run one effect; a capture produces the next event. `was_shown` is
    /// whether the overlay was mapped before the transition that asked for it.
    fn run_effect(&mut self, effect: Effect, was_shown: bool) -> Result<Option<Event>, String> {
        match effect {
            Effect::HideOverlay => {
                if was_shown {
                    self.backend.hide()?;
                    self.view.forget_frame();
                }
                Ok(None)
            }
            Effect::Capture { selection } => {
                let sel = if selection {
                    self.backend.selected_text()
                } else {
                    None
                };
                let shot = match &self.opts.capture_cmd {
                    Some(cmd) => backend::capture_with(cmd),
                    None => self.backend.capture(),
                };
                Ok(Some(match shot {
                    Ok(px) if (px.width(), px.height()) == self.backend.size() => {
                        let shot = Arc::new(px);
                        self.view.backdrop(shot.clone());
                        self.last_shot = Some(shot.clone());
                        Event::Captured {
                            shot,
                            selection: sel,
                        }
                    }
                    Ok(px) => Event::CaptureFailed(format!(
                        "the capture is {}x{} but the overlay is {:?}",
                        px.width(),
                        px.height(),
                        self.backend.size()
                    )),
                    Err(e) => Event::CaptureFailed(e),
                }))
            }
            Effect::ShowOverlay(keyboard) => {
                self.keyboard = keyboard;
                // Back from acting with the ball up: it reappears in its corner.
                let ball = self.ball.collapsed() && matches!(self.activity(), Activity::Busy(_));
                self.backend.show(if ball { Keyboard::Passive } else { keyboard })?;
                self.dirty = true;
                Ok(None)
            }
            Effect::Ask { turns } => {
                self.source = Some(UiSource::default());
                self.spawn_request(turns);
                Ok(None)
            }
            Effect::CancelAsk => {
                if let Some(r) = self.request.take() {
                    r.cancel.store(true, Ordering::Relaxed);
                }
                self.source = None;
                Ok(None)
            }
            Effect::FadeOut => {
                self.view.fade_out();
                self.dirty = true;
                Ok(None)
            }
            Effect::Run(action) => {
                self.spawn_run(action);
                Ok(None)
            }
            Effect::KillRun => {
                if let Some(r) = self.running.take() {
                    r.cancel.store(true, Ordering::Relaxed);
                }
                Ok(None)
            }
            Effect::Act(action) => {
                let result = self.backend.act(&action);
                if result.is_ok() {
                    std::thread::sleep(Duration::from_millis(400));
                }
                Ok(Some(Event::Acted(result)))
            }
        }
    }

    /// Run a command or file write on its own thread; it reports `Ran`.
    fn spawn_run(&mut self, action: PcAction) {
        self.generation += 1;
        let generation = self.generation;
        let cancel = Arc::new(AtomicBool::new(false));
        self.running = Some(Request2 { generation, cancel: cancel.clone() });
        let tx = self.tx.clone();
        let wake = self.wake_tx.try_clone().expect("dup of a socketpair end");
        std::thread::spawn(move || {
            let report = crate::exec::run(&action, &cancel);
            if tx.send((generation, ModelMsg::Ran(report))).is_ok() {
                if let Err(e) = (&wake).write(&[1]) {
                    eprintln!("weaver-overlay: waking the daemon: {e}");
                }
            }
        });
    }

    fn spawn_request(&mut self, turns: Vec<Turn>) {
        self.generation += 1;
        let generation = self.generation;
        let cancel = Arc::new(AtomicBool::new(false));
        self.request = Some(Request2 {
            generation,
            cancel: cancel.clone(),
        });
        let tx = self.tx.clone();
        let wake = Arc::new(self.wake_tx.try_clone().expect("dup of a socketpair end"));
        let send = move |m: ModelMsg| {
            // Both fail only once the daemon is gone, when nobody is left to tell.
            if tx.send((generation, m)).is_ok() {
                if let Err(e) = (&*wake).write(&[1]) {
                    eprintln!("weaver-overlay: waking the daemon: {e}");
                }
            }
        };
        let (w, h) = self.backend.size();
        let job: Box<dyn FnOnce() -> Result<(), String> + Send> = match &self.opts.replies {
            Replies::Model(cfg) => {
                let cfg = cfg.clone();
                let send = send.clone();
                let cancel = cancel.clone();
                Box::new(move || {
                    let body = model::request_body(&cfg, &turns, w, h)?;
                    model::stream(&cfg, &body, &cancel, |t| send(ModelMsg::Token(t)))?;
                    Ok(())
                })
            }
            Replies::Canned {
                path,
                chars_per_sec,
            } => {
                let (path, rate) = (path.clone(), (*chars_per_sec).max(1));
                let send = send.clone();
                let cancel = cancel.clone();
                Box::new(move || {
                    let text = std::fs::read_to_string(&path)
                        .map_err(|e| format!("{}: {e}", path.display()))?;
                    // A model takes a moment before the first token.
                    std::thread::sleep(Duration::from_millis(700));
                    let chars: Vec<char> = text.chars().collect();
                    let per_tick = (rate / 30).max(1);
                    for chunk in chars.chunks(per_tick) {
                        if cancel.load(Ordering::Relaxed) {
                            return Ok(());
                        }
                        send(ModelMsg::Token(chunk.iter().collect()));
                        std::thread::sleep(Duration::from_millis(33));
                    }
                    Ok(())
                })
            }
        };
        std::thread::spawn(move || match job() {
            Ok(()) if cancel.load(Ordering::Relaxed) => {}
            Ok(()) => send(ModelMsg::Done),
            Err(e) => send(ModelMsg::Failed(e)),
        });
    }

    fn activity(&self) -> Activity {
        let drawn = self.view.card() == &Card::Reply || self.view.anchor_count() > 0;
        ball::activity(&self.state, drawn)
    }

    /// Collapse the card into the ball, or bring it back, as the agent's
    /// activity asks.
    fn sync_ball(&mut self) -> Result<(), String> {
        if !self.opts.ball.enabled {
            return Ok(());
        }
        let activity = self.activity();
        if activity == Activity::Hidden {
            self.last_shot = None;
            self.view.drop_ball();
        }
        let was = self.ball.collapsed();
        let now = self.ball.update(activity, Instant::now());
        let shown = self.state.on_screen();
        if now && !was {
            let (w, h) = self.backend.size();
            let corner = match self.opts.ball.corner {
                Some(c) => c,
                None => {
                    let desktop = self.backend.desktop();
                    ball::pick_corner(&Scene {
                        width: f64::from(w),
                        height: f64::from(h),
                        shot: self.last_shot.as_deref(),
                        windows: &desktop.windows,
                        pointer: desktop.pointer,
                        active: desktop.active,
                    })
                }
            };
            let to = corner.square(f64::from(w), f64::from(h), self.opts.ball.diameter(), ball::INSET);
            // Collapsing while hidden (acting): it reappears in place.
            self.view.collapse(to, self.ball.orb(), self.opts.ball.size, shown);
            if shown {
                self.backend.show(Keyboard::Passive)?;
            }
            self.dirty = true;
        } else if !now && was {
            self.view.expand();
            if shown {
                self.backend.show(self.keyboard)?;
            }
            self.dirty = true;
        }
        self.view.ball_state(self.ball.orb());
        Ok(())
    }

    /// Make the view show the state.
    fn sync_view(&mut self) -> Result<(), String> {
        self.dirty = true;
        self.sync_ball()?;
        let shown = match &self.state {
            State::Idle { .. }
            | State::Capturing { .. }
            | State::Acting { .. }
            | State::Dismissing { .. }
            | State::Streaming { .. } => Ok(()),
            State::Interacting {
                input,
                turns,
                selection,
                ..
            } => {
                let question = (!turns.is_empty())
                    .then(|| self.state.asked().map(str::to_owned))
                    .flatten();
                self.view.set(
                    Card::Prompt {
                        input: input.clone(),
                        question,
                        selection: selection.is_some(),
                    },
                    vec![],
                )
            }
            State::Asking { .. } => {
                let q = self.state.asked().unwrap_or_default().to_owned();
                let progress = self.state.task().map(|t| {
                    format!(
                        "Step {} · {}",
                        t.steps.max(1),
                        t.doing
                    )
                });
                // Only say so when a screenshot really went along.
                let progress = progress.or_else(|| self.state.looking().then(|| "Looking at your screen…".to_owned()));
                self.view.set(
                    Card::Thinking {
                        question: q,
                        progress,
                    },
                    vec![],
                )
            }
            State::Running { action, .. } => {
                let q = self.state.asked().unwrap_or_default().to_owned();
                self.view.set(Card::Thinking { question: q, progress: Some(format!("{} · Esc to stop", action.describe())) }, vec![])
            }
            State::Permitting { action, .. } => self.view.set(
                Card::Permit {
                    action: action.describe(),
                    detail: action.detail(),
                    always: action.always_label().into(),
                },
                action_anchors(action),
            ),
            State::Showing { .. } => match self.finished.take() {
                Some(result) => {
                    self.shown_reply = Some(result.clone());
                    self.view.show_reply(result, true)
                }
                None if matches!(self.view.card(), Card::Permit { .. }) => {
                    match self.shown_reply.clone() {
                        Some(result) => self.view.show_reply(result, true),
                        None => Ok(()),
                    }
                }
                None => Ok(()),
            },
            State::Error { message, .. } => {
                eprintln!("weaver-overlay: {message}");
                Err(message.clone())
            }
        };
        shown.or_else(|e| {
            // The card says it in plain words; the details go to the log.
            eprintln!("weaver-overlay: {e}");
            let retry = self.state.asked().map(str::to_owned);
            self.view.set(Card::Error { message: e, retry }, vec![])
        })
    }

    fn tick(&mut self, dt: f64) -> Result<(), String> {
        if !self.state.on_screen() {
            return Ok(());
        }
        // The collapse delay runs out between events.
        if self.ball.deadline().is_some() {
            self.sync_ball()?;
        }
        if !self.dirty {
            return Ok(());
        }
        // Tokens arrive faster than frames: parse what came in since the last frame once.
        if let Some(reply) = self.source.as_mut().and_then(UiSource::take) {
            if let Err(e) = self.view.show_reply(reply, false) {
                eprintln!("weaver-overlay: partial reply not drawable yet: {e}");
            }
            // A plain answer starting to render brings the card back.
            self.sync_ball()?;
        }
        let moving = self.view.advance(dt);
        if matches!(self.state, State::Dismissing { .. }) && self.view.faded_out() {
            self.present()?;
            return self.event(Event::FadedOut { now: Instant::now() });
        }
        self.present()?;
        self.dirty = moving;
        Ok(())
    }

    fn present(&mut self) -> Result<(), String> {
        let input = self.view.input_rects();
        let (frame, damage) = self.view.frame()?;
        match damage {
            Some(damage) => self.backend.present(frame, damage, &input),
            None => Ok(()),
        }
    }
}

/// `weaver-overlay snap`: write what the screen shows now (overlay included,
/// on backends whose capture sees it).
pub fn snap(kind: backend::Kind, capture_cmd: Option<&str>, out: &Path) -> Result<(), String> {
    let shot = match capture_cmd {
        Some(cmd) => backend::capture_with(cmd)?,
        None => backend::open(kind, None, false)?.capture()?,
    };
    shot.save_png(out)
        .map_err(|e| format!("{}: {e}", out.display()))
}

/// `weaver-overlay check`: does the backend start, and what does it offer?
pub fn check(kind: backend::Kind) -> Result<String, String> {
    let b = backend::open(kind, None, false)?;
    let (w, h) = b.size();
    Ok(format!(
        "{} backend OK: {w}x{h}, overlay + input region + capture available",
        b.name()
    ))
}

fn action_anchors(action: &PcAction) -> Vec<Anchor> {
    let Some((x, y)) = action.point() else {
        return Vec::new();
    };
    let (x, y) = (x as f64, y as f64);
    vec![
        Anchor {
            id: "pc-target".into(),
            shape: AnchorShape::Highlight {
                rect: Rect {
                    x: x - 16.0,
                    y: y - 16.0,
                    w: 32.0,
                    h: 32.0,
                },
                label: Some(action.describe()),
            },
        },
        Anchor {
            id: "pc-arrow".into(),
            shape: AnchorShape::Arrow {
                from: Point {
                    x: x + 72.0,
                    y: y + 72.0,
                },
                to: Point { x, y },
            },
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_round_trip() {
        for r in [
            Request::Ask(None),
            Request::Ask(Some("where is wifi?".into())),
            Request::Dismiss,
            Request::Quit,
        ] {
            assert_eq!(Request::decode(&r.encode()), Ok(r));
        }
        assert_eq!(Request::decode("ask   "), Ok(Request::Ask(None)));
        assert_eq!(Request::Ask(Some("a\nb".into())).encode(), "ask a b");
        assert!(Request::decode("reboot").is_err());
    }

    #[test]
    fn ask_without_daemon_says_how_to_start_one() {
        let e = send(Path::new("/nonexistent/weaver.sock"), &Request::Dismiss).unwrap_err();
        assert!(e.contains("weaver-overlay daemon"), "{e}");
    }

    #[test]
    fn socket_path_honours_explicit() {
        assert_eq!(
            socket_path(Some(Path::new("/x/s"))).unwrap(),
            PathBuf::from("/x/s")
        );
    }
}
