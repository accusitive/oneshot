//! Linux/X11 backend: pure-Rust `x11rb` bindings, no libxcb/libX11.
//!
//! Mirrors the Windows side's use of the `windows` crate: the X protocol
//! bindings are generated and type-checked instead of hand-written FFI
//! (which is how this file previously called a nonexistent
//! `xcb_create_pixmap_cursor` — the real core request is `CreateCursor`).
//! Nothing X-related is linked at build or run time; the only remaining
//! libc calls are the fork/exec/pipe plumbing for `--daemonize` and the
//! save-file dialog, via the `libc` crate.
//!
//! Daemon shape (mirrors the Windows side's priorities):
//!   * One connection, one thread, blocked in `wait_for_event`. No timer,
//!     no polling, no threads. Hotkeys are GrabKey grabs on the root window
//!     (per lock-modifier variants), so the server wakes us only on the key.
//!   * Atoms, keycode mapping and a never-mapped 1x1 selection-owner window
//!     are set up once at startup, while idle — nothing about them is paid
//!     on the hot path between hotkey and first frame.
//!   * Capture is a single GetImage on the root window. The reply's
//!     allocation itself is kept as the frame buffer and passed straight
//!     to PutImage for display: the pixels are copied socket->client and
//!     client->socket exactly once each, never memcpy'd in user space.
//!     (PutImage is tiled to stay under the 256 KiB request limit.)
//!   * The frame buffer is freed the moment the overlay closes, followed
//!     by malloc_trim, so idle RSS returns to the few MB of process +
//!     shared pages. The only thing retained while we own the clipboard
//!     selection is the *cropped* image, freed on SelectionClear.
//!   * Clipboard: we own the CLIPBOARD selection from a persistent hidden
//!     window and serve TARGETS / image/png. Large PNGs go through the
//!     ICCCM INCR protocol (chunked appends driven by PropertyNotify),
//!     because a single ChangeProperty request cannot exceed ~256 KiB.
//!
//! Only the preferred X screen is captured (the normal XRandR
//! multi-monitor setup is a single X screen, so all monitors are
//! covered). Wayland is out of scope: there is no global-grab /
//! root-capture equivalent.

use std::ffi::CString;
use std::os::fd::{AsFd, AsRawFd};
use std::path::PathBuf;

use x11rb::connection::Connection;
use x11rb::protocol::xproto::*;
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;

use oneshot::config::{Config, Hotkey, Key};
use crate::frame::Frame;

const CURRENT_TIME: Timestamp = 0;

pub fn attach_parent_console() {}

pub fn local_now() -> (i32, u32, u32, u32, u32, u32) {
    unsafe {
        let mut now: libc::time_t = 0;
        libc::time(&mut now);
        let mut tm: libc::tm = std::mem::zeroed();
        if !libc::localtime_r(&now, &mut tm).is_null() && tm.tm_year != 0 {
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
        libc::malloc_trim(0);
    }
}

/// EINTR retry predicate for the read/waitpid loops in the save dialog.
fn interrupted() -> bool {
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR)
}

fn gen_id(conn: &RustConnection) -> u32 {
    conn.generate_id().unwrap_or(0)
}

fn flush(conn: &RustConnection) {
    let _ = conn.flush();
}

struct Atoms {
    clipboard: Atom,
    targets: Atom,
    image_png: Atom,
    incr: Atom,
}

struct Incr {
    window: Window,
    property: Atom,
    target: Atom,
    data: Vec<u8>,
    offset: usize,
}

type SelRect = (i32, i32, i32, i32); // l, t, r, b (exclusive)

struct Overlay {
    window: Window,
    gc: Gcontext,
    cursor: Cursor,
    /// The GetImage reply allocation, kept whole (tight unless the
    /// server padded rows) and handed straight to PutImage tiles.
    frame: Vec<u8>,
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
    conn: RustConnection,
    root: Window,
    depth: u8,
    visual: Visualid,
    width: u32,
    height: u32,
    msb_first: bool,
    atoms: Atoms,
    owner_window: Window,
    hotkey_keycodes: Vec<Keycode>,
    /// Every (keycode, modifiers) pair currently grabbed, so a config
    /// reload can ungrab exactly what startup/reload registered.
    grabs: Vec<(Keycode, ModMask)>,
    /// The startup config (command line already merged), kept as the
    /// base a reload re-reads config.ini under: CLI-specified hotkeys
    /// and save_dir keep winning over the file, as at startup.
    base_config: Config,
    min_kc: Keycode,
    max_kc: Keycode,
    return_keycode: Option<Keycode>,
    kp_enter_keycode: Option<Keycode>,
    escape_keycode: Option<Keycode>,
    c_keycode: Option<Keycode>,
    s_keycode: Option<Keycode>,
    save_dir: PathBuf,
    clipboard: Option<Frame>,
    incr: Option<Incr>,
    pending_request: Option<SelectionRequestEvent>,
}

