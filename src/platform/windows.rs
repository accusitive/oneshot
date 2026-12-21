//! Windows backend: raw Win32 FFI, no crates.
//!
//! Daemon shape (every choice serves idle memory + time-to-first-frame):
//!   * One thread, blocked in GetMessageW. No timer, no worker, no polling.
//!   * A message-only window owns the tray icon + RegisterHotKey hotkeys.
//!   * The capture surface is a GDI compatible bitmap. BitBlt screen -> that
//!     bitmap, then overlay WM_PAINT BitBlts it back. No pixel ever touches
//!     client RAM on the display path, so there is no full-screen copy to
//!     allocate, convert, or free.
//!   * The capture bitmap exists only while the overlay is open and is
//!     deleted on close, so idle memory is just the process + shared system
//!     DLL pages (a few MB working set, most of it shared).
//!   * Window classes, the tray icon and the 1x1 dimming bitmap are created
//!     once at startup; the hot path (hotkey -> overlay) allocates nothing
//!     but the GDI capture surface it immediately paints from.

use std::path::PathBuf;
use std::ptr::{null, null_mut};

use crate::config::{Config, Hotkey, Key};
use crate::frame::Frame;

type Hw = *mut std::ffi::c_void; // HWND / HICON / HBITMAP / HGLOBAL / HMENU ...
type Hdc = *mut std::ffi::c_void;
type WndProc = extern "system" fn(Hw, u32, usize, isize) -> isize;

