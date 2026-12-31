//! Linux/X11 backend: raw libxcb FFI, no crates.
//!
//! Daemon shape (mirrors the Windows side's priorities):
//!   * One connection, one thread, blocked in xcb_wait_for_event. No timer,
//!     no polling, no threads. Hotkeys are XGrabKey grabs on the root window
//!     (per lock-modifier variants), so the server wakes us only on the key.
//!   * Atoms, keycode mapping and a never-mapped 1x1 selection-owner window
//!     are set up once at startup, while idle — nothing about them is paid
//!     on the hot path between hotkey and first frame.
//!   * Capture is a single xcb_get_image on the root window. The reply
//!     allocation itself is kept as the frame buffer and passed straight to
//!     xcb_put_image for display: the pixels are copied socket->client and
//!     client->socket exactly once each, never memcpy'd in user space.
//!     (PutImage is tiled to stay under the 256 KiB request limit.)
//!   * The frame buffer is freed the moment the overlay closes, followed by
//!     malloc_trim, so idle RSS returns to the few MB of process + shared
//!     libxcb pages. The only thing retained while we own the clipboard
//!     selection is the *cropped* image, freed on SelectionClear.
//!   * Clipboard: we own the CLIPBOARD selection from a persistent hidden
//!     window and serve TARGETS / image/png. Large PNGs go through the
//!     ICCCM INCR protocol (chunked appends driven by PropertyNotify),
//!     because a single ChangeProperty request cannot exceed ~256 KiB.
//!
//! Only the first X screen is captured (the normal XRandR multi-monitor
//! setup is a single X screen, so all monitors are covered). Wayland is
//! out of scope: there is no global-grab / root-capture equivalent.

use std::ffi::{c_char, c_int, c_void, CString};
use std::path::PathBuf;
use std::ptr::{null, null_mut};

use crate::config::{Config, Hotkey, Key};
use crate::frame::Frame;

type Conn = c_void;
const EVENT_KEY_PRESS: u8 = 2;
const EVENT_BUTTON_PRESS: u8 = 4;
const EVENT_BUTTON_RELEASE: u8 = 5;
const EVENT_MOTION: u8 = 6;
const EVENT_EXPOSE: u8 = 12;
const EVENT_PROPERTY_NOTIFY: u8 = 28;
const EVENT_SELECTION_CLEAR: u8 = 29;
const EVENT_SELECTION_REQUEST: u8 = 30;
const MASK_KEY_PRESS: u32 = 1 << 0;
const MASK_BUTTON_PRESS: u32 = 1 << 2;
const MASK_BUTTON_RELEASE: u32 = 1 << 3;
const MASK_POINTER_MOTION: u32 = 1 << 6;
const MASK_EXPOSURE: u32 = 1 << 15;
const MASK_PROPERTY_CHANGE: u32 = 1 << 22;
const CW_OVERRIDE_REDIRECT: u32 = 1 << 9;
const CW_EVENT_MASK: u32 = 1 << 11;
const CW_CURSOR: u32 = 1 << 14;
const GC_FOREGROUND: u32 = 1 << 0;
const XA_ATOM: u32 = 31;
const IMAGE_FORMAT_ZPIXMAP: u8 = 2;
const GRAB_ASYNC: u8 = 0;
const CURRENT_TIME: u32 = 0;
// ModifierState bits.
const MOD_SHIFT_BIT: u16 = 1 << 0;
const MOD_LOCK_BIT: u16 = 1 << 1;
const MOD_CONTROL_BIT: u16 = 1 << 2;
const MOD_1_BIT: u16 = 1 << 3;
const MOD_2_BIT: u16 = 1 << 4;
const MOD_4_BIT: u16 = 1 << 6;

#[repr(C)]
struct Cookie {
    sequence: u32,
}
#[repr(C)]
struct Setup {
    status: u8,
    _pad0: u8,
    protocol_major: u16,
    protocol_minor: u16,
    length: u16,
    release_number: u32,
    resource_id_base: u32,
    resource_id_mask: u32,
    motion_buffer_size: u32,
    vendor_len: u16,
    maximum_request_length: u16,
    roots_len: u8,
    pixmap_formats_len: u8,
    image_byte_order: u8,
    bitmap_format_bit_order: u8,
    bitmap_format_scanline_unit: u8,
    bitmap_format_scanline_pad: u8,
    min_keycode: u8,
    max_keycode: u8,
    _pad1: [u8; 4],
}
#[repr(C)]
struct Screen {
    root: u32,
    default_colormap: u32,
    white_pixel: u32,
    black_pixel: u32,
    current_input_masks: u32,
    width_in_pixels: u16,
    height_in_pixels: u16,
    min_installed_maps: u16,
    max_installed_maps: u16,
    root_visual: u32,
    backing_stores: u8,
    save_unders: u8,
    root_depth: u8,
    allowed_depths_len: u8,
}
#[repr(C)]
struct ScreenIter {
    data: *mut Screen,
    index: c_int,
}
#[repr(C)]
struct GenericError {
    response_type: u8,
    error_code: u8,
    sequence: u16,
    resource_id: u32,
    minor_opcode: u16,
    major_opcode: u8,
    _pad: [u8; 5],
}
#[repr(C)]
struct InternAtomReply {
    response_type: u8,
    exists: u8,
    sequence: u16,
    length: u32,
    atom: u32,
}
#[repr(C)]
struct GrabReply {
    response_type: u8,
    same_screen: u8,
    sequence: u16,
    length: u32,
    status: u8,
    _pad: [u8; 23],
}
#[repr(C)]
struct GetImageReply {
    response_type: u8,
    depth: u8,
    sequence: u16,
    length: u32,
    visual: u32,
    _pad: [u8; 20],
}
#[repr(C)]
struct GetKeyboardMappingReply {
    response_type: u8,
    keysyms_per_keycode: u8,
    sequence: u16,
    length: u32,
}
#[repr(C)]
struct Tm {
    tm_sec: c_int,
    tm_min: c_int,
    tm_hour: c_int,
    tm_mday: c_int,
    tm_mon: c_int,
    tm_year: c_int,
    tm_wday: c_int,
    tm_yday: c_int,
    tm_isdst: c_int,
    tm_gmtoff: isize,
    tm_zone: *const c_char,
}

#[repr(C)]
struct XRect {
    x: i16,
    y: i16,
    width: u16,
    height: u16,
}

