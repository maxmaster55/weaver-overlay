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

## 2026-12-10: OpenUI components in OpenUI's look, not weaver_ui

Max's call: the overlay draws OpenUI, not the weaver_ui design (no catalog,
no Rune theme, no pen-trace borders). What changed:

- **Replies are OpenUI Lang.** `lang.rs` evaluates openui-lang's front end
  (`preprocess`, `tokenize_spanned`, `split`/`auto_close`, `parse_expression`)
  into `openui::Element` trees, shaped like lang-core's `ElementNode`.
  openui-lang has no evaluator yet, so this is a small one. It handles
  literals, references, components and `@ToAssistant`, and rejects
  `$state`, queries and arithmetic loudly. Missing `root` falls back to the
  first `Card`.
- **Streaming.** `UiSource::push` re-parses the text so far with the
  auto-closer and yields a tree only when it changed. Unparseable prefixes
  yield nothing. `finish` parses strictly, so a cut-off reply is an error.
- **One component table.** `library.rs` lists each component's positional
  params, its prompt signature, and whether it is panel or anchor. The parser,
  the panel and the model prompt all read it, so they can't drift.
- **Panel.** `panel.rs` lays out Card, CardHeader, TextContent, Callout,
  Steps, Buttons, Button, Input and Stack with react-ui's dark tokens and
  Inter. Text wraps with real glyph advances from skrifa (`text.rs`). Any
  other component draws a visible `unsupported: <Name>`.
  - Enum props: a value still streaming (`"seco"`) draws as the default; an
    invalid value in a finished element is an error.
- **Anchors.** Drawn in the accent, with no glow. A Highlight closes in onto
  its box, an Arrow traces from its tail, and a Step pops in. These are
  progress, so they use a critically damped 750 ms spring. UI moves (panel
  height) use a 300 ms spring with a little bounce; fades take 200 ms.
- **Buttons.** `panel::Action::Send` for `@ToAssistant(msg)`, or for the
  label when there is no action (OpenUI's default). The daemon turns it into
  the next user turn.
- **Deps.** weaver-genui is gone; weave-motion stays for springs.
  - The crate opts out of the workspace's `unsafe_code = "forbid"`, because
    the Wayland backend mmaps shm and calls libxkbcommon. The clippy denies
    are kept.

Known gaps:
- The panel is a stand-in. Tables, charts, forms and tabs show
  `unsupported`.
- Accent `#155dfc` is Max's pick. OpenUI's own dark accent token is a
  near-white oklch.
- Hyprland, niri and KDE are untested live.
