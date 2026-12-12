//! Display backends. The daemon only talks to [`Backend`]; `x11` and
//! `wayland` each implement it fully (surface, input region, frames, screen
//! capture, trigger).

use std::os::fd::BorrowedFd;

use resvg::tiny_skia::Pixmap;

use crate::actions::PcAction;
use crate::anchors::Rect;
use crate::machine::{Key, Keyboard};

pub mod wayland;
pub mod x11;

/// Something the user did to the overlay (or the global hotkey).
#[derive(Clone, Debug, PartialEq)]
pub enum Input {
    Key(Key),
    /// Primary button on the overlay, in screen pixels.
    Press {
        x: f64,
        y: f64,
    },
    /// Mouse wheel over the overlay, in pixels (down is positive).
    Scroll {
        dy: f64,
    },
    /// The backend's own global hotkey (X11 only).
    Hotkey,
}

/// What a backend can cheaply tell about the desktop, in screen pixels.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Desktop {
    /// Mapped top-level windows.
    pub windows: Vec<Rect>,
    pub pointer: Option<(f64, f64)>,
    pub active: Option<Rect>,
}

/// How the overlay gets triggered on this backend.
#[derive(Clone, Debug, PartialEq)]
pub enum Trigger {
    /// The backend grabbed this global key itself.
    Hotkey(String),
    /// No global grabs exist (Wayland): bind `weaver-overlay ask` in the
    /// compositor.
    External,
}

/// Input the overlay injects into the desktop. Implemented per backend so
/// the state machine stays pure.
pub trait Control {
    /// Hide is the caller's job: this types into whatever currently has focus.
    fn act(&mut self, action: &PcAction) -> Result<(), String>;
    /// The PRIMARY selection (X11) or `wl-paste --primary`, best-effort.
    fn selected_text(&mut self) -> Option<String>;
}

pub trait Backend: Control {
    fn name(&self) -> &'static str;
    /// Screen size in pixels; overlay frames and captures are this size.
    fn size(&self) -> (u32, u32);
    fn trigger(&self) -> Trigger;
    /// The fd to poll for display events.
    fn fd(&self) -> BorrowedFd<'_>;
    /// Send everything queued and get ready to sleep on [`Backend::fd`].
    fn flush(&mut self) -> Result<(), String>;
    /// Handle whatever arrived without blocking.
    fn dispatch(&mut self) -> Result<Vec<Input>, String>;
    /// Put the overlay on screen, taking the keyboard as asked.
    fn show(&mut self, keyboard: Keyboard) -> Result<(), String>;
    /// Take the overlay off screen. Returns once the display server has
    /// processed it, so a following capture doesn't see the overlay.
    fn hide(&mut self) -> Result<(), String>;
    /// Show `frame` (premultiplied RGBA, screen sized). Only `damage`
    /// changed since the last frame; only `input` takes the pointer.
    fn present(&mut self, frame: &Pixmap, damage: Rect, input: &[Rect]) -> Result<(), String>;
    /// Cheap facts about the desktop for placing the ball (never a capture).
    /// Backends that can't know (Wayland) say nothing.
    fn desktop(&mut self) -> Desktop {
        Desktop::default()
    }
    /// The whole screen as it looks now.
    fn capture(&mut self) -> Result<Pixmap, String>;
}

/// Which backend to run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Kind {
    X11,
    Wayland,
}

impl Kind {
    /// Wayland when `WAYLAND_DISPLAY` is set, else X11 when `DISPLAY` is.
    /// Xwayland sets both, and there the native protocol is the one that
    /// can stack above everything.
    pub fn detect(wayland_display: Option<&str>, display: Option<&str>) -> Result<Kind, String> {
        let set = |v: Option<&str>| v.is_some_and(|v| !v.is_empty());
        if set(wayland_display) {
            Ok(Kind::Wayland)
        } else if set(display) {
            Ok(Kind::X11)
        } else {
            Err("no display: neither WAYLAND_DISPLAY nor DISPLAY is set (run inside your desktop session, \
                 or pass --backend with the matching variable exported)"
                .into())
        }
    }
}