#[link(name = "xcb")]
extern "C" {
    fn xcb_connect(display: *const c_char, screen: *mut c_int) -> *mut Conn;
    fn xcb_disconnect(conn: *mut Conn);
    fn xcb_connection_has_error(conn: *mut Conn) -> c_int;
    fn xcb_get_setup(conn: *mut Conn) -> *const Setup;
    fn xcb_setup_roots_iterator(setup: *const Setup) -> ScreenIter;
    fn xcb_flush(conn: *mut Conn) -> c_int;
    fn xcb_wait_for_event(conn: *mut Conn) -> *mut c_void;
    fn xcb_generate_id(conn: *mut Conn) -> u32;
    fn xcb_request_check(conn: *mut Conn, cookie: Cookie) -> *mut GenericError;
    fn xcb_intern_atom(
        conn: *mut Conn,
        only_if_exists: u8,
        name_len: u16,
        name: *const c_char,
    ) -> Cookie;
    fn xcb_intern_atom_reply(
        conn: *mut Conn,
        cookie: Cookie,
        error: *mut *mut GenericError,
    ) -> *mut InternAtomReply;
    fn xcb_grab_key(
        conn: *mut Conn,
        owner_events: u8,
        grab_window: u32,
        modifiers: u16,
        key: u8,
        pointer_mode: u8,
        keyboard_mode: u8,
    ) -> Cookie;
    fn xcb_grab_keyboard(
        conn: *mut Conn,
        owner_events: u8,
        grab_window: u32,
        time: u32,
        pointer_mode: u8,
        keyboard_mode: u8,
    ) -> Cookie;
    fn xcb_grab_keyboard_reply(conn: *mut Conn, cookie: Cookie, error: *mut *mut GenericError) -> *mut GrabReply;
    fn xcb_grab_pointer(
        conn: *mut Conn,
        owner_events: u8,
        grab_window: u32,
        event_mask: u16,
        pointer_mode: u8,
        keyboard_mode: u8,
        confine_to: u32,
        cursor: u32,
        time: u32,
    ) -> Cookie;
    fn xcb_grab_pointer_reply(conn: *mut Conn, cookie: Cookie, error: *mut *mut GenericError) -> *mut GrabReply;
    fn xcb_ungrab_keyboard(conn: *mut Conn, time: u32) -> Cookie;
    fn xcb_ungrab_pointer(conn: *mut Conn, time: u32) -> Cookie;
    fn xcb_create_window(
        conn: *mut Conn,
        depth: u8,
        wid: u32,
        parent: u32,
        x: i16,
        y: i16,
        width: u16,
        height: u16,
        border_width: u16,
        window_class: u16,
        visual: u32,
        value_mask: u32,
        value_list: *const u32,
    ) -> Cookie;
    fn xcb_destroy_window(conn: *mut Conn, window: u32) -> Cookie;
    fn xcb_map_window(conn: *mut Conn, window: u32) -> Cookie;
    fn xcb_create_gc(conn: *mut Conn, cid: u32, drawable: u32, value_mask: u32, value_list: *const u32) -> Cookie;
    fn xcb_free_gc(conn: *mut Conn, gc: u32) -> Cookie;
    fn xcb_create_pixmap(conn: *mut Conn, depth: u8, pid: u32, drawable: u32, width: u16, height: u16) -> Cookie;
    fn xcb_free_pixmap(conn: *mut Conn, pixmap: u32) -> Cookie;
    fn xcb_poly_fill_rectangle(
        conn: *mut Conn,
        drawable: u32,
        gc: u32,
        rects_len: u32,
        rects: *const XRect,
    ) -> Cookie;
    #[allow(clippy::too_many_arguments)]
    fn xcb_create_pixmap_cursor(
        conn: *mut Conn,
        cursor: u32,
        source: u32,
        mask: u32,
        fg_r: u16,
        fg_g: u16,
        fg_b: u16,
        bg_r: u16,
        bg_g: u16,
        bg_b: u16,
        x: u16,
        y: u16,
    ) -> Cookie;
    fn xcb_free_cursor(conn: *mut Conn, cursor: u32) -> Cookie;
    fn xcb_get_image(
        conn: *mut Conn,
        format: u8,
        drawable: u32,
        x: i16,
        y: i16,
        width: u16,
        height: u16,
        plane_mask: u32,
    ) -> Cookie;
    fn xcb_get_image_reply(conn: *mut Conn, cookie: Cookie, error: *mut *mut GenericError) -> *mut GetImageReply;
    #[allow(clippy::too_many_arguments)]
    fn xcb_put_image(
        conn: *mut Conn,
        format: u8,
        drawable: u32,
        gc: u32,
        width: u16,
        height: u16,
        dst_x: i16,
        dst_y: i16,
        left_pad: u8,
        depth: u8,
        data_len: u16,
        data: *const u8,
    ) -> Cookie;
    fn xcb_change_window_attributes(
        conn: *mut Conn,
        window: u32,
        value_mask: u32,
        value_list: *const u32,
    ) -> Cookie;
    fn xcb_change_property(
        conn: *mut Conn,
        mode: u8,
        window: u32,
        property: u32,
        type_: u32,
        format: u8,
        data_len: u32,
        data: *const u8,
    ) -> Cookie;
    fn xcb_set_selection_owner(conn: *mut Conn, owner: u32, selection: u32, time: u32) -> Cookie;
    fn xcb_send_event(
        conn: *mut Conn,
        propagate: u8,
        destination: u32,
        event_mask: u32,
        event: *const c_char,
    ) -> Cookie;
    fn xcb_get_keyboard_mapping(
        conn: *mut Conn,
        first_keycode: u8,
        count: u8,
    ) -> Cookie;
    fn xcb_get_keyboard_mapping_reply(
        conn: *mut Conn,
        cookie: Cookie,
        error: *mut *mut GenericError,
    ) -> *mut GetKeyboardMappingReply;
}

#[link(name = "c")]
extern "C" {
    fn free(ptr: *mut c_void);
    fn malloc_trim(pad: usize) -> c_int;
    fn fork() -> c_int;
    fn setsid() -> c_int;
    fn time(t: *mut i64) -> i64;
    fn localtime_r(timep: *const i64, result: *mut Tm) -> *mut Tm;
    // Save-file dialog helper (fork/exec zenity or kdialog; see
    // run_file_dialog). Plain pipes + waitpid keep this dependency-free:
    // no GTK/Qt libraries are linked into the daemon.
    fn pipe(fds: *mut c_int) -> c_int;
    fn dup2(oldfd: c_int, newfd: c_int) -> c_int;
    fn close(fd: c_int) -> c_int;
    fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
    fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
    fn execvp(file: *const c_char, argv: *const *const c_char) -> c_int;
    fn _exit(status: c_int) -> !;
    fn __errno_location() -> *mut c_int;
}

/// EINTR retry predicate for the read/waitpid loops in the save dialog.
fn interrupted() -> bool {
    unsafe { *__errno_location() == 4 } // EINTR
}

pub fn attach_parent_console() {}

pub fn local_now() -> (i32, u32, u32, u32, u32, u32) {
    unsafe {
        let mut now: i64 = 0;
        time(&mut now);
        let mut tm: Tm = std::mem::zeroed();
        if !localtime_r(&now, &mut tm).is_null() && tm.tm_year != 0 {
            return (
                tm.tm_year + 1900,
                (tm.tm_mon + 1) as u32,
                tm.tm_mday as u32,
                tm.tm_hour as u32,
                tm.tm_min as u32,
                tm.tm_sec as u32,
            );
        }
    }
    crate::frame::utc_now()
}

