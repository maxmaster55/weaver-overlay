//! X11: an override-redirect ARGB window over the whole screen. Click-through
//! comes from the SHAPE extension's input region; the screen is read with
//! GetImage on the root; the hotkey is a passive grab on the root.

use std::os::fd::{AsFd, BorrowedFd};
use std::time::Duration;

use resvg::tiny_skia::Pixmap;
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::shape::{self, ConnectionExt as _, SK, SO};
use x11rb::protocol::xproto::{
    ClipOrdering, ColormapAlloc, ConfigureWindowAux, ConnectionExt as _, CreateGCAux,
    CreateWindowAux, EventMask, GrabMode, GrabStatus, ImageFormat, Keycode, ModMask, PropMode,
    Rectangle, StackMode, VisualClass, Window, WindowClass,
};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::CURRENT_TIME;

use super::{bgrx_to_pixmap, clamp_damage, rgba_to_bgra, Backend, Input, Rows, Trigger};
use crate::anchors::Rect;
use crate::machine::{Key, Keyboard};

const XK_ESCAPE: u32 = 0xff1b;
const XK_RETURN: u32 = 0xff0d;
const XK_KP_ENTER: u32 = 0xff8d;
const XK_BACKSPACE: u32 = 0xff08;

/// A parsed hotkey like `Super+slash`.
#[derive(Clone, Debug, PartialEq)]
pub struct Hotkey {
    pub mods: ModMask,
    pub keysym: u32,
}

impl Hotkey {
    pub fn parse(spec: &str) -> Result<Hotkey, String> {
        let mut mods = ModMask::from(0u16);
        let parts: Vec<&str> = spec.split('+').map(str::trim).collect();
        let (key, mod_names) = parts.split_last().ok_or("empty hotkey")?;
        for m in mod_names {
            mods |= match m.to_ascii_lowercase().as_str() {
                "super" | "mod4" | "win" => ModMask::M4,
                "ctrl" | "control" => ModMask::CONTROL,
                "alt" | "mod1" => ModMask::M1,
                "shift" => ModMask::SHIFT,
                other => return Err(format!("hotkey `{spec}`: unknown modifier `{other}`")),
            };
        }
        let keysym = match key.to_ascii_lowercase().as_str() {
            "slash" | "/" => 0x2f,
            "space" => 0x20,
            "period" | "." => 0x2e,
            "comma" | "," => 0x2c,
            "semicolon" | ";" => 0x3b,
            "return" | "enter" => XK_RETURN,
            k if k.starts_with('f')
                && k.len() > 1
                && k[1..].parse::<u32>().is_ok_and(|n| (1..=12).contains(&n)) =>
            {
                0xffbe + k[1..].parse::<u32>().expect("checked") - 1
            }
            k if k.chars().count() == 1 && k.is_ascii() => {
                k.chars().next().expect("one char") as u32
            }
            _ => return Err(format!("hotkey `{spec}`: unknown key `{key}`")),
        };
        Ok(Hotkey { mods, keysym })
    }
}

/// Keysym to overlay key. Latin-1 keysyms are their code point.
pub fn key_of(keysym: u32) -> Option<Key> {
    match keysym {
        XK_ESCAPE => Some(Key::Escape),
        XK_RETURN | XK_KP_ENTER => Some(Key::Enter),
        XK_BACKSPACE => Some(Key::Backspace),
        0x20..=0x7e | 0xa0..=0xff => char::from_u32(keysym).map(Key::Char),
        // Unicode keysyms (0x01000000 + code point).
        0x0100_0100..=0x0110_ffff => char::from_u32(keysym - 0x0100_0000).map(Key::Char),
        _ => None,
    }
}

pub struct X11 {
    conn: RustConnection,
    root: Window,
    win: Window,
    gc: u32,
    width: u32,
    height: u32,
    min_keycode: Keycode,
    per_keycode: usize,
    keysyms: Vec<u32>,
    hotkey: Option<(Keycode, ModMask, String)>,
    escape: Keycode,
    mapped: bool,
    grabbed_keyboard: bool,
    max_request: usize,
}

