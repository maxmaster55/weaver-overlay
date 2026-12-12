//! weaver-overlay: a generative-UI assistant drawn over the Linux desktop.
//!
//! A hotkey (X11) or `weaver-overlay ask` (bound in the compositor on
//! Wayland) captures the screen, sends it with a question to a vision model,
//! and draws the streamed reply, written in OpenUI Lang, as OpenUI components
//! on a transparent overlay that only takes the pointer where it draws a card.

pub mod actions;
pub mod anchors;
pub mod backend;
pub mod ball;
pub mod daemon;
pub mod exec;
pub mod headless;
pub mod library;
pub mod machine;
pub mod model;
pub mod permissions;
pub mod source;
pub mod view;