fn default_save_dir() -> PathBuf {
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() {
            return PathBuf::from(home).join("Pictures").join("Screenshots");
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn trim() {
    unsafe {
        malloc_trim(0);
    }
}

// ---- event byte helpers (events are fixed 32-byte wire structs) ----

fn ev_u8(ev: &[u8; 32], off: usize) -> u8 {
    ev[off]
}
fn ev_u16(ev: &[u8; 32], off: usize) -> u16 {
    u16::from_le_bytes([ev[off], ev[off + 1]])
}
fn ev_i16(ev: &[u8; 32], off: usize) -> i16 {
    i16::from_le_bytes([ev[off], ev[off + 1]])
}
fn ev_u32(ev: &[u8; 32], off: usize) -> u32 {
    u32::from_le_bytes([ev[off], ev[off + 1], ev[off + 2], ev[off + 3]])
}
fn put_u32(ev: &mut [u8; 32], off: usize, v: u32) {
    ev[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

struct Atoms {
    clipboard: u32,
    targets: u32,
    image_png: u32,
    incr: u32,
}

struct Incr {
    window: u32,
    property: u32,
    target: u32,
    data: Vec<u8>,
    offset: usize,
}

enum FrameSource {
    /// Owned xcb_get_image reply allocation: base pointer + data pointer.
    Reply { base: *mut u8, data: *const u8 },
    Owned(Vec<u8>),
}

impl FrameSource {
    fn data_ptr(&self) -> *const u8 {
        match self {
            FrameSource::Reply { data, .. } => *data,
            FrameSource::Owned(v) => v.as_ptr(),
        }
    }
}

impl Drop for FrameSource {
    fn drop(&mut self) {
        if let FrameSource::Reply { base, .. } = self {
            unsafe {
                free(*base as *mut c_void);
            }
        }
    }
}

type SelRect = (i32, i32, i32, i32); // l, t, r, b (exclusive)

struct Overlay {
    window: u32,
    gc: u32,
    cursor: u32,
    frame: FrameSource,
    frame_stride: usize,
    sel: Option<SelRect>,
    dragging: bool,
    drag_start: (i32, i32),
    drag_cur: (i32, i32),
    first_expose_pending: bool,
    scratch: Vec<u8>,
}

impl Overlay {
    fn current_rect(&self, width: i32, height: i32) -> Option<SelRect> {
        if self.dragging {
            let (x0, y0) = self.drag_start;
            let (x1, y1) = self.drag_cur;
            Some((
                x0.min(x1).clamp(0, width),
                y0.min(y1).clamp(0, height),
                x0.max(x1).clamp(0, width),
                y0.max(y1).clamp(0, height),
            ))
        } else {
            Some(self.sel.unwrap_or((0, 0, width, height)))
        }
    }
}

struct Daemon {
    conn: *mut Conn,
    root: u32,
    depth: u8,
    visual: u32,
    width: u32,
    height: u32,
    byte_order: u8,
    atoms: Atoms,
    owner_window: u32,
    hotkey_keycodes: Vec<u8>,
    return_keycode: Option<u8>,
    kp_enter_keycode: Option<u8>,
    escape_keycode: Option<u8>,
    c_keycode: Option<u8>,
    s_keycode: Option<u8>,
    save_dir: PathBuf,
    clipboard: Option<Frame>,
    incr: Option<Incr>,
    pending_request: Option<[u8; 32]>,
}

fn intern_atom(conn: *mut Conn, name: &[u8]) -> u32 {
    unsafe {
        let cookie = xcb_intern_atom(conn, 0, name.len() as u16, name.as_ptr() as *const c_char);
        let mut err: *mut GenericError = null_mut();
        let reply = xcb_intern_atom_reply(conn, cookie, &mut err);
        if reply.is_null() {
            if !err.is_null() {
                free(err as *mut c_void);
            }
            return 0;
        }
        let atom = (*reply).atom;
        free(reply as *mut c_void);
        atom
    }
}

fn check_void(conn: *mut Conn, cookie: Cookie) -> bool {
    unsafe {
        let err = xcb_request_check(conn, cookie);
        if err.is_null() {
            true
        } else {
            free(err as *mut c_void);
            false
        }
    }
}

fn modifiers_for(hk: &Hotkey) -> u16 {
    let mut m = 0u16;
    if hk.ctrl {
        m |= MOD_CONTROL_BIT;
    }
    if hk.alt {
        m |= MOD_1_BIT;
    }
    if hk.shift {
        m |= MOD_SHIFT_BIT;
    }
    if hk.super_key {
        m |= MOD_4_BIT;
    }
    m
}

fn keysym_for(key: &Key) -> u32 {
    match key {
        Key::Char(b) => b.to_ascii_lowercase() as u32,
        Key::F(n) => 0xFFBE + (*n as u32 - 1),
        Key::PrintScreen => 0xFF61,
        Key::Insert => 0xFF63,
        Key::Delete => 0xFFFF,
        Key::Home => 0xFF50,
        Key::End => 0xFF57,
    }
}

/// Find the keycode producing `keysym` from the keyboard mapping.
/// Mapping layout: row per keycode, `per` keysyms each (index 0 = unshifted).
fn find_keycode(conn: *mut Conn, min_kc: u8, max_kc: u8, keysym: u32) -> Option<u8> {
    unsafe {
        let count = (max_kc as u16 - min_kc as u16 + 1) as u8;
        let cookie = xcb_get_keyboard_mapping(conn, min_kc, count);
        let mut err: *mut GenericError = null_mut();
        let reply = xcb_get_keyboard_mapping_reply(conn, cookie, &mut err);
        if reply.is_null() {
            if !err.is_null() {
                free(err as *mut c_void);
            }
            return None;
        }
        let per = (*reply).keysyms_per_keycode as usize;
        let base = (reply as *const u8).add(8) as *const u32;
        let total = count as usize * per;
        let slice = std::slice::from_raw_parts(base, total);
        let mut found = None;
        for (i, &ks) in slice.iter().enumerate() {
            if ks == keysym {
                found = Some(min_kc + (i / per.max(1)) as u8);
                break;
            }
        }
        free(reply as *mut c_void);
        found
    }
}

fn create_window(
    conn: *mut Conn,
    parent: u32,
    x: i16,
    y: i16,
    w: u16,
    h: u16,
    depth: u8,
    visual: u32,
    event_mask: u32,
    override_redirect: bool,
) -> u32 {
    unsafe {
        let wid = xcb_generate_id(conn);
        let (mask, values): (u32, [u32; 2]) = if override_redirect {
            (CW_EVENT_MASK | CW_OVERRIDE_REDIRECT, [event_mask, 1])
        } else if event_mask != 0 {
            (CW_EVENT_MASK, [event_mask, 0])
        } else {
            (0, [0, 0])
        };
        let list_ptr = if mask == 0 { null() } else { values.as_ptr() };
        xcb_create_window(
            conn, depth, wid, parent, x, y, w, h, 0, 1, visual, mask, list_ptr,
        );
        wid
    }
}

fn grab_status(conn: *mut Conn, cookie: Cookie, is_keyboard: bool) -> i32 {
    unsafe {
        let mut err: *mut GenericError = null_mut();
        let reply = if is_keyboard {
            xcb_grab_keyboard_reply(conn, cookie, &mut err)
        } else {
            xcb_grab_pointer_reply(conn, cookie, &mut err)
        };
        if reply.is_null() {
            if !err.is_null() {
                free(err as *mut c_void);
            }
            return 1;
        }
        let status = (*reply).status as i32;
        free(reply as *mut c_void);
        status
    }
}

/// Colour of the selection border at (x, y), or None for selection content.
/// Matches the original draw order: 2px black inner edge, then a 1px white
/// inset line for selections large enough to hold it.
fn selection_border_color(x: i32, y: i32, l: i32, t: i32, r: i32, b: i32) -> Option<[u8; 4]> {
    let w = r - l;
    let h = b - t;
    if w > 6 && h > 6 {
        let white = ((y == t + 2 || y == b - 3) && x >= l + 2 && x <= r - 3)
            || ((x == l + 2 || x == r - 3) && y >= t + 2 && y <= b - 3);
        if white {
            return Some([255, 255, 255, 255]);
        }
    }
    if x < l + 2 || x >= r - 2 || y < t + 2 || y >= b - 2 {
        Some([0, 0, 0, 255])
    } else {
        None
    }
}

fn union_rect(a: Option<SelRect>, b: Option<SelRect>, width: i32, height: i32) -> Option<SelRect> {
    let mut out: Option<SelRect> = None;
    for rect in [a, b].into_iter().flatten() {
        let (l, t, r, b) = rect;
        if r <= l || b <= t {
            continue;
        }
        out = Some(match out {
            Some((ol, ot, or, ob)) => (ol.min(l), ot.min(t), or.max(r), ob.max(b)),
            None => (l, t, r, b),
        });
    }
    let (l, t, r, b) = out?;
    let l = l.clamp(0, width);
    let t = t.clamp(0, height);
    let r = r.clamp(0, width);
    let b = b.clamp(0, height);
    if r > l && b > t {
        Some((l, t, r, b))
    } else {
        None
    }
}

/// Composite `region` of the overlay in a single pass: dimmed frame outside
/// the current selection, full brightness inside, plus the border. Every
/// pixel is written exactly once with its final colour, so resizing the
/// selection never flashes an intermediate dimmed/bright state.
fn paint_region(d: &Daemon, ov: &mut Overlay, region: SelRect) {
    let width = d.width as i32;
    let height = d.height as i32;
    let l = region.0.clamp(0, width);
    let t = region.1.clamp(0, height);
    let r = region.2.clamp(0, width);
    let b = region.3.clamp(0, height);
    let rw = (r - l) as u32;
    let rh = (b - t) as u32;
    if rw == 0 || rh == 0 {
        return;
    }
    let sel = if ov.dragging || ov.sel.is_some() {
        ov.current_rect(width, height)
            .filter(|s| s.2 > s.0 && s.3 > s.1)
    } else {
        None
    };
    let frame_stride = ov.frame_stride;
    let data_ptr = ov.frame.data_ptr();
    let (window, gc) = (ov.window, ov.gc);
    let scratch = &mut ov.scratch;
    let row_bytes = rw as usize * 4;
    let (tile_w, tile_h) = if row_bytes > 60_000 {
        (15_000u32, 1u32)
    } else {
        let rows = (60_000 / row_bytes).max(1) as u32;
        (rw, rows.min(rh))
    };
    unsafe {
        let mut ly = 0u32;
        while ly < rh {
            let cur_h = tile_h.min(rh - ly);
            let mut lx = 0u32;
            while lx < rw {
                let cur_w = tile_w.min(rw - lx);
                let dx = l + lx as i32;
                let dy = t + ly as i32;
                let tile_r = dx + cur_w as i32;
                let tile_b = dy + cur_h as i32;
                let tile_row_bytes = cur_w as usize * 4;
                let need = tile_row_bytes * cur_h as usize;
                scratch.clear();
                scratch.resize(need, 0);
                // 0 = dimmed, 1 = bright interior, 2 = mixed (border/edge tile)
                let mode = match sel {
                    Some((sl, st, sr, sb)) if dx < sr && tile_r > sl && dy < sb && tile_b > st => {
                        if dx >= sl + 3 && tile_r <= sr - 3 && dy >= st + 3 && tile_b <= sb - 3 {
                            1
                        } else {
                            2
                        }
                    }
                    _ => 0,
                };
                for row in 0..cur_h as usize {
                    let y = dy + row as i32;
                    let src_off = (dy + row as i32) as usize * frame_stride + dx as usize * 4;
                    let src = std::slice::from_raw_parts(data_ptr.add(src_off), tile_row_bytes);
                    let dst_off = row * tile_row_bytes;
                    let dst = &mut scratch[dst_off..dst_off + tile_row_bytes];
                    match mode {
                        1 => dst.copy_from_slice(src),
                        0 => {
                            for (dpx, spx) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                                dpx[0] = ((spx[0] as u16 * 3) >> 2) as u8;
                                dpx[1] = ((spx[1] as u16 * 3) >> 2) as u8;
                                dpx[2] = ((spx[2] as u16 * 3) >> 2) as u8;
                                dpx[3] = 255;
                            }
                        }
                        _ => {
                            let (sl, st, sr, sb) = sel.unwrap();
                            for (col, (dpx, spx)) in
                                dst.chunks_exact_mut(4).zip(src.chunks_exact(4)).enumerate()
                            {
                                let x = dx + col as i32;
                                if x >= sl && x < sr && y >= st && y < sb {
                                    if let Some(color) =
                                        selection_border_color(x, y, sl, st, sr, sb)
                                    {
                                        dpx.copy_from_slice(&color);
                                    } else {
                                        dpx.copy_from_slice(spx);
                                    }
                                } else {
                                    dpx[0] = ((spx[0] as u16 * 3) >> 2) as u8;
                                    dpx[1] = ((spx[1] as u16 * 3) >> 2) as u8;
                                    dpx[2] = ((spx[2] as u16 * 3) >> 2) as u8;
                                    dpx[3] = 255;
                                }
                            }
                        }
                    }
                }
                xcb_put_image(
                    d.conn,
                    IMAGE_FORMAT_ZPIXMAP,
                    window,
                    gc,
                    cur_w as u16,
                    cur_h as u16,
                    dx as i16,
                    dy as i16,
                    0,
                    d.depth,
                    need as u16,
                    scratch.as_ptr(),
                );
                lx += cur_w;
            }
            ly += cur_h;
        }
    }
}

fn paint_overlay(d: &Daemon, ov: &mut Overlay) {
    paint_region(d, ov, (0, 0, d.width as i32, d.height as i32));
}

fn extract_crop(d: &Daemon, ov: &Overlay, rect: SelRect) -> Option<Frame> {
    let (l, t, r, b) = rect;
    let (w, h) = ((r - l) as u32, (b - t) as u32);
    if w == 0 || h == 0 {
        return None;
    }
    let mut out = vec![0u8; (w * h * 4) as usize];
    let data_ptr = ov.frame.data_ptr();
    unsafe {
        for row in 0..h as usize {
            let src_off = (t as usize + row) * ov.frame_stride + (l as usize) * 4;
            let src = std::slice::from_raw_parts(data_ptr.add(src_off), (w * 4) as usize);
            out[row * (w as usize * 4)..(row + 1) * (w as usize * 4)].copy_from_slice(src);
        }
    }
    for px in out.chunks_exact_mut(4) {
        px[3] = 255;
    }
    let _ = d;
    Some(Frame { width: w, height: h, pixels: out })
}

fn close_overlay(d: &Daemon, overlay: &mut Option<Overlay>) {
    if let Some(ov) = overlay.take() {
        unsafe {
            xcb_ungrab_pointer(d.conn, CURRENT_TIME);
            xcb_ungrab_keyboard(d.conn, CURRENT_TIME);
            xcb_destroy_window(d.conn, ov.window);
            xcb_free_gc(d.conn, ov.gc);
            if ov.cursor != 0 {
                xcb_free_cursor(d.conn, ov.cursor);
            }
            xcb_flush(d.conn);
        }
        // ov.frame (the GetImage reply) is freed by Drop here.
        drop(ov);
        trim();
    }
}

/// A 21x21 precision-select crosshair cursor built from core pixmaps
/// (no font glyphs, no libXcursor dependency). Hotspot at the centre cross.
fn create_crosshair_cursor(conn: *mut Conn, root: u32) -> u32 {
    unsafe {
        let source = xcb_generate_id(conn);
        let mask = xcb_generate_id(conn);
        let gc_src = xcb_generate_id(conn);
        let gc_mask = xcb_generate_id(conn);
        let cursor = xcb_generate_id(conn);
        xcb_create_pixmap(conn, 1, source, root, 21, 21);
        xcb_create_pixmap(conn, 1, mask, root, 21, 21);
        let one = [1u32];
        xcb_create_gc(conn, gc_src, source, GC_FOREGROUND, one.as_ptr());
        xcb_create_gc(conn, gc_mask, mask, GC_FOREGROUND, one.as_ptr());
        let cross = [
            XRect { x: 10, y: 0, width: 1, height: 21 },
            XRect { x: 0, y: 10, width: 21, height: 1 },
        ];
        xcb_poly_fill_rectangle(conn, source, gc_src, cross.len() as u32, cross.as_ptr());
        let full = [XRect { x: 0, y: 0, width: 21, height: 21 }];
        xcb_poly_fill_rectangle(conn, mask, gc_mask, 1, full.as_ptr());
        // Black crosshair on white background, hotspot at the crossing.
        xcb_create_pixmap_cursor(conn, cursor, source, mask, 0, 0, 0, 65535, 65535, 65535, 10, 10);
        xcb_free_pixmap(conn, source);
        xcb_free_pixmap(conn, mask);
        xcb_free_gc(conn, gc_src);
        xcb_free_gc(conn, gc_mask);
        cursor
    }
}

fn start_overlay(d: &Daemon, overlay: &mut Option<Overlay>) {
    if overlay.is_some() {
        return;
    }
    unsafe {
        // --- capture: one GetImage on the root window ---
        let cookie = xcb_get_image(
            d.conn,
            IMAGE_FORMAT_ZPIXMAP,
            d.root,
            0,
            0,
            d.width as u16,
            d.height as u16,
            0xFFFF_FFFF,
        );
        let mut err: *mut GenericError = null_mut();
        let reply = xcb_get_image_reply(d.conn, cookie, &mut err);
        if reply.is_null() {
            if !err.is_null() {
                free(err as *mut c_void);
            }
            eprintln!("oneshot: screen capture failed");
            return;
        }
        let payload = ((*reply).length as usize) * 4;
        let tight = (d.width * 4) as usize;
        let expected = tight * d.height as usize;
        let stride = if payload >= expected {
            tight
        } else if d.height > 0 && payload / d.height as usize >= tight {
            payload / d.height as usize
        } else {
            eprintln!("oneshot: unexpected capture size");
            free(reply as *mut c_void);
            return;
        };
        let data_ptr = (reply as *const u8).add(32);

        let frame_source = if d.byte_order == 1 {
            // MSB-first: bytes are ARGB; swap R/B into a tight BGRA buffer.
            let mut buf = vec![0u8; expected];
            for y in 0..d.height as usize {
                for x in 0..d.width as usize {
                    let s = y * stride + x * 4;
                    let so = data_ptr.add(s);
                    let dst = (y * (d.width as usize) + x) * 4;
                    buf[dst] = *so.add(2);
                    buf[dst + 1] = *so.add(1);
                    buf[dst + 2] = *so.add(0);
                    buf[dst + 3] = 255;
                }
            }
            free(reply as *mut c_void);
            FrameSource::Owned(buf)
        } else {
            FrameSource::Reply { base: reply as *mut u8, data: data_ptr }
        };
        let frame_stride = if d.byte_order == 1 { tight } else { stride };

        // --- overlay window + grabs ---
        let event_mask = MASK_KEY_PRESS | MASK_BUTTON_PRESS | MASK_BUTTON_RELEASE
            | MASK_POINTER_MOTION | MASK_EXPOSURE;
        let window = create_window(
            d.conn, d.root, 0, 0, d.width as u16, d.height as u16,
            d.depth, d.visual, event_mask, true,
        );
        let gc = xcb_generate_id(d.conn);
        xcb_create_gc(d.conn, gc, window, 0, null());
        let cursor = create_crosshair_cursor(d.conn, d.root);
        if cursor != 0 {
            // Precision-select cursor while hovering the overlay; the grab
            // below also carries it, so it shows throughout the drag.
            let vals = [cursor];
            xcb_change_window_attributes(d.conn, window, CW_CURSOR, vals.as_ptr());
        }

        let ptr_cookie = xcb_grab_pointer(
            d.conn, 0, window, event_mask as u16, GRAB_ASYNC, GRAB_ASYNC, 0, cursor, CURRENT_TIME,
        );
        if grab_status(d.conn, ptr_cookie, false) != 0 {
            eprintln!("oneshot: could not grab pointer; aborting overlay");
            xcb_destroy_window(d.conn, window);
            xcb_free_gc(d.conn, gc);
            if cursor != 0 {
                xcb_free_cursor(d.conn, cursor);
            }
            drop(frame_source);
            xcb_flush(d.conn);
            return;
        }
        let kbd_cookie = xcb_grab_keyboard(
            d.conn, 0, window, CURRENT_TIME, GRAB_ASYNC, GRAB_ASYNC,
        );
        if grab_status(d.conn, kbd_cookie, true) != 0 {
            eprintln!("oneshot: could not grab keyboard; aborting overlay");
            xcb_ungrab_pointer(d.conn, CURRENT_TIME);
            xcb_destroy_window(d.conn, window);
            xcb_free_gc(d.conn, gc);
            if cursor != 0 {
                xcb_free_cursor(d.conn, cursor);
            }
            drop(frame_source);
            xcb_flush(d.conn);
            return;
        }

        xcb_map_window(d.conn, window);

        let mut ov = Overlay {
            window,
            gc,
            cursor,
            frame: frame_source,
            frame_stride,
            sel: None,
            dragging: false,
            drag_start: (0, 0),
            drag_cur: (0, 0),
            first_expose_pending: true,
            scratch: Vec::with_capacity(65_536),
        };
        // Paint BEFORE flush: map + first-frame pixels go out in one batch.
        paint_overlay(d, &mut ov);
        *overlay = Some(ov);
        xcb_flush(d.conn);
    }
}

fn confirm_copy(d: &mut Daemon, overlay: &mut Option<Overlay>) {
    let crop = {
        let ov = match overlay.as_ref() {
            Some(o) => o,
            None => return,
        };
        let rect = match ov.current_rect(d.width as i32, d.height as i32) {
            Some(r) => r,
            None => return,
        };
        match extract_crop(d, ov, rect) {
            Some(f) => f,
            None => return,
        }
    };
    close_overlay(d, overlay);
    d.incr = None;
    d.pending_request = None;
    d.clipboard = Some(crop);
    unsafe {
        xcb_set_selection_owner(d.conn, d.owner_window, d.atoms.clipboard, CURRENT_TIME);
        xcb_flush(d.conn);
    }
}

/// Outcome of running an external save-file dialog program.
enum SavePrompt {
    Path(PathBuf),
    /// The user dismissed the dialog; the save is aborted.
    Cancelled,
    /// The program is not installed (or failed to run); try the next one.
    Unavailable,
}

/// Run `argv[0]` as a save-file dialog, capturing the chosen path from
/// its stdout (zenity/kdialog print it there and exit 0; cancelling
/// exits 1). The dialog is a separate process: the daemon stays free
/// of any GTK/Qt dependency, at the cost of the dialog being whatever
/// tool the desktop provides. Blocks until the dialog closes; X
/// events simply queue in the socket meanwhile.
fn run_file_dialog(argv: Vec<String>) -> SavePrompt {
    let program = argv.first().cloned().unwrap_or_default();
    let Ok(argv_c): Result<Vec<CString>, _> =
        argv.iter().map(|a| CString::new(a.as_str())).collect()
    else {
        return SavePrompt::Unavailable;
    };
    let mut argv_ptrs: Vec<*const c_char> =
        argv_c.iter().map(|a| a.as_ptr()).collect();
    argv_ptrs.push(null());

    unsafe {
        let mut fds = [0 as c_int; 2];
        if pipe(fds.as_mut_ptr()) != 0 {
            return SavePrompt::Unavailable;
        }
        match fork() {
            -1 => {
                close(fds[0]);
                close(fds[1]);
                SavePrompt::Unavailable
            }
            0 => {
                // Child: stdout -> pipe, then replace the image. Only
                // async-signal-safe calls between fork and exec.
                close(fds[0]);
                dup2(fds[1], 1);
                close(fds[1]);
                execvp(argv_ptrs[0], argv_ptrs.as_ptr());
                _exit(127); // exec failed: program not installed
            }
            pid => {
                close(fds[1]);
                let mut out: Vec<u8> = Vec::new();
                let mut buf = [0u8; 512];
                loop {
                    let n = read(fds[0], buf.as_mut_ptr() as *mut c_void, buf.len());
                    if n > 0 {
                        out.extend_from_slice(&buf[..n as usize]);
                    } else if n < 0 && interrupted() {
                        continue; // EINTR: retry
                    } else {
                        break; // EOF (or a real error: keep what we have)
                    }
                }
                close(fds[0]);
                let mut status = 0 as c_int;
                while waitpid(pid, &mut status, 0) < 0 && interrupted() {
                    // EINTR: a signal landed while waiting; keep waiting.
                    // Any other error falls through with status still 0,
                    // which reads as a successful exit with no output and
                    // is treated as a cancellation below.
                }
                if status & 0x7f != 0 {
                    SavePrompt::Cancelled // killed by a signal
                } else {
                    match (status >> 8) & 0xff {
                        0 => {
                            let text = String::from_utf8_lossy(&out);
                            let chosen = text.trim();
                            match chosen.lines().next() {
                                Some(line) if !line.is_empty() => {
                                    SavePrompt::Path(PathBuf::from(line))
                                }
                                _ => SavePrompt::Cancelled,
                            }
                        }
                        127 => SavePrompt::Unavailable,
                        1 => SavePrompt::Cancelled,
                        other => {
                            eprintln!("oneshot: {program} exited with status {other}");
                            SavePrompt::Unavailable
                        }
                    }
                }
            }
        }
    }
}

/// Ask the user where to save via the desktop's file dialog
/// (zenity, then kdialog), pre-filled with `suggested`. Returns None
/// only when the user cancels. When no dialog program is installed
/// at all, fall back to the suggested path in the save directory so
/// Ctrl+S still works on minimal installs (with a warning).
fn prompt_for_save_path(suggested: &std::path::Path) -> Option<PathBuf> {
    let suggested_str = suggested.to_string_lossy().into_owned();
    let start_dir = suggested
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let attempts: Vec<Vec<String>> = vec![
        vec![
            "zenity".to_string(),
            "--file-selection".to_string(),
            "--save".to_string(),
            "--title=Save screenshot".to_string(),
            format!("--filename={suggested_str}"),
        ],
        vec![
            "kdialog".to_string(),
            "--getsavefilename".to_string(),
            start_dir,
            "PNG image (*.png)".to_string(),
        ],
    ];
    for argv in attempts {
        match run_file_dialog(argv) {
            // The dialog may also have appended a ".png" preference the
            // user stripped, leaving a bare filename.
            SavePrompt::Path(p) => return Some(crate::frame::with_png_extension(p)),
            SavePrompt::Cancelled => return None,
            SavePrompt::Unavailable => continue,
        }
    }
    eprintln!(
        "oneshot: no save-dialog program found (install zenity for a file \
         dialog); saving to {}",
        suggested.display()
    );
    Some(suggested.to_path_buf())
}

fn confirm_save(d: &mut Daemon, overlay: &mut Option<Overlay>) {
    let crop = {
        let ov = match overlay.as_ref() {
            Some(o) => o,
            None => return,
        };
        let rect = match ov.current_rect(d.width as i32, d.height as i32) {
            Some(r) => r,
            None => return,
        };
        match extract_crop(d, ov, rect) {
            Some(f) => f,
            None => return,
        }
    };
    // Close the overlay (releasing the pointer/keyboard grabs) before
    // the dialog opens, or the dialog could never take focus.
    close_overlay(d, overlay);
    // save_dir is now only the dialog's starting folder. Create it so
    // the suggested filename opens in place; if that fails the dialog
    // still opens in its own default folder.
    if std::fs::create_dir_all(&d.save_dir).is_err() {
        eprintln!("oneshot: cannot create save directory {}", d.save_dir.display());
    }
    let suggested = crate::frame::timestamped_path(&d.save_dir);
    let Some(path) = prompt_for_save_path(&suggested) else {
        return;
    };
    if let Err(e) = crop.save_png(&path) {
        eprintln!("oneshot: failed to save {}: {e}", path.display());
    }
}

fn send_selection_notify(
    d: &Daemon,
    requestor: u32,
    selection: u32,
    target: u32,
    property: u32,
    time: u32,
) {
    let mut buf = [0u8; 32];
    buf[0] = 31; // SelectionNotify
    put_u32(&mut buf, 4, time);
    put_u32(&mut buf, 8, d.owner_window);
    put_u32(&mut buf, 12, requestor);
    put_u32(&mut buf, 16, selection);
    put_u32(&mut buf, 20, target);
    put_u32(&mut buf, 24, property);
    unsafe {
        xcb_send_event(d.conn, 0, requestor, 0, buf.as_ptr() as *const c_char);
    }
}

fn serve_image_png_request(d: &mut Daemon, requestor: u32, property: u32, target: u32, time: u32, selection: u32) {
    let png = match d.clipboard.as_ref() {
        Some(f) => crate::png::png_to_vec(f),
        None => {
            send_selection_notify(d, requestor, selection, target, 0, time);
            return;
        }
    };
    unsafe {
        if png.len() <= 100_000 {
            xcb_change_property(
                d.conn, 0, requestor, property, target, 8,
                png.len() as u32, png.as_ptr(),
            );
            send_selection_notify(d, requestor, selection, target, property, time);
        } else {
            // INCR: announce total size, then append chunks as the
            // requestor deletes each one (PropertyNotify drives us).
            let masks = [MASK_PROPERTY_CHANGE];
            xcb_change_window_attributes(d.conn, requestor, CW_EVENT_MASK, masks.as_ptr());
            let total = png.len() as u32;
            xcb_change_property(
                d.conn, 0, requestor, property, d.atoms.incr, 32,
                1, total.to_le_bytes().as_ptr(),
            );
            send_selection_notify(d, requestor, selection, target, property, time);
            d.incr = Some(Incr { window: requestor, property, target, data: png, offset: 0 });
        }
        xcb_flush(d.conn);
    }
}

fn handle_selection_request(d: &mut Daemon, ev: &[u8; 32]) {
    let time = ev_u32(ev, 4);
    let requestor = ev_u32(ev, 12);
    let selection = ev_u32(ev, 16);
    let target = ev_u32(ev, 20);
    let property = ev_u32(ev, 24);

    if selection != d.atoms.clipboard {
        send_selection_notify(d, requestor, selection, target, 0, time);
        unsafe {
            xcb_flush(d.conn);
        }
        return;
    }
    if target == d.atoms.targets {
        let list = [d.atoms.targets, d.atoms.image_png];
        unsafe {
            xcb_change_property(
                d.conn, 0, requestor, property, XA_ATOM, 32,
                list.len() as u32, list.as_ptr() as *const u8,
            );
            send_selection_notify(d, requestor, selection, target, property, time);
            xcb_flush(d.conn);
        }
    } else if target == d.atoms.image_png {
        if d.incr.is_some() {
            // One transfer at a time; queue a single follow-up request.
            if d.pending_request.is_none() {
                d.pending_request = Some(*ev);
            } else {
                send_selection_notify(d, requestor, selection, target, 0, time);
                unsafe {
                    xcb_flush(d.conn);
                }
            }
            return;
        }
        serve_image_png_request(d, requestor, property, target, time, selection);
    } else {
        send_selection_notify(d, requestor, selection, target, 0, time);
        unsafe {
            xcb_flush(d.conn);
        }
    }
}

fn handle_property_notify(d: &mut Daemon, ev: &[u8; 32]) {
    let window = ev_u32(ev, 8);
    let atom = ev_u32(ev, 12);
    let state = ev_u8(ev, 20); // 0 = NewValue, 1 = Delete
    if state != 1 {
        return;
    }
    // Deleting the property is the requestor's "ready for the next chunk".
    let finished = {
        let incr = match d.incr.as_mut() {
            Some(i) if i.window == window && i.property == atom => i,
            _ => return,
        };
        let remaining = incr.data.len() - incr.offset;
        if remaining > 0 {
            let n = remaining.min(65_536);
            let (w, p, t) = (incr.window, incr.property, incr.target);
            let ptr = unsafe { incr.data.as_ptr().add(incr.offset) };
            unsafe {
                xcb_change_property(d.conn, 2, w, p, t, 8, n as u32, ptr);
            }
            incr.offset += n;
            false
        } else {
            // EOF: a zero-length append.
            let (w, p, t) = (incr.window, incr.property, incr.target);
            let dummy = [0u8; 1];
            unsafe {
                xcb_change_property(d.conn, 2, w, p, t, 8, 0, dummy.as_ptr());
            }
            true
        }
    };
    unsafe {
        xcb_flush(d.conn);
    }
    if finished {
        d.incr = None;
        if let Some(pending) = d.pending_request.take() {
            handle_selection_request(d, &pending);
        }
    }
}

fn handle_selection_clear(d: &mut Daemon, ev: &[u8; 32]) {
    let selection = ev_u32(ev, 12);
    if selection == d.atoms.clipboard {
        d.clipboard = None;
        d.incr = None;
        d.pending_request = None;
        trim();
    }
}

pub fn run(cfg: Config) -> i32 {
    if cfg.daemonize {
        unsafe {
            let pid = fork();
            if pid > 0 {
                return 0; // parent: done
            }
            if pid == 0 {
                setsid();
            }
            // pid < 0: fork failed; continue in foreground.
        }
    }

    unsafe {
        let mut screen_number: c_int = -1;
        let conn = xcb_connect(null(), &mut screen_number);
        if conn.is_null() || xcb_connection_has_error(conn) != 0 {
            eprintln!("oneshot: cannot connect to X11 server (is DISPLAY set?)");
            if !conn.is_null() {
                xcb_disconnect(conn);
            }
            return 1;
        }

        let setup = xcb_get_setup(conn);
        if setup.is_null() {
            eprintln!("oneshot: no X11 setup");
            xcb_disconnect(conn);
            return 1;
        }
        let setup_ref = &*setup;
        let min_kc = setup_ref.min_keycode;
        let max_kc = setup_ref.max_keycode;
        let byte_order = setup_ref.image_byte_order;
        let mut iter = xcb_setup_roots_iterator(setup);
        if iter.data.is_null() {
            eprintln!("oneshot: X11 screen not found");
            xcb_disconnect(conn);
            return 1;
        }
        let (root, depth, visual, width, height) = {
            let s = &*iter.data;
            (s.root, s.root_depth, s.root_visual, s.width_in_pixels as u32, s.height_in_pixels as u32)
        };
        let _ = &mut iter;
        if width == 0 || height == 0 {
            eprintln!("oneshot: X11 screen has zero size");
            xcb_disconnect(conn);
            return 1;
        }

        // One-time setup at startup (idle), not on the capture hot path.
        let atoms = Atoms {
            clipboard: intern_atom(conn, b"CLIPBOARD\0"),
            targets: intern_atom(conn, b"TARGETS\0"),
            image_png: intern_atom(conn, b"image/png\0"),
            incr: intern_atom(conn, b"INCR\0"),
        };
        if atoms.clipboard == 0 || atoms.targets == 0 || atoms.image_png == 0 || atoms.incr == 0 {
            eprintln!("oneshot: failed to intern clipboard atoms");
            xcb_disconnect(conn);
            return 1;
        }

        let owner_window = create_window(conn, root, 0, 0, 1, 1, depth, visual, 0, false);

        let mut d = Daemon {
            conn,
            root,
            depth,
            visual,
            width,
            height,
            byte_order,
            atoms,
            owner_window,
            hotkey_keycodes: Vec::new(),
            return_keycode: find_keycode(conn, min_kc, max_kc, 0xFF0D),
            kp_enter_keycode: find_keycode(conn, min_kc, max_kc, 0xFF8D),
            escape_keycode: find_keycode(conn, min_kc, max_kc, 0xFF1B),
            c_keycode: find_keycode(conn, min_kc, max_kc, b'c' as u32),
            s_keycode: find_keycode(conn, min_kc, max_kc, b's' as u32),
            save_dir: cfg.save_dir.clone().unwrap_or_else(default_save_dir),
            clipboard: None,
            incr: None,
            pending_request: None,
        };

        // Register hotkey grabs (with CapsLock/NumLock variants, since the
        // lock modifiers otherwise silently break grabs).
        let mut any_registered = false;
        let mut specified_failed = false;
        for hk in &cfg.hotkeys {
            let ks = keysym_for(&hk.key);
            let kc = match find_keycode(conn, min_kc, max_kc, ks) {
                Some(v) => v,
                None => {
                    eprintln!("oneshot: no keycode for keysym {ks:#x}; skipping hotkey");
                    if cfg.key_specified {
                        specified_failed = true;
                    }
                    continue;
                }
            };
            let base = modifiers_for(hk);
            let variants = [base, base | MOD_LOCK_BIT, base | MOD_2_BIT, base | MOD_LOCK_BIT | MOD_2_BIT];
            let mut first: Option<Cookie> = None;
            for &m in &variants {
                let cookie = xcb_grab_key(conn, 0, root, m, kc, GRAB_ASYNC, GRAB_ASYNC);
                if first.is_none() {
                    first = Some(cookie);
                }
            }
            xcb_flush(conn);
            let ok = match first {
                Some(c) => check_void(conn, c),
                None => false,
            };
            if ok {
                any_registered = true;
                if !d.hotkey_keycodes.contains(&kc) {
                    d.hotkey_keycodes.push(kc);
                }
            } else {
                eprintln!("oneshot: hotkey already grabbed by another application");
                if cfg.key_specified {
                    specified_failed = true;
                }
            }
        }
        if !any_registered || specified_failed {
            eprintln!("oneshot: no usable hotkey; exiting");
            xcb_destroy_window(conn, owner_window);
            xcb_disconnect(conn);
            return 1;
        }
        xcb_flush(conn);

        // Main loop: block until the server wakes us. Zero idle CPU.
        let mut overlay: Option<Overlay> = None;
        loop {
            let ev_ptr = xcb_wait_for_event(conn);
            if ev_ptr.is_null() {
                break;
            }
            let mut ev = [0u8; 32];
            std::ptr::copy_nonoverlapping(ev_ptr as *const u8, ev.as_mut_ptr(), 32);
            free(ev_ptr);
            let typ = ev_u8(&ev, 0) & 0x7F;

            match typ {
                EVENT_SELECTION_REQUEST => handle_selection_request(&mut d, &ev),
                EVENT_SELECTION_CLEAR => handle_selection_clear(&mut d, &ev),
                EVENT_PROPERTY_NOTIFY => handle_property_notify(&mut d, &ev),
                EVENT_KEY_PRESS => {
                    let kc = ev_u8(&ev, 1);
                    let state = ev_u16(&ev, 28);
                    if overlay.is_some() {
                        if Some(kc) == d.escape_keycode {
                            close_overlay(&d, &mut overlay);
                        } else if Some(kc) == d.return_keycode || Some(kc) == d.kp_enter_keycode {
                            confirm_copy(&mut d, &mut overlay);
                        } else if state & MOD_CONTROL_BIT != 0 && Some(kc) == d.c_keycode {
                            confirm_copy(&mut d, &mut overlay);
                        } else if state & MOD_CONTROL_BIT != 0 && Some(kc) == d.s_keycode {
                            confirm_save(&mut d, &mut overlay);
                        }
                    } else if d.hotkey_keycodes.contains(&kc) {
                        start_overlay(&d, &mut overlay);
                    }
                }
                EVENT_BUTTON_PRESS => {
                    if let Some(ov) = overlay.as_mut() {
                        if ev_u8(&ev, 1) == 1 {
                            ov.dragging = true;
                            let x = (ev_i16(&ev, 24) as i32).clamp(0, d.width as i32);
                            let y = (ev_i16(&ev, 26) as i32).clamp(0, d.height as i32);
                            ov.drag_start = (x, y);
                            ov.drag_cur = (x, y);
                            ov.sel = None;
                            paint_overlay(&d, ov);
                            xcb_flush(conn);
                        }
                    }
                }
                EVENT_BUTTON_RELEASE => {
                    let button = ev_u8(&ev, 1);
                    if button == 3 {
                        // Right click: clear selection, or cancel if none.
                        let has_sel = overlay.as_ref().map(|ov| ov.sel.is_some() || ov.dragging).unwrap_or(false);
                        if has_sel {
                            if let Some(ov) = overlay.as_mut() {
                                ov.sel = None;
                                ov.dragging = false;
                                paint_overlay(&d, ov);
                                xcb_flush(conn);
                            }
                        } else {
                            close_overlay(&d, &mut overlay);
                        }
                    } else if button == 1 {
                        if let Some(ov) = overlay.as_mut() {
                            if ov.dragging {
                                ov.dragging = false;
                                let x = (ev_i16(&ev, 24) as i32).clamp(0, d.width as i32);
                                let y = (ev_i16(&ev, 26) as i32).clamp(0, d.height as i32);
                                ov.drag_cur = (x, y);
                                let (x0, y0) = ov.drag_start;
                                let r = (
                                    x0.min(x).clamp(0, d.width as i32),
                                    y0.min(y).clamp(0, d.height as i32),
                                    x0.max(x).clamp(0, d.width as i32),
                                    y0.max(y).clamp(0, d.height as i32),
                                );
                                ov.sel = if r.2 - r.0 >= 3 && r.3 - r.1 >= 3 { Some(r) } else { None };
                                paint_overlay(&d, ov);
                                xcb_flush(conn);
                            }
                        }
                    }
                }
                EVENT_MOTION => {
                    if let Some(ov) = overlay.as_mut() {
                        if ov.dragging {
                            let x = (ev_i16(&ev, 24) as i32).clamp(0, d.width as i32);
                            let y = (ev_i16(&ev, 26) as i32).clamp(0, d.height as i32);
                            if (x, y) != ov.drag_cur {
                                let old = ov.current_rect(d.width as i32, d.height as i32);
                                ov.drag_cur = (x, y);
                                let new = ov.current_rect(d.width as i32, d.height as i32);
                                // Only the old and new selection areas changed; repaint
                                // their union so the rest of the screen is untouched.
                                if let Some(region) =
                                    union_rect(old, new, d.width as i32, d.height as i32)
                                {
                                    paint_region(&d, ov, region);
                                    xcb_flush(conn);
                                }
                            }
                        }
                    }
                }
                EVENT_EXPOSE => {
                    if let Some(ov) = overlay.as_mut() {
                        if ev_u32(&ev, 4) == ov.window {
                            if ov.first_expose_pending {
                                let count = ev_u16(&ev, 16);
                                if count == 0 {
                                    ov.first_expose_pending = false;
                                }
                            } else {
                                let ex = ev_u16(&ev, 8) as i32;
                                let ey = ev_u16(&ev, 10) as i32;
                                let ew = ev_u16(&ev, 12) as i32;
                                let eh = ev_u16(&ev, 14) as i32;
                                paint_region(&d, ov, (ex, ey, ex + ew, ey + eh));
                                xcb_flush(conn);
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        close_overlay(&d, &mut overlay);
        xcb_destroy_window(conn, owner_window);
        xcb_disconnect(conn);
        0
    }
}
