//! Live XTest/clipboard check for a nested display (Xephyr). Not a unit test.
//!
//!   DISPLAY=:5 cargo run -p weaver-overlay --example pc-check

use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use weaver_overlay::actions::{MouseButton, PcAction};
use weaver_overlay::backend::x11::X11;
use weaver_overlay::backend::{Backend, Control};

fn main() {
    let mut x = X11::open(None).expect("X11");
    x.act(&PcAction::Paste {
        text: "weaver-overlay-probe".into(),
        terminal: false,
    })
    .expect("paste_text");

    let mut child = Command::new("xclip")
        .args(["-selection", "clipboard", "-o"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("xclip");
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(2) {
        let _ = x.dispatch();
        if child.try_wait().ok().flatten().is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let out = child.wait_with_output().expect("xclip wait");
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        text.trim(),
        "weaver-overlay-probe",
        "clipboard={text:?} err={}",
        String::from_utf8_lossy(&out.stderr)
    );

    x.act(&PcAction::Click {
        x: 200,
        y: 100,
        button: MouseButton::Left,
        double: false,
    })
    .expect("click");
    x.act(&PcAction::Keys("a".into())).expect("press_keys");
    println!("ok clipboard+xtest");
}