fn err(what: &str) -> impl Fn(String) -> String + '_ {
    move |e| format!("X11: {what}: {e}")
}

/// Lock and NumLock change the modifier state; a passive grab must list each
/// combination or the hotkey dies when NumLock is on.
fn lock_variants(mods: ModMask) -> [ModMask; 4] {
    [
        mods,
        mods | ModMask::LOCK,
        mods | ModMask::M2,
        mods | ModMask::LOCK | ModMask::M2,
    ]
}

impl X11 {
    /// Open the overlay window; with `hotkey`, also grab it globally
    /// (`snap`/`check` pass none so they can run next to a daemon).
    pub fn open(hotkey: Option<&str>) -> Result<X11, String> {
        let hotkey_spec = hotkey.map(Hotkey::parse).transpose()?;
        let (conn, screen_num) = x11rb::connect(None).map_err(|e| {
            format!(
                "X11: cannot connect to DISPLAY={:?}: {e}",
                std::env::var("DISPLAY").ok()
            )
        })?;
        if conn
            .extension_information(shape::X11_EXTENSION_NAME)
            .map_err(|e| err("query SHAPE")(e.to_string()))?
            .is_none()
        {
            return Err(
                "X11: the SHAPE extension is missing, so the overlay can't be click-through".into(),
            );
        }
        let screen = &conn.setup().roots[screen_num];
        let (root, width, height) = (
            screen.root,
            screen.width_in_pixels as u32,
            screen.height_in_pixels as u32,
        );
        let visual = screen
            .allowed_depths
            .iter()
            .filter(|d| d.depth == 32)
            .flat_map(|d| d.visuals.iter())
            .find(|v| v.class == VisualClass::TRUE_COLOR)
            .ok_or("X11: no 32-bit TrueColor visual, so the overlay can't be transparent")?
            .visual_id;
        // Without a compositing manager an ARGB window is drawn opaque black.
        let cm = conn
            .intern_atom(false, format!("_NET_WM_CM_S{screen_num}").as_bytes())
            .map_err(|e| err("intern atom")(e.to_string()))?
            .reply()
            .map_err(|e| err("intern atom")(e.to_string()))?
            .atom;
        let owner = conn
            .get_selection_owner(cm)
            .map_err(|e| err("query compositor")(e.to_string()))?
            .reply()
            .map_err(|e| err("query compositor")(e.to_string()))?
            .owner;
        if owner == x11rb::NONE {
            return Err("X11: no compositing manager is running, so a transparent overlay would cover the screen \
                        in black (enable compositing in your window manager, or run picom)"
                .into());
        }

        let cmap = conn.generate_id().map_err(|e| err("id")(e.to_string()))?;
        conn.create_colormap(ColormapAlloc::NONE, cmap, root, visual)
            .map_err(|e| err("colormap")(e.to_string()))?;
        let win = conn.generate_id().map_err(|e| err("id")(e.to_string()))?;
        conn.create_window(
            32,
            win,
            root,
            0,
            0,
            width as u16,
            height as u16,
            0,
            WindowClass::INPUT_OUTPUT,
            visual,
            &CreateWindowAux::new()
                .background_pixel(0)
                .border_pixel(0)
                .colormap(cmap)
                .override_redirect(1)
                .event_mask(EventMask::BUTTON_PRESS | EventMask::KEY_PRESS),
        )
        .map_err(|e| err("create window")(e.to_string()))?;
        conn.change_property8(
            PropMode::REPLACE,
            win,
            x11rb::protocol::xproto::AtomEnum::WM_NAME,
            x11rb::protocol::xproto::AtomEnum::STRING,
            b"weaver-overlay",
        )
        .map_err(|e| err("name window")(e.to_string()))?;
        conn.change_property8(
            PropMode::REPLACE,
            win,
            x11rb::protocol::xproto::AtomEnum::WM_CLASS,
            x11rb::protocol::xproto::AtomEnum::STRING,
            b"weaver-overlay\0weaver-overlay\0",
        )
        .map_err(|e| err("class window")(e.to_string()))?;
        let gc = conn.generate_id().map_err(|e| err("id")(e.to_string()))?;
        conn.create_gc(gc, win, &CreateGCAux::new())
            .map_err(|e| err("gc")(e.to_string()))?;

        let setup = conn.setup();
        let (min_keycode, max_keycode) = (setup.min_keycode, setup.max_keycode);
        let map = conn
            .get_keyboard_mapping(min_keycode, max_keycode - min_keycode + 1)
            .map_err(|e| err("keyboard mapping")(e.to_string()))?
            .reply()
            .map_err(|e| err("keyboard mapping")(e.to_string()))?;
        let per_keycode = map.keysyms_per_keycode as usize;
        let keycode_of = |sym: u32| -> Option<Keycode> {
            map.keysyms
                .chunks(per_keycode)
                .position(|syms| syms.first() == Some(&sym))
                .map(|i| min_keycode + i as u8)
        };
        let hk = match (&hotkey_spec, hotkey) {
            (Some(spec), Some(name)) => Some((
                keycode_of(spec.keysym).ok_or_else(|| {
                    format!("X11: no key on this keyboard produces the hotkey `{name}`")
                })?,
                spec.mods,
                name.to_owned(),
            )),
            _ => None,
        };
        let escape = keycode_of(XK_ESCAPE).ok_or("X11: this keyboard has no Escape key")?;

        let mut x = X11 {
            max_request: conn.maximum_request_bytes(),
            conn,
            root,
            win,
            gc,
            width,
            height,
            min_keycode,
            per_keycode,
            keysyms: map.keysyms,
            hotkey: hk.clone(),
            escape,
            mapped: false,
            grabbed_keyboard: false,
        };
        x.set_input(&[])?;
        if let Some((code, mods, name)) = hk {
            for mods in lock_variants(mods) {
                x.conn
                    .grab_key(true, root, mods, code, GrabMode::ASYNC, GrabMode::ASYNC)
                    .map_err(|e| err("grab hotkey")(e.to_string()))?
                    .check()
                    .map_err(|e| {
                        format!("X11: cannot grab `{name}` (another program owns it?): {e:?}")
                    })?;
            }
        }
        Ok(x)
    }