/// Start the chosen backend; errors say what is missing. With
/// `external_capture` the daemon captures through a command instead, so a
/// compositor without wlr-screencopy is acceptable.
pub fn open(
    kind: Kind,
    hotkey: Option<&str>,
    external_capture: bool,
) -> Result<Box<dyn Backend>, String> {
    match kind {
        Kind::X11 => Ok(Box::new(x11::X11::open(hotkey)?)),
        Kind::Wayland => Ok(Box::new(wayland::Wayland::open(external_capture)?)),
    }
}

/// After hiding, how long to let the compositor repaint before the screen is
/// read. A guess at one or two frames; waiting for a frame callback needs a
/// mapped surface, and the overlay's is gone by then.
pub const REPAINT_WAIT: std::time::Duration = std::time::Duration::from_millis(60);

/// Run `cmd` (with `{out}` replaced by a temp PNG path) and read the PNG it
/// wrote: the capture path for compositors without wlr-screencopy.
pub fn capture_with(cmd: &str) -> Result<Pixmap, String> {
    if !cmd.contains("{out}") {
        return Err(format!(
            "--capture-cmd `{cmd}` must contain {{out}}, the PNG path to write"
        ));
    }
    // The user's runtime dir is private; elsewhere the file must be new, so
    // a link another user planted at the name fails instead of being written through.
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map_or_else(std::env::temp_dir, std::path::PathBuf::from);
    let out = dir.join(format!("weaver-overlay-capture-{}.png", std::process::id()));
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&out)
        .map_err(|e| format!("capture file {}: {e}", out.display()))?;
    let shot = run_capture(cmd, &out);
    if let Err(e) = std::fs::remove_file(&out) {
        eprintln!("weaver-overlay: removing {}: {e}", out.display());
    }
    shot
}

fn run_capture(cmd: &str, out: &std::path::Path) -> Result<Pixmap, String> {
    let full = cmd.replace("{out}", &out.display().to_string());
    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg(&full)
        .status()
        .map_err(|e| format!("capture command `{full}`: {e}"))?;
    if !status.success() {
        return Err(format!("capture command `{full}` failed: {status}"));
    }
    Pixmap::load_png(out).map_err(|e| format!("capture command `{full}` wrote no readable PNG: {e}"))
}

/// Premultiplied RGBA (tiny-skia) to premultiplied BGRA (X11 ARGB32 and
/// Wayland ARGB8888 are both BGRA in memory on little-endian machines).
pub fn rgba_to_bgra(src: &[u8], dst: &mut [u8]) {
    for (s, d) in src
        .as_chunks::<4>()
        .0
        .iter()
        .zip(dst.as_chunks_mut::<4>().0.iter_mut())
    {
        d[0] = s[2];
        d[1] = s[1];
        d[2] = s[0];
        d[3] = s[3];
    }
}

/// Which way up a screen image's rows come.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Rows {
    TopDown,
    BottomUp,
}

/// An opaque BGRX/BGRA screen image to an RGBA pixmap.
pub fn bgrx_to_pixmap(src: &[u8], width: u32, height: u32, stride: usize, rows: Rows) -> Result<Pixmap, String> {
    to_pixmap(src, width, height, stride, [2, 1, 0], rows)
}

/// Like [`bgrx_to_pixmap`] for R,G,B,X byte order (wl_shm XBGR8888).
pub fn rgbx_to_pixmap(src: &[u8], width: u32, height: u32, stride: usize, rows: Rows) -> Result<Pixmap, String> {
    to_pixmap(src, width, height, stride, [0, 1, 2], rows)
}

