# weaver-overlay

**Press Super+A anywhere on Linux, ask a question, and get the answer as a live native OpenUI card.**

[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)
[![Rust](https://img.shields.io/badge/rust-stable-orange.svg?logo=rust)](https://www.rust-lang.org/)
[![Desktop: X11 | Wayland](https://img.shields.io/badge/desktop-X11%20%7C%20Wayland-555.svg?logo=linux&logoColor=white)](#where-it-runs)

<p align="center">
  <img src="docs/hero.png" alt="A weather card for Cairo: current conditions, a 3-day table, an hourly chart and follow-up buttons" width="680">
</p>

## What it does

- **Answers as UI, not chat text.** The model writes [OpenUI Lang](https://github.com/thesysdev/openui)
  and the card streams in as it writes: dashboards, tables, charts, steps, forms.
- **Does things on your PC.** It can fetch data, run commands, write files, open links, and click, type
  and scroll. Every action waits for your OK first.
- **Looks at the screen only when needed.** A screenshot goes to the model only when the question is
  about the screen. Selected text is sent along with the question.
- **Works with any OpenAI-compatible endpoint**: OpenAI, Groq, OpenRouter, Nebius, or a local llama.cpp
  or vLLM server.
- **X11 and Wayland.** Any X11 window manager, plus wlr-layer-shell compositors (sway, Hyprland, niri).

| 1. Ask | 2. Approve | 3. Answer |
|:---:|:---:|:---:|
| <img src="docs/prompt.png" alt="The Ask anything prompt card" width="270"> | <img src="docs/permit.png" alt="A permission card asking to run df -h /home" width="270"> | <img src="docs/streaming.gif" alt="The weather card streaming in" width="300"> |
| Super+A opens the prompt. | Every action shows a permission card. | The card builds itself as the reply streams. |

All images are real output of `weaver-overlay render` (see [Develop](#develop)) over a plain gradient
background.

## Smart ball

While the agent works on its own (waiting for the model, running a command,
clicking or typing), the card collapses into a 56 px
[weaver-orbs](https://github.com/maxmaster55/weaver-orbs) orb on a dark round
backdrop, in the least busy screen corner. It waits 600 ms first, so a quick
answer never flashes a ball. When the agent needs you (a permission, the
answer, an error, an interactive card) it flies back and opens into the card.
All of this is one critically damped spring (~0.3 s, no bounce).

![The smart ball in the bottom-right corner](docs/ball.png)

- **The orb shows what is happening:** *Breathing* while waiting for an answer, or
  *Solving* inside a task. *Composing* while the reply streams. *Listening* during a
  capture. *Weaving* for clicks, keys and pastes. *Working* for commands and file
  writes. *Searching* for URLs and `curl`/`wget`.
- **Picking the corner:** if the conversation already took a screenshot, the
  ball uses the corner (240×240) with the fewest edges in that screenshot.
  Otherwise, on X11, it uses the corner with the fewest windows
  (`_NET_CLIENT_LIST`) covering it or crossing it. It avoids the pointer's
  corner and the active window's title-bar buttons. When nothing is known,
  it picks bottom-right. The ball never captures the screen just for this.
- **Your keyboard stays yours:** while the ball is up, the overlay grabs no
  keys, not even Esc, and only the ball itself takes clicks. **Click the ball**
  to bring back the card with the current progress. Esc then stops the task,
  as before.
- `--no-ball`, or `WEAVER_OVERLAY_BALL=0`, keeps the full card on screen.
  `--ball` overrides the environment variable. `--ball-size 56` sets the orb's
  size, and `--ball-corner auto|tl|tr|bl|br` sets its corner.
- `weaver-overlay render --card ball --screenshot shot.png --reply cmd.txt --out frames/`
  renders the collapse → fly → return sequence without a display.

## Safety first

The agent cannot act without asking. Its tools are `run_command`, `write_file`, `paste_text`,
`press_keys`, `click`, `scroll`, `open_url` and the read-only `look_at_screen`.

- **One permission card per action.** Before it runs a command, writes a file, types, clicks or opens a
  link, a card says in plain words what it will do. Your choices:
  - **Allow once** (Enter)
  - **Allow for this task**
  - **Always allow** that kind of action, e.g. *Always allow commands*. This is saved in
    `~/.config/weaver-overlay/always-allow`. `weaver-overlay permissions` lists the saved kinds,
    `--revoke run_command` forgets one and `--reset` forgets all of them.
  - **Deny** (Esc)
- **Esc stops everything.** It denies the pending action and stops a running task.
- **15-step cap.** A task can take at most 15 actions, then it stops and says so.
- **`write_file` only writes under `$HOME` and `/tmp`.** Paths are expanded and checked first. Relative
  paths, `..` escapes and anything outside those two folders are refused.
- **The screen stays private by default.** A screenshot is sent only when the question is about the
  screen, or after an allowed desktop action so the model can see the result.
- **Input goes where you expect.** The overlay hides itself before it types or clicks, so input reaches
  your focused window and never the overlay.
- **The API key never touches disk.** It is read from an environment variable whose name you choose.
- **Errors are readable.** A reply that can't be drawn shows *Couldn't draw that answer* with a Retry
  button, never raw code.

## Install

```sh
cargo install --git https://github.com/maxmaster55/weaver-overlay
```

Or from a clone: `cargo build --release` (the binary is `target/release/weaver-overlay`).

Requirements:

- Linux with X11, or a Wayland compositor with wlr-layer-shell (see [Where it runs](#where-it-runs))
- A recent stable Rust toolchain
- `libxkbcommon` (loaded at runtime)
- The **Inter** font (`Inter-{Regular,Medium,SemiBold}.ttf`, e.g. in `~/.local/share/fonts`). The
  overlay refuses to start without it rather than draw OpenUI in another font.
- An API key for an OpenAI-compatible chat endpoint. Use a vision model if you want it to read the screen.
- On Wayland, PC actions need `wtype` or `ydotool`, plus `wl-copy`, on `PATH`. `open_url` uses `xdg-open`.

## Run

```sh
export NEBIUS_API_KEY=...        # or point WEAVER_OVERLAY_KEY_VAR at your own variable
weaver-overlay daemon            # keep it running; on X11 it grabs Super+A
weaver-overlay ask "what's the weather in Cairo?"   # or press the hotkey
```

On X11 the daemon grabs `Super+a` (change with `--hotkey`) and also the Copilot key
(`Shift+Super+F23`) when present. **Wayland has no global hotkeys**, so bind `weaver-overlay ask` in your
compositor:

```
# sway (~/.config/sway/config)
bindsym $mod+a exec weaver-overlay ask
# Hyprland (~/.config/hypr/hyprland.conf)
bind = SUPER, A, exec, weaver-overlay ask
# niri (~/.config/niri/config.kdl, inside binds { })
Mod+A { spawn "weaver-overlay" "ask"; }
```

On KDE Plasma, add a command shortcut for `weaver-overlay ask` and start the daemon with
`weaver-overlay daemon --capture-cmd 'spectacle -b -n -f -o {out}'`.

Try it without a key: `weaver-overlay daemon --canned-reply examples/weather.oui` replays a reply file
instead of calling a model.

| Command | What it does |
|---|---|
| `daemon [--backend x11\|wayland] [--hotkey Super+a] [--capture-cmd CMD] [--canned-reply FILE]` | Run the overlay |
| `ask [QUESTION]` | Ask the running daemon. With no question it opens the prompt |
| `permissions [--reset] [--revoke KIND]` | List or forget "Always allow" choices |
| `dismiss`, `quit` | Hide the card, or stop the daemon |
| `check` | Check that the backend can draw, take input and capture |
| `prompt` | Print the system prompt |
| `render --screenshot shot.png --reply r.oui --out frames/ [--card prompt\|permit\|error]` | Play a reply (or one of the overlay's own cards) over a screenshot, without a display |

## Configuration

Set with environment variables (read in [`src/model.rs`](src/model.rs)). Any OpenAI-compatible
`/chat/completions` endpoint works.

| Variable | Default | Meaning |
|---|---|---|
| `WEAVER_OVERLAY_BASE_URL` | `https://api.studio.nebius.com/v1` | Base URL of the OpenAI-compatible API |
| `WEAVER_OVERLAY_MODEL` | `Qwen/Qwen2.5-VL-72B-Instruct` | Model name |
| `WEAVER_OVERLAY_KEY_VAR` | `NEBIUS_API_KEY` | **Name** of the variable that holds the API key, so the key stays out of config files and process lists |
| *(the variable named above)* | none | The API key itself. If it is missing, the error names the variable |
| `XDG_CONFIG_HOME` | `~/.config` | Where `weaver-overlay/always-allow` is stored |

Example for OpenAI:

```sh
export OPENAI_API_KEY=...
export WEAVER_OVERLAY_BASE_URL=https://api.openai.com/v1
export WEAVER_OVERLAY_MODEL=gpt-4o
export WEAVER_OVERLAY_KEY_VAR=OPENAI_API_KEY
```

## Example questions

- "What's the weather in Cairo?" (a forecast card with a table and chart)
- "Which folders take the most space in my home directory?" (runs `du` after you allow it, then a table)
- "What's this error?" (with the error on screen; the question is about the screen, so it takes a screenshot)
- "Where do I click to change the display scale?" (draws highlights and arrows on the screen itself)
- "Plan a weekend in Alexandria"
- "Draft a polite reply to this" (with text selected; the selection rides along)
- "Save these notes to ~/notes/meeting.md" (one permission card for the file write)

## How it works

```
 Super+A / `weaver-overlay ask`
            │
            ▼
   weaver-overlay daemon ──(question, selection, screenshot only if needed)──▶ OpenAI-compatible model
            ▲                                                                        │
            │                                                     streams OpenUI Lang (.oui)
            │                                                                        ▼
            │                                    openui-lang parses + evaluates ──▶ openui-native draws the card
            │                                                                        │
            │                                                     tool call (Mutation), e.g. run_command
            │                                                                        ▼
            └──── result goes back to the model ◀── exec ◀── Allow? ◀── permission card
```

- The card draws everything openui-native supports: cards, text, callouts, steps, buttons, forms,
  tables, charts, tabs and more. Unknown components show a visible `unsupported: <Name>` note.
- The card's width fits its content: 440 px for simple answers, up to 55% of the screen for dashboards.
- `Highlight`, `Arrow` and `Step` anchors are drawn on the screen itself, pointing at what the answer
  talks about.
- Replies are evaluated by openui-lang, so `$state`, expressions and forms work as they do in OpenUI.
- The agent calls tools through OpenUI `Mutation`s. The daemon is one explicit state machine
  ([`src/machine.rs`](src/machine.rs)), covered by unit tests.

## Where it runs

| Desktop | Status | Notes |
|---|---|---|
| X11 (any WM) | ✅ verified live (Cinnamon) | built-in hotkey `Super+a`; also the Copilot key when present |
| sway | ✅ verified live (nested) | wlr-layer-shell + wlr-screencopy |
| Hyprland | expected to work, untested | wlr-layer-shell + wlr-screencopy |
| niri | expected to work, untested | wlr-layer-shell + wlr-screencopy |
| KDE Plasma (Wayland) | expected to work with `--capture-cmd`, untested | has layer-shell but no wlr-screencopy |
| GNOME (Wayland) | ❌ unsupported | Mutter has no wlr-layer-shell; the daemon exits with an error. Use an X11 session. |

## Limitations

- Linux only. GNOME on Wayland is not supported.
- Answer quality depends on the model. A small model may write OpenUI Lang the overlay can't draw; you
  get the Retry card.
- Reading the screen needs a vision model.
- On Wayland, typing and clicking need `wtype` or `ydotool`.
- Selected text is read best-effort (X11 PRIMARY or `wl-paste --primary`).

## Develop

```sh
cargo test
cargo clippy --all-targets -- -D warnings
scripts/live-x11.sh      # on a real X11 session
scripts/live-sway.sh     # nested sway on X11

# regenerate the README images as PNG frames, no display needed
weaver-overlay render --screenshot bg.png --reply examples/weather.oui --out frames/ \
  --question "What's the weather in Cairo?"
echo 'df -h /home' > cmd.txt
weaver-overlay render --screenshot bg.png --reply cmd.txt --out permit/ --card permit
```

The renderer crates are pinned by git revision in `Cargo.toml`. Design notes are in
[NOTES.md](NOTES.md).

## Built on openui-weaver

The cards are drawn by [**openui-weaver**](https://github.com/maxmaster55/openui-weaver), a native Rust
renderer for OpenUI Lang. Its `openui-lang` crate parses and evaluates replies, and `openui-native` draws
them. This repo is the desktop agent built on top of it.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT) at
your option.
