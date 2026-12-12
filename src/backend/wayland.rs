//! Wayland: a wlr-layer-shell surface on the Overlay layer, anchored to every
//! edge, with an input region of just the card. The screen is read with
//! wlr-screencopy. There is no global hotkey on Wayland: the compositor
//! binds a key to `weaver-overlay ask`.

// The only module that may: it maps shared memory and calls libxkbcommon.
#![allow(unsafe_code)]

use std::ffi::c_char;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::ptr::null_mut;

use resvg::tiny_skia::{FilterQuality, Pixmap, PixmapPaint, Transform};
use rustix::fs::{fcntl_add_seals, ftruncate, memfd_create, MemfdFlags, SealFlags};
use rustix::mm::{mmap, munmap, MapFlags, ProtFlags};
use wayland_client::globals::{registry_queue_init, GlobalList, GlobalListContents};
use wayland_client::protocol::{
    wl_buffer::{self, WlBuffer},
    wl_compositor::WlCompositor,
    wl_keyboard::{self, WlKeyboard},
    wl_output::WlOutput,
    wl_pointer::{self, WlPointer},
    wl_region::WlRegion,
    wl_registry::WlRegistry,
    wl_seat::{self, WlSeat},
    wl_shm::{self, WlShm},
    wl_shm_pool::WlShmPool,
    wl_surface::WlSurface,
};
use wayland_client::{delegate_noop, Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::{Layer, ZwlrLayerShellV1},
    zwlr_layer_surface_v1::{self, Anchor, KeyboardInteractivity, ZwlrLayerSurfaceV1},
};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
};
use xkbcommon_dl::{
    xkb_context, xkb_context_flags, xkb_keymap_compile_flags, xkb_keymap_format, xkb_state,
    xkbcommon_option, XkbCommon,
};

use super::{bgrx_to_pixmap, clamp_damage, rgba_to_bgra, rgbx_to_pixmap, Backend, Control, Input, Rows, Trigger};
use crate::actions::{MouseButton, PcAction};
use crate::anchors::Rect;
use crate::machine::{Key, Keyboard};

const BTN_LEFT: u32 = 0x110;

fn err(what: &str) -> impl Fn(String) -> String + '_ {
    move |e| format!("Wayland: {what}: {e}")
}

/// Shared memory backing wl_shm buffers: `count` equal buffers that the
/// compositor reads (or, for screencopy, writes) while it holds them.
struct ShmFile {
    fd: OwnedFd,
    ptr: *mut u8,
    len: usize,
    one: usize,
}

impl ShmFile {
    fn new(one: usize, count: usize) -> Result<ShmFile, String> {
        let len = one * count;
        let fd = memfd_create("weaver-overlay", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING)
            .map_err(|e| err("memfd")(e.to_string()))?;
        ftruncate(&fd, len as u64).map_err(|e| err("size shm")(e.to_string()))?;
        // The compositor gets the fd; once it cannot shrink the file, touching
        // the mapping cannot SIGBUS.
        fcntl_add_seals(&fd, SealFlags::SHRINK | SealFlags::SEAL).map_err(|e| err("seal shm")(e.to_string()))?;
        // SAFETY: a fresh shared mapping of a file we own and just sized.
        let ptr = unsafe {
            mmap(
                null_mut(),
                len,
                ProtFlags::READ | ProtFlags::WRITE,
                MapFlags::SHARED,
                &fd,
                0,
            )
        }
        .map_err(|e| err("mmap shm")(e.to_string()))?;
        Ok(ShmFile {
            fd,
            ptr: ptr.cast(),
            len,
            one,
        })
    }

    /// Buffer `i`, which the caller must know the compositor does not hold
    /// (never attached, released, or a finished screencopy). The other
    /// buffers stay out of the slice, so it never covers memory the
    /// compositor may be reading.
    fn buffer_mut(&mut self, i: usize) -> &mut [u8] {
        assert!(i < self.len / self.one, "shm buffer {i} out of range");
        // SAFETY: in bounds of the mapping, which lives as long as self; the
        // file is sealed against shrinking; `&mut self` makes this the only
        // slice into it, and the compositor is not using buffer `i`.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.add(self.one * i), self.one) }
    }
}