fn intern_atom(conn: &RustConnection, name: &[u8]) -> Atom {
    match conn.intern_atom(false, name) {
        Ok(cookie) => cookie.reply().map(|r| r.atom).unwrap_or(0),
        Err(_) => 0,
    }
}

fn modifiers_for(hk: &Hotkey) -> ModMask {
    let mut m = ModMask::from(0u16);
    if hk.ctrl {
        m |= ModMask::CONTROL;
    }
    if hk.alt {
        m |= ModMask::M1;
    }
    if hk.shift {
        m |= ModMask::SHIFT;
    }
    if hk.super_key {
        m |= ModMask::M4;
    }
    m
}

fn keysym_for(key: &Key) -> Keysym {
    match key {
        Key::Char(b) => b.to_ascii_lowercase() as Keysym,
        Key::F(n) => 0xFFBE + (*n as Keysym - 1),
        Key::PrintScreen => 0xFF61,
        Key::Insert => 0xFF63,
        Key::Delete => 0xFFFF,
        Key::Home => 0xFF50,
        Key::End => 0xFF57,
    }
}

/// Find the keycode producing `keysym` from the keyboard mapping.
/// Mapping layout: row per keycode, `per` keysyms each (index 0 = unshifted).
fn find_keycode(
    conn: &RustConnection,
    min_kc: Keycode,
    max_kc: Keycode,
    keysym: Keysym,
) -> Option<Keycode> {
    let count = (max_kc as u16 - min_kc as u16 + 1) as u8;
    let reply = conn
        .get_keyboard_mapping(min_kc, count)
        .ok()?
        .reply()
        .ok()?;
    let per = reply.keysyms_per_keycode as usize;
    if per == 0 {
        return None;
    }
    for (i, &ks) in reply.keysyms.iter().enumerate() {
        if ks == keysym {
            return Some(min_kc + (i / per) as u8);
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn create_window(
    conn: &RustConnection,
    parent: Window,
    x: i16,
    y: i16,
    w: u16,
    h: u16,
    depth: u8,
    visual: Visualid,
    event_mask: EventMask,
    override_redirect: bool,
) -> Window {
    let wid = gen_id(conn);
    let mut aux = CreateWindowAux::new();
    if u32::from(event_mask) != 0 {
        aux = aux.event_mask(event_mask);
    }
    if override_redirect {
        aux = aux.override_redirect(1); // Bool32
    }
    let _ = conn.create_window(
        depth,
        wid,
        parent,
        x,
        y,
        w,
        h,
        0,
        WindowClass::INPUT_OUTPUT,
        visual,
        &aux,
    );
    wid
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
    let data_ptr = ov.frame.as_ptr();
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
                let _ = d.conn.put_image(
                    ImageFormat::Z_PIXMAP,
                    window,
                    gc,
                    cur_w as u16,
                    cur_h as u16,
                    dx as i16,
                    dy as i16,
                    0,
                    d.depth,
                    &scratch[..need],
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
    let data_ptr = ov.frame.as_ptr();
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
    Some(Frame {
        width: w,
        height: h,
        pixels: out,
    })
}

fn close_overlay(d: &Daemon, overlay: &mut Option<Overlay>) {
    if let Some(ov) = overlay.take() {
        let _ = d.conn.ungrab_pointer(CURRENT_TIME);
        let _ = d.conn.ungrab_keyboard(CURRENT_TIME);
        let _ = d.conn.destroy_window(ov.window);
        let _ = d.conn.free_gc(ov.gc);
        if ov.cursor != 0 {
            let _ = d.conn.free_cursor(ov.cursor);
        }
        flush(&d.conn);
        // ov.frame (the GetImage reply buffer) is freed by Drop here.
        drop(ov);
        trim();
    }
}

/// A 21x21 precision-select crosshair cursor built from core pixmaps
/// (no font glyphs, no libXcursor dependency). Hotspot at the centre cross.
fn create_crosshair_cursor(conn: &RustConnection, root: Window) -> Cursor {
    let source = gen_id(conn);
    let mask = gen_id(conn);
    let gc_src = gen_id(conn);
    let gc_mask = gen_id(conn);
    let cursor = gen_id(conn);
    let _ = conn.create_pixmap(1, source, root, 21, 21);
    let _ = conn.create_pixmap(1, mask, root, 21, 21);
    let _ = conn.create_gc(gc_src, source, &CreateGCAux::new().foreground(1));
    let _ = conn.create_gc(gc_mask, mask, &CreateGCAux::new().foreground(1));
    let cross = [
        Rectangle {
            x: 10,
            y: 0,
            width: 1,
            height: 21,
        },
        Rectangle {
            x: 0,
            y: 10,
            width: 21,
            height: 1,
        },
    ];
    let _ = conn.poly_fill_rectangle(source, gc_src, &cross);
    let full = [Rectangle {
        x: 0,
        y: 0,
        width: 21,
        height: 21,
    }];
    let _ = conn.poly_fill_rectangle(mask, gc_mask, &full);
    // Black crosshair on white background, hotspot at the crossing.
    // (Core CreateCursor request — there is no CreatePixmapCursor.)
    let _ = conn.create_cursor(cursor, source, mask, 0, 0, 0, 65535, 65535, 65535, 10, 10);
    let _ = conn.free_pixmap(source);
    let _ = conn.free_pixmap(mask);
    let _ = conn.free_gc(gc_src);
    let _ = conn.free_gc(gc_mask);
    cursor
}

fn start_overlay(d: &Daemon, overlay: &mut Option<Overlay>) {
    if overlay.is_some() {
        return;
    }
    // --- capture: one GetImage on the root window ---
    let reply = match d.conn.get_image(
        ImageFormat::Z_PIXMAP,
        d.root,
        0,
        0,
        d.width as u16,
        d.height as u16,
        0xFFFF_FFFF,
    ) {
        Ok(cookie) => match cookie.reply() {
            Ok(r) => r,
            Err(_) => {
                eprintln!("oneshot: screen capture failed");
                return;
            }
        },
        Err(_) => {
            eprintln!("oneshot: screen capture failed");
            return;
        }
    };
    let payload = reply.data.len();
    let tight = (d.width * 4) as usize;
    let expected = tight * d.height as usize;
    let stride = if payload >= expected {
        tight
    } else if d.height > 0 && payload / d.height as usize >= tight {
        payload / d.height as usize
    } else {
        eprintln!("oneshot: unexpected capture size");
        return;
    };

    let (frame_source, frame_stride) = if d.msb_first {
        // MSB-first: bytes are ARGB; swap R/B into a tight BGRA buffer.
        let mut buf = vec![0u8; expected];
        for y in 0..d.height as usize {
            for x in 0..d.width as usize {
                let s = y * stride + x * 4;
                let dst = (y * (d.width as usize) + x) * 4;
                buf[dst] = reply.data[s + 2];
                buf[dst + 1] = reply.data[s + 1];
                buf[dst + 2] = reply.data[s];
                buf[dst + 3] = 255;
            }
        }
        (buf, tight)
    } else {
        (reply.data, stride)
    };

    // --- overlay window + grabs ---
    let event_mask = EventMask::KEY_PRESS
        | EventMask::BUTTON_PRESS
        | EventMask::BUTTON_RELEASE
        | EventMask::POINTER_MOTION
        | EventMask::EXPOSURE;
    let window = create_window(
        &d.conn,
        d.root,
        0,
        0,
        d.width as u16,
        d.height as u16,
        d.depth,
        d.visual,
        event_mask,
        true,
    );
    let gc = gen_id(&d.conn);
    let _ = d.conn.create_gc(gc, window, &CreateGCAux::new());
    let cursor = create_crosshair_cursor(&d.conn, d.root);
    if cursor != 0 {
        // Precision-select cursor while hovering the overlay; the grab
        // below also carries it, so it shows throughout the drag.
        let _ = d
            .conn
            .change_window_attributes(window, &ChangeWindowAttributesAux::new().cursor(cursor));
    }

    // Map BEFORE grabbing: GrabPointer on an unmapped window fails
    // with GrabStatus::NOT_VIEWABLE. Queue map + paint first, then the
    // grabs' replies flush the whole batch (map, pixels, grab) in
    // server order, so the first frame is painted before the grabs —
    // and the window becomes visible — take effect.
    let _ = d.conn.map_window(window);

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
    paint_overlay(d, &mut ov);
    *overlay = Some(ov);

    // Pointer-grab mask: pointer events only. Including KEY_PRESS or
    // EXPOSURE here is a Value error on GrabPointer.
    let grab_mask = EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION;
    let ptr_status = match d.conn.grab_pointer(
        false,
        window,
        grab_mask,
        GrabMode::ASYNC,
        GrabMode::ASYNC,
        0u32, // confine_to: None
        cursor,
        CURRENT_TIME,
    ) {
        Ok(cookie) => match cookie.reply() {
            Ok(r) => r.status,
            Err(e) => {
                eprintln!("oneshot: grab pointer error: {e}");
                close_overlay(d, overlay);
                return;
            }
        },
        Err(e) => {
            eprintln!("oneshot: grab pointer error: {e}");
            close_overlay(d, overlay);
            return;
        }
    };
    if ptr_status != GrabStatus::SUCCESS {
        eprintln!(
            "oneshot: could not grab pointer (status {}); aborting overlay",
            u8::from(ptr_status)
        );
        close_overlay(d, overlay);
        return;
    }
    let kbd_status = match d.conn.grab_keyboard(
        false,
        window,
        CURRENT_TIME,
        GrabMode::ASYNC,
        GrabMode::ASYNC,
    ) {
        Ok(cookie) => cookie
            .reply()
            .map(|r| r.status)
            .unwrap_or(GrabStatus::ALREADY_GRABBED),
        Err(_) => GrabStatus::ALREADY_GRABBED,
    };
    if kbd_status != GrabStatus::SUCCESS {
        eprintln!("oneshot: could not grab keyboard; aborting overlay");
        close_overlay(d, overlay);
        return;
    }
    flush(&d.conn);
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
    let _ = d
        .conn
        .set_selection_owner(d.owner_window, d.atoms.clipboard, CURRENT_TIME);
    flush(&d.conn);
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
    let mut argv_ptrs: Vec<*const std::ffi::c_char> = argv_c.iter().map(|a| a.as_ptr()).collect();
    argv_ptrs.push(std::ptr::null());

    unsafe {
        let mut fds = [0 as libc::c_int; 2];
        if libc::pipe(fds.as_mut_ptr()) != 0 {
            return SavePrompt::Unavailable;
        }
        match libc::fork() {
            -1 => {
                libc::close(fds[0]);
                libc::close(fds[1]);
                SavePrompt::Unavailable
            }
            0 => {
                // Child: stdout -> pipe, then replace the image. Only
                // async-signal-safe calls between fork and exec.
                libc::close(fds[0]);
                libc::dup2(fds[1], 1);
                libc::close(fds[1]);
                libc::execvp(argv_ptrs[0], argv_ptrs.as_ptr());
                libc::_exit(127); // exec failed: program not installed
            }
            pid => {
                libc::close(fds[1]);
                let mut out: Vec<u8> = Vec::new();
                let mut buf = [0u8; 512];
                loop {
                    let n = libc::read(fds[0], buf.as_mut_ptr() as *mut libc::c_void, buf.len());
                    if n > 0 {
                        out.extend_from_slice(&buf[..n as usize]);
                    } else if n < 0 && interrupted() {
                        continue; // EINTR: retry
                    } else {
                        break; // EOF (or a real error: keep what we have)
                    }
                }
                libc::close(fds[0]);
                let mut status = 0 as libc::c_int;
                while libc::waitpid(pid, &mut status, 0) < 0 && interrupted() {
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
        eprintln!(
            "oneshot: cannot create save directory {}",
            d.save_dir.display()
        );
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
    requestor: Window,
    selection: Atom,
    target: Atom,
    property: Atom,
    time: Timestamp,
) {
    let ev = SelectionNotifyEvent {
        response_type: SELECTION_NOTIFY_EVENT,
        sequence: 0,
        time,
        requestor,
        selection,
        target,
        property,
    };
    let _ = d.conn.send_event(false, requestor, EventMask::NO_EVENT, ev);
}

fn serve_image_png_request(
    d: &mut Daemon,
    requestor: Window,
    property: Atom,
    target: Atom,
    time: Timestamp,
    selection: Atom,
) {
    let png = match d.clipboard.as_ref() {
        Some(f) => crate::png::png_to_vec(f),
        None => {
            send_selection_notify(d, requestor, selection, target, 0, time);
            return;
        }
    };
    if png.len() <= 100_000 {
        let _ = d.conn.change_property(
            PropMode::REPLACE,
            requestor,
            property,
            target,
            8,
            png.len() as u32,
            &png,
        );
        send_selection_notify(d, requestor, selection, target, property, time);
    } else {
        // INCR: announce total size, then append chunks as the
        // requestor deletes each one (PropertyNotify drives us).
        let _ = d.conn.change_window_attributes(
            requestor,
            &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        );
        let total = png.len() as u32;
        let _ = d.conn.change_property(
            PropMode::REPLACE,
            requestor,
            property,
            d.atoms.incr,
            32,
            1,
            &total.to_le_bytes(),
        );
        send_selection_notify(d, requestor, selection, target, property, time);
        d.incr = Some(Incr {
            window: requestor,
            property,
            target,
            data: png,
            offset: 0,
        });
    }
    flush(&d.conn);
}

fn handle_selection_request(d: &mut Daemon, ev: &SelectionRequestEvent) {
    let (time, requestor, selection, target, property) =
        (ev.time, ev.requestor, ev.selection, ev.target, ev.property);

    if selection != d.atoms.clipboard {
        send_selection_notify(d, requestor, selection, target, 0, time);
        flush(&d.conn);
        return;
    }
    if target == d.atoms.targets {
        let list = [d.atoms.targets, d.atoms.image_png];
        let mut bytes = [0u8; 8];
        bytes[..4].copy_from_slice(&list[0].to_le_bytes());
        bytes[4..].copy_from_slice(&list[1].to_le_bytes());
        let _ = d.conn.change_property(
            PropMode::REPLACE,
            requestor,
            property,
            AtomEnum::ATOM,
            32,
            list.len() as u32,
            &bytes,
        );
        send_selection_notify(d, requestor, selection, target, property, time);
        flush(&d.conn);
    } else if target == d.atoms.image_png {
        if d.incr.is_some() {
            // One transfer at a time; queue a single follow-up request.
            if d.pending_request.is_none() {
                d.pending_request = Some(*ev);
            } else {
                send_selection_notify(d, requestor, selection, target, 0, time);
                flush(&d.conn);
            }
            return;
        }
        serve_image_png_request(d, requestor, property, target, time, selection);
    } else {
        send_selection_notify(d, requestor, selection, target, 0, time);
        flush(&d.conn);
    }
}

fn handle_property_notify(d: &mut Daemon, ev: &PropertyNotifyEvent) {
    if ev.state != Property::DELETE {
        return;
    }
    // Deleting the property is the requestor's "ready for the next chunk".
    let finished = {
        let incr = match d.incr.as_mut() {
            Some(i) if i.window == ev.window && i.property == ev.atom => i,
            _ => return,
        };
        let remaining = incr.data.len() - incr.offset;
        if remaining > 0 {
            let n = remaining.min(65_536);
            let (w, p, t) = (incr.window, incr.property, incr.target);
            let chunk = &incr.data[incr.offset..incr.offset + n];
            let _ = d
                .conn
                .change_property(PropMode::APPEND, w, p, t, 8, n as u32, chunk);
            incr.offset += n;
            false
        } else {
            // EOF: a zero-length append.
            let (w, p, t) = (incr.window, incr.property, incr.target);
            let _ = d.conn.change_property(PropMode::APPEND, w, p, t, 8, 0, &[]);
            true
        }
    };
    flush(&d.conn);
    if finished {
        d.incr = None;
        if let Some(pending) = d.pending_request.take() {
            handle_selection_request(d, &pending);
        }
    }
}

fn handle_selection_clear(d: &mut Daemon, ev: &SelectionClearEvent) {
    if ev.selection == d.atoms.clipboard {
        d.clipboard = None;
        d.incr = None;
        d.pending_request = None;
        trim();
    }
}

/// Set by the SIGUSR1 handler (sent by oneshot-config on Save, and
/// usable by hand: `kill -USR1 $(pgrep oneshot)`); the event loop
/// turns it into a config reload. Installed without SA_RESTART so
/// the blocking poll in wait_for_event returns EINTR and the flag is
/// acted on immediately instead of at the next X event.
static RELOAD_REQUESTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

extern "C" fn handle_reload_signal(_sig: libc::c_int) {
    RELOAD_REQUESTED.store(true, std::sync::atomic::Ordering::SeqCst);
}

fn install_reload_handler() {
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = handle_reload_signal as usize;
        action.sa_flags = 0; // no SA_RESTART: see above
        libc::sigemptyset(&mut action.sa_mask);
        libc::sigaction(libc::SIGUSR1, &action, std::ptr::null_mut());
    }
}

/// Grab every hotkey (with CapsLock/NumLock variants, since the lock
/// modifiers otherwise silently break grabs), recording the grabs in
/// `d` for later ungrab. Returns (any_registered, any_explicitly_
/// specified_one_failed); the caller decides the fatal policy.
fn register_hotkeys(
    d: &mut Daemon,
    hotkeys: &[Hotkey],
    key_specified: bool,
) -> (bool, bool) {
    let mut any_registered = false;
    let mut specified_failed = false;
    for hk in hotkeys {
        let ks = keysym_for(&hk.key);
        let kc = match find_keycode(&d.conn, d.min_kc, d.max_kc, ks) {
            Some(v) => v,
            None => {
                eprintln!("oneshot: no keycode for keysym {ks:#x}; skipping hotkey");
                if key_specified {
                    specified_failed = true;
                }
                continue;
            }
        };
        let base = modifiers_for(hk);
        let variants = [
            base,
            base | ModMask::LOCK,
            base | ModMask::M2,
            base | ModMask::LOCK | ModMask::M2,
        ];
        let mut first_ok: Option<bool> = None;
        for m in variants {
            match d
                .conn
                .grab_key(false, d.root, m, kc, GrabMode::ASYNC, GrabMode::ASYNC)
            {
                // Only the first variant's error decides (later ones
                // would only repeat it); checking it also surfaces
                // "already grabbed by another application".
                Ok(cookie) => {
                    if first_ok.is_none() {
                        first_ok = Some(cookie.check().is_ok());
                    }
                }
                Err(_) => {
                    if first_ok.is_none() {
                        first_ok = Some(false);
                    }
                }
            }
            d.grabs.push((kc, m));
        }
        flush(&d.conn);
        if first_ok.unwrap_or(false) {
            any_registered = true;
            if !d.hotkey_keycodes.contains(&kc) {
                d.hotkey_keycodes.push(kc);
            }
        } else {
            eprintln!("oneshot: hotkey already grabbed by another application");
            if key_specified {
                specified_failed = true;
            }
        }
    }
    (any_registered, specified_failed)
}

/// Re-read config.ini under the startup (command-line) configuration,
/// replacing the hotkey grabs and save directory in place. This is
/// what oneshot-config's Save triggers via SIGUSR1; hand-editing the
/// file and sending the same signal does the same thing.
fn reload_config(d: &mut Daemon) {
    let mut cfg = d.base_config.clone();
    let persisted = oneshot::config::load_persisted();
    oneshot::config::merge_persisted(&mut cfg, &persisted, false);
    for (kc, m) in d.grabs.drain(..) {
        let root = d.root;
        let _ = d.conn.ungrab_key(kc, root, m);
    }
    d.hotkey_keycodes.clear();
    d.save_dir = cfg.save_dir.clone().unwrap_or_else(default_save_dir);
    let _ = register_hotkeys(d, &cfg.hotkeys, cfg.key_specified);
    flush(&d.conn);
    eprintln!("oneshot: reloaded configuration");
}

pub fn run(cfg: Config) -> i32 {
    if cfg.daemonize {
        unsafe {
            match libc::fork() {
                0 => {
                    libc::setsid();
                }
                -1 => {
                    // Fork failed; continue in foreground.
                }
                _ => return 0, // parent: done
            }
        }
    }

    install_reload_handler();

    let (conn, screen_num) = match x11rb::connect(None) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("oneshot: cannot connect to X11 server (is DISPLAY set?): {e}");
            return 1;
        }
    };

    // Copy everything we need out of the setup before moving the
    // connection into the Daemon.
    let (min_kc, max_kc, msb_first, root, depth, visual, width, height) = {
        let setup = conn.setup();
        let screen = setup.roots.get(screen_num).or_else(|| setup.roots.first());
        match screen {
            Some(s) => (
                setup.min_keycode,
                setup.max_keycode,
                setup.image_byte_order == ImageOrder::MSB_FIRST,
                s.root,
                s.root_depth,
                s.root_visual,
                s.width_in_pixels as u32,
                s.height_in_pixels as u32,
            ),
            None => {
                eprintln!("oneshot: X11 screen not found");
                return 1;
            }
        }
    };
    if width == 0 || height == 0 {
        eprintln!("oneshot: X11 screen has zero size");
        return 1;
    }

    // One-time setup at startup (idle), not on the capture hot path.
    let atoms = Atoms {
        clipboard: intern_atom(&conn, b"CLIPBOARD"),
        targets: intern_atom(&conn, b"TARGETS"),
        image_png: intern_atom(&conn, b"image/png"),
        incr: intern_atom(&conn, b"INCR"),
    };
    if atoms.clipboard == 0 || atoms.targets == 0 || atoms.image_png == 0 || atoms.incr == 0 {
        eprintln!("oneshot: failed to intern clipboard atoms");
        return 1;
    }

    let owner_window = create_window(
        &conn,
        root,
        0,
        0,
        1,
        1,
        depth,
        visual,
        EventMask::NO_EVENT,
        false,
    );

    let return_keycode = find_keycode(&conn, min_kc, max_kc, 0xFF0D);
    let kp_enter_keycode = find_keycode(&conn, min_kc, max_kc, 0xFF8D);
    let escape_keycode = find_keycode(&conn, min_kc, max_kc, 0xFF1B);
    let c_keycode = find_keycode(&conn, min_kc, max_kc, b'c' as u32);
    let s_keycode = find_keycode(&conn, min_kc, max_kc, b's' as u32);

    let mut d = Daemon {
        conn,
        root,
        depth,
        visual,
        width,
        height,
        msb_first,
        atoms,
        owner_window,
        hotkey_keycodes: Vec::new(),
        grabs: Vec::new(),
        base_config: cfg.clone(),
        min_kc,
        max_kc,
        return_keycode,
        kp_enter_keycode,
        escape_keycode,
        c_keycode,
        s_keycode,
        save_dir: cfg.save_dir.clone().unwrap_or_else(default_save_dir),
        clipboard: None,
        incr: None,
        pending_request: None,
    };

    let (any_registered, specified_failed) =
        register_hotkeys(&mut d, &cfg.hotkeys, cfg.key_specified);
    if !any_registered || specified_failed {
        eprintln!("oneshot: no usable hotkey; exiting");
        let _ = d.conn.destroy_window(owner_window);
        return 1;
    }
    flush(&d.conn);

    // Main loop: block until the server (or a reload signal) wakes
    // us. Zero idle CPU in the common case: poll() on the X socket
    // sleeps until readable, exactly like wait_for_event did. The
    // poll wrapper exists for SIGUSR1: x11rb's wait_for_event retries
    // internally on EINTR, so a reload signal alone would never wake
    // it; poll_for_event + our own poll() lets the signal interrupt
    // the poll and the flag get checked immediately.
    let mut overlay: Option<Overlay> = None;
    let x_fd = d.conn.stream().as_fd().as_raw_fd();
    loop {
        let event = match d.conn.poll_for_event() {
            Ok(Some(ev)) => ev,
            Ok(None) => {
                if RELOAD_REQUESTED.swap(false, std::sync::atomic::Ordering::SeqCst) {
                    reload_config(&mut d);
                    continue;
                }
                let mut pfd = libc::pollfd {
                    fd: x_fd,
                    events: libc::POLLIN,
                    revents: 0,
                };
                // Timeout is only a safety net; readable wakes at once
                // and SIGUSR1 interrupts the poll (no SA_RESTART).
                unsafe {
                    libc::poll(&mut pfd, 1, 50);
                }
                continue;
            }
            Err(_) => {
                if RELOAD_REQUESTED.swap(false, std::sync::atomic::Ordering::SeqCst) {
                    reload_config(&mut d);
                    continue;
                }
                break;
            }
        };
        match event {
            Event::SelectionRequest(ev) => handle_selection_request(&mut d, &ev),
            Event::SelectionClear(ev) => handle_selection_clear(&mut d, &ev),
            Event::PropertyNotify(ev) => handle_property_notify(&mut d, &ev),
            Event::KeyPress(ev) => {
                let kc = ev.detail;
                let ctrl = u16::from(ev.state) & u16::from(KeyButMask::CONTROL) != 0;
                if overlay.is_some() {
                    if Some(kc) == d.escape_keycode {
                        close_overlay(&d, &mut overlay);
                    } else if Some(kc) == d.return_keycode
                        || Some(kc) == d.kp_enter_keycode
                        || (ctrl && Some(kc) == d.c_keycode)
                    {
                        confirm_copy(&mut d, &mut overlay);
                    } else if ctrl && Some(kc) == d.s_keycode {
                        confirm_save(&mut d, &mut overlay);
                    }
                } else if d.hotkey_keycodes.contains(&kc) {
                    start_overlay(&d, &mut overlay);
                }
            }
            Event::ButtonPress(ev) => {
                if let Some(ov) = overlay.as_mut() {
                    if ev.detail == 1 {
                        ov.dragging = true;
                        let x = (ev.event_x as i32).clamp(0, d.width as i32);
                        let y = (ev.event_y as i32).clamp(0, d.height as i32);
                        ov.drag_start = (x, y);
                        ov.drag_cur = (x, y);
                        ov.sel = None;
                        paint_overlay(&d, ov);
                        let conn = &d.conn;
                        flush(conn);
                    }
                }
            }
            Event::ButtonRelease(ev) => {
                let button = ev.detail;
                if button == 3 {
                    // Right click: clear selection, or cancel if none.
                    let has_sel = overlay
                        .as_ref()
                        .map(|ov| ov.sel.is_some() || ov.dragging)
                        .unwrap_or(false);
                    if has_sel {
                        if let Some(ov) = overlay.as_mut() {
                            ov.sel = None;
                            ov.dragging = false;
                            paint_overlay(&d, ov);
                            flush(&d.conn);
                        }
                    } else {
                        close_overlay(&d, &mut overlay);
                    }
                } else if button == 1 {
                    if let Some(ov) = overlay.as_mut() {
                        if ov.dragging {
                            ov.dragging = false;
                            let x = (ev.event_x as i32).clamp(0, d.width as i32);
                            let y = (ev.event_y as i32).clamp(0, d.height as i32);
                            ov.drag_cur = (x, y);
                            let (x0, y0) = ov.drag_start;
                            let r = (
                                x0.min(x).clamp(0, d.width as i32),
                                y0.min(y).clamp(0, d.height as i32),
                                x0.max(x).clamp(0, d.width as i32),
                                y0.max(y).clamp(0, d.height as i32),
                            );
                            ov.sel = if r.2 - r.0 >= 3 && r.3 - r.1 >= 3 {
                                Some(r)
                            } else {
                                None
                            };
                            paint_overlay(&d, ov);
                            flush(&d.conn);
                        }
                    }
                }
            }
            Event::MotionNotify(ev) => {
                if let Some(ov) = overlay.as_mut() {
                    if ov.dragging {
                        let x = (ev.event_x as i32).clamp(0, d.width as i32);
                        let y = (ev.event_y as i32).clamp(0, d.height as i32);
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
                                flush(&d.conn);
                            }
                        }
                    }
                }
            }
            Event::Expose(ev) => {
                if let Some(ov) = overlay.as_mut() {
                    if ev.window == ov.window {
                        if ov.first_expose_pending {
                            if ev.count == 0 {
                                ov.first_expose_pending = false;
                            }
                        } else {
                            let ex = ev.x as i32;
                            let ey = ev.y as i32;
                            let ew = ev.width as i32;
                            let eh = ev.height as i32;
                            paint_region(&d, ov, (ex, ey, ex + ew, ey + eh));
                            flush(&d.conn);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    close_overlay(&d, &mut overlay);
    let _ = d.conn.destroy_window(owner_window);
    // The RustConnection disconnects on drop.
    0
}
