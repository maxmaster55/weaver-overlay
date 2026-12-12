use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

use weaver_overlay::backend::Kind;
use weaver_overlay::ball::{BallOptions, Corner};
use weaver_overlay::daemon::{self, Daemon, DaemonOptions, Replies, Request};
use weaver_overlay::headless::{self, RenderOptions};
use weaver_overlay::model::ModelConfig;

/// An OpenUI assistant drawn over your desktop.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the overlay (keep it running; trigger it with `ask` or the hotkey).
    Daemon {
        /// Display backend; default: wayland if WAYLAND_DISPLAY is set, else x11.
        #[arg(long, value_enum)]
        backend: Option<Kind>,
        /// Global hotkey (X11 only; Super+a, also the Copilot key when present). On Wayland bind `weaver-overlay ask`.
        #[arg(long, default_value = "Super+a")]
        hotkey: String,
        /// Capture with a command instead of the backend, e.g. on KDE:
        /// 'spectacle -b -n -f -o {out}'. `{out}` is the PNG path to write.
        #[arg(long)]
        capture_cmd: Option<String>,
        /// Stream this reply file instead of calling the model (demo/testing).
        #[arg(long)]
        canned_reply: Option<PathBuf>,
        /// Speed of --canned-reply, in characters per second.
        #[arg(long, default_value_t = 900)]
        canned_rate: usize,
        #[arg(long)]
        socket: Option<PathBuf>,
        /// Collapse the card into an orb while the agent works on its own
        /// (the default; WEAVER_OVERLAY_BALL=0 turns it off unless --ball is given).
        #[arg(long, overrides_with = "no_ball")]
        ball: bool,
        /// Keep the full card on screen while the agent works.
        #[arg(long, overrides_with = "ball")]
        no_ball: bool,
        /// The orb's size in pixels.
        #[arg(long, default_value_t = weaver_overlay::ball::SIZE)]
        ball_size: f64,
        /// Where the orb goes: auto (the least busy corner), tl, tr, bl or br.
        #[arg(long, default_value = "auto")]
        ball_corner: String,
    },
    /// Trigger the overlay: ask a question, or open the prompt.
    Ask {
        question: Vec<String>,
        #[arg(long)]
        socket: Option<PathBuf>,
    },
    /// List the PC actions allowed for good ("Always allow"), or forget them.
    Permissions {
        /// Forget every "Always allow".
        #[arg(long)]
        reset: bool,
        /// Forget one, e.g. `run_command`.
        #[arg(long)]
        revoke: Option<String>,
    },
    /// Close the overlay.
    Dismiss {
        #[arg(long)]
        socket: Option<PathBuf>,
    },
    /// Stop the daemon.
    Quit {
        #[arg(long)]
        socket: Option<PathBuf>,
    },
    /// Save a screenshot of the screen as it looks now.
    Snap {
        out: PathBuf,
        #[arg(long, value_enum)]
        backend: Option<Kind>,
        #[arg(long)]
        capture_cmd: Option<String>,
    },
    /// Check that the backend starts on this desktop.
    Check {
        #[arg(long, value_enum)]
        backend: Option<Kind>,
    },
    /// Print the system prompt sent to the model.
    Prompt {
        #[arg(long, default_value_t = 1920)]
        width: u32,
        #[arg(long, default_value_t = 1080)]
        height: u32,
    },
    /// Play a reply over a screenshot without a display; writes PNG frames.
    Render {
        #[arg(long)]
        screenshot: PathBuf,
        /// A reply in OpenUI Lang (.oui), as the model would stream it.
        #[arg(long)]
        reply: PathBuf,
        #[arg(long)]
        out: PathBuf,
        #[arg(long, default_value_t = 30)]
        fps: u32,
        #[arg(long, default_value_t = 24)]
        chars_per_frame: usize,
        #[arg(long, default_value = "How do I change the display scale?")]
        question: String,
        #[arg(long, default_value_t = 2.0)]
        hold: f64,
        /// Show the overlay's own card instead: prompt, permit or error; or
        /// `ball`: the thinking card collapsing into the smart ball, flying to
        /// a corner and coming back (the reply file is ignored).
        #[arg(long)]
        card: Option<String>,
    },
}