impl Drop for ShmFile {
    fn drop(&mut self) {
        // SAFETY: unmapping exactly what new() mapped.
        if let Err(e) = unsafe { munmap(self.ptr.cast(), self.len) } {
            eprintln!("weaver-overlay: unmapping shm: {e}");
        }
    }
}

/// Keymap state for turning key events into [`Key`]s.
struct Xkb {
    lib: &'static XkbCommon,
    ctx: *mut xkb_context,
    state: *mut xkb_state,
}

impl Xkb {
    fn new() -> Result<Xkb, String> {
        let lib = xkbcommon_option().ok_or(
            "Wayland: libxkbcommon.so.0 is not installed, so the prompt can't read the keyboard",
        )?;
        // SAFETY: plain constructor; checked for null.
        let ctx = unsafe { (lib.xkb_context_new)(xkb_context_flags::XKB_CONTEXT_NO_FLAGS) };
        if ctx.is_null() {
            return Err("Wayland: xkb_context_new failed".into());
        }
        Ok(Xkb {
            lib,
            ctx,
            state: null_mut(),
        })
    }

    fn set_keymap(&mut self, fd: OwnedFd, size: usize) -> Result<(), String> {
        if size == 0 {
            return Err("Wayland: the compositor sent an empty keymap".into());
        }
        // SAFETY: a private read-only mapping of `size` bytes of the fd.
        let map = unsafe { mmap(null_mut(), size, ProtFlags::READ, MapFlags::PRIVATE, &fd, 0) }
            .map_err(|e| err("mmap keymap")(e.to_string()))?;
        // The protocol promises a trailing NUL; the length bound keeps xkb
        // inside the mapping even when a compositor leaves it out.
        // SAFETY: `size` readable bytes at `map`; xkb copies what it needs.
        let keymap = unsafe {
            let text = std::slice::from_raw_parts(map as *const u8, size);
            let len = text.iter().position(|&b| b == 0).unwrap_or(size);
            (self.lib.xkb_keymap_new_from_buffer)(
                self.ctx,
                map as *const c_char,
                len,
                xkb_keymap_format::XKB_KEYMAP_FORMAT_TEXT_V1,
                xkb_keymap_compile_flags::XKB_KEYMAP_COMPILE_NO_FLAGS,
            )
        };
        // SAFETY: unmapping what we mapped above.
        if let Err(e) = unsafe { munmap(map, size) } {
            eprintln!("weaver-overlay: unmapping the keymap: {e}");
        }
        if keymap.is_null() {
            return Err("Wayland: the compositor sent a keymap xkbcommon can't compile".into());
        }
        // SAFETY: keymap is valid; the state holds its own reference.
        unsafe {
            if !self.state.is_null() {
                (self.lib.xkb_state_unref)(self.state);
            }
            self.state = (self.lib.xkb_state_new)(keymap);
            (self.lib.xkb_keymap_unref)(keymap);
        }
        Ok(())
    }

    fn modifiers(&mut self, depressed: u32, latched: u32, locked: u32, group: u32) {
        if !self.state.is_null() {
            // SAFETY: state is valid while non-null.
            unsafe {
                (self.lib.xkb_state_update_mask)(
                    self.state, depressed, latched, locked, 0, 0, group,
                )
            };
        }
    }

    fn key(&self, evdev: u32) -> Option<Key> {
        if self.state.is_null() {
            return None;
        }
        let code = evdev + 8;
        // SAFETY: state is valid while non-null.
        let (sym, ch) = unsafe {
            (
                (self.lib.xkb_state_key_get_one_sym)(self.state, code),
                (self.lib.xkb_state_key_get_utf32)(self.state, code),
            )
        };
        match sym {
            0xff1b => Some(Key::Escape),
            0xff0d | 0xff8d => Some(Key::Enter),
            0xff08 => Some(Key::Backspace),
            _ => char::from_u32(ch)
                .filter(|c| !c.is_control())
                .map(Key::Char),
        }
    }
}