#[repr(C)]
struct Point {
    x: i32,
    y: i32,
}
#[repr(C)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}
#[repr(C)]
struct Msg {
    hwnd: Hw,
    message: u32,
    _pad: u32,
    wparam: usize,
    lparam: isize,
    time: u32,
    pt: Point,
    l_private: u32,
}
#[repr(C)]
struct WndClassW {
    style: u32,
    lpfn: WndProc,
    cb_cls_extra: i32,
    cb_wnd_extra: i32,
    instance: Hw,
    icon: Hw,
    cursor: Hw,
    background: Hw,
    menu_name: *const u16,
    class_name: *const u16,
}
#[repr(C)]
struct PaintStruct {
    dc: Hdc,
    erase: i32,
    _pad0: i32,
    paint_rect: Rect,
    restore: i32,
    inc_update: i32,
    reserved: [u8; 32],
}
#[repr(C)]
#[derive(Clone, Copy)]
struct BitmapInfoHeader {
    size: u32,
    width: i32,
    height: i32,
    planes: u16,
    bit_count: u16,
    compression: u32,
    size_image: u32,
    x_pels: i32,
    y_pels: i32,
    clr_used: u32,
    clr_important: u32,
}
#[repr(C)]
struct IconInfo {
    f_icon: i32,
    x_hotspot: u32,
    y_hotspot: u32,
    mask: Hw,
    color: Hw,
}
#[repr(C)]
struct NotifyIconData {
    cb_size: u32,
    hwnd: Hw,
    id: u32,
    flags: u32,
    callback: u32,
    icon: Hw,
    tip: [u16; 128],
    state: u32,
    state_mask: u32,
    info: [u16; 256],
    version: u32,
    info_title: [u16; 64],
    info_flags: u32,
    guid: [u8; 16],
    balloon: Hw,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SystemTime {
    year: u16,
    month: u16,
    day_of_week: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    milliseconds: u16,
}

const WM_DESTROY: u32 = 0x0002;
const WM_CLOSE: u32 = 0x0010;
const WM_PAINT: u32 = 0x000F;
const WM_ERASEBKGND: u32 = 0x0014;
const WM_KEYDOWN: u32 = 0x0100;
const WM_COMMAND: u32 = 0x0111;
const WM_USER: u32 = 0x0400;
const WM_TRAY: u32 = WM_USER + 100;
const WM_HOTKEY: u32 = 0x0312;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_LBUTTONDBLCLK: u32 = 0x0203;
const WM_MOUSEMOVE: u32 = 0x0200;
const WM_RBUTTONUP: u32 = 0x0205;
const WM_CONTEXTMENU: u32 = 0x007B;

const WS_POPUP: u32 = 0x8000_0000;
const WS_EX_TOPMOST: u32 = 0x0000_0008;
const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
const SW_SHOW: i32 = 5;
const SRCCOPY: u32 = 0x00CC_0020;
const DIB_RGB_COLORS: u32 = 0;
const CF_DIB: u32 = 8;
const GMEM_MOVEABLE: u32 = 0x0002;
const MOD_ALT: u32 = 0x0001;
const MOD_CONTROL: u32 = 0x0002;
const MOD_SHIFT: u32 = 0x0004;
const MOD_WIN: u32 = 0x0008;
const MOD_NOREPEAT: u32 = 0x4000;
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_CONTROL: u32 = 0x11;
const SM_XVIRTUALSCREEN: i32 = 76;
const SM_YVIRTUALSCREEN: i32 = 77;
const SM_CXVIRTUALSCREEN: i32 = 78;
const SM_CYVIRTUALSCREEN: i32 = 79;
const NIM_ADD: u32 = 0;
const NIM_DELETE: u32 = 2;
const NIF_MESSAGE: u32 = 0x01;
const NIF_ICON: u32 = 0x02;
const NIF_TIP: u32 = 0x04;
const MF_STRING: u32 = 0x0000;
const TPM_RETURNCMD: u32 = 0x0100;
const TPM_RIGHTBUTTON: u32 = 0x0002;
const ID_TAKE: usize = 1001;
const ID_QUIT: usize = 1002;
const TRAY_ID: u32 = 1;
const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
const NULL_BRUSH: usize = 5;
const ERROR_ALREADY_EXISTS: u32 = 183;

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(name: *const u16) -> Hw;
    fn GetLocalTime(out: *mut SystemTime);
    fn CreateMutexW(attrs: *const std::ffi::c_void, initial_owner: i32, name: *const u16) -> Hw;
    fn GetLastError() -> u32;
    fn GlobalAlloc(flags: u32, bytes: usize) -> Hw;
    fn GlobalLock(mem: Hw) -> *mut std::ffi::c_void;
    fn GlobalUnlock(mem: Hw) -> i32;
    fn GlobalFree(mem: Hw) -> Hw;
    fn GetCurrentProcess() -> Hw;
    fn OutputDebugStringW(s: *const u16);
    fn AttachConsole(process_id: u32) -> i32;
    fn AllocConsole() -> i32;
    fn SetStdHandle(which: u32, handle: Hw) -> i32;
    fn CreateFileW(
        name: *const u16,
        access: u32,
        share: u32,
        security: *const std::ffi::c_void,
        creation: u32,
        flags: u32,
        template: Hw,
    ) -> Hw;
}
#[link(name = "psapi")]
extern "system" {
    fn EmptyWorkingSet(process: Hw) -> i32;
}
#[link(name = "user32")]
extern "system" {
    fn RegisterClassW(wc: *const WndClassW) -> u16;
    fn CreateWindowExW(
        ex_style: u32,
        class: *const u16,
        name: *const u16,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        parent: Hw,
        menu: Hw,
        instance: Hw,
        param: *const std::ffi::c_void,
    ) -> Hw;
    fn DestroyWindow(hwnd: Hw) -> i32;
    fn DefWindowProcW(hwnd: Hw, msg: u32, wp: usize, lp: isize) -> isize;
    fn ShowWindow(hwnd: Hw, cmd: i32) -> i32;
    fn UpdateWindow(hwnd: Hw) -> i32;
    fn SetWindowPos(hwnd: Hw, insert_after: Hw, x: i32, y: i32, w: i32, h: i32, flags: u32) -> i32;
    fn SetForegroundWindow(hwnd: Hw) -> i32;
    fn SetFocus(hwnd: Hw) -> Hw;
    fn SetCapture(hwnd: Hw) -> Hw;
    fn ReleaseCapture() -> i32;
    fn GetCursorPos(pt: *mut Point) -> i32;
    fn GetMessageW(msg: *mut Msg, hwnd: Hw, min: u32, max: u32) -> i32;
    fn TranslateMessage(msg: *const Msg) -> i32;
    fn DispatchMessageW(msg: *const Msg) -> isize;
    fn PostQuitMessage(code: i32);
    fn PostMessageW(hwnd: Hw, msg: u32, wp: usize, lp: isize) -> i32;
    fn RegisterHotKey(hwnd: Hw, id: i32, mods: u32, vk: u32) -> i32;
    fn UnregisterHotKey(hwnd: Hw, id: i32) -> i32;
    fn GetKeyState(vk: i32) -> i16;
    fn InvalidateRect(hwnd: Hw, rect: *const Rect, erase: i32) -> i32;
    fn BeginPaint(hwnd: Hw, ps: *mut PaintStruct) -> Hdc;
    fn EndPaint(hwnd: Hw, ps: *const PaintStruct) -> i32;
    fn GetSystemMetrics(index: i32) -> i32;
    fn LoadIconW(instance: Hw, name: *const u16) -> Hw;
    fn LoadCursorW(instance: Hw, name: *const u16) -> Hw;
    fn DestroyIcon(icon: Hw) -> i32;
    fn CreatePopupMenu() -> Hw;
    fn AppendMenuW(menu: Hw, flags: u32, id: usize, item: *const u16) -> i32;
    fn TrackPopupMenu(menu: Hw, flags: u32, x: i32, y: i32, reserved: i32, hwnd: Hw, rect: *const Rect) -> u32;
    fn DestroyMenu(menu: Hw) -> i32;
    fn OpenClipboard(hwnd: Hw) -> i32;
    fn EmptyClipboard() -> i32;
    fn SetClipboardData(format: u32, mem: Hw) -> Hw;
    fn CloseClipboard() -> i32;
}
#[link(name = "shell32")]
extern "system" {
    fn Shell_NotifyIconW(op: u32, data: *mut NotifyIconData) -> i32;
}
#[link(name = "msimg32")]
extern "system" {
    fn AlphaBlend(dc: Hdc, x: i32, y: i32, w: i32, h: i32, src: Hdc, sx: i32, sy: i32, sw: i32, sh: i32, blend: u32) -> i32;
}
#[link(name = "gdi32")]
extern "system" {
    fn GetDC(hwnd: Hw) -> Hdc;
    fn ReleaseDC(hwnd: Hw, dc: Hdc) -> i32;
    fn CreateCompatibleDC(dc: Hdc) -> Hdc;
    fn DeleteDC(dc: Hdc) -> i32;
    fn CreateCompatibleBitmap(dc: Hdc, w: i32, h: i32) -> Hw;
    fn CreateBitmap(w: i32, h: i32, planes: u32, bpp: u32, bits: *const std::ffi::c_void) -> Hw;
    fn DeleteObject(obj: Hw) -> i32;
    fn SelectObject(dc: Hdc, obj: Hw) -> Hw;
    fn BitBlt(dc: Hdc, x: i32, y: i32, w: i32, h: i32, src: Hdc, sx: i32, sy: i32, rop: u32) -> i32;
    fn CreateSolidBrush(color: u32) -> Hw;
    fn CreatePen(style: u32, width: i32, color: u32) -> Hw;
    fn GetStockObject(id: i32) -> Hw;
    fn FillRect(dc: Hdc, rect: *const Rect, brush: Hw) -> i32;
    fn ExcludeClipRect(dc: Hdc, l: i32, t: i32, r: i32, b: i32) -> i32;
    fn SaveDC(dc: Hdc) -> i32;
    fn RestoreDC(dc: Hdc, saved: i32) -> i32;
    fn Rectangle(dc: Hdc, l: i32, t: i32, r: i32, b: i32) -> i32;
    fn CreateDIBSection(dc: Hdc, info: *const BitmapInfoHeader, usage: u32, bits: *mut *mut std::ffi::c_void, file: Hw, off: u32) -> Hw;
    fn CreateIconIndirect(info: *const IconInfo) -> Hw;
    fn GetDIBits(dc: Hdc, bmp: Hw, start: u32, lines: u32, bits: *mut std::ffi::c_void, info: *mut BitmapInfoHeader, usage: u32) -> i32;
}

