//! Windows backend: Win32 via the official `windows` crate.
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

use std::ffi::c_void;
use std::path::PathBuf;

use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    GetLastError, COLORREF, ERROR_ALREADY_EXISTS, GENERIC_READ, GENERIC_WRITE, GlobalFree, HANDLE,
    HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    AlphaBlend, BeginPaint, BitBlt, CreateBitmap, CreateCompatibleBitmap, CreateCompatibleDC,
    CreateDIBSection, CreatePen, CreateSolidBrush, DeleteDC, DeleteObject, EndPaint, ExcludeClipRect,
    FillRect, GetDC, GetDIBits, GetStockObject, InvalidateRect, Rectangle, ReleaseDC, RestoreDC,
    SaveDC, SelectObject, UpdateWindow, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, NULL_BRUSH, PAINTSTRUCT, PS_SOLID, SRCCOPY,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Console::{
    AllocConsole, AttachConsole, SetStdHandle, ATTACH_PARENT_PROCESS, STD_ERROR_HANDLE,
    STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Diagnostics::Debug::OutputDebugStringW;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::CF_DIB;
use windows::Win32::System::ProcessStatus::EmptyWorkingSet;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentProcess};
use windows::Win32::UI::Controls::Dialogs::{
    CommDlgExtendedError, GetSaveFileNameW, OPENFILENAMEW, OFN_HIDEREADONLY, OFN_NOCHANGEDIR,
    OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetDoubleClickTime, GetKeyState, RegisterHotKey, ReleaseCapture, SetCapture, SetFocus,
    UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN,
    VK_CONTROL, VK_ESCAPE, VK_RETURN,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon,
    DestroyMenu, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW,
    GetSystemMetrics, KillTimer, LoadCursorW, PostMessageW, PostQuitMessage, RegisterClassW,
    SetForegroundWindow, SetTimer, SetWindowPos, ShowWindow, TrackPopupMenu, TranslateMessage,
    HCURSOR, HICON, HWND_MESSAGE, HWND_TOPMOST, ICONINFO, IDC_CROSS, MF_SEPARATOR, MF_STRING, MSG,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SW_SHOW, TPM_RETURNCMD, TPM_RIGHTBUTTON, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_CLOSE, WM_COMMAND, WM_CONTEXTMENU, WM_DESTROY, WM_ERASEBKGND, WM_HOTKEY,
    WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT,
    WM_RBUTTONUP, WM_TIMER, WNDCLASSW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use oneshot::config::{Config, Hotkey, Key};
use oneshot_common::{wide, WM_RELOAD_CONFIG};
use crate::frame::Frame;
use super::default_save_dir;

const WM_USER: u32 = 0x0400;
const WM_TRAY_MSG: u32 = WM_USER + 100;
const ID_TAKE: usize = 1001;
const ID_QUIT: usize = 1002;
const ID_INSTALL_UPDATE: usize = 1003;
const ID_CHECK_UPDATE: usize = 1004;
const ID_CONFIGURE: usize = 1005;
// WM_RELOAD_CONFIG (posted by oneshot-config after a save) lives in
// oneshot_common so both programs agree on the value.
const TRAY_ID: u32 = 1;
const TRAY_CLICK_TIMER_ID: usize = 1;

struct Capture {
    dc: HDC,
    bmp: HBITMAP,
    prev: HGDIOBJ,
    /// Dimmed copy of the capture, built after the first frame is shown
    /// (see trigger_capture). Until then `dim_dc == dc` (pristine).
    /// Painting: BitBlt(dim_dc) full frame + BitBlt(dc) over the selection.
    /// (Partial-alpha AlphaBlend onto a BeginPaint window DC proved
    /// unreliable on this platform; memory-DC blending is exact.)
    dim_dc: HDC,
    dim_bmp: HBITMAP,
    dim_prev: HGDIOBJ,
    dim_built: bool,
    width: i32,
    height: i32,
}

struct WinState {
    tray: HWND,
    overlay: HWND,
    icon: HICON,
    cfg: Config,
    save_dir: PathBuf,
    cap: Option<Capture>,
    // Selection rect in overlay client coords (0..width, 0..height).
    sel: Option<(i32, i32, i32, i32)>, // l, t, r, b (r/b exclusive)
    dragging: bool,
    drag_start: (i32, i32),
    drag_cur: (i32, i32),
    // Persistent 1x1 black bitmap DC used for AlphaBlend dimming.
    dim_dc: HDC,
    /// True while the modal Ctrl+S save dialog is up. The dialog pumps
    /// messages on this thread, so a hotkey pressed during it would
    /// otherwise be dispatched to `tray_proc` re-entrantly.
    in_save_dialog: bool,
    hotkey_ids: Vec<i32>,
    /// A downloaded-manifest update waiting for the user to install it.
    update: Option<crate::update::UpdateInfo>,
    /// Set by a tray double-click so the WM_LBUTTONUP that follows it
    /// does not arm the single-click (configure) timer again.
    suppress_tray_lbutton_up: bool,
}

static mut STATE: Option<Box<WinState>> = None;

fn state() -> &'static mut WinState {
    unsafe {
        let s = std::ptr::addr_of_mut!(STATE);
        (*s).as_mut().expect("state initialised")
    }
}