impl Drop for Xkb {
    fn drop(&mut self) {
        // SAFETY: releasing references we own.
        unsafe {
            if !self.state.is_null() {
                (self.lib.xkb_state_unref)(self.state);
            }
            (self.lib.xkb_context_unref)(self.ctx);
        }
    }
}

/// A screencopy in flight.
#[derive(Default)]
struct Copy {
    /// (format, width, height, stride) offered for shm.
    shm: Option<(WEnum<wl_shm::Format>, u32, u32, u32)>,
    buffer_done: bool,
    y_invert: bool,
    ready: bool,
    failed: bool,
}

/// Everything events write into.
struct St {
    xkb: Xkb,
    configured: Option<(u32, u32)>,
    closed: bool,
    busy: [bool; 2],
    pointer: (f64, f64),
    input: Vec<Input>,
    copy: Copy,
    keyboard_error: Option<String>,
}

pub struct Wayland {
    conn: Connection,
    queue: EventQueue<St>,
    qh: QueueHandle<St>,
    st: St,
    compositor: WlCompositor,
    shm: WlShm,
    layer_shell: ZwlrLayerShellV1,
    screencopy: Option<ZwlrScreencopyManagerV1>,
    output: WlOutput,
    _seat: Option<WlSeat>,
    surface: Option<(WlSurface, ZwlrLayerSurfaceV1)>,
    /// The connection's socket, owned so `fd()` can lend it.
    poll_fd: OwnedFd,
    keyboard: Keyboard,
    width: u32,
    height: u32,
    buffers: Option<(ShmFile, WlShmPool, [WlBuffer; 2])>,
    next: usize,
    /// Per buffer, the area where it no longer matches the latest frame.
    stale: [Option<Rect>; 2],
}

fn bind<I>(
    globals: &GlobalList,
    qh: &QueueHandle<St>,
    v: std::ops::RangeInclusive<u32>,
    what: &str,
) -> Result<I, String>
where
    I: wayland_client::Proxy + 'static,
    St: Dispatch<I, ()>,
{
    globals
        .bind::<I, St, ()>(qh, v, ())
        .map_err(|e| format!("Wayland: the compositor has no {what}: {e}"))
}

impl Wayland {
    /// Connect and check every protocol the overlay needs. Without
    /// `external_capture`, wlr-screencopy is required too.
    pub fn open(external_capture: bool) -> Result<Wayland, String> {
        let conn = Connection::connect_to_env().map_err(|e| {
            format!(
                "Wayland: cannot connect to WAYLAND_DISPLAY={:?}: {e}",
                std::env::var("WAYLAND_DISPLAY").ok()
            )
        })?;
        let (globals, queue) =
            registry_queue_init::<St>(&conn).map_err(|e| err("registry")(e.to_string()))?;
        let qh = queue.handle();
        let layer_shell: ZwlrLayerShellV1 = globals.bind(&qh, 1..=4, ()).map_err(|_| {
            "Wayland: this compositor has no wlr-layer-shell (GNOME/Mutter doesn't implement it), so the overlay \
             can't float above other windows; see the support table in README.md"
                .to_string()
        })?;
        let screencopy: Option<ZwlrScreencopyManagerV1> = globals.bind(&qh, 1..=3, ()).ok();
        if screencopy.is_none() && !external_capture {
            return Err("Wayland: this compositor has no wlr-screencopy (KDE Plasma doesn't implement it). Pass \
                        --capture-cmd, e.g. --capture-cmd 'spectacle -b -n -f -o {out}'; see README.md"
                .into());
        }
        let compositor: WlCompositor = bind::<_>(&globals, &qh, 4..=6, "wl_compositor v4+")?;
        let shm: WlShm = bind::<_>(&globals, &qh, 1..=1, "wl_shm")?;
        // TODO(multi-monitor): the first output only; see NOTES.md#multi-monitor.
        let output: WlOutput = bind::<_>(&globals, &qh, 1..=4, "wl_output")?;
        let seat: Option<WlSeat> = globals.bind(&qh, 1..=7, ()).ok();
        let st = St {
            xkb: Xkb::new()?,
            configured: None,
            closed: false,
            busy: [false; 2],
            pointer: (0.0, 0.0),
            input: Vec::new(),
            copy: Copy::default(),
            keyboard_error: None,
        };
        let poll_fd = conn
            .backend()
            .poll_fd()
            .try_clone_to_owned()
            .map_err(|e| err("dup fd")(e.to_string()))?;
        let mut w = Wayland {
            poll_fd,
            conn,
            queue,
            qh,
            st,
            compositor,
            shm,
            layer_shell,
            screencopy,
            output,
            _seat: seat,
            surface: None,
            keyboard: Keyboard::OnDemand,
            width: 0,
            height: 0,
            buffers: None,
            next: 0,
            stale: [None; 2],
        };
        // The layer surface's first configure is the only way to learn the
        // logical screen size the overlay will get.
        w.map(Keyboard::OnDemand)?;
        w.unmap()?;
        w.roundtrip()?;
        Ok(w)
    }

