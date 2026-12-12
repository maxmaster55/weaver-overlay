//! X11: an override-redirect ARGB window over the whole screen. Click-through
//! comes from the SHAPE extension's input region; the screen is read with
//! GetImage on the root; the hotkey is a passive grab on the root.

use std::os::fd::{AsFd, BorrowedFd};
use std::time::Duration;

use resvg::tiny_skia::Pixmap;
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::shape::{self, ConnectionExt as _, SK, SO};
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ClipOrdering, MapState, ColormapAlloc, ConfigureWindowAux, ConnectionExt as _, CreateGCAux,
    CreateWindowAux, EventMask, GrabMode, GrabStatus, ImageFormat, Keycode, ModMask, PropMode,
    Rectangle, SelectionNotifyEvent, SelectionRequestEvent, StackMode, VisualClass, Window, WindowClass,
    KEY_PRESS_EVENT, KEY_RELEASE_EVENT, BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT, MOTION_NOTIFY_EVENT,
    SELECTION_NOTIFY_EVENT,
};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::CURRENT_TIME;

use super::{bgrx_to_pixmap, clamp_damage, rgba_to_bgra, Backend, Control, Desktop, Input, Rows, Trigger};
use crate::actions::{self, MouseButton, PcAction};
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
                && k[1..].parse::<u32>().is_ok_and(|n| (1..=24).contains(&n)) =>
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
    copilot: Option<Keycode>,
    escape: Keycode,
    mapped: bool,
    grabbed_keyboard: bool,
    grabbed_escape: bool,
    max_request: usize,
    atom_clipboard: Atom,
    atom_primary: Atom,
    atom_utf8: Atom,
    atom_targets: Atom,
    atom_text: Atom,
    atom_string: Atom,
    atom_atom: Atom,
    atom_property: Atom,
    clip_text: Option<String>,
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
                .event_mask(EventMask::BUTTON_PRESS | EventMask::KEY_PRESS | EventMask::PROPERTY_CHANGE),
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

        let intern = |conn: &RustConnection, name: &[u8]| -> Result<Atom, String> {
            Ok(conn
                .intern_atom(false, name)
                .map_err(|e| err("intern atom")(e.to_string()))?
                .reply()
                .map_err(|e| err("intern atom")(e.to_string()))?
                .atom)
        };
        let atom_clipboard = intern(&conn, b"CLIPBOARD")?;
        let atom_primary = AtomEnum::PRIMARY.into();
        let atom_utf8 = intern(&conn, b"UTF8_STRING")?;
        let atom_targets = intern(&conn, b"TARGETS")?;
        let atom_text = intern(&conn, b"TEXT")?;
        let atom_string = AtomEnum::STRING.into();
        let atom_atom = AtomEnum::ATOM.into();
        let atom_property = intern(&conn, b"WEAVER_SEL")?;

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
            copilot: None,
            escape,
            mapped: false,
            grabbed_keyboard: false,
            grabbed_escape: false,
            atom_clipboard,
            atom_primary,
            atom_utf8,
            atom_targets,
            atom_text,
            atom_string,
            atom_atom,
            atom_property,
            clip_text: None,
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
        // Copilot key on many laptops: Shift+Super+F23. Missing or already
        // grabbed is fine — Super+a still works.
        if let Some(code) = x.keycode_of(0xffd4) {
            let mods = ModMask::SHIFT | ModMask::M4;
            let mut grabbed = false;
            for mods in lock_variants(mods) {
                if x.conn
                    .grab_key(true, root, mods, code, GrabMode::ASYNC, GrabMode::ASYNC)
                    .map_err(|e| err("grab Copilot")(e.to_string()))?
                    .check()
                    .is_ok()
                {
                    grabbed = true;
                }
            }
            if grabbed {
                x.copilot = Some(code);
            }
        }
        Ok(x)
    }

    fn keycode_of(&self, sym: u32) -> Option<Keycode> {
        self.keysyms
            .chunks(self.per_keycode)
            .position(|syms| syms.first() == Some(&sym))
            .map(|i| self.min_keycode + i as u8)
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
        if on == self.grabbed_escape {
            return Ok(());
        }
        self.grabbed_escape = on;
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
            Some(Keyboard::OnDemand | Keyboard::Passive) | None if self.grabbed_keyboard => {
                self.conn
                    .ungrab_keyboard(CURRENT_TIME)
                    .map_err(|e| err("ungrab keyboard")(e.to_string()))?;
                self.grabbed_keyboard = false;
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Pointer, mapped top-level windows (`_NET_CLIENT_LIST`) and the active
    /// window, in root coordinates. A few round trips; no screen capture.
    fn read_desktop(&self) -> Result<Desktop, String> {
        let pointer = self.conn.query_pointer(self.root).map_err(|x| format!("query pointer: {x}"))?
            .reply().map_err(|x| format!("query pointer: {x}"))?;
        let atom = |name: &[u8]| -> Result<Atom, String> {
            Ok(self.conn.intern_atom(false, name).map_err(|x| x.to_string())?.reply().map_err(|x| x.to_string())?.atom)
        };
        let windows_of = |prop: Atom| -> Result<Vec<Window>, String> {
            let reply = self.conn.get_property(false, self.root, prop, AtomEnum::WINDOW, 0, 4096)
                .map_err(|x| x.to_string())?.reply().map_err(|x| x.to_string())?;
            Ok(reply.value32().map(Iterator::collect).unwrap_or_default())
        };
        // A window may vanish between the list and the query: skip it.
        let rect_of = |w: Window| -> Option<Rect> {
            let attrs = self.conn.get_window_attributes(w).ok()?.reply().ok()?;
            if attrs.map_state != MapState::VIEWABLE {
                return None;
            }
            let g = self.conn.get_geometry(w).ok()?.reply().ok()?;
            let at = self.conn.translate_coordinates(w, self.root, 0, 0).ok()?.reply().ok()?;
            Some(Rect { x: f64::from(at.dst_x), y: f64::from(at.dst_y), w: f64::from(g.width), h: f64::from(g.height) })
        };
        let windows = windows_of(atom(b"_NET_CLIENT_LIST")?)?.into_iter().filter_map(rect_of).collect();
        let active = windows_of(atom(b"_NET_ACTIVE_WINDOW")?)?.first().copied().filter(|&w| w != 0).and_then(rect_of);
        Ok(Desktop { windows, pointer: Some((f64::from(pointer.root_x), f64::from(pointer.root_y))), active })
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
                        && (self.hotkey.as_ref().is_some_and(|h| h.0 == k.detail)
                            || self.copilot == Some(k.detail)) =>
                {
                    out.push(Input::Hotkey)
                }
                Event::KeyPress(k) => {
                    let state = u16::from(k.state);
                    let keysym = self.keysym(k.detail, state);
                    let key = if state & u16::from(ModMask::CONTROL) != 0
                        && matches!(key_of(keysym), Some(Key::Char('n' | 'N')))
                    {
                        Some(Key::NewChat)
                    } else {
                        key_of(keysym)
                    };
                    if let Some(key) = key {
                        out.push(Input::Key(key));
                    }
                }
                Event::ButtonPress(b) if b.detail == 1 => out.push(Input::Press {
                    x: b.event_x as f64,
                    y: b.event_y as f64,
                }),
                Event::ButtonPress(b) if b.detail == 4 || b.detail == 5 => {
                    out.push(Input::Scroll { dy: if b.detail == 5 { 60.0 } else { -60.0 } })
                }
                Event::SelectionRequest(r) => self.answer_selection(r)?,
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
            self.mapped = true;
        }
        // The ball (`Passive`) leaves Escape to the desktop.
        self.grab_escape(keyboard != Keyboard::Passive)?;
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

    fn desktop(&mut self) -> Desktop {
        match self.read_desktop() {
            Ok(d) => d,
            Err(e) => {
                // Only a hint for the ball's corner: say so and use what's known.
                eprintln!("weaver-overlay: X11 window list for the ball: {e}");
                Desktop::default()
            }
        }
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



impl X11 {
    fn fake(&self, ty: u8, detail: u8, x: i16, y: i16) -> Result<(), String> {
        self.conn
            .xtest_fake_input(ty, detail, CURRENT_TIME, self.root, x, y, 0)
            .map_err(|e| err("XTest")(e.to_string()))?;
        Ok(())
    }

    fn tap_key(&self, keysym: u32, down: bool) -> Result<(), String> {
        let code = self.keycode_of(keysym).ok_or_else(|| {
            format!("X11: no keycode for keysym {keysym:#x} on this keyboard")
        })?;
        self.fake(if down { KEY_PRESS_EVENT } else { KEY_RELEASE_EVENT }, code, 0, 0)
    }

    fn chord(&mut self, keys: &str) -> Result<(), String> {
        let syms = actions::chord(keys)?;
        for s in &syms {
            self.tap_key(*s, true)?;
        }
        for s in syms.iter().rev() {
            self.tap_key(*s, false)?;
        }
        self.sync()
    }

    fn move_pointer(&self, x: i32, y: i32) -> Result<(), String> {
        let x = x.clamp(0, self.width.saturating_sub(1) as i32) as i16;
        let y = y.clamp(0, self.height.saturating_sub(1) as i32) as i16;
        self.fake(MOTION_NOTIFY_EVENT, 0, x, y)?;
        self.sync()
    }

    fn tap_button(&self, button: u8) -> Result<(), String> {
        self.fake(BUTTON_PRESS_EVENT, button, 0, 0)?;
        self.fake(BUTTON_RELEASE_EVENT, button, 0, 0)?;
        self.sync()
    }

    fn answer_selection(&mut self, req: SelectionRequestEvent) -> Result<(), String> {
        let mut property = req.property;
        match (self.clip_text.as_deref(), req.target) {
            (Some(_), t) if t == self.atom_targets => {
                let atoms = [self.atom_utf8, self.atom_text, self.atom_string, self.atom_targets];
                self.conn
                    .change_property32(PropMode::REPLACE, req.requestor, property, self.atom_atom, &atoms)
                    .map_err(|e| err("clipboard TARGETS")(e.to_string()))?;
            }
            (Some(text), t) if t == self.atom_utf8 || t == self.atom_text || t == self.atom_string => {
                self.conn
                    .change_property8(PropMode::REPLACE, req.requestor, property, t, text.as_bytes())
                    .map_err(|e| err("clipboard data")(e.to_string()))?;
            }
            _ => property = x11rb::NONE,
        }
        let ev = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: req.time,
            requestor: req.requestor,
            selection: req.selection,
            target: req.target,
            property,
        };
        self.conn
            .send_event(false, req.requestor, EventMask::NO_EVENT, ev)
            .map_err(|e| err("SelectionNotify")(e.to_string()))?;
        self.flush()
    }

    fn take_clipboard(&mut self, text: String) -> Result<Option<String>, String> {
        let prev = self.convert_selection(self.atom_clipboard);
        self.clip_text = Some(text);
        self.conn
            .set_selection_owner(self.win, self.atom_clipboard, CURRENT_TIME)
            .map_err(|e| err("own CLIPBOARD")(e.to_string()))?;
        self.sync()?;
        Ok(prev)
    }

    fn restore_clipboard(&mut self, prev: Option<String>) -> Result<(), String> {
        match prev {
            Some(text) => {
                self.clip_text = Some(text);
                self.conn
                    .set_selection_owner(self.win, self.atom_clipboard, CURRENT_TIME)
                    .map_err(|e| err("restore CLIPBOARD")(e.to_string()))?;
            }
            None => {
                // Leave what we pasted rather than emptying the clipboard.
            }
        }
        self.sync()
    }

    fn convert_selection(&mut self, selection: Atom) -> Option<String> {
        if self
            .conn
            .convert_selection(self.win, selection, self.atom_utf8, self.atom_property, CURRENT_TIME)
            .is_err()
        {
            return None;
        }
        let _ = self.conn.flush();
        let deadline = std::time::Instant::now() + Duration::from_millis(200);
        while std::time::Instant::now() < deadline {
            match self.conn.poll_for_event() {
                Ok(Some(Event::SelectionNotify(n))) if n.requestor == self.win && n.property != x11rb::NONE => {
                    return self.read_property();
                }
                Ok(Some(Event::SelectionRequest(r))) => {
                    let _ = self.answer_selection(r);
                }
                Ok(Some(_)) | Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                Err(_) => return None,
            }
        }
        None
    }

    fn read_property(&mut self) -> Option<String> {
        let reply = self
            .conn
            .get_property(true, self.win, self.atom_property, AtomEnum::ANY, 0, 64 * 1024)
            .ok()?
            .reply()
            .ok()?;
        let bytes = reply.value;
        let mut s = String::from_utf8_lossy(&bytes).into_owned();
        if s.chars().count() > 2000 {
            s = s.chars().take(2000).collect();
        }
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    }

    fn serve_briefly(&mut self, wait: Duration) {
        let deadline = std::time::Instant::now() + wait;
        while std::time::Instant::now() < deadline {
            match self.conn.poll_for_event() {
                Ok(Some(Event::SelectionRequest(r))) => {
                    let _ = self.answer_selection(r);
                }
                Ok(Some(_)) | Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                Err(_) => break,
            }
        }
    }
}

impl Control for X11 {
    fn act(&mut self, action: &PcAction) -> Result<(), String> {
        if self
            .conn
            .extension_information(x11rb::protocol::xtest::X11_EXTENSION_NAME)
            .map_err(|e| err("query XTEST")(e.to_string()))?
            .is_none()
        {
            return Err("X11: the XTEST extension is missing, so the overlay cannot type or click".into());
        }
        match action {
            PcAction::Paste { text, terminal } => {
                let prev = self.take_clipboard(text.clone())?;
                let keys = if *terminal { "ctrl+shift+v" } else { "ctrl+v" };
                self.chord(keys)?;
                self.serve_briefly(Duration::from_millis(250));
                self.restore_clipboard(prev)
            }
            PcAction::Keys(keys) => self.chord(keys),
            PcAction::Click { x, y, button, double } => {
                self.move_pointer(*x, *y)?;
                let b = match button {
                    MouseButton::Left => 1,
                    MouseButton::Right => 3,
                };
                self.tap_button(b)?;
                if *double {
                    std::thread::sleep(Duration::from_millis(50));
                    self.tap_button(b)?;
                }
                Ok(())
            }
            PcAction::Scroll { x, y, dy } => {
                self.move_pointer(*x, *y)?;
                let b = if *dy < 0 { 4 } else { 5 };
                for _ in 0..dy.unsigned_abs().max(1) {
                    self.tap_button(b)?;
                }
                Ok(())
            }
            PcAction::OpenUrl(url) => {
                std::process::Command::new("xdg-open")
                    .arg(url)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .map_err(|e| format!("open_url: xdg-open: {e}"))?;
                Ok(())
            }
            other => Err(format!("{} is not a desktop action", other.describe())),
        }
    }

    fn selected_text(&mut self) -> Option<String> {
        self.convert_selection(self.atom_primary)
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
        assert_eq!(Hotkey::parse("Shift+Super+F23").unwrap().keysym, 0xffd4);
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
