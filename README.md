# weaver-overlay

Ask about your screen, get an answer drawn on top of it. A hotkey captures the
screen and sends it to a vision model. The model answers in
[OpenUI Lang](https://github.com/thesysdev/openui) (the spec is
`spec/language.md` in that repo), and the overlay draws the reply
as it streams in:

- the OpenUI components go in a floating card, in OpenUI's dark look (Inter,
  accent `#155dfc`);
- `Highlight`, `Arrow` and `Step` anchors are drawn on the screen itself,
  pointing at what the answer talks about.

The demo GIF is build output and is not committed. Render it over any
screenshot (use a test screen, not your real desktop):

```sh
cargo run --release -p weaver-overlay -- render --screenshot shot.png \
  --reply crates/weaver-overlay/examples/wifi-mint.oui --out target/overlay-frames
ffmpeg -framerate 30 -i target/overlay-frames/frame-%04d.png \
  -vf "split[a][b];[a]palettegen[p];[b][p]paletteuse" crates/weaver-overlay/assets/demo.gif
```

## Run

```sh
export NEBIUS_API_KEY=...          # or WEAVER_OVERLAY_KEY_VAR=NAME_OF_YOUR_VAR
cargo run --release -p weaver-overlay -- daemon
weaver-overlay ask "how do I connect to wifi?"   # or press the hotkey / your bind
```

- The model defaults to `Qwen/Qwen2.5-VL-72B-Instruct` on Nebius. Point it
  elsewhere with `WEAVER_OVERLAY_BASE_URL` and `WEAVER_OVERLAY_MODEL`; any
  OpenAI-compatible endpoint with vision works.
- `--canned-reply examples/wifi-mint.oui` replays a reply file instead of
  calling the model, so no key is needed.
- `weaver-overlay prompt` prints the system prompt.
- `weaver-overlay render --screenshot shot.png --reply r.oui --out frames/`
  plays a reply over a screenshot without a display.

Inter has to be installed (`Inter-{Regular,Medium,SemiBold}.ttf`, for example
in `~/.local/share/fonts`). The overlay won't start without it rather than draw
OpenUI in another font.

## Where it runs

| Desktop | Status | Notes |
|---|---|---|
| X11 (any WM) | ✅ verified live (Cinnamon) | built-in hotkey `Super+a` (`--hotkey`); also grabs the Copilot key (`Shift+Super+F23`) when present |
| sway | ✅ verified live (nested) | wlr-layer-shell + wlr-screencopy |
| Hyprland | expected to work, untested | wlr-layer-shell + wlr-screencopy |
| niri | expected to work, untested | wlr-layer-shell + wlr-screencopy |
| KDE Plasma (Wayland) | expected to work with `--capture-cmd`, untested | has layer-shell but no wlr-screencopy |
| GNOME (Wayland) | ❌ **unsupported** | Mutter has no wlr-layer-shell; the daemon exits with an error saying so. Use an X11 session. |

Wayland has no global hotkeys, so bind `weaver-overlay ask` in your compositor.

**sway** (`~/.config/sway/config`)
```
bindsym $mod+a exec weaver-overlay ask
```

**Hyprland** (`~/.config/hypr/hyprland.conf`)
```
bind = SUPER, A, exec, weaver-overlay ask
```

**niri** (`~/.config/niri/config.kdl`, inside `binds { }`)
```
Mod+A { spawn "weaver-overlay" "ask"; }
```

**KDE Plasma**: System Settings → Shortcuts → Add Command → `weaver-overlay ask`.
Start the daemon with Spectacle doing the capture:
```sh
weaver-overlay daemon --capture-cmd 'spectacle -b -n -f -o {out}'
```

## What the card can draw

The card is an [openui-native](../openui-native/README.md) `Surface`: OpenUI's
components in OpenUI's dark tokens. Replies are parsed and evaluated by
openui-lang, so `$state`, expressions and forms work as in OpenUI.

PC control uses OpenUI `Mutation` tools. A button's `@Run(ref)` (or a task
step named `next`) asks permission first: Allow once, Allow for this task, or
Deny. Enter allows once; Escape denies. The overlay hides before it types or
clicks so input goes to the focused window, never itself. Tools:

- `paste_text {text, terminal?}` — clipboard + Ctrl+V (Ctrl+Shift+V in a terminal)
- `press_keys {keys}` — a chord like `ctrl+s`
- `click {x, y, button?, double?}` — screenshot pixels
- `scroll {x, y, dy}`
- `open_url {url}` — http(s) via `xdg-open`

There is no shell tool. On Wayland, actions need `wtype`/`ydotool`/`wl-copy`
on PATH; otherwise the card shows an error.

| Component | Drawn |
|---|---|
| everything openui-native draws (cards, text, callouts, steps, buttons, forms, tables, charts, tabs, …; see its coverage table) | ✅ in the card |
| Highlight, Arrow, Step | ✅ on the screen, not in the card |
| anything else | an `unsupported: <Name>` note in the card |

- Buttons run their action plan in the runtime. `@ToAssistant("…")` (or no
  action: the label is sent, as in OpenUI) becomes the next user turn, with a
  fresh screenshot. `@Run` of a PC `Mutation` shows the permission card, then
  runs the action if you allow it. A plan that ends in any other event
  (`@OpenUrl`, …) shows an error; `@Set` and other state changes just update
  the card.

## How a reply streams

Model tokens arrive on their own thread and are queued, not parsed. Once per
frame `UiSource` feeds what arrived to one `openui_lang` `StreamParser`, which
re-parses only the statements still being written, and the card is updated
with the result (user input and running springs survive). When the model
finishes, `UiSource::finish` parses strictly: a cut-off reply or a parse issue
other than an unknown component is an error card.

The card's raster is cached by openui-native and re-rendered only when it
changed; each frame only the screen area that changed is cleared and redrawn,
and only that damage is sent to X11 or Wayland.

## Develop

```sh
cargo test -p weaver-overlay
cargo clippy --workspace --all-targets -- -D warnings
crates/weaver-overlay/scripts/live-x11.sh      # on a real X11 session
crates/weaver-overlay/scripts/live-sway.sh     # nested sway on X11
```