fn debug_log(msg: &str) {
    let w = wide(msg);
    unsafe {
        OutputDebugStringW(PCWSTR(w.as_ptr()));
        eprintln!("{msg}");
    }
}

fn module_instance() -> HINSTANCE {
    unsafe { GetModuleHandleW(None).map(Into::into).unwrap_or_default() }
}

/// For --help/--version/errors: make sure stdout/stderr actually go
/// somewhere. Try the parent console first; if there is none (or this
/// GUI-subsystem process inherited no usable handles), allocate a fresh
/// console and point the standard handles at it. The daemon path in
/// `run` deliberately does NOT use this — it only attaches, so launching
/// from Explorer never pops a console window.
pub fn attach_parent_console() {
    unsafe {
        if AttachConsole(ATTACH_PARENT_PROCESS).is_ok() {
            return;
        }
        if AllocConsole().is_err() {
            return;
        }
        let open_console =
            |name: PCWSTR, access: u32, share: windows::Win32::Storage::FileSystem::FILE_SHARE_MODE| {
            CreateFileW(
                name,
                access,
                share,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
        };
        let conout = w!("CONOUT$");
        if let Ok(out) = open_console(conout, GENERIC_WRITE.0, FILE_SHARE_WRITE) {
            let _ = SetStdHandle(STD_OUTPUT_HANDLE, out);
            if let Ok(err) = open_console(conout, GENERIC_WRITE.0, FILE_SHARE_WRITE) {
                let _ = SetStdHandle(STD_ERROR_HANDLE, err);
            }
        }
        if let Ok(inp) = open_console(w!("CONIN$"), GENERIC_READ.0, FILE_SHARE_READ) {
            let _ = SetStdHandle(STD_INPUT_HANDLE, inp);
        }
    }
}

pub fn local_now() -> (i32, u32, u32, u32, u32, u32) {
    let st = unsafe { GetLocalTime() };
    if st.wYear == 0 {
        return crate::frame::utc_now();
    }
    (
        st.wYear as i32,
        st.wMonth as u32,
        st.wDay as u32,
        st.wHour as u32,
        st.wMinute as u32,
        st.wSecond as u32,
    )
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

fn modifiers_for(hk: &Hotkey) -> HOT_KEY_MODIFIERS {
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

type WndProc = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;

fn register_class(name: PCWSTR, proc: WndProc, crosshair_cursor: bool) -> bool {
    unsafe {
        let cursor = if crosshair_cursor {
            LoadCursorW(None, IDC_CROSS).unwrap_or_default()
        } else {
            HCURSOR::default()
        };
        let wc = WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: module_instance(),
            hCursor: cursor,
            lpszClassName: name,
            ..Default::default()
        };
        if RegisterClassW(&wc) != 0 {
            return true;
        }
        GetLastError() == ERROR_ALREADY_EXISTS
    }
}

fn notify_icon_data(hwnd: HWND, icon: HICON, tip: &str) -> NOTIFYICONDATAW {
    let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = hwnd;
    data.uID = TRAY_ID;
    data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    data.uCallbackMessage = WM_TRAY_MSG;
    data.hIcon = icon;
    let tw = wide(tip);
    let n = tw.len().min(127);
    data.szTip[..n].copy_from_slice(&tw[..n]);
    data
}

/// A 32x32 tray icon drawn pixel-by-pixel into a DIB section: dark rounded
/// square, cyan ring, white centre. No resource file, no GDI+ init.
fn make_tray_icon() -> HICON {
    unsafe {
        let screen = GetDC(None);
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: 40,
                biWidth: 32,
                biHeight: -32, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biSizeImage: 32 * 32 * 4,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let dib =
            CreateDIBSection(Some(screen), &info, DIB_RGB_COLORS, &mut bits, None, 0).unwrap_or_default();
        if dib.is_invalid() || bits.is_null() {
            ReleaseDC(None, screen);
            return HICON::default();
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
        let mask = CreateBitmap(32, 32, 1, 1, None);
        let icon_info = ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask,
            hbmColor: dib,
        };
        let icon = CreateIconIndirect(&icon_info).unwrap_or_default();
        // CreateIconIndirect copies the bitmaps; ours can go.
        let _ = DeleteObject(mask.into());
        let _ = DeleteObject(dib.into());
        ReleaseDC(None, screen);
        icon
    }
}

fn cleanup_capture(st: &mut WinState) {
    let had_capture = st.cap.is_some();
    if let Some(cap) = st.cap.take() {
        unsafe {
            if !cap.dim_bmp.is_invalid() {
                SelectObject(cap.dim_dc, cap.dim_prev);
                let _ = DeleteObject(cap.dim_bmp.into());
                let _ = DeleteDC(cap.dim_dc);
            }
            SelectObject(cap.dc, cap.prev);
            let _ = DeleteObject(cap.bmp.into());
            let _ = DeleteDC(cap.dc);
        }
    }
    if had_capture {
        // Return the capture surface's pages to the OS now that the
        // interaction is over. This runs after the overlay is gone, so
        // its cost never delays time-to-first-frame; it keeps the
        // background working set at idle levels between screenshots.
        unsafe {
            let _ = EmptyWorkingSet(GetCurrentProcess());
        }
    }
    st.overlay = HWND::default();
    st.sel = None;
    st.dragging = false;
}

fn trigger_capture() {
    let st = state();
    if st.in_save_dialog {
        return;
    }
    if !st.overlay.is_invalid() {
        unsafe {
            let _ = SetForegroundWindow(st.overlay);
            let _ = SetFocus(Some(st.overlay));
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
        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return;
        }
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        let bmp = CreateCompatibleBitmap(screen_dc, vw, vh);
        ReleaseDC(None, screen_dc);
        if mem_dc.is_invalid() || bmp.is_invalid() {
            if !bmp.is_invalid() {
                let _ = DeleteObject(bmp.into());
            }
            if !mem_dc.is_invalid() {
                let _ = DeleteDC(mem_dc);
            }
            debug_log("oneshot: failed to allocate capture surface");
            return;
        }
        let prev = SelectObject(mem_dc, bmp.into());
        let screen_dc2 = GetDC(None);
        let ok = BitBlt(mem_dc, 0, 0, vw, vh, Some(screen_dc2), vx, vy, SRCCOPY).is_ok();
        ReleaseDC(None, screen_dc2);
        if !ok {
            destroy_cropped(mem_dc, bmp, prev);
            debug_log("oneshot: screen capture failed (secure desktop?)");
            return;
        }

        let overlay = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            w!("OneShot.Overlay"),
            w!("oneshot"),
            WS_POPUP,
            vx,
            vy,
            vw,
            vh,
            None,
            None,
            Some(module_instance()),
            None,
        )
        .unwrap_or_default();
        if overlay.is_invalid() {
            destroy_cropped(mem_dc, bmp, prev);
            debug_log("oneshot: failed to create overlay window");
            return;
        }
        // Publish capture BEFORE showing: WM_PAINT may arrive during ShowWindow.
        st.cap = Some(Capture {
            dc: mem_dc,
            bmp,
            prev,
            dim_dc: mem_dc, // pristine until the dimmed copy is built below
            dim_bmp: HBITMAP::default(),
            dim_prev: HGDIOBJ::default(),
            dim_built: false,
            width: vw,
            height: vh,
        });
        st.overlay = overlay;
        st.sel = None;
        st.dragging = false;
        let _ = SetWindowPos(
            overlay,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE,
        );
        let _ = ShowWindow(overlay, SW_SHOW);
        let _ = SetForegroundWindow(overlay);
        let _ = SetFocus(Some(overlay));
        // Paint the pristine capture NOW (UpdateWindow forces a synchronous
        // WM_PAINT): time-to-first-frame must not wait for dimming. Then
        // build the dimmed copy and repaint; the user sees the overlay
        // settle to its slightly dimmed state a beat later.
        let _ = UpdateWindow(overlay);
        let dim_bmp = CreateCompatibleBitmap(mem_dc, vw, vh);
        if !dim_bmp.is_invalid() {
            let dim_dc = CreateCompatibleDC(Some(mem_dc));
            if !dim_dc.is_invalid() {
                let dim_prev = SelectObject(dim_dc, dim_bmp.into());
                let _ = BitBlt(dim_dc, 0, 0, vw, vh, Some(mem_dc), 0, 0, SRCCOPY);
                let blend = BLENDFUNCTION {
                    BlendOp: AC_SRC_OVER as u8,
                    BlendFlags: 0,
                    SourceConstantAlpha: BASE_DIM_ALPHA,
                    AlphaFormat: 0,
                };
                if !AlphaBlend(dim_dc, 0, 0, vw, vh, st.dim_dc, 0, 0, 1, 1, blend).as_bool() {
                    debug_log(&format!("oneshot: dimming capture failed (GLE={})", GetLastError().0));
                }
                if let Some(cap) = st.cap.as_mut() {
                    cap.dim_dc = dim_dc;
                    cap.dim_bmp = dim_bmp;
                    cap.dim_prev = dim_prev;
                    cap.dim_built = true;
                }
                let _ = InvalidateRect(Some(overlay), None, false);
            } else {
                let _ = DeleteObject(dim_bmp.into());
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
    hwnd: HWND,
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
    let rect = RECT {
        left: (l - 2).clamp(0, width),
        top: (t - 2).clamp(0, height),
        right: (r + 2).clamp(0, width),
        bottom: (b + 2).clamp(0, height),
    };
    if rect.right > rect.left && rect.bottom > rect.top {
        unsafe {
            let _ = InvalidateRect(Some(hwnd), Some(&rect), false);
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
) -> Option<(HDC, HBITMAP, HGDIOBJ)> {
    let mem_dc = CreateCompatibleDC(Some(cap.dc));
    let bmp = CreateCompatibleBitmap(cap.dc, w, h);
    if mem_dc.is_invalid() || bmp.is_invalid() {
        if !bmp.is_invalid() {
            let _ = DeleteObject(bmp.into());
        }
        if !mem_dc.is_invalid() {
            let _ = DeleteDC(mem_dc);
        }
        return None;
    }
    let prev = SelectObject(mem_dc, bmp.into());
    if BitBlt(mem_dc, 0, 0, w, h, Some(cap.dc), l, t, SRCCOPY).is_err() {
        destroy_cropped(mem_dc, bmp, prev);
        return None;
    }
    Some((mem_dc, bmp, prev))
}

unsafe fn destroy_cropped(mem_dc: HDC, bmp: HBITMAP, prev: HGDIOBJ) {
    SelectObject(mem_dc, prev);
    let _ = DeleteObject(bmp.into());
    let _ = DeleteDC(mem_dc);
}

fn dib_header(w: i32, h: i32) -> BITMAPINFOHEADER {
    BITMAPINFOHEADER {
        biSize: 40,
        biWidth: w,
        biHeight: h,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: 0,
        biSizeImage: (w.max(0) as usize * h.max(0) as usize * 4) as u32,
        ..Default::default()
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
        let mut info = BITMAPINFO {
            bmiHeader: dib_header(w, h), // positive height => bottom-up rows
            ..Default::default()
        };
        let total = 40usize + (w as usize) * (h as usize) * 4;
        let hg = match GlobalAlloc(GMEM_MOVEABLE, total) {
            Ok(h) => h,
            Err(_) => {
                destroy_cropped(mem_dc, bmp, prev);
                return false;
            }
        };
        let locked = GlobalLock(hg) as *mut u8;
        if locked.is_null() {
            let _ = GlobalFree(Some(hg));
            destroy_cropped(mem_dc, bmp, prev);
            return false;
        }
        let lines = GetDIBits(
            mem_dc,
            bmp,
            0,
            h as u32,
            Some(locked.add(40) as *mut c_void),
            &mut info,
            DIB_RGB_COLORS,
        );
        // Write the header after the call too, in case GetDIBits filled fields.
        std::ptr::write(locked as *mut BITMAPINFOHEADER, dib_header(w, h));
        let _ = GlobalUnlock(hg);
        destroy_cropped(mem_dc, bmp, prev);
        if lines == 0 {
            let _ = GlobalFree(Some(hg));
            return false;
        }
        if OpenClipboard(Some(st.tray)).is_err() {
            let _ = GlobalFree(Some(hg));
            return false;
        }
        let _ = EmptyClipboard();
        let handoff = HANDLE(hg.0);
        let set = SetClipboardData(CF_DIB.0 as u32, Some(handoff));
        let _ = CloseClipboard();
        if set.is_err() {
            let _ = GlobalFree(Some(hg));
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
        let mut info = BITMAPINFO {
            bmiHeader: dib_header(w, h),
            ..Default::default()
        };
        let mut buf = vec![0u8; (w as usize) * (h as usize) * 4];
        let lines = GetDIBits(
            mem_dc,
            bmp,
            0,
            h as u32,
            Some(buf.as_mut_ptr() as *mut c_void),
            &mut info,
            DIB_RGB_COLORS,
        );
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
            let _ = DestroyWindow(overlay);
        }
    } else {
        debug_log("oneshot: clipboard copy failed");
    }
}

/// Show the system Save As dialog (GetSaveFileNameW), pre-filled with
/// `suggested_name` in `initial_dir`. Returns None when the user
/// cancels (a genuine dialog failure is logged).
fn prompt_save_path(initial_dir: &std::path::Path, suggested_name: &str) -> Option<PathBuf> {
    // Double-NUL-terminated filter list: "PNG image (*.png)" / "*.png",
    // then "All files (*.*)" / "*.*".
    let mut filter: Vec<u16> = Vec::new();
    for part in ["PNG image (*.png)", "*.png", "All files (*.*)", "*.*"] {
        filter.extend(part.encode_utf16());
        filter.push(0);
    }
    filter.push(0);

    let mut file_buf = vec![0u16; 4096];
    for (dst, src) in file_buf.iter_mut().zip(suggested_name.encode_utf16()) {
        *dst = src;
    }
    let initial_dir_wide = wide(&initial_dir.to_string_lossy());
    // A nonexistent initial directory makes the dialog fail to open, so
    // only pass one that exists (confirm_save creates save_dir first).
    let initial_dir = if initial_dir.is_dir() {
        PCWSTR(initial_dir_wide.as_ptr())
    } else {
        PCWSTR::null()
    };

    state().in_save_dialog = true;
    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        // No owner: the overlay is already destroyed and the tray window
        // is message-only; an unowned dialog centres on the screen.
        hwndOwner: HWND::default(),
        lpstrFilter: PCWSTR(filter.as_ptr()),
        nFilterIndex: 1,
        lpstrFile: PWSTR(file_buf.as_mut_ptr()),
        nMaxFile: file_buf.len() as u32,
        lpstrInitialDir: initial_dir,
        lpstrTitle: w!("Save screenshot"),
        Flags: OFN_OVERWRITEPROMPT | OFN_HIDEREADONLY | OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST,
        lpstrDefExt: w!("png"),
        ..Default::default()
    };
    let ok = unsafe { GetSaveFileNameW(&mut ofn).as_bool() };
    state().in_save_dialog = false;

    if !ok {
        // CommDlgExtendedError() == 0 (CDERR_GENERALCODES) is the user
        // pressing Cancel/Esc; anything else is a real failure.
        let err = unsafe { CommDlgExtendedError() }.0;
        if err != 0 {
            debug_log(&format!("oneshot: save dialog failed (error {err})"));
        }
        return None;
    }
    let end = file_buf.iter().position(|&c| c == 0).unwrap_or(file_buf.len());
    let chosen = String::from_utf16_lossy(&file_buf[..end]);
    if chosen.is_empty() {
        None
    } else {
        Some(PathBuf::from(chosen))
    }
}

fn confirm_save() {
    let st = state();
    let (l, t, r, b) = match current_rect(st) {
        Some(v) => v,
        None => return,
    };
    let frame = match extract_frame(st, l, t, r, b) {
        Some(f) => f,
        None => {
            debug_log("oneshot: failed to extract cropped image for save");
            return;
        }
    };
    // The save directory is only the dialog's starting folder now, but
    // create it so the dialog opens there (and it exists for the
    // timestamped suggestion). Failure just means the dialog opens in
    // its own default folder.
    let _ = std::fs::create_dir_all(&st.save_dir);
    let save_dir = st.save_dir.clone();
    let overlay = st.overlay;
    // Close first: the fullscreen topmost overlay would otherwise sit
    // over the save dialog. Cancelling the dialog ends the capture,
    // just like Esc.
    unsafe {
        let _ = DestroyWindow(overlay);
    }
    let Some(path) = prompt_save_path(&save_dir, &crate::frame::timestamped_name()) else {
        return;
    };
    if let Err(e) = frame.save_png(&path) {
        debug_log(&format!("oneshot: failed to save {}: {e}", path.display()));
    }
}

fn cancel_overlay() {
    let st = state();
    let overlay = st.overlay;
    if !overlay.is_invalid() {
        unsafe {
            let _ = DestroyWindow(overlay);
        }
    }
}

/// Alpha (0-255) of the black wash applied to the dimmed copy:
/// 70/255 ≈ 27% black, i.e. the overlay sits at ~73% brightness. The
/// selection region is repainted undimmed from the pristine capture.
const BASE_DIM_ALPHA: u8 = 70;

unsafe fn draw_border(dc: HDC, l: i32, t: i32, r: i32, b: i32) {
    let hollow = GetStockObject(NULL_BRUSH);
    let black_pen = CreatePen(PS_SOLID, 3, COLORREF(0x000000));
    let white_pen = CreatePen(PS_SOLID, 1, COLORREF(0xFFFFFF));
    let prev_pen = SelectObject(dc, black_pen.into());
    let prev_brush = SelectObject(dc, hollow);
    let _ = Rectangle(dc, l, t, r, b);
    SelectObject(dc, white_pen.into());
    let _ = Rectangle(dc, l + 2, t + 2, r - 2, b - 2);
    SelectObject(dc, prev_pen);
    SelectObject(dc, prev_brush);
    let _ = DeleteObject(black_pen.into());
    let _ = DeleteObject(white_pen.into());
}

fn paint_overlay(hwnd: HWND) {
    let st = state();
    let cap = match st.cap.as_ref() {
        Some(c) => c,
        None => return,
    };
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(hwnd, &mut ps);
        if dc.is_invalid() {
            return;
        }
        // rcPaint is the bounding box of the invalidated area. With partial
        // invalidation during a drag this is just the changed selection area,
        // not the whole desktop. The DC's clip is the exact update region.
        let pl = ps.rcPaint.left;
        let pt = ps.rcPaint.top;
        let pr = ps.rcPaint.right;
        let pb = ps.rcPaint.bottom;
        if pr <= pl || pb <= pt {
            let _ = EndPaint(hwnd, &ps);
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
            if s != 0 && ExcludeClipRect(dc, l, t, r, b).0 != 0 {
                s
            } else {
                if s != 0 {
                    let _ = RestoreDC(dc, s);
                }
                0
            }
        } else {
            0
        };
        let _ = BitBlt(dc, pl, pt, pr - pl, pb - pt, Some(base_dc), pl, pt, SRCCOPY);
        if saved != 0 {
            let _ = RestoreDC(dc, saved);
        }
        if let Some((l, t, r, b)) = rect {
            // Restore the selection region to full brightness from the
            // pristine capture surface, then draw its border on top.
            let _ = BitBlt(dc, l, t, r - l, b - t, Some(cap.dc), l, t, SRCCOPY);
            draw_border(dc, l, t, r, b);
        }
        let _ = EndPaint(hwnd, &ps);
    }
}

fn point_from_lparam(lp: LPARAM) -> (i32, i32) {
    let lp = lp.0;
    let x = (lp & 0xFFFF) as u16 as i16 as i32;
    let y = ((lp >> 16) & 0xFFFF) as u16 as i16 as i32;
    (x, y)
}

unsafe extern "system" fn overlay_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1), // we paint everything; erasing only flickers
        WM_PAINT => {
            paint_overlay(hwnd);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let st = state();
            let (x, y) = point_from_lparam(lp);
            st.dragging = true;
            st.drag_start = (x, y);
            st.drag_cur = (x, y);
            st.sel = None;
            SetCapture(hwnd);
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let st = state();
            if st.dragging {
                let (x, y) = point_from_lparam(lp);
                if (x, y) != st.drag_cur {
                    let old = current_rect(st);
                    st.drag_cur = (x, y);
                    let new = current_rect(st);
                    if let Some(cap) = st.cap.as_ref() {
                        invalidate_selection_damage(hwnd, old, new, cap.width, cap.height);
                    }
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let st = state();
            if st.dragging {
                let (x, y) = point_from_lparam(lp);
                st.drag_cur = (x, y);
                st.dragging = false;
                let _ = ReleaseCapture();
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
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let st = state();
            if st.sel.is_some() || st.dragging {
                st.sel = None;
                st.dragging = false;
                let _ = ReleaseCapture();
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            } else {
                cancel_overlay();
                LRESULT(0)
            }
        }
        WM_KEYDOWN => {
            let vk = wp.0 as u32;
            let ctrl_down = GetKeyState(VK_CONTROL.0 as i32) < 0;
            if vk == VK_ESCAPE.0 as u32 {
                cancel_overlay();
            } else if vk == VK_RETURN.0 as u32 {
                confirm_copy();
            } else if vk == 0x43 && ctrl_down {
                confirm_copy(); // 'C'
            } else if vk == 0x53 && ctrl_down {
                confirm_save(); // 'S'
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            // Overlay destruction only tears down the capture surface.
            // The tray/messageloop keeps running.
            let st = state();
            cleanup_capture(st);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Show a balloon tip on the existing tray icon.
fn balloon(st: &WinState, title: &str, text: &str) {
    unsafe {
        let mut data = notify_icon_data(st.tray, st.icon, "oneshot");
        data.uFlags |= NIF_INFO;
        data.dwInfoFlags = NIIF_INFO;
        let t = wide(title);
        data.szInfoTitle[..t.len().min(63)].copy_from_slice(&t[..t.len().min(63)]);
        let x = wide(text);
        data.szInfo[..x.len().min(255)].copy_from_slice(&x[..x.len().min(255)]);
        let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
    }
}

/// Kick off downloading+installing the pending update, if there is one.
fn start_update_install() {
    let st = state();
    let Some(info) = st.update.take() else { return };
    let addr = st.tray.0 as usize;
    crate::update::spawn_download(info, addr);
}

/// Register every hotkey in `hotkeys` on `hwnd`; returns the ids that
/// registered (possibly fewer, possibly empty), logging each failure
/// when `log_failures` is set (startup path).
fn register_hotkey_set(hwnd: HWND, hotkeys: &[Hotkey], log_failures: bool) -> Vec<i32> {
    let mut ids = Vec::new();
    for (i, hk) in hotkeys.iter().enumerate() {
        let id = (i + 1) as i32;
        if unsafe { RegisterHotKey(Some(hwnd), id, modifiers_for(hk), vk_for(hk)) }.is_ok() {
            ids.push(id);
        } else if log_failures {
            debug_log(&format!("oneshot: could not register hotkey #{id} (already in use?)"));
        }
    }
    ids
}

/// Launch the separate oneshot-config.exe (liquid-glass settings UI)
/// sitting next to this executable, anchored at the tray-menu click
/// point so it flies out beside the tray icon.
fn launch_configure(anchor: POINT) {
    let exe = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("oneshot-config.exe")))
        .filter(|p| p.is_file());
    let Some(exe) = exe else {
        debug_log("oneshot: oneshot-config.exe not found next to oneshot.exe");
        balloon(
            state(),
            "oneshot",
            "oneshot-config.exe not found next to oneshot.exe.",
        );
        return;
    };
    let mut cmd = std::process::Command::new(&exe);
    cmd.arg(format!("--anchor-x={}", anchor.x))
        .arg(format!("--anchor-y={}", anchor.y));
    if let Some(info) = state().update.as_ref() {
        // Mirror the tray's pending update in the configurator so its
        // Update button is ready without another manifest fetch.
        cmd.arg(format!("--update-version={}", info.version_str))
            .arg(format!("--update-sha256={}", info.sha256));
    }
    match cmd.spawn() {
        Ok(_) => {}
        Err(e) => debug_log(&format!("oneshot: failed to launch oneshot-config: {e}")),
    }
}

/// Re-read the config file (posted by oneshot-config.exe after a save)
/// and apply it live: save directory, update-check gate, and hotkey
/// re-registration. Command-line --key/--save-dir still win over the
/// file, and if no new hotkey registers the previous set is restored.
fn reload_config(hwnd: HWND) {
    let st = state();
    let file = oneshot::config::load_persisted();

    let save_dir = st
        .cfg
        .save_dir
        .clone()
        .or_else(|| file.save_dir.clone())
        .unwrap_or_else(default_save_dir);
    // A CLI --no-check-update stays in effect for this run.
    let check_updates = st.cfg.check_updates && file.check_updates.unwrap_or(true);
    let hotkeys = if st.cfg.key_specified {
        st.cfg.hotkeys.clone()
    } else {
        file.hotkeys.clone().unwrap_or_else(|| st.cfg.hotkeys.clone())
    };

    for id in &st.hotkey_ids {
        unsafe {
            let _ = UnregisterHotKey(Some(hwnd), *id);
        }
    }
    let registered = register_hotkey_set(hwnd, &hotkeys, false);
    if registered.is_empty() {
        let restored = register_hotkey_set(hwnd, &st.cfg.hotkeys.clone(), false);
        st.hotkey_ids = restored;
        debug_log("oneshot: configured hotkeys unavailable; keeping previous bindings");
        balloon(
            st,
            "oneshot",
            "Couldn't register the new hotkeys. Previous ones kept.",
        );
        return;
    }
    st.hotkey_ids = registered;
    st.cfg.hotkeys = hotkeys;
    st.cfg.check_updates = check_updates;
    st.save_dir = save_dir;
    balloon(st, "oneshot", "Configuration reloaded.");
}

fn show_tray_menu(hwnd: HWND) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let _ = AppendMenuW(menu, MF_STRING, ID_TAKE, w!("Take screenshot"));
        let _ = AppendMenuW(menu, MF_STRING, ID_CONFIGURE, w!("Configure\u{2026}"));
        let update_label = state()
            .update
            .as_ref()
            .map(|i| wide(&format!("Update oneshot to v{}\u{2026}", i.version_str)));
        if let Some(label) = &update_label {
            let _ = AppendMenuW(menu, MF_STRING, ID_INSTALL_UPDATE, PCWSTR(label.as_ptr()));
        }
        if state().cfg.check_updates {
            let _ = AppendMenuW(menu, MF_STRING, ID_CHECK_UPDATE, w!("Check for updates"));
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, ID_QUIT, w!("Quit"));
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            None,
            hwnd,
            None,
        )
        .0 as usize;
        let _ = DestroyMenu(menu);
        match cmd {
            ID_TAKE => trigger_capture(),
            ID_CONFIGURE => launch_configure(pt),
            ID_INSTALL_UPDATE => start_update_install(),
            ID_CHECK_UPDATE => crate::update::spawn_check(hwnd.0 as usize, true),
            ID_QUIT => {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            _ => {}
        }
    }
}

unsafe extern "system" fn tray_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    match msg {
        WM_HOTKEY => {
            trigger_capture();
            LRESULT(0)
        }
        WM_RELOAD_CONFIG => {
            reload_config(hwnd);
            LRESULT(0)
        }
        WM_TRAY_MSG => {
            match lp.0 as u32 {
                WM_LBUTTONDBLCLK => {
                    // Double click still takes a screenshot. Cancel the
                    // pending single-click timer and ignore the second
                    // button-up that follows this message.
                    state().suppress_tray_lbutton_up = true;
                    unsafe {
                        let _ = KillTimer(Some(hwnd), TRAY_CLICK_TIMER_ID);
                    }
                    trigger_capture();
                }
                // A single left click opens the configurator, delayed by
                // the double-click interval so a double click only
                // captures instead of also opening the window.
                WM_LBUTTONUP => {
                    let st = state();
                    if st.suppress_tray_lbutton_up {
                        st.suppress_tray_lbutton_up = false;
                    } else {
                        unsafe {
                            let _ = SetTimer(
                                Some(hwnd),
                                TRAY_CLICK_TIMER_ID,
                                GetDoubleClickTime(),
                                None,
                            );
                        }
                    }
                }
                WM_RBUTTONUP | WM_CONTEXTMENU => show_tray_menu(hwnd),
                _ => {}
            }
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TRAY_CLICK_TIMER_ID => {
            unsafe {
                let _ = KillTimer(Some(hwnd), TRAY_CLICK_TIMER_ID);
            }
            let mut pt = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut pt);
            }
            launch_configure(pt);
            LRESULT(0)
        }
        WM_COMMAND => {
            match wp.0 & 0xFFFF {
                ID_TAKE => trigger_capture(),
                ID_INSTALL_UPDATE => start_update_install(),
                ID_CHECK_UPDATE => crate::update::spawn_check(hwnd.0 as usize, true),
                ID_QUIT => {
                    let _ = DestroyWindow(hwnd);
                }
                _ => {}
            }
            LRESULT(0)
        }
        // Worker-thread outcomes (see update.rs). WPARAM=1 means the user
        // asked explicitly, so report even "nothing new"; background
        // checks stay silent unless an update is available.
        crate::update::WM_ONESHOT_UPDATE_AVAILABLE => {
            if let Some(info) = crate::update::take_pending() {
                let version = info.version_str.clone();
                state().update = Some(info);
                balloon(
                    state(),
                    "oneshot update available",
                    &format!(
                        "oneshot {version} is available. Click the tray icon, then Update."
                    ),
                );
            }
            LRESULT(0)
        }
        crate::update::WM_ONESHOT_UPDATE_NONE => {
            if wp.0 == 1 {
                balloon(
                    state(),
                    "oneshot",
                    &format!("oneshot {} is up to date.", env!("CARGO_PKG_VERSION")),
                );
            }
            LRESULT(0)
        }
        crate::update::WM_ONESHOT_UPDATE_ERROR => {
            if wp.0 == 1 {
                let detail = crate::update::take_status().unwrap_or_else(|| "network error".to_string());
                balloon(state(), "Update check failed", &detail);
            }
            LRESULT(0)
        }
        crate::update::WM_ONESHOT_DOWNLOAD_STARTED => {
            balloon(
                state(),
                "Updating oneshot",
                "Downloading the installer; oneshot will close and the installer will restart it.",
            );
            LRESULT(0)
        }
        crate::update::WM_ONESHOT_DOWNLOAD_FAILED => {
            let detail = crate::update::take_status().unwrap_or_else(|| "download failed".to_string());
            balloon(state(), "Update failed", &detail);
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            let st = state();
            let data = notify_icon_data(hwnd, st.icon, "oneshot");
            let _ = Shell_NotifyIconW(NIM_DELETE, &data);
            for id in &st.hotkey_ids {
                let _ = UnregisterHotKey(Some(hwnd), *id);
            }
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

pub fn run(cfg: Config) -> i32 {
    // Best-effort console for log lines when launched from a terminal.
    // Never allocate one: the tray daemon must stay windowless.
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }

    // The Explorer-style save dialog (GetSaveFileNameW) needs a COM
    // apartment on this thread; initialise once for the process
    // lifetime (single-threaded daemon, nothing else uses COM).
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }

    // Single instance: a second daemon would fight over the same hotkeys.
    unsafe {
        let Ok(_mutex) = CreateMutexW(None, false, w!("OneShotSingleton")) else {
            debug_log("oneshot: CreateMutex failed");
            return 1;
        };
        // Deliberately leaked: the mutex must live as long as the process.
        if GetLastError() == ERROR_ALREADY_EXISTS {
            debug_log("oneshot: already running");
            return 0;
        }
    }

    if !register_class(w!("OneShot.Tray"), tray_proc, false)
        || !register_class(w!("OneShot.Overlay"), overlay_proc, true)
    {
        debug_log("oneshot: window class registration failed");
        return 1;
    }

    let save_dir = cfg.save_dir.clone().unwrap_or_else(default_save_dir);

    // Persistent dimming DC (1x1 black), created once.
    let (dim_dc, dim_bmp, dim_prev) = unsafe {
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, 1, 1);
        let prev = if !dc.is_invalid() && !bmp.is_invalid() {
            let p = SelectObject(dc, bmp.into());
            let brush = CreateSolidBrush(COLORREF(0x000000));
            FillRect(
                dc,
                &RECT {
                    left: 0,
                    top: 0,
                    right: 1,
                    bottom: 1,
                },
                brush,
            );
            let _ = DeleteObject(brush.into());
            p
        } else {
            HGDIOBJ::default()
        };
        ReleaseDC(None, screen);
        (dc, bmp, prev)
    };

    unsafe {
        let tray = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("OneShot.Tray"),
            w!("oneshot"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(module_instance()),
            None,
        )
        .unwrap_or_default();
        if tray.is_invalid() {
            debug_log("oneshot: failed to create tray window");
            return 1;
        }

        let icon = make_tray_icon();

        {
            let s = std::ptr::addr_of_mut!(STATE);
            *s = Some(Box::new(WinState {
                tray,
                overlay: HWND::default(),
                icon,
                cfg,
                save_dir,
                cap: None,
                sel: None,
                dragging: false,
                drag_start: (0, 0),
                drag_cur: (0, 0),
                dim_dc,
                in_save_dialog: false,
                hotkey_ids: Vec::new(),
                update: None,
                suppress_tray_lbutton_up: false,
            }));
        }

        // Tray icon.
        {
            let data = notify_icon_data(tray, icon, "oneshot — PrintScreen / Ctrl+Alt+Shift+S");
            if !Shell_NotifyIconW(NIM_ADD, &data).as_bool() {
                debug_log("oneshot: Shell_NotifyIcon failed (tray unavailable?)");
            }
        }

        // Hotkeys.
        let hotkeys = state().cfg.hotkeys.clone();
        let specified = state().cfg.key_specified;
        let registered = register_hotkey_set(tray, &hotkeys, true);
        let fatal = if registered.is_empty() {
            Some("oneshot: no hotkey could be registered; exiting")
        } else if specified && registered.len() != hotkeys.len() {
            Some("oneshot: requested hotkey unavailable; exiting")
        } else {
            None
        };
        if let Some(msg) = fatal {
            debug_log(msg);
            let data = notify_icon_data(tray, icon, "oneshot");
            let _ = Shell_NotifyIconW(NIM_DELETE, &data);
            let _ = DestroyWindow(tray);
            return 1;
        }
        state().hotkey_ids = registered;

        // Daily background update check (throttled inside update.rs; only
        // ever surfaces as a balloon/menu item when a release is newer).
        // Skipped when disabled via --no-check-update / the config file.
        if state().cfg.check_updates {
            crate::update::spawn_check(tray.0 as usize, false);
        }

        // Message loop. Blocks in the kernel when idle: 0% CPU, and the
        // only pages touched are the ones the message queue itself needs.
        let mut msg: MSG = std::mem::zeroed();
        loop {
            let r = GetMessageW(&mut msg, None, 0, 0);
            if r.0 <= 0 {
                break;
            }
            let _ = TranslateMessage(&msg);
            let _ = DispatchMessageW(&msg);
        }

        // Loop exited (WM_QUIT via tray destroy, or a GetMessage error).
        // Cleanup in WM_DESTROY already handled tray icon + hotkeys.
        let st = state();
        cleanup_capture(st);
        if !dim_dc.is_invalid() {
            destroy_cropped(dim_dc, dim_bmp, dim_prev);
        }
        if !icon.is_invalid() {
            let _ = DestroyIcon(icon);
        }
        0
    }
}