struct Capture {
    dc: Hdc,
    bmp: Hw,
    prev: Hw,
    /// Dimmed copy of the capture, built after the first frame is shown
    /// (see trigger_capture). Until then `dim_dc == dc` (pristine).
    /// Painting: BitBlt(dim_dc) full frame + BitBlt(dc) over the selection.
    /// (Partial-alpha AlphaBlend onto a BeginPaint window DC proved
    /// unreliable on this platform; memory-DC blending is exact.)
    dim_dc: Hdc,
    dim_bmp: Hw,
    dim_prev: Hw,
    dim_built: bool,
    width: i32,
    height: i32,
}

struct WinState {
    tray: Hw,
    overlay: Hw,
    icon: Hw,
    cfg: Config,
    save_dir: PathBuf,
    cap: Option<Capture>,
    // Selection rect in overlay client coords (0..width, 0..height).
    sel: Option<(i32, i32, i32, i32)>, // l, t, r, b (r/b exclusive)
    dragging: bool,
    drag_start: (i32, i32),
    drag_cur: (i32, i32),
    // Persistent 1x1 black bitmap DC used for AlphaBlend dimming.
    dim_dc: Hdc,
    hotkey_ids: Vec<i32>,
}

static mut STATE: Option<Box<WinState>> = None;

fn state() -> &'static mut WinState {
    unsafe {
        let s = std::ptr::addr_of_mut!(STATE);
        (*s).as_mut().expect("state initialised")
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn leaked_wide(s: &str) -> &'static [u16] {
    Box::leak(wide(s).into_boxed_slice())
}

fn debug_log(msg: &str) {
    let w = wide(msg);
    unsafe {
        OutputDebugStringW(w.as_ptr());
        eprintln!("{msg}");
    }
}

/// For --help/--version/errors: make sure stdout/stderr actually go
/// somewhere. Try the parent console first; if there is none (or this
/// GUI-subsystem process inherited no usable handles), allocate a fresh
/// console and point the standard handles at it. The daemon path in
/// `run` deliberately does NOT use this — it only attaches, so launching
/// from Explorer never pops a console window.
pub fn attach_parent_console() {
    unsafe {
        if AttachConsole(ATTACH_PARENT_PROCESS) != 0 {
            return;
        }
        if AllocConsole() == 0 {
            return;
        }
        const GENERIC_WRITE: u32 = 0x4000_0000;
        const GENERIC_READ: u32 = 0x8000_0000;
        const FILE_SHARE_WRITE: u32 = 0x2;
        const FILE_SHARE_READ: u32 = 0x1;
        const OPEN_EXISTING: u32 = 3;
        let conout = wide("CONOUT$");
        let out = CreateFileW(conout.as_ptr(), GENERIC_WRITE, FILE_SHARE_WRITE, null(), OPEN_EXISTING, 0, null_mut());
        if !out.is_null() {
            SetStdHandle(u32::MAX - 10, out); // STD_OUTPUT_HANDLE (-11)
            let err = CreateFileW(conout.as_ptr(), GENERIC_WRITE, FILE_SHARE_WRITE, null(), OPEN_EXISTING, 0, null_mut());
            if !err.is_null() {
                SetStdHandle(u32::MAX - 11, err); // STD_ERROR_HANDLE (-12)
            }
        }
        let conin = wide("CONIN$");
        let inp = CreateFileW(conin.as_ptr(), GENERIC_READ, FILE_SHARE_READ, null(), OPEN_EXISTING, 0, null_mut());
        if !inp.is_null() {
            SetStdHandle(u32::MAX - 9, inp); // STD_INPUT_HANDLE (-10)
        }
    }
}

pub fn local_now() -> (i32, u32, u32, u32, u32, u32) {
    let mut st = SystemTime::default();
    unsafe {
        GetLocalTime(&mut st);
    }
    if st.year == 0 {
        return crate::frame::utc_now();
    }
    (
        st.year as i32,
        st.month as u32,
        st.day as u32,
        st.hour as u32,
        st.minute as u32,
        st.second as u32,
    )
}