    fn roundtrip(&mut self) -> Result<(), String> {
        self.queue
            .roundtrip(&mut self.st)
            .map_err(|e| err("roundtrip")(e.to_string()))?;
        if let Some(e) = self.st.keyboard_error.take() {
            return Err(e);
        }
        Ok(())
    }

    fn interactivity(keyboard: Keyboard, version: u32) -> KeyboardInteractivity {
        match keyboard {
            Keyboard::Exclusive => KeyboardInteractivity::Exclusive,
            // On-demand needs layer-shell v4; older compositors get no
            // keyboard while a reply shows (Escape then needs `dismiss`).
            Keyboard::OnDemand if version >= 4 => KeyboardInteractivity::OnDemand,
            Keyboard::OnDemand | Keyboard::Passive => KeyboardInteractivity::None,
        }
    }

    fn map(&mut self, keyboard: Keyboard) -> Result<(), String> {
        let surface = self.compositor.create_surface(&self.qh, ());
        let layer = self.layer_shell.get_layer_surface(
            &surface,
            Some(&self.output),
            Layer::Overlay,
            "weaver-overlay".into(),
            &self.qh,
            (),
        );
        layer.set_anchor(Anchor::Top | Anchor::Bottom | Anchor::Left | Anchor::Right);
        // -1: cover panels and docks too instead of fitting between them.
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(Self::interactivity(keyboard, self.layer_shell.version()));
        let empty = self.compositor.create_region(&self.qh, ());
        surface.set_input_region(Some(&empty));
        empty.destroy();
        surface.commit();
        self.st.configured = None;
        self.st.closed = false;
        self.surface = Some((surface, layer));
        self.keyboard = keyboard;
        while self.st.configured.is_none() {
            self.queue
                .blocking_dispatch(&mut self.st)
                .map_err(|e| err("wait for configure")(e.to_string()))?;
            if self.st.closed {
                return Err(
                    "Wayland: the compositor closed the overlay surface before showing it".into(),
                );
            }
        }
        let (w, h) = self.st.configured.expect("loop waits for it");
        if (w, h) != (self.width, self.height) {
            if self.width != 0 {
                return Err(format!(
                    "Wayland: the screen changed size ({}x{} -> {w}x{h}); restart the daemon",
                    self.width, self.height
                ));
            }
            self.width = w;
            self.height = h;
        }
        Ok(())
    }

