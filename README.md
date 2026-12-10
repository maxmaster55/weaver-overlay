# weaver-overlay

**Press Super+A and ask anything.** weaver-overlay is a desktop agent for Linux.
It answers with live, native [OpenUI](https://github.com/thesysdev/openui) cards
drawn over your desktop, and the cards stream in as the model writes them.

- **Ask anything.** Explain something, draft text, design a UI, convert units,
  check the weather or the news. The answer is a card built for it (forecast,
  table, chart, steps, form), not a wall of text.
- **It does things.** The agent can fetch live data, run commands, write files,
  and control the PC: paste text, press keys, click, scroll, open URLs.
  **Every action waits for your OK on a permission card.**
- **The screen stays private unless you ask.** A screenshot goes to the model
  only when your question is about the screen ("what's this error?", "where do I
  click?") or during a task you allowed to drive the desktop.
- **X11 and Wayland.** It runs on any X11 window manager and on wlr-layer-shell
  compositors (sway, Hyprland, niri). See the table below.

> 🎬 **Demo video:** _coming soon_

The cards are drawn by [**openui-weaver**](https://github.com/maxmaster55/openui-weaver),
a native Rust renderer for OpenUI Lang. Its `openui-lang` crate parses and
evaluates replies, and `openui-native` draws them. This repo is the desktop
agent built on top of it.

## Requirements

- Linux with X11, or a Wayland compositor with wlr-layer-shell (see below)
- A recent stable Rust toolchain to build
- `libxkbcommon` (loaded at runtime)
- The **Inter** font (`Inter-{Regular,Medium,SemiBold}.ttf`, for example in
  `~/.local/share/fonts`). The overlay refuses to start without it rather than
  draw OpenUI in another font.
- An API key for any **OpenAI-compatible** chat endpoint. Use a vision model if
  you want it to read the screen.
- On Wayland, PC actions need `wtype` or `ydotool`, plus `wl-copy`, on `PATH`.
  `open_url` uses `xdg-open`.

## Install

```sh
cargo install --git https://github.com/maxmaster55/weaver-overlay
```

Or from a clone: `cargo build --release` (the binary lands in `target/release/weaver-overlay`).

## Run

```sh
export NEBIUS_API_KEY=...              # or point WEAVER_OVERLAY_KEY_VAR at your own variable
weaver-overlay daemon                  # X11: grabs Super+A
weaver-overlay ask "what's the weather in Cairo?"   # or press the hotkey / your compositor bind
```

Other subcommands:

| Command | What it does |
|---|---|
| `daemon [--backend x11\|wayland] [--hotkey Super+a] [--capture-cmd CMD] [--canned-reply FILE]` | Run the overlay |
| `ask [QUESTION]` | Ask the running daemon. With no question it opens the prompt |
| `dismiss`, `quit` | Hide the card, or stop the daemon |
| `check` | Check that the backend can draw, take input and capture |
| `prompt` | Print the system prompt |
| `render --screenshot shot.png --reply r.oui --out frames/` | Play a reply over a screenshot without a display |

`--canned-reply examples/weather.oui` replays a reply file instead of calling
a model, so you can try it without a key.

## Configuration

Everything is set with environment variables. Any OpenAI-compatible
`/chat/completions` endpoint works (OpenAI, Groq, OpenRouter, Nebius, a local
llama.cpp or vLLM server, and so on).

| Variable | Default | Meaning |
|---|---|---|
| `WEAVER_OVERLAY_BASE_URL` | `https://api.studio.nebius.com/v1` | Base URL of the OpenAI-compatible API |
| `WEAVER_OVERLAY_MODEL` | `Qwen/Qwen2.5-VL-72B-Instruct` | Model name |
| `WEAVER_OVERLAY_KEY_VAR` | `NEBIUS_API_KEY` | **Name** of the variable that holds the key. This keeps the key itself out of config files and process lists |

Example for OpenAI:

```sh
export OPENAI_API_KEY=...
export WEAVER_OVERLAY_BASE_URL=https://api.openai.com/v1
export WEAVER_OVERLAY_MODEL=gpt-4o
export WEAVER_OVERLAY_KEY_VAR=OPENAI_API_KEY
```

## Safety

The permission card offers Allow once, Allow for this task, **Always allow** (that kind of action, e.g. commands; saved in `~/.config/weaver-overlay/always-allow`, forget with `weaver-overlay permissions --reset`), or Deny.


- **One permission card per action.** Before the agent runs a command, writes a
  file, types, clicks or opens a URL, a card shows exactly what it will do.
  Your choices are *Allow once*, *Allow for this task* or *Deny*. Enter allows
  once.
- **Esc or Deny stops it.** Escape denies the pending action and stops a
  running task.
- **15-step cap.** A task can take at most 15 actions, then it stops and says so.
- **`write_file` is limited to `$HOME` and `/tmp`.** Paths are expanded and
  checked first. `..` escapes, relative paths and anything outside those two
  roots are refused.
- **The screen is sent only when needed.** A screenshot goes with a question
  only when the question is about the screen, or after an allowed desktop
  action so the model can see what happened. `look_at_screen` is read-only.
- The overlay hides itself before it types or clicks, so input goes to your
  focused window and never back into the overlay.
- The API key is read from an environment variable and never written anywhere.

## Where it runs

| Desktop | Status | Notes |
|---|---|---|
| X11 (any WM) | ✅ verified live (Cinnamon) | built-in hotkey `Super+a` (`--hotkey`); also grabs the Copilot key (`Shift+Super+F23`) when present |
| sway | ✅ verified live (nested) | wlr-layer-shell + wlr-screencopy |
| Hyprland | expected to work, untested | wlr-layer-shell + wlr-screencopy |
| niri | expected to work, untested | wlr-layer-shell + wlr-screencopy |
| KDE Plasma (Wayland) | expected to work with `--capture-cmd`, untested | has layer-shell but no wlr-screencopy |
| GNOME (Wayland) | ❌ unsupported | Mutter has no wlr-layer-shell; the daemon exits with an error. Use an X11 session. |

Wayland has no global hotkeys, so bind `weaver-overlay ask` in your compositor:

```
# sway (~/.config/sway/config)
bindsym $mod+a exec weaver-overlay ask
# Hyprland (~/.config/hypr/hyprland.conf)
bind = SUPER, A, exec, weaver-overlay ask
# niri (~/.config/niri/config.kdl, inside binds { })
Mod+A { spawn "weaver-overlay" "ask"; }
```

On KDE Plasma, add a command shortcut for `weaver-overlay ask` and start the
daemon with `weaver-overlay daemon --capture-cmd 'spectacle -b -n -f -o {out}'`.

## What the card can draw

Everything openui-native draws: cards, text, callouts, steps, buttons, forms,
tables, charts, tabs and more. Replies are evaluated by openui-lang, so
`$state`, expressions and forms work as they do in OpenUI. `Highlight`, `Arrow`
and `Step` anchors are drawn on the screen itself, pointing at what the answer
talks about. Unknown components show a visible `unsupported: <Name>` note.

The agent calls tools through OpenUI `Mutation`s: `run_command`, `write_file`,
`paste_text`, `press_keys`, `click`, `scroll`, `open_url` and `look_at_screen`.

## Develop

```sh
cargo test
cargo clippy --all-targets -- -D warnings
scripts/live-x11.sh      # on a real X11 session
scripts/live-sway.sh     # nested sway on X11
```

The renderer crates are pinned by git revision in `Cargo.toml`. Design notes
are in [NOTES.md](NOTES.md).

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.