    fn set_input(&mut self, rects: &[Rect]) -> Result<(), String> {
        let rects: Vec<Rectangle> = rects
            .iter()
            .filter_map(|r| clamp_damage(*r, self.width, self.height))
            .map(|(x, y, w, h)| Rectangle {
                x: x as i16,
                y: y as i16,
                width: w as u16,
                height: h as u16,
            })
            .collect();
        self.conn
            .shape_rectangles(
                SO::SET,
                SK::INPUT,
                ClipOrdering::UNSORTED,
                self.win,
                0,
                0,
                &rects,
            )
            .map_err(|e| err("set input region")(e.to_string()))?;
        Ok(())
    }

    fn keysym(&self, keycode: Keycode, state: u16) -> u32 {
        let base = (keycode - self.min_keycode) as usize * self.per_keycode;
        let shifted = state & u16::from(ModMask::SHIFT) != 0;
        let syms = &self.keysyms[base..base + self.per_keycode];
        match (shifted, syms.get(1)) {
            (true, Some(&s)) if s != 0 => s,
            _ => syms[0],
        }
    }

    fn grab_escape(&mut self, on: bool) -> Result<(), String> {
        for mods in lock_variants(ModMask::from(0u16)) {
            if on {
                self.conn
                    .grab_key(
                        true,
                        self.root,
                        mods,
                        self.escape,
                        GrabMode::ASYNC,
                        GrabMode::ASYNC,
                    )
                    .map_err(|e| err("grab Escape")(e.to_string()))?;
            } else {
                self.conn
                    .ungrab_key(self.escape, self.root, mods)
                    .map_err(|e| err("ungrab Escape")(e.to_string()))?;
            }
        }
        Ok(())
    }