/// Copy opaque 32-bit rows into a pixmap; `order[i]` is the source byte of
/// channel i (R, G, B). Bottom-up rows are flipped in the same pass.
fn to_pixmap(src: &[u8], width: u32, height: u32, stride: usize, order: [usize; 3], rows: Rows) -> Result<Pixmap, String> {
    let mut px = Pixmap::new(width, height).ok_or("the screen has zero size")?;
    let row = width as usize * 4;
    if src.len() < stride * (height as usize - 1) + row {
        return Err(format!(
            "screen image is {} bytes, expected {}x{} at stride {stride}",
            src.len(),
            width,
            height
        ));
    }
    let dst = px.data_mut();
    for y in 0..height as usize {
        let from = match rows {
            Rows::TopDown => y,
            Rows::BottomUp => height as usize - 1 - y,
        };
        let s = &src[from * stride..from * stride + row];
        let d = &mut dst[y * row..(y + 1) * row];
        for (s, d) in s
            .as_chunks::<4>()
            .0
            .iter()
            .zip(d.as_chunks_mut::<4>().0.iter_mut())
        {
            d[0] = s[order[0]];
            d[1] = s[order[1]];
            d[2] = s[order[2]];
            d[3] = 255;
        }
    }
    Ok(px)
}

/// `damage` clamped to the screen, in whole pixels: (x, y, w, h).
pub fn clamp_damage(damage: Rect, width: u32, height: u32) -> Option<(u32, u32, u32, u32)> {
    let x0 = damage.x.floor().max(0.0) as u32;
    let y0 = damage.y.floor().max(0.0) as u32;
    let x1 = (damage.right().ceil().max(0.0) as u32).min(width);
    let y1 = (damage.bottom().ceil().max(0.0) as u32).min(height);
    (x1 > x0 && y1 > y0).then(|| (x0, y0, x1 - x0, y1 - y0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_byte_orders_become_rgba() {
        let bgrx = bgrx_to_pixmap(&[30, 20, 10, 0], 1, 1, 4, Rows::TopDown).unwrap();
        let rgbx = rgbx_to_pixmap(&[10, 20, 30, 0], 1, 1, 4, Rows::TopDown).unwrap();
        assert_eq!(bgrx.data(), &[10, 20, 30, 255]);
        assert_eq!(rgbx.data(), bgrx.data());
    }

    #[test]
    fn bottom_up_rows_are_flipped() {
        let px = rgbx_to_pixmap(&[1, 2, 3, 0, 4, 5, 6, 0], 1, 2, 4, Rows::BottomUp).unwrap();
        assert_eq!(px.data(), &[4, 5, 6, 255, 1, 2, 3, 255]);
    }

    #[test]
    fn detect_prefers_wayland_and_fails_without_display() {
        assert_eq!(
            Kind::detect(Some("wayland-1"), Some(":0")),
            Ok(Kind::Wayland)
        );
        assert_eq!(Kind::detect(None, Some(":0")), Ok(Kind::X11));
        assert_eq!(Kind::detect(Some(""), Some(":0")), Ok(Kind::X11));
        assert!(Kind::detect(None, None).unwrap_err().contains("no display"));
    }

    #[test]
    fn pixel_conversions() {
        let mut out = [0u8; 4];
        rgba_to_bgra(&[1, 2, 3, 4], &mut out);
        assert_eq!(out, [3, 2, 1, 4]);
        // 2x1 image at stride 12 (one padding pixel per row).
        let px = bgrx_to_pixmap(&[10, 20, 30, 0, 11, 21, 31, 0, 9, 9, 9, 9], 2, 1, 12, Rows::TopDown).unwrap();
        assert_eq!(&px.data()[..8], &[30, 20, 10, 255, 31, 21, 11, 255]);
        assert!(bgrx_to_pixmap(&[0; 4], 2, 1, 8, Rows::TopDown).is_err());
    }

    #[test]
    fn damage_is_clamped() {
        let r = Rect {
            x: -10.0,
            y: 5.5,
            w: 50.0,
            h: 2000.0,
        };
        assert_eq!(clamp_damage(r, 100, 100), Some((0, 5, 40, 95)));
        assert_eq!(
            clamp_damage(
                Rect {
                    x: 200.0,
                    y: 0.0,
                    w: 5.0,
                    h: 5.0
                },
                100,
                100
            ),
            None
        );
    }
}