    fn unmap(&mut self) -> Result<(), String> {
        if let Some((surface, layer)) = self.surface.take() {
            layer.destroy();
            surface.destroy();
        }
        // The next show starts from a cleared frame, so the buffers must catch up everywhere.
        let screen = Rect { x: 0.0, y: 0.0, w: f64::from(self.width), h: f64::from(self.height) };
        self.stale = [Some(screen); 2];
        self.flush()
    }

    fn ensure_buffers(&mut self) -> Result<(), String> {
        if self.buffers.is_some() {
            return Ok(());
        }
        let stride = self.width as i32 * 4;
        let one = stride as usize * self.height as usize;
        let file = ShmFile::new(one, 2)?;
        let pool = self
            .shm
            .create_pool(file.fd.as_fd(), (one * 2) as i32, &self.qh, ());
        let mk = |i: usize| {
            pool.create_buffer(
                (one * i) as i32,
                self.width as i32,
                self.height as i32,
                stride,
                wl_shm::Format::Argb8888,
                &self.qh,
                i,
            )
        };
        let buffers = [mk(0), mk(1)];
        self.buffers = Some((file, pool, buffers));
        Ok(())
    }

    fn screencopy(&mut self) -> Result<Pixmap, String> {
        let manager = self
            .screencopy
            .as_ref()
            .ok_or("Wayland: no wlr-screencopy")?;
        self.st.copy = Copy::default();
        let frame = manager.capture_output(0, &self.output, &self.qh, ());
        let v3 = manager.version() >= 3;
        loop {
            self.queue
                .blocking_dispatch(&mut self.st)
                .map_err(|e| err("screencopy")(e.to_string()))?;
            let c = &self.st.copy;
            if c.failed {
                frame.destroy();
                return Err("Wayland: the compositor refused to copy the screen".into());
            }
            if c.shm.is_some() && (c.buffer_done || !v3) {
                break;
            }
        }
        let (format, w, h, stride) = self.st.copy.shm.expect("loop waits for it");
        // GL renderers read back in RGBA order (XBGR8888 in wl_shm terms).
        let bgr_order = match format {
            WEnum::Value(wl_shm::Format::Xrgb8888 | wl_shm::Format::Argb8888) => false,
            WEnum::Value(wl_shm::Format::Xbgr8888 | wl_shm::Format::Abgr8888) => true,
            other => {
                frame.destroy();
                return Err(format!(
                    "Wayland: screencopy offers {other:?}; only XRGB8888/ARGB8888/XBGR8888/ABGR8888 are supported"
                ));
            }
        };
        let size = stride as usize * h as usize;
        let mut file = ShmFile::new(size, 1)?;
        let pool = self
            .shm
            .create_pool(file.fd.as_fd(), size as i32, &self.qh, ());
        let fmt = match format {
            WEnum::Value(f) => f,
            WEnum::Unknown(_) => unreachable!("checked above"),
        };
        let buffer = pool.create_buffer(
            0,
            w as i32,
            h as i32,
            stride as i32,
            fmt,
            &self.qh,
            usize::MAX,
        );
        frame.copy(&buffer);
        while !self.st.copy.ready && !self.st.copy.failed {
            self.queue
                .blocking_dispatch(&mut self.st)
                .map_err(|e| err("screencopy")(e.to_string()))?;
        }
        frame.destroy();
        buffer.destroy();
        pool.destroy();
        if self.st.copy.failed {
            return Err("Wayland: the screen copy failed".into());
        }
        let rows = if self.st.copy.y_invert { Rows::BottomUp } else { Rows::TopDown };
        let mut shot = if bgr_order {
            rgbx_to_pixmap(file.buffer_mut(0), w, h, stride as usize, rows)?
        } else {
            bgrx_to_pixmap(file.buffer_mut(0), w, h, stride as usize, rows)?
        };
        // HiDPI: the overlay works in logical pixels, so the model must see
        // the screen at that size or its coordinates land in the wrong place.
        if (w, h) != (self.width, self.height) {
            shot = scale_to(&shot, self.width, self.height)?;
        }
        Ok(shot)
    }
}