    fn set_keyboard(&mut self, keyboard: Option<Keyboard>) -> Result<(), String> {
        match keyboard {
            Some(Keyboard::Exclusive) if !self.grabbed_keyboard => {
                // Grabs fail while another client holds the keyboard (e.g.
                // the hotkey's own key is still down); retry briefly.
                for _ in 0..20 {
                    let status = self
                        .conn
                        .grab_keyboard(
                            true,
                            self.win,
                            CURRENT_TIME,
                            GrabMode::ASYNC,
                            GrabMode::ASYNC,
                        )
                        .map_err(|e| err("grab keyboard")(e.to_string()))?
                        .reply()
                        .map_err(|e| err("grab keyboard")(e.to_string()))?
                        .status;
                    if status == GrabStatus::SUCCESS {
                        self.grabbed_keyboard = true;
                        return Ok(());
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err("X11: could not take the keyboard for the prompt (another program holds a grab)".into())
            }
            Some(Keyboard::Exclusive) => Ok(()),
            Some(Keyboard::OnDemand) | None if self.grabbed_keyboard => {
                self.conn
                    .ungrab_keyboard(CURRENT_TIME)
                    .map_err(|e| err("ungrab keyboard")(e.to_string()))?;
                self.grabbed_keyboard = false;
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn sync(&self) -> Result<(), String> {
        self.conn.sync().map_err(|e| err("sync")(e.to_string()))
    }
}

impl Backend for X11 {
    fn name(&self) -> &'static str {
        "x11"
    }

    fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn trigger(&self) -> Trigger {
        match &self.hotkey {
            Some((_, _, name)) => Trigger::Hotkey(name.clone()),
            None => Trigger::External,
        }
    }

    fn fd(&self) -> BorrowedFd<'_> {
        self.conn.stream().as_fd()
    }

    fn flush(&mut self) -> Result<(), String> {
        self.conn.flush().map_err(|e| err("flush")(e.to_string()))
    }

    fn dispatch(&mut self) -> Result<Vec<Input>, String> {
        let mut out = Vec::new();
        while let Some(event) = self
            .conn
            .poll_for_event()
            .map_err(|e| err("read events")(e.to_string()))?
        {
            match event {
                Event::KeyPress(k)
                    if k.event == self.root
                        && self.hotkey.as_ref().is_some_and(|h| h.0 == k.detail) =>
                {
                    out.push(Input::Hotkey)
                }
                Event::KeyPress(k) => {
                    if let Some(key) = key_of(self.keysym(k.detail, u16::from(k.state))) {
                        out.push(Input::Key(key));
                    }
                }
                Event::ButtonPress(b) if b.detail == 1 => out.push(Input::Press {
                    x: b.event_x as f64,
                    y: b.event_y as f64,
                }),
                Event::Error(e) => return Err(format!("X11 error: {e:?}")),
                _ => {}
            }
        }
        Ok(out)
    }

    fn show(&mut self, keyboard: Keyboard) -> Result<(), String> {
        if !self.mapped {
            self.conn
                .map_window(self.win)
                .map_err(|e| err("map")(e.to_string()))?;
            self.grab_escape(true)?;
            self.mapped = true;
        }
        self.conn
            .configure_window(
                self.win,
                &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE),
            )
            .map_err(|e| err("raise")(e.to_string()))?;
        self.set_keyboard(Some(keyboard))?;
        self.flush()
    }

    fn hide(&mut self) -> Result<(), String> {
        self.set_keyboard(None)?;
        if self.mapped {
            self.grab_escape(false)?;
            self.conn
                .unmap_window(self.win)
                .map_err(|e| err("unmap")(e.to_string()))?;
            self.mapped = false;
        }
        self.sync()?;
        // The X server has unmapped the window, but the compositor repaints
        // the screen on its next frame; wait for it before anything reads
        // the screen.
        std::thread::sleep(super::REPAINT_WAIT);
        Ok(())
    }

    fn present(&mut self, frame: &Pixmap, damage: Rect, input: &[Rect]) -> Result<(), String> {
        self.set_input(input)?;
        let Some((x, y, w, h)) = clamp_damage(damage, self.width, self.height) else {
            return self.flush();
        };
        let row = w as usize * 4;
        // PutImage is one request; split tall damage into bands that fit.
        let band = ((self.max_request.saturating_sub(64)) / row).clamp(1, h as usize) as u32;
        let src = frame.data();
        let stride = frame.width() as usize * 4;
        let mut buf = vec![0u8; row * band as usize];
        let mut top = y;
        while top < y + h {
            let rows = band.min(y + h - top);
            for r in 0..rows as usize {
                let s = (top as usize + r) * stride + x as usize * 4;
                rgba_to_bgra(&src[s..s + row], &mut buf[r * row..(r + 1) * row]);
            }
            self.conn
                .put_image(
                    ImageFormat::Z_PIXMAP,
                    self.win,
                    self.gc,
                    w as u16,
                    rows as u16,
                    x as i16,
                    top as i16,
                    0,
                    32,
                    &buf[..row * rows as usize],
                )
                .map_err(|e| err("put image")(e.to_string()))?;
            top += rows;
        }
        self.flush()
    }

    fn capture(&mut self) -> Result<Pixmap, String> {
        let reply = self
            .conn
            .get_image(
                ImageFormat::Z_PIXMAP,
                self.root,
                0,
                0,
                self.width as u16,
                self.height as u16,
                !0,
            )
            .map_err(|e| err("capture")(e.to_string()))?
            .reply()
            .map_err(|e| err("capture (GetImage on the root window)")(format!("{e:?}")))?;
        let bpp = self
            .conn
            .setup()
            .pixmap_formats
            .iter()
            .find(|f| f.depth == reply.depth)
            .map(|f| f.bits_per_pixel);
        if bpp != Some(32) {
            return Err(format!(
                "X11: capture: root depth {} at {bpp:?} bpp is not supported (need 24/32-bit)",
                reply.depth
            ));
        }
        bgrx_to_pixmap(
            &reply.data,
            self.width,
            self.height,
            self.width as usize * 4,
            Rows::TopDown,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkeys_parse() {
        assert_eq!(
            Hotkey::parse("Super+slash"),
            Ok(Hotkey {
                mods: ModMask::M4,
                keysym: 0x2f
            })
        );
        assert_eq!(
            Hotkey::parse("Ctrl+Alt+F2").unwrap(),
            Hotkey {
                mods: ModMask::CONTROL | ModMask::M1,
                keysym: 0xffbf
            }
        );
        assert_eq!(Hotkey::parse("Super+a").unwrap().keysym, 'a' as u32);
        assert!(Hotkey::parse("Hyper+slash").is_err());
        assert!(Hotkey::parse("Super+Banana").is_err());
    }

    #[test]
    fn keysyms_map_to_keys() {
        assert_eq!(key_of(0xff1b), Some(Key::Escape));
        assert_eq!(key_of(0xff0d), Some(Key::Enter));
        assert_eq!(key_of('Q' as u32), Some(Key::Char('Q')));
        assert_eq!(key_of(0xe9), Some(Key::Char('é')));
        assert_eq!(key_of(0x0100_20ac), Some(Key::Char('€')));
        assert_eq!(
            key_of(0xffe1),
            None,
            "Shift alone is not a key for the prompt"
        );
    }
}
