# weaver-overlay notes

## 2026-12-10: replies through openui-lang + openui-native

The overlay's own reply reader (`lang.rs`, `openui.rs`), its stand-in panel
(`panel.rs`) and `text.rs` are gone:

- **Parsing and evaluation.** `openui-lang` handles both, against
  `library::library()`: openui-native's component table plus the screen
  anchors, rooted at `Card`. That makes `$state`, forms and action plans work
  in replies.
- **Streaming.** `UiSource` only strips the Markdown fence. `finish` fails on
  an incomplete reply and on any parse issue except unknown components. Those
  still draw, as a visible `unsupported: <Name>` note.
- **The panel.** It is an openui-native `Surface` with the anchors hosted out
  (`Surface::hosting`). The prompt, thinking and error cards are OpenUI Lang
  text, so they look like OpenUI too.
- **Buttons.** The runtime runs each button's action plan. A
  `continue_conversation` event becomes `Press::ToAssistant`; any other action
  is a loud error.
- **Anchors.** `anchors::split` reads openui-lang's evaluated `Element`. The
  parser already rejects anchors with non-numeric coordinates.

## Unsafe code

The workspace sets `unsafe_code = "forbid"` and this crate inherits it. Only
`src/backend/wayland.rs` opts out (`#![allow(unsafe_code)]`): it maps the shm
pool and the compositor's keymap fd and calls libxkbcommon. Every `unsafe`
block there carries a `SAFETY:` comment. Nothing else in the crate may use
`unsafe`.

Known gaps:
- Accent `#155dfc` is Max's pick. OpenUI's own dark accent token is a
  near-white oklch.
- Hyprland, niri and KDE are untested live.