fn backend_kind(explicit: Option<Kind>) -> Result<Kind, String> {
    match explicit {
        Some(k) => Ok(k),
        None => Kind::detect(
            std::env::var("WAYLAND_DISPLAY").ok().as_deref(),
            std::env::var("DISPLAY").ok().as_deref(),
        ),
    }
}

fn run(cli: Cli) -> Result<(), String> {
    match cli.cmd {
        Cmd::Daemon {
            backend,
            hotkey,
            capture_cmd,
            canned_reply,
            canned_rate,
            socket,
            ball,
            no_ball,
            ball_size,
            ball_corner,
        } => {
            let kind = backend_kind(backend)?;
            if !(16.0..=256.0).contains(&ball_size) {
                return Err(format!("--ball-size {ball_size}: expected 16 to 256 pixels"));
            }
            let mut ball_opts = BallOptions { enabled: !no_ball, size: ball_size, corner: Corner::parse(&ball_corner)? };
            if !ball {
                ball_opts = ball_opts.with_env(std::env::var("WEAVER_OVERLAY_BALL").ok().as_deref());
            }
            let replies = match canned_reply {
                Some(path) => Replies::Canned {
                    path,
                    chars_per_sec: canned_rate,
                },
                None => Replies::Model(ModelConfig::from_env()?),
            };
            let opts = DaemonOptions {
                backend: kind,
                hotkey: (kind == Kind::X11).then_some(hotkey),
                capture_cmd,
                socket: daemon::socket_path(socket.as_deref())?,
                replies,
                permissions: match weaver_overlay::permissions::default_path() {
                    Some(p) => weaver_overlay::permissions::Permissions::load(&p),
                    None => weaver_overlay::permissions::Permissions::in_memory(),
                },
                ball: ball_opts,
            };
            let mut d = Daemon::start(opts)?;
            eprintln!("{}", d.describe());
            d.run()
        }
        Cmd::Ask { question, socket } => {
            let q = question.join(" ");
            let req = Request::Ask(Some(q).filter(|q| !q.trim().is_empty()));
            daemon::send(&daemon::socket_path(socket.as_deref())?, &req)
        }
        Cmd::Permissions { reset, revoke } => {
            let path = weaver_overlay::permissions::default_path().ok_or("HOME is not set")?;
            let mut p = weaver_overlay::permissions::Permissions::load(&path);
            if reset || revoke.is_some() {
                p.revoke(revoke.as_deref())?;
                println!("saved {} (restart the daemon to apply)", path.display());
            }
            let kinds: Vec<&str> = p.kinds().collect();
            if kinds.is_empty() {
                println!("Every PC action asks first.");
            } else {
                println!("Allowed without asking: {}", kinds.join(", "));
            }
            Ok(())
        }
        Cmd::Dismiss { socket } => {
            daemon::send(&daemon::socket_path(socket.as_deref())?, &Request::Dismiss)
        }
        Cmd::Quit { socket } => {
            daemon::send(&daemon::socket_path(socket.as_deref())?, &Request::Quit)
        }
        Cmd::Snap {
            out,
            backend,
            capture_cmd,
        } => daemon::snap(backend_kind(backend)?, capture_cmd.as_deref(), &out),
        Cmd::Check { backend } => {
            println!("{}", daemon::check(backend_kind(backend)?)?);
            Ok(())
        }
        Cmd::Prompt { width, height } => {
            println!("{}", weaver_overlay::model::system_prompt(width, height));
            Ok(())
        }
        Cmd::Render {
            screenshot,
            reply,
            out,
            fps,
            chars_per_frame,
            question,
            hold,
            card,
        } => {
            let opts = RenderOptions {
                screenshot,
                reply,
                out: out.clone(),
                fps,
                chars_per_frame,
                question,
                hold,
                card,
            };
            let n = headless::render(&opts)?;
            println!("wrote {n} frames to {}", out.display());
            Ok(())
        }
    }
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("weaver-overlay: {e}");
            ExitCode::FAILURE
        }
    }
}