fn scale_to(src: &Pixmap, w: u32, h: u32) -> Result<Pixmap, String> {
    let mut out = Pixmap::new(w, h).ok_or("zero-sized screen")?;
    let t = Transform::from_scale(
        w as f32 / src.width() as f32,
        h as f32 / src.height() as f32,
    );
    out.draw_pixmap(
        0,
        0,
        src.as_ref(),
        &PixmapPaint {
            quality: FilterQuality::Bilinear,
            ..Default::default()
        },
        t,
        None,
    );
    Ok(out)
}

impl Backend for Wayland {
    fn name(&self) -> &'static str {
        "wayland"
    }

    fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn trigger(&self) -> Trigger {
        Trigger::External
    }

    fn fd(&self) -> BorrowedFd<'_> {
        self.poll_fd.as_fd()
    }

    fn flush(&mut self) -> Result<(), String> {
        self.conn.flush().map_err(|e| err("flush")(e.to_string()))
    }

    fn dispatch(&mut self) -> Result<Vec<Input>, String> {
        if let Some(guard) = self.queue.prepare_read() {
            match guard.read() {
                Ok(_) => {}
                Err(wayland_client::backend::WaylandError::Io(e))
                    if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(err("read events")(e.to_string())),
            }
        }
        self.queue
            .dispatch_pending(&mut self.st)
            .map_err(|e| err("dispatch")(e.to_string()))?;
        if let Some(e) = self.st.keyboard_error.take() {
            return Err(e);
        }
        if self.st.closed {
            return Err("Wayland: the compositor closed the overlay surface".into());
        }
        Ok(std::mem::take(&mut self.st.input))
    }

    fn show(&mut self, keyboard: Keyboard) -> Result<(), String> {
        match &self.surface {
            None => self.map(keyboard)?,
            Some((surface, layer)) if keyboard != self.keyboard => {
                layer.set_keyboard_interactivity(Self::interactivity(
                    keyboard,
                    self.layer_shell.version(),
                ));
                surface.commit();
                self.keyboard = keyboard;
            }
            Some(_) => {}
        }
        self.flush()
    }

    fn hide(&mut self) -> Result<(), String> {
        self.unmap()?;
        self.roundtrip()?;
        // The compositor has unmapped the surface; give it a frame to repaint
        // before anything copies the screen.
        std::thread::sleep(super::REPAINT_WAIT);
        Ok(())
    }

    fn present(&mut self, frame: &Pixmap, damage: Rect, input: &[Rect]) -> Result<(), String> {
        if self.surface.is_none() {
            return Ok(());
        }
        if (frame.width(), frame.height()) != (self.width, self.height) {
            return Err(format!(
                "frame is {}x{}, screen is {}x{}",
                frame.width(),
                frame.height(),
                self.width,
                self.height
            ));
        }
        self.ensure_buffers()?;
        for stale in &mut self.stale {
            *stale = Some(stale.map_or(damage, |s| s.union(&damage)));
        }
        let i = self.next;
        if self.st.busy[i] {
            // The compositor still reads both buffers: drop this frame, the
            // next tick draws a newer one.
            return Ok(());
        }
        self.next = 1 - i;
        let Some((x, y, w, h)) = self.stale[i].take().and_then(|r| clamp_damage(r, self.width, self.height)) else {
            return Ok(());
        };
        let (file, _, buffers) = self.buffers.as_mut().expect("ensured");
        // Buffer `i` is behind only inside its stale area; copy just that.
        let row = self.width as usize * 4;
        let (x0, x1) = (x as usize * 4, (x + w) as usize * 4);
        let dst = file.buffer_mut(i);
        for y in y as usize..(y + h) as usize {
            let at = y * row;
            rgba_to_bgra(&frame.data()[at + x0..at + x1], &mut dst[at + x0..at + x1]);
        }
        let (surface, _) = self.surface.as_ref().expect("checked");
        let region = self.compositor.create_region(&self.qh, ());
        for r in input {
            if let Some((x, y, w, h)) = clamp_damage(*r, self.width, self.height) {
                region.add(x as i32, y as i32, w as i32, h as i32);
            }
        }
        surface.set_input_region(Some(&region));
        region.destroy();
        surface.attach(Some(&buffers[i]), 0, 0);
        surface.damage_buffer(x as i32, y as i32, w as i32, h as i32);
        surface.commit();
        self.st.busy[i] = true;
        self.flush()
    }

    fn capture(&mut self) -> Result<Pixmap, String> {
        self.screencopy()
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for St {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wayland_client::protocol::wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(St: ignore WlCompositor);
delegate_noop!(St: ignore WlSurface);
delegate_noop!(St: ignore WlRegion);
delegate_noop!(St: ignore WlShm);
delegate_noop!(St: ignore WlShmPool);
delegate_noop!(St: ignore WlOutput);
delegate_noop!(St: ignore ZwlrLayerShellV1);
delegate_noop!(St: ignore ZwlrScreencopyManagerV1);

impl Dispatch<WlBuffer, usize> for St {
    fn event(
        st: &mut Self,
        _: &WlBuffer,
        event: wl_buffer::Event,
        i: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let (wl_buffer::Event::Release, Some(b)) = (event, st.busy.get_mut(*i)) {
            *b = false;
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, ()> for St {
    fn event(
        st: &mut Self,
        layer: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_layer_surface_v1::Event::Configure {
                serial,
                width,
                height,
            } => {
                layer.ack_configure(serial);
                st.configured = Some((width, height));
            }
            zwlr_layer_surface_v1::Event::Closed => st.closed = true,
            _ => {}
        }
    }
}

impl Dispatch<ZwlrScreencopyFrameV1, ()> for St {
    fn event(
        st: &mut Self,
        _: &ZwlrScreencopyFrameV1,
        event: zwlr_screencopy_frame_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use zwlr_screencopy_frame_v1::Event as E;
        match event {
            E::Buffer {
                format,
                width,
                height,
                stride,
            } => {
                // v3 may offer several formats; take XRGB/ARGB if it is among them.
                let preferred = matches!(
                    format,
                    WEnum::Value(wl_shm::Format::Xrgb8888 | wl_shm::Format::Argb8888)
                );
                if st.copy.shm.is_none() || preferred {
                    st.copy.shm = Some((format, width, height, stride));
                }
            }
            E::BufferDone => st.copy.buffer_done = true,
            E::Flags { flags } => {
                st.copy.y_invert = matches!(flags, WEnum::Value(f) if f.contains(zwlr_screencopy_frame_v1::Flags::YInvert))
            }
            E::Ready { .. } => st.copy.ready = true,
            E::Failed => st.copy.failed = true,
            _ => {}
        }
    }
}

impl Dispatch<WlSeat, ()> for St {
    fn event(
        _: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        {
            if caps.contains(wl_seat::Capability::Pointer) {
                seat.get_pointer(qh, ());
            }
            if caps.contains(wl_seat::Capability::Keyboard) {
                seat.get_keyboard(qh, ());
            }
        }
    }
}

impl Dispatch<WlPointer, ()> for St {
    fn event(
        st: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                surface_x,
                surface_y,
                ..
            }
            | wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => st.pointer = (surface_x, surface_y),
            wl_pointer::Event::Button {
                button: BTN_LEFT,
                state: WEnum::Value(wl_pointer::ButtonState::Pressed),
                ..
            } => st.input.push(Input::Press {
                x: st.pointer.0,
                y: st.pointer.1,
            }),
            wl_pointer::Event::Axis {
                axis: WEnum::Value(wl_pointer::Axis::VerticalScroll),
                value,
                ..
            } => st.input.push(Input::Scroll { dy: value * 4.0 }),
            _ => {}
        }
    }
}

impl Dispatch<WlKeyboard, ()> for St {
    fn event(
        st: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Keymap {
                format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1),
                fd,
                size,
            } => {
                if let Err(e) = st.xkb.set_keymap(fd, size as usize) {
                    st.keyboard_error = Some(e);
                }
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => st
                .xkb
                .modifiers(mods_depressed, mods_latched, mods_locked, group),
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(wl_keyboard::KeyState::Pressed),
                ..
            } => {
                if let Some(k) = st.xkb.key(key) {
                    st.input.push(Input::Key(k));
                }
            }
            _ => {}
        }
    }
}