fn default_save_dir() -> PathBuf {
    if let Ok(profile) = std::env::var("USERPROFILE") {
        if !profile.is_empty() {
            return PathBuf::from(profile).join("Pictures").join("Screenshots");
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn vk_for(hk: &Hotkey) -> u32 {
    match hk.key {
        Key::Char(b) => b.to_ascii_uppercase() as u32,
        Key::F(n) => 0x70 + (n as u32 - 1), // VK_F1 == 0x70
        Key::PrintScreen => 0x2C,           // VK_SNAPSHOT
        Key::Insert => 0x2D,
        Key::Delete => 0x2E,
        Key::Home => 0x24,
        Key::End => 0x23,
    }
}

fn modifiers_for(hk: &Hotkey) -> u32 {
    let mut m = MOD_NOREPEAT;
    if hk.ctrl {
        m |= MOD_CONTROL;
    }
    if hk.alt {
        m |= MOD_ALT;
    }
    if hk.shift {
        m |= MOD_SHIFT;
    }
    if hk.super_key {
        m |= MOD_WIN;
    }
    m
}

fn register_class(name: &str, proc: WndProc, crosshair_cursor: bool) -> bool {
    let class_name = leaked_wide(name);
    unsafe {
        // IDC_CROSS (32515) = the precision-select crosshair cursor.
        let cursor = if crosshair_cursor {
            LoadCursorW(null_mut(), 32515usize as *const u16)
        } else {
            null_mut()
        };
        let wc = WndClassW {
            style: 0,
            lpfn: proc,
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            instance: GetModuleHandleW(null()),
            icon: null_mut(),
            cursor,
            background: null_mut(),
            menu_name: null(),
            class_name: class_name.as_ptr(),
        };
        if RegisterClassW(&wc) != 0 {
            return true;
        }
        GetLastError() == ERROR_ALREADY_EXISTS
    }
}

fn notify_icon_data(hwnd: Hw, icon: Hw, tip: &str) -> NotifyIconData {
    let mut data: NotifyIconData = unsafe { std::mem::zeroed() };
    data.cb_size = std::mem::size_of::<NotifyIconData>() as u32;
    data.hwnd = hwnd;
    data.id = TRAY_ID;
    data.flags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    data.callback = WM_TRAY;
    data.icon = icon;
    let tw = wide(tip);
    let n = tw.len().min(127);
    data.tip[..n].copy_from_slice(&tw[..n]);
    data
}

/// A 32x32 tray icon drawn pixel-by-pixel into a DIB section: dark rounded
/// square, cyan ring, white centre. No resource file, no GDI+ init.
fn make_tray_icon() -> Hw {
    unsafe {
        let screen = GetDC(null_mut());
        let info = BitmapInfoHeader {
            size: 40,
            width: 32,
            height: -32, // top-down
            planes: 1,
            bit_count: 32,
            compression: 0,
            size_image: 32 * 32 * 4,
            x_pels: 0,
            y_pels: 0,
            clr_used: 0,
            clr_important: 0,
        };
        let mut bits: *mut std::ffi::c_void = null_mut();
        let dib = CreateDIBSection(screen, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        if dib.is_null() || bits.is_null() {
            ReleaseDC(null_mut(), screen);
            return null_mut();
        }
        let px = std::slice::from_raw_parts_mut(bits as *mut u8, 32 * 32 * 4);
        for y in 0..32i32 {
            for x in 0..32i32 {
                let idx = ((y * 32 + x) * 4) as usize;
                // Rounded-rect SDF around (15.5,15.5), half-size 13, radius 6.
                let dx = (x as f32 - 15.5).abs();
                let dy = (y as f32 - 15.5).abs();
                let qx = (dx - (13.0 - 6.0)).max(0.0);
                let qy = (dy - (13.0 - 6.0)).max(0.0);
                let d = (qx * qx + qy * qy).sqrt() + dx.max(dy).min(13.0 - 6.0) - 6.0;
                if d > 0.5 {
                    continue; // transparent
                }
                let dist = ((x as f32 - 15.5).powi(2) + (y as f32 - 15.5).powi(2)).sqrt();
                let (b, g, r) = if (7.5..=10.0).contains(&dist) {
                    (250, 200, 40) // BGRA cyan-ish ring (B,G,R)
                } else if dist < 3.0 {
                    (255, 255, 255)
                } else {
                    (52, 44, 34) // dark slate (B,G,R)
                };
                px[idx] = b;
                px[idx + 1] = g;
                px[idx + 2] = r;
                px[idx + 3] = 255;
            }
        }
        let mask = CreateBitmap(32, 32, 1, 1, null());
        let icon_info = IconInfo { f_icon: 1, x_hotspot: 0, y_hotspot: 0, mask, color: dib };
        let icon = CreateIconIndirect(&icon_info);
        // CreateIconIndirect copies the bitmaps; ours can go.
        DeleteObject(mask);
        DeleteObject(dib);
        ReleaseDC(null_mut(), screen);
        icon
    }
}

fn cleanup_capture(st: &mut WinState) {
    let had_capture = st.cap.is_some();
    if let Some(cap) = st.cap.take() {
        unsafe {
            if !cap.dim_bmp.is_null() {
                SelectObject(cap.dim_dc, cap.dim_prev);
                DeleteObject(cap.dim_bmp);
                DeleteDC(cap.dim_dc);
            }
            SelectObject(cap.dc, cap.prev);
            DeleteObject(cap.bmp);
            DeleteDC(cap.dc);
        }
    }
    if had_capture {
        // Return the capture surface's pages to the OS now that the
        // interaction is over. This runs after the overlay is gone, so
        // its cost never delays time-to-first-frame; it keeps the
        // background working set at idle levels between screenshots.
        unsafe {
            EmptyWorkingSet(GetCurrentProcess());
        }
    }
    st.overlay = null_mut();
    st.sel = None;
    st.dragging = false;
}

fn trigger_capture() {
    let st = state();
    if !st.overlay.is_null() {
        unsafe {
            SetForegroundWindow(st.overlay);
            SetFocus(st.overlay);
        }
        return;
    }
    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        if vw <= 0 || vh <= 0 {
            return;
        }
        let screen_dc = GetDC(null_mut());
        if screen_dc.is_null() {
            return;
        }
        let mem_dc = CreateCompatibleDC(screen_dc);
        let bmp = CreateCompatibleBitmap(screen_dc, vw, vh);
        ReleaseDC(null_mut(), screen_dc);
        if mem_dc.is_null() || bmp.is_null() {
            if !bmp.is_null() {
                DeleteObject(bmp);
            }
            if !mem_dc.is_null() {
                DeleteDC(mem_dc);
            }
            debug_log("oneshot: failed to allocate capture surface");
            return;
        }
        let prev = SelectObject(mem_dc, bmp);
        let screen_dc2 = GetDC(null_mut());
        let ok = BitBlt(mem_dc, 0, 0, vw, vh, screen_dc2, vx, vy, SRCCOPY);
        ReleaseDC(null_mut(), screen_dc2);
        if ok == 0 {
            SelectObject(mem_dc, prev);
            DeleteObject(bmp);
            DeleteDC(mem_dc);
            debug_log("oneshot: screen capture failed (secure desktop?)");
            return;
        }

        let overlay_class = leaked_wide("OneShot.Overlay");
        let title = leaked_wide("oneshot");
        let overlay = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            overlay_class.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            vx,
            vy,
            vw,
            vh,
            null_mut(),
            null_mut(),
            GetModuleHandleW(null()),
            null(),
        );
        if overlay.is_null() {
            SelectObject(mem_dc, prev);
            DeleteObject(bmp);
            DeleteDC(mem_dc);
            debug_log("oneshot: failed to create overlay window");
            return;
        }
        // Publish capture BEFORE showing: WM_PAINT may arrive during ShowWindow.
        st.cap = Some(Capture {
            dc: mem_dc,
            bmp,
            prev,
            dim_dc: mem_dc, // pristine until the dimmed copy is built below
            dim_bmp: null_mut(),
            dim_prev: null_mut(),
            dim_built: false,
            width: vw,
            height: vh,
        });
        st.overlay = overlay;
        st.sel = None;
        st.dragging = false;
        // HWND_TOPMOST == -1
        SetWindowPos(overlay, -1isize as Hw, 0, 0, 0, 0, 0x0001 | 0x0002 | 0x0010);
        ShowWindow(overlay, SW_SHOW);
        SetForegroundWindow(overlay);
        SetFocus(overlay);
        // Paint the pristine capture NOW (UpdateWindow forces a synchronous
        // WM_PAINT): time-to-first-frame must not wait for dimming. Then
        // build the dimmed copy and repaint; the user sees the overlay
        // settle to its slightly dimmed state a beat later.
        UpdateWindow(overlay);
        let dim_bmp = CreateCompatibleBitmap(mem_dc, vw, vh);
        if !dim_bmp.is_null() {
            let dim_dc = CreateCompatibleDC(mem_dc);
            if !dim_dc.is_null() {
                let dim_prev = SelectObject(dim_dc, dim_bmp);
                BitBlt(dim_dc, 0, 0, vw, vh, mem_dc, 0, 0, SRCCOPY);
                // BLENDFUNCTION { BlendOp=AC_SRC_OVER(0), BlendFlags=0, SourceConstantAlpha, AlphaFormat=0 }
                let blend: u32 = BASE_DIM_ALPHA << 16;
                if AlphaBlend(dim_dc, 0, 0, vw, vh, st.dim_dc, 0, 0, 1, 1, blend) == 0 {
                    debug_log(&format!("oneshot: dimming capture failed (GLE={})", GetLastError()));
                }
                if let Some(cap) = st.cap.as_mut() {
                    cap.dim_dc = dim_dc;
                    cap.dim_bmp = dim_bmp;
                    cap.dim_prev = dim_prev;
                    cap.dim_built = true;
                }
                InvalidateRect(overlay, null(), 0);
            } else {
                DeleteObject(dim_bmp);
            }
        }
    }
}

fn current_rect(st: &WinState) -> Option<(i32, i32, i32, i32)> {
    let cap = st.cap.as_ref()?;
    if st.dragging {
        let (x0, y0) = st.drag_start;
        let (x1, y1) = st.drag_cur;
        return Some((
            x0.min(x1).clamp(0, cap.width),
            y0.min(y1).clamp(0, cap.height),
            x0.max(x1).clamp(0, cap.width),
            y0.max(y1).clamp(0, cap.height),
        ));
    }
    Some(match st.sel {
        Some(r) => r,
        None => (0, 0, cap.width, cap.height),
    })
}

/// Invalidate just the bounding union of the previous and new selection
/// rects (inflated slightly for the wide border pen), clipped to the overlay.
fn invalidate_selection_damage(
    hwnd: Hw,
    old: Option<(i32, i32, i32, i32)>,
    new: Option<(i32, i32, i32, i32)>,
    width: i32,
    height: i32,
) {
    let mut bounds: Option<(i32, i32, i32, i32)> = None;
    for (l, t, r, b) in [old, new].into_iter().flatten() {
        if r <= l || b <= t {
            continue;
        }
        bounds = Some(match bounds {
            Some((ol, ot, or, ob)) => (ol.min(l), ot.min(t), or.max(r), ob.max(b)),
            None => (l, t, r, b),
        });
    }
    let Some((l, t, r, b)) = bounds else {
        return;
    };
    let rect = Rect {
        left: (l - 2).clamp(0, width),
        top: (t - 2).clamp(0, height),
        right: (r + 2).clamp(0, width),
        bottom: (b + 2).clamp(0, height),
    };
    if rect.right > rect.left && rect.bottom > rect.top {
        unsafe {
            InvalidateRect(hwnd, &rect, 0);
        }
    }
}

/// Copy a region of the capture surface into a fresh cropped GDI bitmap in
/// `mem_dc` (caller owns mem_dc/bmp/prev and must clean up).
unsafe fn cropped_bitmap(
    cap: &Capture,
    l: i32,
    t: i32,
    w: i32,
    h: i32,
) -> Option<(Hdc, Hw, Hw)> {
    let mem_dc = CreateCompatibleDC(cap.dc);
    let bmp = CreateCompatibleBitmap(cap.dc, w, h);
    if mem_dc.is_null() || bmp.is_null() {
        if !bmp.is_null() {
            DeleteObject(bmp);
        }
        if !mem_dc.is_null() {
            DeleteDC(mem_dc);
        }
        return None;
    }
    let prev = SelectObject(mem_dc, bmp);
    if BitBlt(mem_dc, 0, 0, w, h, cap.dc, l, t, SRCCOPY) == 0 {
        SelectObject(mem_dc, prev);
        DeleteObject(bmp);
        DeleteDC(mem_dc);
        return None;
    }
    Some((mem_dc, bmp, prev))
}

unsafe fn destroy_cropped(mem_dc: Hdc, bmp: Hw, prev: Hw) {
    SelectObject(mem_dc, prev);
    DeleteObject(bmp);
    DeleteDC(mem_dc);
}

fn dib_header(w: i32, h: i32) -> BitmapInfoHeader {
    BitmapInfoHeader {
        size: 40,
        width: w,
        height: h,
        planes: 1,
        bit_count: 32,
        compression: 0,
        size_image: (w.max(0) as usize * h.max(0) as usize * 4) as u32,
        x_pels: 0,
        y_pels: 0,
        clr_used: 0,
        clr_important: 0,
    }
}

/// Copy cropped region to the clipboard as CF_DIB (bottom-up BGRA).
/// On success the system owns the HGLOBAL.
fn copy_to_clipboard(st: &WinState, l: i32, t: i32, r: i32, b: i32) -> bool {
    let (w, h) = (r - l, b - t);
    if w <= 0 || h <= 0 {
        return false;
    }
    let cap = match st.cap.as_ref() {
        Some(c) => c,
        None => return false,
    };
    unsafe {
        let (mem_dc, bmp, prev) = match cropped_bitmap(cap, l, t, w, h) {
            Some(v) => v,
            None => return false,
        };
        let mut info = dib_header(w, h); // positive height => bottom-up rows
        let total = 40usize + (w as usize) * (h as usize) * 4;
        let hg = GlobalAlloc(GMEM_MOVEABLE, total);
        if hg.is_null() {
            destroy_cropped(mem_dc, bmp, prev);
            return false;
        }
        let locked = GlobalLock(hg) as *mut u8;
        if locked.is_null() {
            GlobalFree(hg);
            destroy_cropped(mem_dc, bmp, prev);
            return false;
        }
        let lines = GetDIBits(mem_dc, bmp, 0, h as u32, locked.add(40) as *mut std::ffi::c_void, &mut info, DIB_RGB_COLORS);
        // Write the header after the call too, in case GetDIBits filled fields.
        std::ptr::write(locked as *mut BitmapInfoHeader, dib_header(w, h));
        GlobalUnlock(hg);
        destroy_cropped(mem_dc, bmp, prev);
        if lines == 0 {
            GlobalFree(hg);
            return false;
        }
        if OpenClipboard(st.tray) == 0 {
            GlobalFree(hg);
            return false;
        }
        EmptyClipboard();
        let set = SetClipboardData(CF_DIB, hg);
        CloseClipboard();
        if set.is_null() {
            GlobalFree(hg);
            return false;
        }
        true
    }
}

/// Extract cropped region into a top-down BGRA Frame (for PNG save).
fn extract_frame(st: &WinState, l: i32, t: i32, r: i32, b: i32) -> Option<Frame> {
    let (w, h) = (r - l, b - t);
    if w <= 0 || h <= 0 {
        return None;
    }
    let cap = st.cap.as_ref()?;
    unsafe {
        let (mem_dc, bmp, prev) = cropped_bitmap(cap, l, t, w, h)?;
        let mut info = dib_header(w, h);
        let mut buf = vec![0u8; (w as usize) * (h as usize) * 4];
        let lines = GetDIBits(mem_dc, bmp, 0, h as u32, buf.as_mut_ptr() as *mut std::ffi::c_void, &mut info, DIB_RGB_COLORS);
        destroy_cropped(mem_dc, bmp, prev);
        if lines == 0 {
            return None;
        }
        Some(Frame::from_bottom_up(buf, w as u32, h as u32))
    }
}

fn confirm_copy() {
    let st = state();
    let (l, t, r, b) = match current_rect(st) {
        Some(v) => v,
        None => return,
    };
    if copy_to_clipboard(st, l, t, r, b) {
        let overlay = st.overlay;
        unsafe {
            DestroyWindow(overlay);
        }
    } else {
        debug_log("oneshot: clipboard copy failed");
    }
}

fn confirm_save() {
    let st = state();
    let (l, t, r, b) = match current_rect(st) {
        Some(v) => v,
        None => return,
    };
    if std::fs::create_dir_all(&st.save_dir).is_err() {
        debug_log("oneshot: cannot create save directory");
        return;
    }
    let frame = match extract_frame(st, l, t, r, b) {
        Some(f) => f,
        None => {
            debug_log("oneshot: failed to extract cropped image for save");
            return;
        }
    };
    let path = crate::frame::timestamped_path(&st.save_dir);
    let overlay = st.overlay;
    // Close first: the user sees the overlay vanish instantly; the PNG
    // write (milliseconds) happens with the overlay already gone.
    unsafe {
        DestroyWindow(overlay);
    }
    if let Err(e) = frame.save_png(&path) {
        debug_log(&format!("oneshot: failed to save {}: {e}", path.display()));
    }
}

fn cancel_overlay() {
    let st = state();
    let overlay = st.overlay;
    if !overlay.is_null() {
        unsafe {
            DestroyWindow(overlay);
        }
    }
}

/// Alpha (0-255) of the black wash applied to the dimmed copy:
/// 70/255 ≈ 27% black, i.e. the overlay sits at ~73% brightness. The
/// selection region is repainted undimmed from the pristine capture.
const BASE_DIM_ALPHA: u32 = 70;

unsafe fn draw_border(dc: Hdc, l: i32, t: i32, r: i32, b: i32) {
    let hollow = GetStockObject(NULL_BRUSH as i32);
    let black_pen = CreatePen(0, 3, 0x000000);
    let white_pen = CreatePen(0, 1, 0xFFFFFF);
    let prev_pen = SelectObject(dc, black_pen);
    let prev_brush = SelectObject(dc, hollow);
    Rectangle(dc, l, t, r, b);
    SelectObject(dc, white_pen);
    Rectangle(dc, l + 2, t + 2, r - 2, b - 2);
    SelectObject(dc, prev_pen);
    SelectObject(dc, prev_brush);
    DeleteObject(black_pen);
    DeleteObject(white_pen);
}

fn paint_overlay(hwnd: Hw) {
    let st = state();
    let cap = match st.cap.as_ref() {
        Some(c) => c,
        None => return,
    };
    unsafe {
        let mut ps: PaintStruct = std::mem::zeroed();
        let dc = BeginPaint(hwnd, &mut ps);
        if dc.is_null() {
            return;
        }
        // rcPaint is the bounding box of the invalidated area. With partial
        // invalidation during a drag this is just the changed selection area,
        // not the whole desktop. The DC's clip is the exact update region.
        let pl = ps.paint_rect.left;
        let pt = ps.paint_rect.top;
        let pr = ps.paint_rect.right;
        let pb = ps.paint_rect.bottom;
        if pr <= pl || pb <= pt {
            EndPaint(hwnd, &ps);
            return;
        }
        let rect = if st.dragging {
            let (x0, y0) = st.drag_start;
            let (x1, y1) = st.drag_cur;
            Some((
                x0.min(x1).clamp(0, cap.width),
                y0.min(y1).clamp(0, cap.height),
                x0.max(x1).clamp(0, cap.width),
                y0.max(y1).clamp(0, cap.height),
            ))
        } else {
            st.sel
        }
        .filter(|(l, t, r, b)| r > l && b > t);
        // Base layer: dimmed copy once built, pristine capture until then.
        let base_dc = if cap.dim_built { cap.dim_dc } else { cap.dc };
        // Keep the dim pass off the selection so bright pixels are never
        // briefly dimmed during a resize (that intermediate state flickers).
        let saved = if let Some((l, t, r, b)) = rect {
            let s = SaveDC(dc);
            if s != 0 && ExcludeClipRect(dc, l, t, r, b) != 0 {
                s
            } else {
                if s != 0 {
                    RestoreDC(dc, s);
                }
                0
            }
        } else {
            0
        };
        BitBlt(dc, pl, pt, pr - pl, pb - pt, base_dc, pl, pt, SRCCOPY);
        if saved != 0 {
            RestoreDC(dc, saved);
        }
        if let Some((l, t, r, b)) = rect {
            // Restore the selection region to full brightness from the
            // pristine capture surface, then draw its border on top.
            BitBlt(dc, l, t, r - l, b - t, cap.dc, l, t, SRCCOPY);
            draw_border(dc, l, t, r, b);
        }
        EndPaint(hwnd, &ps);
    }
}

fn point_from_lparam(lp: isize) -> (i32, i32) {
    let x = (lp & 0xFFFF) as u16 as i16 as i32;
    let y = ((lp >> 16) & 0xFFFF) as u16 as i16 as i32;
    (x, y)
}

extern "system" fn overlay_proc(hwnd: Hw, msg: u32, wp: usize, lp: isize) -> isize {
    match msg {
        WM_ERASEBKGND => 1, // we paint everything; erasing only flickers
        WM_PAINT => {
            paint_overlay(hwnd);
            0
        }
        WM_LBUTTONDOWN => {
            let st = state();
            let (x, y) = point_from_lparam(lp);
            st.dragging = true;
            st.drag_start = (x, y);
            st.drag_cur = (x, y);
            st.sel = None;
            unsafe {
                SetCapture(hwnd);
            }
            unsafe {
                InvalidateRect(hwnd, null(), 0);
            }
            0
        }
        WM_MOUSEMOVE => {
            let st = state();
            if st.dragging {
                let (x, y) = point_from_lparam(lp);
                if (x, y) != st.drag_cur {
                    let old = current_rect(&st);
                    st.drag_cur = (x, y);
                    let new = current_rect(&st);
                    if let Some(cap) = st.cap.as_ref() {
                        invalidate_selection_damage(hwnd, old, new, cap.width, cap.height);
                    }
                }
            }
            0
        }
        WM_LBUTTONUP => {
            let st = state();
            if st.dragging {
                let (x, y) = point_from_lparam(lp);
                st.drag_cur = (x, y);
                st.dragging = false;
                unsafe {
                    ReleaseCapture();
                }
                let (x0, y0) = st.drag_start;
                let rect = (
                    x0.min(x).max(0),
                    y0.min(y).max(0),
                    x0.max(x),
                    y0.max(y),
                );
                if rect.2 - rect.0 >= 3 && rect.3 - rect.1 >= 3 {
                    // Clamp to screen.
                    if let Some(cap) = st.cap.as_ref() {
                        let r = (
                            rect.0.min(cap.width),
                            rect.1.min(cap.height),
                            rect.2.min(cap.width),
                            rect.3.min(cap.height),
                        );
                        st.sel = Some(r);
                    }
                } else {
                    st.sel = None;
                }
                unsafe {
                    InvalidateRect(hwnd, null(), 0);
                }
            }
            0
        }
        WM_RBUTTONUP => {
            let st = state();
            if st.sel.is_some() || st.dragging {
                st.sel = None;
                st.dragging = false;
                unsafe {
                    ReleaseCapture();
                    InvalidateRect(hwnd, null(), 0);
                }
                0
            } else {
                cancel_overlay();
                0
            }
        }
        WM_KEYDOWN => {
            let vk = wp as u32;
            let ctrl_down = unsafe { GetKeyState(VK_CONTROL as i32) } < 0;
            match vk {
                VK_ESCAPE => cancel_overlay(),
                VK_RETURN => confirm_copy(),
                0x43 if ctrl_down => confirm_copy(), // 'C'
                0x53 if ctrl_down => confirm_save(), // 'S'
                _ => {}
            }
            0
        }
        WM_CLOSE => {
            unsafe {
                DestroyWindow(hwnd);
            }
            0
        }
        WM_DESTROY => {
            // Overlay destruction only tears down the capture surface.
            // The tray/messageloop keeps running.
            let st = state();
            cleanup_capture(st);
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

fn show_tray_menu(hwnd: Hw) {
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        let take = wide("Take screenshot");
        let quit = wide("Quit");
        AppendMenuW(menu, MF_STRING, ID_TAKE, take.as_ptr());
        AppendMenuW(menu, MF_STRING, ID_QUIT, quit.as_ptr());
        let mut pt = Point { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, 0, hwnd, null());
        DestroyMenu(menu);
        match cmd as usize {
            ID_TAKE => trigger_capture(),
            ID_QUIT => {
                PostMessageW(hwnd, WM_CLOSE, 0, 0);
            }
            _ => {}
        }
    }
}

extern "system" fn tray_proc(hwnd: Hw, msg: u32, wp: usize, lp: isize) -> isize {
    match msg {
        WM_HOTKEY => {
            trigger_capture();
            0
        }
        WM_TRAY => {
            match lp as u32 {
                WM_LBUTTONDBLCLK => trigger_capture(),
                WM_RBUTTONUP | WM_CONTEXTMENU => show_tray_menu(hwnd),
                _ => {}
            }
            0
        }
        WM_COMMAND => {
            match wp & 0xFFFF {
                ID_TAKE => trigger_capture(),
                ID_QUIT => {
                    unsafe {
                        DestroyWindow(hwnd);
                    }
                }
                _ => {}
            }
            0
        }
        WM_CLOSE => {
            unsafe {
                DestroyWindow(hwnd);
            }
            0
        }
        WM_DESTROY => {
            let st = state();
            let mut data = notify_icon_data(hwnd, st.icon, "oneshot");
            unsafe {
                Shell_NotifyIconW(NIM_DELETE, &mut data);
                for id in &st.hotkey_ids {
                    UnregisterHotKey(hwnd, *id);
                }
                PostQuitMessage(0);
            }
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

pub fn run(cfg: Config) -> i32 {
    // Best-effort console for log lines when launched from a terminal.
    // Never allocate one: the tray daemon must stay windowless.
    unsafe {
        AttachConsole(ATTACH_PARENT_PROCESS);
    }

    // Single instance: a second daemon would fight over the same hotkeys.
    unsafe {
        let mutex_name = leaked_wide("OneShotSingleton");
        let _mutex = CreateMutexW(null(), 0, mutex_name.as_ptr());
        if _mutex.is_null() {
            debug_log("oneshot: CreateMutex failed");
            return 1;
        }
        if GetLastError() == ERROR_ALREADY_EXISTS {
            debug_log("oneshot: already running");
            return 0;
        }
        // Deliberately leaked: the mutex must live as long as the process.
    }

    if !register_class("OneShot.Tray", tray_proc, false) || !register_class("OneShot.Overlay", overlay_proc, true) {
        debug_log("oneshot: window class registration failed");
        return 1;
    }

    let save_dir = cfg.save_dir.clone().unwrap_or_else(default_save_dir);

    // Persistent dimming DC (1x1 black), created once.
    let (dim_dc, dim_bmp, dim_prev) = unsafe {
        let screen = GetDC(null_mut());
        let dc = CreateCompatibleDC(screen);
        let bmp = CreateCompatibleBitmap(screen, 1, 1);
        let prev = if !dc.is_null() && !bmp.is_null() {
            let p = SelectObject(dc, bmp);
            let brush = CreateSolidBrush(0x000000);
            FillRect(dc, &Rect { left: 0, top: 0, right: 1, bottom: 1 }, brush);
            DeleteObject(brush);
            p
        } else {
            null_mut()
        };
        ReleaseDC(null_mut(), screen);
        (dc, bmp, prev)
    };

    let device_id_icon = unsafe { LoadIconW(null_mut(), 32512usize as *const u16) };
    let _ = device_id_icon; // fallback only; our drawn icon is preferred

    unsafe {
        let tray_class = leaked_wide("OneShot.Tray");
        let tray_name = leaked_wide("oneshot");
        let instance = GetModuleHandleW(null());
        // HWND_MESSAGE == -3: no visible window, no taskbar entry.
        let tray = CreateWindowExW(
            0,
            tray_class.as_ptr(),
            tray_name.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            -3isize as Hw,
            null_mut(),
            instance,
            null(),
        );
        if tray.is_null() {
            debug_log("oneshot: failed to create tray window");
            return 1;
        }

        let icon = make_tray_icon();

        {
            let s = std::ptr::addr_of_mut!(STATE);
            *s = Some(Box::new(WinState {
                tray,
                overlay: null_mut(),
                icon,
                cfg,
                save_dir,
                cap: None,
                sel: None,
                dragging: false,
                drag_start: (0, 0),
                drag_cur: (0, 0),
                dim_dc,
                hotkey_ids: Vec::new(),
            }));
        }

        // Tray icon.
        {
            let mut data = notify_icon_data(tray, icon, "oneshot — PrintScreen / Ctrl+Alt+Shift+S");
            if Shell_NotifyIconW(NIM_ADD, &mut data) == 0 {
                debug_log("oneshot: Shell_NotifyIcon failed (tray unavailable?)");
            }
        }

        // Hotkeys.
        let mut registered: Vec<i32> = Vec::new();
        let hotkeys = state().cfg.hotkeys.clone();
        let specified = state().cfg.key_specified;
        for (i, hk) in hotkeys.iter().enumerate() {
            let id = (i + 1) as i32;
            if RegisterHotKey(tray, id, modifiers_for(hk), vk_for(hk)) != 0 {
                registered.push(id);
            } else {
                debug_log(&format!("oneshot: could not register hotkey #{id} (already in use?)"));
            }
        }
        if registered.is_empty() {
            debug_log("oneshot: no hotkey could be registered; exiting");
            let mut data = notify_icon_data(tray, icon, "oneshot");
            Shell_NotifyIconW(NIM_DELETE, &mut data);
            DestroyWindow(tray);
            return 1;
        }
        if specified && registered.len() != hotkeys.len() {
            debug_log("oneshot: requested hotkey unavailable; exiting");
            let mut data = notify_icon_data(tray, icon, "oneshot");
            Shell_NotifyIconW(NIM_DELETE, &mut data);
            DestroyWindow(tray);
            return 1;
        }
        state().hotkey_ids = registered;

        // Message loop. Blocks in the kernel when idle: 0% CPU, and the
        // only pages touched are the ones the message queue itself needs.
        let mut msg: Msg = std::mem::zeroed();
        loop {
            let r = GetMessageW(&mut msg, null_mut(), 0, 0);
            if r <= 0 {
                break;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        // Loop exited (WM_QUIT via tray destroy, or a GetMessage error).
        // Cleanup in WM_DESTROY already handled tray icon + hotkeys.
        let st = state();
        cleanup_capture(st);
        if !dim_dc.is_null() {
            SelectObject(dim_dc, dim_prev);
            DeleteObject(dim_bmp);
            DeleteDC(dim_dc);
        }
        if !icon.is_null() {
            DestroyIcon(icon);
        }
        0
    }
}