fn have_bin(name: &str) -> bool {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .any(|p| p.join(name).is_file())
}

fn run_bin(bin: &str, args: &[&str], stdin: Option<&str>) -> Result<(), String> {
    let mut cmd = std::process::Command::new(bin);
    cmd.args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("{bin}: {e}"))?;
    if let (Some(text), Some(mut sin)) = (stdin, child.stdin.take()) {
        use std::io::Write;
        let _ = sin.write_all(text.as_bytes());
    }
    let out = child.wait_with_output().map_err(|e| format!("{bin}: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "{bin} failed: {}",
            String::from_utf8_lossy(&out.stderr).chars().take(200).collect::<String>()
        ))
    }
}

impl Control for Wayland {
    fn act(&mut self, action: &PcAction) -> Result<(), String> {
        let need = "Wayland: install `wtype` or `ydotool` (and `wl-copy` to paste) to control the PC from the overlay";
        match action {
            PcAction::Paste { text, terminal } => {
                if have_bin("wl-copy") {
                    run_bin("wl-copy", &[], Some(text))?;
                } else {
                    return Err("Wayland: `wl-copy` is not on PATH, so the overlay cannot paste".into());
                }
                if have_bin("wtype") {
                    if *terminal {
                        run_bin("wtype", &["-M", "ctrl", "-M", "shift", "v", "-m", "shift", "-m", "ctrl"], None)
                    } else {
                        run_bin("wtype", &["-M", "ctrl", "v", "-m", "ctrl"], None)
                    }
                } else if have_bin("ydotool") {
                    let keys = if *terminal { "29:1 42:1 47:1 47:0 42:0 29:0" } else { "29:1 47:1 47:0 29:0" };
                    run_bin("ydotool", &["key", keys], None)
                } else {
                    Err(need.into())
                }
            }
            PcAction::Keys(keys) => {
                if have_bin("wtype") {
                    run_bin("wtype", &["-k", keys], None)
                } else {
                    Err(need.into())
                }
            }
            PcAction::Click { x, y, button, double } => {
                if !have_bin("ydotool") {
                    return Err("Wayland: `ydotool` is not on PATH, so the overlay cannot click".into());
                }
                run_bin("ydotool", &["mousemove", "--absolute", &x.to_string(), &y.to_string()], None)?;
                let btn = match button {
                    MouseButton::Left => "0",
                    MouseButton::Right => "1",
                };
                let times = if *double { "2" } else { "1" };
                run_bin("ydotool", &["click", "--repeat", times, btn], None)
            }
            PcAction::Scroll { x, y, dy } => {
                if !have_bin("ydotool") {
                    return Err("Wayland: `ydotool` is not on PATH, so the overlay cannot scroll".into());
                }
                run_bin("ydotool", &["mousemove", "--absolute", &x.to_string(), &y.to_string()], None)?;
                run_bin("ydotool", &["mousemove", "--wheel", "0", &(-dy).to_string()], None)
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
        if !have_bin("wl-paste") {
            return None;
        }
        let out = std::process::Command::new("wl-paste")
            .args(["--primary", "--no-newline"])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
        if s.chars().count() > 2000 {
            s = s.chars().take(2000).collect();
        }
        (!s.is_empty()).then_some(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale() {
        let s = scale_to(&Pixmap::new(4, 4).unwrap(), 2, 2).unwrap();
        assert_eq!((s.width(), s.height()), (2, 2));
    }
}
