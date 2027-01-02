//! The settings panel itself: one ImGui window with the hotkey rows,
//! save-directory field, autostart/update toggles, the
//! recent-screenshots filmstrip, and the liquid-glass sliders. All
//! platform specifics (textures, clipboard, dialogs, key polling,
//! backdrop luminance) arrive through `PlatformServices`, supplied
//! by the platform main.

use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;

use imgui::{
    ColorStackToken, Condition, ImColor32, Key, MouseButton, MouseCursor, StyleColor,
    StyleVar, TextureId, TreeNodeFlags, Ui, WindowFlags,
};

use crate::config_file::{trim, Settings};
use oneshot_common::{parse_hotkey, GlassStyle};
use crate::recent_screenshots::{CopyFn, RecentScreenshots, ScreenshotEntryInfo};
use crate::updater::{StatusKind, Updater};

/// A glass panel rectangle, filled in by `draw_config_ui`. The
/// platform layer draws the liquid-glass shader into it before
/// rendering ImGui, so the ImGui window itself stays transparent.
#[derive(Debug, Clone)]
pub struct GlassRect {
    pub min: [f32; 2],
    pub size: [f32; 2],
    pub radius: f32,
}

pub const PANEL_MARGIN: f32 = 24.0; // glass shadow room around the panel
pub const PANEL_WIDTH: f32 = 440.0;
// Initial panel heights (before the first frame's measured height
// replaces them; see draw_config_ui). Collapsed assumes the recent-
// screenshots strip open and the "Liquid glass" tree closed.
pub const PANEL_HEIGHT_COLLAPSED: f32 = 560.0;
pub const PANEL_RADIUS: f32 = 18.0;

type BackdropLumaFn = Rc<dyn Fn([f32; 2], [f32; 2]) -> f32>;
type BrowseSaveDirFn = Rc<dyn Fn(&mut String) -> bool>;
type ApplyAndSaveFn = Rc<dyn Fn(&Settings) -> Result<(), String>>;
type CreateTextureFn = Rc<dyn Fn(u32, u32, &[u8]) -> Option<TextureId>>;
type RevealScreenshotFn = Rc<dyn Fn(&Path) -> Result<(), String>>;
type DragImageOutFn = Rc<dyn Fn(&Path)>;

/// Platform services supplied by the platform main (windows.rs on
/// Windows, linux.rs on Linux). All callbacks are single-threaded
/// (`Rc`) except the clipboard copy, which runs on the
/// recent-screenshots worker thread (`Arc`, see `CopyFn`).
pub struct PlatformServices {
    /// Mean sRGB luminance (0..1) of the desktop behind a client-space
    /// rect; drives per-widget light/dark text inversion. Unset = dark.
    pub backdrop_luma: Option<BackdropLumaFn>,
    pub browse_save_dir: Option<BrowseSaveDirFn>,
    pub apply_and_save: Option<ApplyAndSaveFn>,
    /// Physical down-state of a key, polled directly from the OS
    /// (GetAsyncKeyState on Windows, XQueryKeymap on Linux) for hotkey
    /// recording: a combo the daemon has grabbed globally is eaten by
    /// the grab and never arrives as a window key event, but its
    /// physical state is still visible. Unset = fall back to ImGui's
    /// own key state.
    pub key_down_async: Option<Rc<dyn Fn(Key) -> bool>>,
    /// Recent-screenshots panel services. create/destroy_texture make
    /// GPU thumbnails from decoded RGBA (DX11 shader-resource views
    /// on Windows, GL textures on Linux) and are only ever called on
    /// the rendering thread, a bounded number per frame.
    pub create_texture: Option<CreateTextureFn>,
    pub destroy_texture: Option<Rc<dyn Fn(TextureId)>>,
    pub copy_screenshot: Option<CopyFn>,
    pub reveal_screenshot: Option<RevealScreenshotFn>,
    /// Begin a native drag of the image file out of the panel (so it
    /// can be dropped on Telegram/Discord/Explorer...). Called on the
    /// UI thread once a thumbnail press turns into a drag past the
    /// threshold; runs the OS drag loop, so it only returns when the
    /// drag ends. Unset on platforms without drag-out.
    pub drag_image_out: Option<DragImageOutFn>,
}

/// One row of the filmstrip. `pending_rgba` holds a decoded
/// thumbnail waiting for its per-frame upload slot.
pub struct RecentEntry {
    pub info: ScreenshotEntryInfo,
    pub texture: Option<TextureId>,
    pub orig_w: u32,
    pub orig_h: u32,
    pub tex_w: u32,
    pub tex_h: u32,
    pub failed: bool, // decode failed; show a placeholder tile
    pub pending_rgba: Vec<u8>,
    pub pending_w: u32,
    pub pending_h: u32,
}

impl RecentEntry {
    fn new(info: ScreenshotEntryInfo) -> Self {
        RecentEntry {
            info,
            texture: None,
            orig_w: 0,
            orig_h: 0,
            tex_w: 0,
            tex_h: 0,
            failed: false,
            pending_rgba: Vec::new(),
            pending_w: 0,
            pending_h: 0,
        }
    }

    /// Placeholder swapped in while a carried entry is rebuilt.
    fn blank() -> Self {
        Self::new(ScreenshotEntryInfo {
            path: Path::new("").to_path_buf(),
            filename: String::new(),
            mtime: 0,
            size: 0,
            display_time: String::new(),
            display_datetime: String::new(),
        })
    }
}

/// Editable state for the one settings panel. Hotkey rows are plain
/// strings: imgui-rs' InputText edits a `String` in place (the C++
/// version needed fixed char buffers).
pub struct ConfigUiState {
    pub hotkey_rows: Vec<String>,
    pub save_dir: String,

    pub autostart: bool,
    pub check_updates: bool,
    pub glass: GlassStyle, // live-edited by the sliders; synced back each frame
    pub glass_open: bool,  // "Liquid glass" tree node expanded?
    pub panel_height: f32, // for the platform resize

    pub request_close: bool,
    pub status_error: String, // save failure, shown above the buttons

    pub capturing_row: i32, // hotkey row recording a key press, or -1
    pub suppress_escape_close: bool, // Esc cancelled a recording; ignore
    // its (possibly next-frame) keydown until the key is seen released

    // Key-capture edge-detection state (previous frame's physical
    // down-states, keyed by ImGuiKey discriminant).
    capture_prev: HashMap<u32, bool>,
    capture_have_baseline: bool,

    // Loaded settings kept for the unknown-key preservation in Settings.
    pub base: Settings,

    pub recent: RecentScreenshots,
    pub recent_entries: Vec<RecentEntry>,
    pub recent_open: bool,
    pub recent_scanned: bool, // at least one scan result applied
    pub recent_dir_exists: bool,
    pub recent_dir: String, // directory recent_entries came from
    pub recent_last_scan: f64, // ImGui time of last applied scan
    pub recent_pending_dir: String, // save-dir text being debounced
    pub recent_pending_since: f64,
    pub recent_scan_outstanding: bool,
    pub recent_reset_scroll: bool,
    pub recent_visible_first: i32,
    pub recent_visible_last: i32,
    pub recent_scroll_target: f32, // smooth-scroll destination
    pub recent_scroll_applied: f32, // last scroll X we set/synced
    pub recent_copy_pending: bool,
    pub recent_press_index: i32, // cell a left press started on, or -1
    pub recent_press_start: [f32; 2], // mouse position at that press
    pub recent_external_dragging: bool, // native drag already launched
    pub recent_status: String, // transient copy feedback under the strip
    pub recent_status_ok: bool,
    pub recent_status_until: f64,

    pub updater: Updater,
}

impl ConfigUiState {
    pub fn new() -> Self {
        ConfigUiState {
            hotkey_rows: Vec::new(),
            save_dir: String::new(),
            autostart: false,
            check_updates: true,
            glass: GlassStyle::default(),
            glass_open: false,
            panel_height: PANEL_HEIGHT_COLLAPSED,
            request_close: false,
            status_error: String::new(),
            capturing_row: -1,
            suppress_escape_close: false,
            capture_prev: HashMap::new(),
            capture_have_baseline: false,
            base: Settings::default(),
            recent: RecentScreenshots::new(),
            recent_entries: Vec::new(),
            recent_open: true,
            recent_scanned: false,
            recent_dir_exists: false,
            recent_dir: String::new(),
            recent_last_scan: -1.0,
            recent_pending_dir: String::new(),
            recent_pending_since: 0.0,
            recent_scan_outstanding: false,
            recent_reset_scroll: false,
            recent_visible_first: -1,
            recent_visible_last: -1,
            recent_scroll_target: -1.0,
            recent_scroll_applied: -1.0,
            recent_copy_pending: false,
            recent_press_index: -1,
            recent_press_start: [0.0, 0.0],
            recent_external_dragging: false,
            recent_status: String::new(),
            recent_status_ok: false,
            recent_status_until: 0.0,
            updater: Updater::new(),
        }
    }

    pub fn init_from_settings(&mut self, settings: Settings) {
        self.hotkey_rows = settings.hotkeys.clone();
        if self.hotkey_rows.is_empty() {
            self.hotkey_rows.push(String::new());
        }
        self.save_dir = settings.save_dir.clone();
        self.autostart = settings.autostart;
        self.check_updates = settings.check_updates;
        self.glass = settings.glass;
        self.capturing_row = -1;
        self.suppress_escape_close = false;
        self.base = settings;
    }

    pub fn build_settings(&self) -> Settings {
        let mut out = self.base.clone(); // preserves unknown keys
        out.hotkeys = self
            .hotkey_rows
            .iter()
            .map(|r| trim(r).to_string())
            .filter(|s| !s.is_empty())
            .collect();
        out.save_dir = trim(&self.save_dir).to_string();
        out.autostart = self.autostart;
        out.check_updates = self.check_updates;
        out.glass = self.glass;
        out
    }

    /// Destroy every thumbnail texture. Call before the renderer's
    /// context/device goes away (the platform mains do this at exit).
    pub fn release_recent_textures(&mut self, services: &PlatformServices) {
        for entry in &mut self.recent_entries {
            destroy_entry_texture(services, entry);
        }
    }
}

impl Default for ConfigUiState {
    fn default() -> Self {
        Self::new()
    }
}

/// Dark-backdrop widget fills, shared by the base style and
/// `push_controls`' dark branch so the two can't drift apart.
const DARK_FRAME_BG: [f32; 4] = [1.0, 1.0, 1.0, 0.22];
const DARK_FRAME_BG_HOVERED: [f32; 4] = [1.0, 1.0, 1.0, 0.32];
const DARK_FRAME_BG_ACTIVE: [f32; 4] = [1.0, 1.0, 1.0, 0.40];
const DARK_BUTTON: [f32; 4] = [1.0, 1.0, 1.0, 0.20];
const DARK_BUTTON_HOVERED: [f32; 4] = [1.0, 1.0, 1.0, 0.32];
const DARK_BUTTON_ACTIVE: [f32; 4] = [1.0, 1.0, 1.0, 0.45];
const DARK_SLIDER_GRAB: [f32; 4] = [1.0, 1.0, 1.0, 0.75];
const DARK_SLIDER_GRAB_ACTIVE: [f32; 4] = [1.0, 1.0, 1.0, 0.95];

/// The glass-panel palette. Panels are drawn by the platform glass
/// pass; let them show through. Applied once at context creation
/// (the values are constant).
pub fn apply_glass_style(style: &mut imgui::Style) {
    let mut set = |idx: StyleColor, c: [f32; 4]| style.colors[idx as usize] = c;
    set(StyleColor::WindowBg, [0.0, 0.0, 0.0, 0.0]);
    set(StyleColor::ChildBg, [0.0, 0.0, 0.0, 0.0]);
    set(StyleColor::PopupBg, [0.08, 0.09, 0.11, 0.92]);
    set(StyleColor::Border, [1.0, 1.0, 1.0, 0.18]);
    // Base palette for dark backdrops; push_controls() inverts per
    // widget when the desktop behind that widget is bright.
    set(StyleColor::FrameBg, DARK_FRAME_BG);
    set(StyleColor::FrameBgHovered, DARK_FRAME_BG_HOVERED);
    set(StyleColor::FrameBgActive, DARK_FRAME_BG_ACTIVE);
    set(StyleColor::Button, DARK_BUTTON);
    set(StyleColor::ButtonHovered, DARK_BUTTON_HOVERED);
    set(StyleColor::ButtonActive, DARK_BUTTON_ACTIVE);
    set(StyleColor::Header, [1.0, 1.0, 1.0, 0.18]);
    set(StyleColor::HeaderHovered, [1.0, 1.0, 1.0, 0.28]);
    set(StyleColor::SliderGrab, DARK_SLIDER_GRAB);
    set(StyleColor::SliderGrabActive, DARK_SLIDER_GRAB_ACTIVE);
    set(StyleColor::CheckMark, [1.0, 1.0, 1.0, 0.9]);
    style.window_rounding = PANEL_RADIUS;
    style.child_rounding = 14.0;
    style.frame_rounding = 8.0;
}

// ---------------------------------------------------------------------------
// Contrast adaptation: the glass shows the real desktop, so over a
// white backdrop the usual near-white text vanishes. The platform
// samples the desktop luminance behind a widget's rect
// (backdrop_luma); bright regions get a dark palette, dark regions
// keep the light one. Widget fills are translucent, so their alphas
// are tuned for the result.

/// The pushed style colors; dropping the tokens rewinds the stack.
type Controls<'ui> = Vec<ColorStackToken<'ui>>;

fn light_at(services: &PlatformServices, min: [f32; 2], size: [f32; 2]) -> bool {
    let Some(f) = &services.backdrop_luma else {
        return false;
    };
    // Expand a little: the glass blurs over ~25px, and text glyphs
    // only cover part of their bounding box.
    let ex_min = [min[0] - 12.0, min[1] - 6.0];
    let ex_size = [size[0] + 24.0, size[1] + 12.0];
    f(ex_min, ex_size) > 0.5
}

fn push_controls<'ui>(ui: &'ui Ui, light: bool) -> Controls<'ui> {
    let v = |dark: [f32; 4], light_c: [f32; 4]| if light { light_c } else { dark };
    let text = v(
        [0.93, 0.93, 0.95, 1.0],
        [0.07, 0.07, 0.09, 1.0],
    );
    let disabled = v(
        [0.93, 0.93, 0.95, 0.50],
        [0.07, 0.07, 0.09, 0.55],
    );
    let frame = v(DARK_FRAME_BG, [0.05, 0.05, 0.07, 0.16]);
    let frame_hover = v(DARK_FRAME_BG_HOVERED, [0.05, 0.05, 0.07, 0.24]);
    let frame_active = v(DARK_FRAME_BG_ACTIVE, [0.05, 0.05, 0.07, 0.32]);
    let button = v(DARK_BUTTON, [0.05, 0.05, 0.07, 0.20]);
    let button_hover = v(DARK_BUTTON_HOVERED, [0.05, 0.05, 0.07, 0.30]);
    let button_active = v(DARK_BUTTON_ACTIVE, [0.05, 0.05, 0.07, 0.40]);
    let grab = v(DARK_SLIDER_GRAB, [0.07, 0.07, 0.09, 0.80]);
    let grab_active = v(DARK_SLIDER_GRAB_ACTIVE, [0.07, 0.07, 0.09, 0.95]);
    let separator = v([1.0, 1.0, 1.0, 0.25], [0.0, 0.0, 0.0, 0.35]);
    let tokens = vec![
        ui.push_style_color(StyleColor::Text, text),
        ui.push_style_color(StyleColor::TextDisabled, disabled),
        ui.push_style_color(StyleColor::FrameBg, frame),
        ui.push_style_color(StyleColor::FrameBgHovered, frame_hover),
        ui.push_style_color(StyleColor::FrameBgActive, frame_active),
        ui.push_style_color(StyleColor::Button, button),
        ui.push_style_color(StyleColor::ButtonHovered, button_hover),
        ui.push_style_color(StyleColor::ButtonActive, button_active),
        ui.push_style_color(StyleColor::CheckMark, text),
        ui.push_style_color(StyleColor::SliderGrab, grab),
        ui.push_style_color(StyleColor::SliderGrabActive, grab_active),
        ui.push_style_color(StyleColor::Separator, separator),
    ];
    tokens
}

fn small_button_size(ui: &Ui, label: &str) -> [f32; 2] {
    let text = ui.calc_text_size(label);
    let pad = unsafe { ui.style() }.frame_padding;
    [text[0] + pad[0] * 2.0, ui.frame_height()]
}

fn draw_separator(ui: &Ui, services: &PlatformServices) {
    let pos = ui.cursor_screen_pos();
    let size = [ui.content_region_avail()[0], ui.text_line_height()];
    let _controls = push_controls(ui, light_at(services, pos, size));
    ui.separator();
}

/// Error/accent text color for the backdrop behind the cursor line.
fn accent_at(
    ui: &Ui,
    services: &PlatformServices,
    on_dark: [f32; 4],
    on_light: [f32; 4],
    text: &str,
) -> [f32; 4] {
    let pos = ui.cursor_screen_pos();
    if light_at(services, pos, ui.calc_text_size(text)) {
        on_light
    } else {
        on_dark
    }
}

// ---------------------------------------------------------------------------
// Recent screenshots: a filmstrip of thumbnails from the save
// directory. Every filesystem touch (listing, decoding, clipboard
// preparation) runs on the RecentScreenshots worker thread; this
// side only drains finished results, uploads at most a few textures
// per frame, and draws the cells near the viewport.

const MAX_RECENT_TEXTURES: usize = 64;
const UPLOADS_PER_FRAME: usize = 4;
const RECENT_CELL_W: f32 = 112.0;
const RECENT_CELL_GAP: f32 = 8.0;
const RECENT_IMG_H: f32 = 63.0;

fn destroy_entry_texture(services: &PlatformServices, entry: &mut RecentEntry) {
    if let (Some(tex), Some(destroy)) = (entry.texture, &services.destroy_texture) {
        destroy(tex);
    }
    entry.texture = None;
    entry.tex_w = 0;
    entry.tex_h = 0;
}

fn effective_recent_dir(state: &ConfigUiState) -> String {
    let dir = trim(&state.save_dir);
    if dir.is_empty() {
        state.base.save_dir.clone()
    } else {
        dir.to_string()
    }
}

fn evict_recent_textures_if_needed(
    state: &mut ConfigUiState,
    services: &PlatformServices,
) {
    let mut count = state.recent_entries.iter().filter(|e| e.texture.is_some()).count();
    let center = if state.recent_visible_first >= 0 {
        (state.recent_visible_first + state.recent_visible_last) / 2
    } else {
        0
    };
    while count >= MAX_RECENT_TEXTURES {
        let mut best: Option<usize> = None;
        let mut best_dist = -1i32;
        for (i, e) in state.recent_entries.iter().enumerate() {
            if e.texture.is_none() {
                continue;
            }
            if (i as i32) >= state.recent_visible_first
                && (i as i32) <= state.recent_visible_last
            {
                continue; // never evict what's on screen
            }
            let dist = (i as i32 - center).abs();
            if dist > best_dist {
                best_dist = dist;
                best = Some(i);
            }
        }
        let Some(best) = best else { break };
        let victim_path = state.recent_entries[best].info.path.clone();
        state.recent.forget_thumbnail(&victim_path); // allow re-decode
        destroy_entry_texture(services, &mut state.recent_entries[best]);
        count -= 1;
    }
}

/// Path -> entry index, for merging worker results by file.
fn entry_index(entries: &[RecentEntry]) -> HashMap<String, usize> {
    let mut index = HashMap::with_capacity(entries.len());
    for (i, e) in entries.iter().enumerate() {
        index.insert(e.info.path.to_string_lossy().into_owned(), i);
    }
    index
}

/// Drain worker results and trigger scans. Runs before any widget is
/// drawn this frame; all work here is bounded and I/O-free.
fn poll_recent_screenshots(ui: &Ui, state: &mut ConfigUiState, services: &PlatformServices) {
    let now = ui.time();
    let eff_dir = effective_recent_dir(state);

    // Scan triggering: debounced directory changes, then a periodic
    // rescan (5s) while open so shots taken/saved meanwhile appear.
    if eff_dir != state.recent_pending_dir {
        state.recent_pending_dir = eff_dir.clone();
        state.recent_pending_since = now;
    }
    let settled = !state.recent_scanned || (now - state.recent_pending_since >= 0.4);
    if !eff_dir.is_empty()
        && !state.recent_scan_outstanding
        && settled
        && (eff_dir != state.recent_dir
            || (state.recent_open && now - state.recent_last_scan >= 5.0))
    {
        state.recent.request_scan(Path::new(&eff_dir));
        state.recent_scan_outstanding = true;
    }

    // Apply scan results, merging by path so surviving entries keep
    // their uploaded textures across rescans.
    while let Some(scan) = state.recent.poll_scan() {
        state.recent_scan_outstanding = false;
        if scan.dir.to_string_lossy() != eff_dir {
            continue; // stale: dir changed meanwhile
        }
        let old_index = entry_index(&state.recent_entries);
        let mut carried = vec![false; state.recent_entries.len()];
        let mut fresh: Vec<RecentEntry> = Vec::with_capacity(scan.entries.len());
        for info in scan.entries {
            let key = info.path.to_string_lossy().into_owned();
            match old_index.get(&key) {
                Some(&idx) if !carried[idx] => {
                    carried[idx] = true;
                    let mut entry =
                        std::mem::replace(&mut state.recent_entries[idx], RecentEntry::blank());
                    // A changed file (e.g. one still being written
                    // when its first decode failed) gets another chance.
                    if entry.info.size != info.size || entry.info.mtime != info.mtime {
                        entry.failed = false;
                    }
                    entry.info = info;
                    fresh.push(entry);
                }
                _ => fresh.push(RecentEntry::new(info)),
            }
        }
        for (i, taken) in carried.iter().enumerate() {
            if !taken {
                // `state.recent_entries[i]` here is either a real
                // evicted entry or... entries were only replaced for
                // carried ones, so non-carried slots are untouched
                // originals whose textures must be released.
                destroy_entry_texture(services, &mut state.recent_entries[i]);
            }
        }
        let dir_changed = scan.dir.to_string_lossy() != state.recent_dir;
        state.recent_entries = fresh;
        state.recent_dir = scan.dir.to_string_lossy().into_owned();
        state.recent_dir_exists = scan.dir_exists;
        state.recent_scanned = true;
        state.recent_last_scan = now;
        if dir_changed {
            state.recent_reset_scroll = true;
            state.recent_scroll_target = -1.0;
            state.recent_scroll_applied = -1.0;
        }
    }

    // Thumbnail results land as pending pixels on their entries.
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut have_index = false;
    while let Some(thumb) = state.recent.poll_thumb() {
        if !have_index {
            have_index = true;
            index = entry_index(&state.recent_entries);
        }
        let thumb_key = thumb.path.to_string_lossy().into_owned();
        let Some(&idx) = index.get(&thumb_key) else {
            continue; // file vanished in a rescan
        };
        let entry = &mut state.recent_entries[idx];
        if thumb.ok {
            entry.orig_w = thumb.width;
            entry.orig_h = thumb.height;
            // A duplicate delivery (requested set was cleared by a
            // rescan mid-decode) must not strand pixels on an entry
            // that already has its texture.
            if entry.texture.is_none() {
                entry.pending_w = thumb.thumb_w;
                entry.pending_h = thumb.thumb_h;
                entry.pending_rgba = thumb.rgba;
            }
            entry.failed = false;
        } else {
            entry.failed = true;
            entry.pending_rgba.clear();
            entry.pending_w = 0;
            entry.pending_h = 0;
        }
    }

    // Copy feedback from the worker.
    while let Some(copy) = state.recent.poll_copy() {
        state.recent_copy_pending = false;
        if copy.ok {
            state.recent_status = "Copied to clipboard".to_string();
            state.recent_status_ok = true;
            state.recent_status_until = now + 3.5;
        } else {
            state.recent_status = if copy.error.is_empty() {
                "Copy failed.".to_string()
            } else {
                copy.error
            };
            state.recent_status_ok = false;
            state.recent_status_until = now + 6.0;
        }
    }

    // Upload a bounded number of decoded thumbnails this frame;
    // texture creation is the only GPU work and it stays off the
    // critical path by being spread across frames.
    let mut uploads = 0;
    for i in 0..state.recent_entries.len() {
        if uploads >= UPLOADS_PER_FRAME {
            break;
        }
        if state.recent_entries[i].pending_rgba.is_empty()
            || state.recent_entries[i].texture.is_some()
        {
            continue;
        }
        let create = services.create_texture.clone();
        let Some(create) = create else {
            state.recent_entries[i].failed = true;
            state.recent_entries[i].pending_rgba.clear();
            continue;
        };
        evict_recent_textures_if_needed(state, services);
        let (pw, ph) = (
            state.recent_entries[i].pending_w,
            state.recent_entries[i].pending_h,
        );
        let tex = create(pw, ph, &state.recent_entries[i].pending_rgba);
        let entry = &mut state.recent_entries[i];
        if tex.is_none() {
            entry.failed = true; // GPU rejected it; show tile
        }
        entry.texture = tex;
        entry.tex_w = pw;
        entry.tex_h = ph;
        entry.pending_rgba = Vec::new();
        entry.pending_w = 0;
        entry.pending_h = 0;
        uploads += 1;
    }
}

fn ellipsize_to_width(ui: &Ui, text: &str, max_width: f32) -> String {
    if ui.calc_text_size(text)[0] <= max_width {
        return text.to_string();
    }
    let mut out = text.to_string();
    while !out.is_empty() && ui.calc_text_size(format!("{out}..."))[0] > max_width {
        out.pop();
    }
    format!("{out}...")
}

/// "oneshot-20261224-203033.png" -> "2026-12-24 20:30:33"; other
/// names pass through unchanged (the caller ellipsizes to the cell
/// width).
fn recent_display_name(filename: &str) -> String {
    oneshot_common::screenshot_timestamp_from_name(filename)
        .unwrap_or_else(|| filename.to_string())
}

fn format_file_size(size: u64) -> String {
    if size >= 1024 * 1024 {
        format!("{:.1} MB", size as f64 / (1024.0 * 1024.0))
    } else if size >= 1024 {
        format!("{:.1} KB", size as f64 / 1024.0)
    } else {
        format!("{size} B")
    }
}

fn draw_recent_screenshots(ui: &Ui, state: &mut ConfigUiState, services: &PlatformServices) {
    ui.spacing();
    draw_separator(ui, services);

    let eff_dir = effective_recent_dir(state);
    let refresh_w = small_button_size(ui, "Refresh")[0];
    {
        let pos = ui.cursor_screen_pos();
        let size = [
            ui.calc_text_size("Recent screenshots")[0] + ui.frame_height(),
            ui.text_line_height(),
        ];
        let _c = push_controls(ui, light_at(services, pos, size));
        // recent_open defaults to true; ImGui's own tree state
        // defaults to closed, so seed it once (later frames keep the
        // user's). imgui-rs has no SetNextItemOpen on Ui, so call
        // the sys entry directly.
        unsafe {
            imgui::sys::igSetNextItemOpen(state.recent_open, Condition::Once as i32);
        }
        state.recent_open = ui.collapsing_header("Recent screenshots", TreeNodeFlags::empty());
    }
    ui.same_line();
    ui.set_cursor_pos([
        ui.window_size()[0] - unsafe { ui.style() }.window_padding[0] - refresh_w,
        ui.cursor_pos()[1],
    ]);
    let refresh_clicked = {
        let pos = ui.cursor_screen_pos();
        let _c = push_controls(ui, light_at(services, pos, [refresh_w, ui.frame_height()]));
        ui.button_with_size("Refresh", [refresh_w, 0.0])
    };
    if refresh_clicked && !eff_dir.is_empty() {
        state.recent.request_scan(Path::new(&eff_dir));
        state.recent_scan_outstanding = true;
    }
    if !state.recent_open {
        state.recent_visible_first = -1;
        state.recent_visible_last = -1;
        return;
    }

    // Helper kept as a closure over ui/services (text only, no state).
    let draw_disabled_line = |ui: &Ui, text: &str| {
        let pos = ui.cursor_screen_pos();
        let _c = push_controls(ui, light_at(services, pos, ui.calc_text_size(text)));
        ui.text_disabled(text);
    };

    if eff_dir.is_empty() {
        draw_disabled_line(ui, "Set a save directory above to see recent screenshots.");
        return;
    }
    if !state.recent_scanned {
        draw_disabled_line(ui, "Looking for screenshots...");
        return;
    }
    if state.recent_entries.is_empty() {
        if !state.recent_dir_exists {
            draw_disabled_line(ui, "Save folder doesn't exist yet:");
        } else {
            draw_disabled_line(ui, "No PNG screenshots in this folder yet.");
        }
        let w = ui.content_region_avail()[0];
        draw_disabled_line(ui, &ellipsize_to_width(ui, &eff_dir, w));
        return;
    }

    let caption_h = ui.text_line_height_with_spacing() * 2.0;
    let cell_h = RECENT_IMG_H + 2.0 + caption_h;
    let strip_h = cell_h + 16.0;
    let stride = RECENT_CELL_W + RECENT_CELL_GAP;
    let count = state.recent_entries.len() as i32;

    let _var1 = ui.push_style_var(StyleVar::WindowPadding([8.0, 8.0]));
    let _var2 = ui.push_style_var(StyleVar::ScrollbarSize(10.0));
    ui.child_window("##recentstrip")
        .size([-1.0, strip_h])
        .border(true)
        .flags(WindowFlags::HORIZONTAL_SCROLLBAR)
        .build(|| {
            draw_recent_strip(ui, state, services, cell_h, strip_h, stride, count);
        });

    // Footer: transient copy feedback, else the folder being shown.
    let now = ui.time();
    if state.recent_copy_pending {
        draw_disabled_line(ui, "Copying...");
    } else if !state.recent_status.is_empty() && now < state.recent_status_until {
        let color = if state.recent_status_ok {
            accent_at(
                ui,
                services,
                [0.45, 0.85, 0.50, 1.0],
                [0.15, 0.50, 0.20, 1.0],
                &state.recent_status.clone(),
            )
        } else {
            accent_at(
                ui,
                services,
                [1.0, 0.45, 0.40, 1.0],
                [0.85, 0.15, 0.10, 1.0],
                &state.recent_status.clone(),
            )
        };
        ui.text_colored(color, state.recent_status.clone());
    } else {
        let avail = ui.content_region_avail()[0] - 140.0;
        let mut line = ellipsize_to_width(ui, &eff_dir, avail);
        line.push_str(&format!("  ·  {count} recent"));
        draw_disabled_line(ui, &line);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_recent_strip(
    ui: &Ui,
    state: &mut ConfigUiState,
    services: &PlatformServices,
    cell_h: f32,
    strip_h: f32,
    stride: f32,
    count: i32,
) {
    if state.recent_reset_scroll {
        ui.set_scroll_x(0.0);
        state.recent_scroll_target = -1.0;
        state.recent_scroll_applied = 0.0;
        state.recent_reset_scroll = false;
    }

    // Smooth wheel scrolling: wheel input moves a target, the actual
    // scroll eases toward it. Grabbing the scrollbar resyncs instantly.
    {
        let scroll_x0 = ui.scroll_x();
        let max_x = ui.scroll_max_x();
        if state.recent_scroll_applied < 0.0 {
            state.recent_scroll_applied = scroll_x0;
        }
        if (scroll_x0 - state.recent_scroll_applied).abs() > 1.0 {
            state.recent_scroll_target = scroll_x0;
            state.recent_scroll_applied = scroll_x0;
        }
        if ui.is_window_hovered() {
            // Shift+wheel is normalized into MouseWheelH by ImGui,
            // so plain wheel and trackpad horizontal scrolls both
            // land here.
            let io = ui.io();
            let wheel = io.mouse_wheel_h + io.mouse_wheel;
            if wheel != 0.0 {
                let base = if state.recent_scroll_target >= 0.0 {
                    state.recent_scroll_target
                } else {
                    scroll_x0
                };
                state.recent_scroll_target =
                    (base - wheel * 72.0).clamp(0.0, max_x);
            }
        }
        if state.recent_scroll_target >= 0.0 {
            let diff = state.recent_scroll_target - ui.scroll_x();
            let step = diff * (1.0 - (-ui.io().delta_time * 14.0).exp());
            if diff.abs() < 0.5 || step.abs() < 0.01 {
                let target = state.recent_scroll_target;
                ui.set_scroll_x(target);
                state.recent_scroll_applied = target;
                state.recent_scroll_target = -1.0;
            } else {
                let next = ui.scroll_x() + step;
                ui.set_scroll_x(next);
                state.recent_scroll_applied = next;
            }
        }
    }

    let scroll_x = ui.scroll_x();
    let avail_w = ui.content_region_avail()[0];
    let first = ((scroll_x / stride) as i32 - 2).clamp(0, count - 1);
    let last = (((scroll_x + avail_w) / stride) as i32 + 2).clamp(first, count - 1);
    state.recent_visible_first = first;
    state.recent_visible_last = last;

    // Ask the worker for visible thumbnails we don't have yet,
    // nearest the viewport first (plain left-to-right order here).
    for i in first..=last {
        let entry = &state.recent_entries[i as usize];
        if entry.texture.is_none() && !entry.failed && entry.pending_rgba.is_empty() {
            let path = entry.info.path.clone();
            state.recent.request_thumbnail(&path);
        }
    }

    let origin = ui.cursor_pos();
    let strip_min = ui.window_pos();
    let light = light_at(
        services,
        strip_min,
        [ui.window_size()[0], strip_h],
    );
    let cell_bg: ImColor32 = if light {
        [0.05, 0.05, 0.07, 0.10].into()
    } else {
        [1.0, 1.0, 1.0, 0.10].into()
    };
    let placeholder: ImColor32 = if light {
        [0.07, 0.07, 0.09, 0.65].into()
    } else {
        [0.93, 0.93, 0.95, 0.65].into()
    };
    let now = ui.time();
    let dl = ui.get_window_draw_list();

    let _controls = push_controls(ui, light);
    for i in first..=last {
        let idx = i as usize;
        let cell_x = origin[0] + i as f32 * stride;
        let _id = ui.push_id_int(i);
        ui.set_cursor_pos([cell_x, origin[1]]);
        let cell_min = ui.cursor_screen_pos();
        dl.add_rect(
            cell_min,
            [cell_min[0] + RECENT_CELL_W, cell_min[1] + cell_h],
            cell_bg,
        )
        .filled(true)
        .rounding(8.0)
        .build();

        ui.invisible_button("##cell", [RECENT_CELL_W, cell_h]);
        let hovered = ui.is_item_hovered();
        let item_activated = ui.is_item_activated();
        let item_active = ui.is_item_active();

        // Drag-out: a left press on the cell that moves past a small
        // threshold hands the file to the platform's native drag
        // loop (Telegram/Discord/Explorer targets accept it).
        if item_activated {
            state.recent_press_index = i;
            state.recent_press_start = ui.io().mouse_pos;
            state.recent_external_dragging = false;
        }
        if hovered && services.drag_image_out.is_some() {
            ui.set_mouse_cursor(Some(MouseCursor::Hand));
        }
        if services.drag_image_out.is_some()
            && state.recent_press_index == i
            && item_active
            && !state.recent_external_dragging
        {
            let mouse = ui.io().mouse_pos;
            let delta = [
                mouse[0] - state.recent_press_start[0],
                mouse[1] - state.recent_press_start[1],
            ];
            if (delta[0] * delta[0] + delta[1] * delta[1]).sqrt() > 8.0 {
                state.recent_external_dragging = true;
                let drag = services.drag_image_out.clone().unwrap();
                let path = state.recent_entries[idx].info.path.clone();
                drag(&path);
            }
        }

        if let Some(token) = ui.begin_popup_context_item() {
            if ui.menu_item("Copy image") {
                let path = state.recent_entries[idx].info.path.clone();
                state.recent.request_copy(&path);
                state.recent_copy_pending = true;
            }
            #[cfg(windows)]
            let reveal_label = "Show in Explorer";
            #[cfg(not(windows))]
            let reveal_label = "Show in file manager";
            if ui.menu_item(reveal_label) {
                if let Some(reveal) = &services.reveal_screenshot {
                    let path = state.recent_entries[idx].info.path.clone();
                    if let Err(error) = reveal(&path) {
                        state.recent_status = if error.is_empty() {
                            "Couldn't open the file manager.".to_string()
                        } else {
                            error
                        };
                        state.recent_status_ok = false;
                        state.recent_status_until = ui.time() + 6.0;
                    }
                }
            }
            token.end();
        }
        if hovered {
            let entry = &state.recent_entries[idx];
            let filename = entry.info.filename.clone();
            let (ow, oh, size) = (entry.orig_w, entry.orig_h, entry.info.size);
            let display_dt = entry.info.display_datetime.clone();
            let full_path = entry.info.path.to_string_lossy().into_owned();
            let has_drag = services.drag_image_out.is_some();
            ui.tooltip(|| {
                ui.text(&filename);
                if ow > 0 {
                    ui.text_disabled(format!("{ow}x{oh}  ·  {}", format_file_size(size)));
                } else {
                    ui.text_disabled(format_file_size(size));
                }
                if !display_dt.is_empty() {
                    ui.text_disabled(&display_dt);
                }
                ui.text_disabled(&full_path);
                if has_drag {
                    ui.text_disabled("Drag into another app to share");
                }
            });
        }

        // Thumbnail, letterboxed into the image box.
        let entry = &state.recent_entries[idx];
        if let Some(tex) = entry.texture {
            let aspect = if entry.tex_h > 0 {
                entry.tex_w as f32 / entry.tex_h as f32
            } else {
                16.0 / 9.0
            };
            let mut disp_w = RECENT_CELL_W;
            let mut disp_h = RECENT_CELL_W / aspect;
            if disp_h > RECENT_IMG_H {
                disp_h = RECENT_IMG_H;
                disp_w = RECENT_IMG_H * aspect;
            }
            let off_x = (RECENT_CELL_W - disp_w) * 0.5;
            let off_y = (RECENT_IMG_H - disp_h) * 0.5;
            ui.set_cursor_pos([cell_x + off_x, origin[1] + off_y]);
            imgui::Image::new(tex, [disp_w, disp_h]).build(ui);
        } else {
            let label = if entry.failed {
                "No preview".to_string()
            } else {
                let dots = (now * 2.0) as i32 % 3 + 1;
                match dots {
                    1 => ".".to_string(),
                    2 => "..".to_string(),
                    _ => "...".to_string(),
                }
            };
            let ts = ui.calc_text_size(&label);
            dl.add_text(
                [
                    cell_min[0] + (RECENT_CELL_W - ts[0]) * 0.5,
                    cell_min[1] + (RECENT_IMG_H - ts[1]) * 0.5,
                ],
                placeholder,
                &label,
            );
        }

        // Caption: name, then capture time.
        ui.set_cursor_pos([cell_x, origin[1] + RECENT_IMG_H + 2.0]);
        let name = {
            let entry = &state.recent_entries[idx];
            ellipsize_to_width(ui, &recent_display_name(&entry.info.filename), RECENT_CELL_W - 4.0)
        };
        ui.text(&name);
        ui.set_cursor_pos([cell_x, ui.cursor_pos()[1]]);
        let time_text = state.recent_entries[idx].info.display_time.clone();
        ui.text_disabled(&time_text);
    }
    drop(_controls);

    if !ui.is_mouse_down(MouseButton::Left) {
        state.recent_press_index = -1;
        state.recent_external_dragging = false;
    }

    // Reserve the full content width even though only the visible
    // cells were drawn, so the scrollbar range covers every entry.
    ui.set_cursor_pos([
        origin[0] + count as f32 * stride - RECENT_CELL_GAP,
        origin[1],
    ]);
    ui.dummy([RECENT_CELL_W, cell_h]);
}

// ---------------------------------------------------------------------------
// Hotkey recording: while a row is capturing, the next non-modifier
// key press (with whatever modifiers are held) becomes its spec,
// spelled in the daemon's --key vocabulary.
//
// Detection polls the physical key state
// (PlatformServices::key_down_async: GetAsyncKeyState on Windows,
// XQueryKeymap on Linux) instead of ImGui's message-fed key state,
// deliberately: a combo the daemon currently has registered
// globally (e.g. the default ctrl+alt+shift+s) is eaten by the
// global grab and never delivered to this window as a key event,
// but its physical key state is still visible here. Modifiers are
// read live the same way, so ctrl+alt+shift+s records correctly
// while held.

#[derive(PartialEq)]
enum CaptureResult {
    None,
    Cancelled,
    Cleared,
    Captured(String),
}

#[derive(Default, Clone, Copy)]
struct Modifiers {
    ctrl: bool,
    alt: bool,
    shift: bool,
    super_key: bool,
}

fn key_down_for(ui: &Ui, services: &PlatformServices, key: Key) -> bool {
    if let Some(f) = &services.key_down_async {
        f(key)
    } else {
        ui.is_key_down(key)
    }
}

fn current_modifiers(ui: &Ui, services: &PlatformServices) -> Modifiers {
    let io = ui.io();
    Modifiers {
        ctrl: io.key_ctrl
            || key_down_for(ui, services, Key::LeftCtrl)
            || key_down_for(ui, services, Key::RightCtrl),
        alt: io.key_alt
            || key_down_for(ui, services, Key::LeftAlt)
            || key_down_for(ui, services, Key::RightAlt),
        shift: io.key_shift
            || key_down_for(ui, services, Key::LeftShift)
            || key_down_for(ui, services, Key::RightShift),
        super_key: io.key_super
            || key_down_for(ui, services, Key::LeftSuper)
            || key_down_for(ui, services, Key::RightSuper),
    }
}

/// Held modifiers as a spec prefix, e.g. `"ctrl+alt+"` (empty when
/// none). Shared by the live-feedback hint and recordings.
fn modifiers_prefix(m: &Modifiers) -> String {
    let mut out = String::new();
    if m.ctrl {
        out.push_str("ctrl+");
    }
    if m.alt {
        out.push_str("alt+");
    }
    if m.shift {
        out.push_str("shift+");
    }
    if m.super_key {
        out.push_str("super+");
    }
    out
}

fn pending_modifiers_text(ui: &Ui, services: &PlatformServices) -> String {
    modifiers_prefix(&current_modifiers(ui, services))
}

/// imgui-rs 0.12's `Key` enum stops at F12, but the underlying
/// ImGuiKey values for F13..F24 are contiguous after F1.
pub(crate) fn key_offset(base: Key, offset: u32) -> Key {
    unsafe { std::mem::transmute::<u32, Key>(base as u32 + offset) }
}

fn capture_candidates() -> Vec<(Key, &'static str)> {
    let mut c: Vec<(Key, &'static str)> = Vec::with_capacity(65);
    let letters: [Key; 26] = [
        Key::A, Key::B, Key::C, Key::D, Key::E, Key::F, Key::G, Key::H, Key::I, Key::J,
        Key::K, Key::L, Key::M, Key::N, Key::O, Key::P, Key::Q, Key::R, Key::S, Key::T,
        Key::U, Key::V, Key::W, Key::X, Key::Y, Key::Z,
    ];
    let letter_names = [
        "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n", "o", "p",
        "q", "r", "s", "t", "u", "v", "w", "x", "y", "z",
    ];
    for i in 0..26 {
        c.push((letters[i], letter_names[i]));
    }
    let digits: [Key; 10] = [
        Key::Alpha0, Key::Alpha1, Key::Alpha2, Key::Alpha3, Key::Alpha4, Key::Alpha5,
        Key::Alpha6, Key::Alpha7, Key::Alpha8, Key::Alpha9,
    ];
    let digit_names = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];
    for i in 0..10 {
        c.push((digits[i], digit_names[i]));
    }
    let fnames = [
        "f1", "f2", "f3", "f4", "f5", "f6", "f7", "f8", "f9", "f10", "f11", "f12", "f13",
        "f14", "f15", "f16", "f17", "f18", "f19", "f20", "f21", "f22", "f23", "f24",
    ];
    for i in 0..24u32 {
        c.push((key_offset(Key::F1, i), fnames[i as usize]));
    }
    c.push((Key::PrintScreen, "printscreen"));
    c.push((Key::Insert, "insert"));
    c.push((Key::Delete, "delete"));
    c.push((Key::Home, "home"));
    c.push((Key::End, "end"));
    c
}

fn poll_key_capture(
    ui: &Ui,
    state: &mut ConfigUiState,
    services: &PlatformServices,
) -> CaptureResult {
    let candidates = capture_candidates();
    // Edge detection over candidate keys. The baseline frame only
    // snapshots current state, so a key already held when recording
    // starts (e.g. the click's own keystrokes) can't fire instantly.
    let mut cur: HashMap<u32, bool> = HashMap::new();
    for (key, _) in &candidates {
        cur.insert(*key as u32, key_down_for(ui, services, *key));
    }
    cur.insert(Key::Escape as u32, key_down_for(ui, services, Key::Escape));
    cur.insert(
        Key::Backspace as u32,
        key_down_for(ui, services, Key::Backspace),
    );

    if !state.capture_have_baseline {
        state.capture_prev = cur;
        state.capture_have_baseline = true;
        return CaptureResult::None;
    }
    let edge = |key: Key| -> bool {
        cur.get(&(key as u32)).copied().unwrap_or(false)
            && !state.capture_prev.get(&(key as u32)).copied().unwrap_or(false)
    };

    let result = if edge(Key::Escape) {
        CaptureResult::Cancelled
    } else if edge(Key::Backspace) {
        CaptureResult::Cleared
    } else {
        let mut hit: Option<&'static str> = None;
        for (key, name) in &candidates {
            if edge(*key) {
                hit = Some(name);
                break;
            }
        }
        match hit {
            Some(name) => {
                let m = current_modifiers(ui, services);
                let mut spec = modifiers_prefix(&m);
                spec.push_str(name);
                CaptureResult::Captured(spec)
            }
            None => CaptureResult::None,
        }
    };
    state.capture_prev = cur;
    result
}

// ---------------------------------------------------------------------------

/// Draw the settings panel at the fixed position/size the platform
/// window was created with. Sets `state.request_close` on Save
/// (after a successful apply), Cancel, the header ×, or Esc while
/// focused.
pub fn draw_config_ui(
    ui: &Ui,
    state: &mut ConfigUiState,
    services: &PlatformServices,
    glass_rects: &mut Vec<GlassRect>,
) {
    glass_rects.clear();
    poll_recent_screenshots(ui, state, services); // worker results in; uploads bounded/frame
    if state.updater.poll() {
        // Installer launched; exit so it can replace the binaries.
        state.request_close = true;
    }

    // Resolve hotkey recording before any widget consumes the keys.
    // An Escape that cancels recording must not fall through to the
    // panel-close Escape check at the bottom of this frame.
    let mut esc_consumed_by_capture = false;
    if state.capturing_row >= 0
        && state.capturing_row as usize >= state.hotkey_rows.len()
    {
        state.capturing_row = -1;
    }
    if state.capturing_row >= 0 {
        match poll_key_capture(ui, state, services) {
            CaptureResult::Captured(spec) => {
                let row = state.capturing_row as usize;
                state.hotkey_rows[row] = spec;
                state.capturing_row = -1;
            }
            CaptureResult::Cleared => {
                let row = state.capturing_row as usize;
                state.hotkey_rows[row].clear();
                state.capturing_row = -1;
            }
            CaptureResult::Cancelled => {
                state.capturing_row = -1;
                esc_consumed_by_capture = true;
                // The async poll can see Escape a frame before its
                // keydown is pumped through to ImGui; keep
                // suppressing the panel-close until release.
                state.suppress_escape_close = true;
            }
            CaptureResult::None => {}
        }
    }

    let flags = WindowFlags::NO_BACKGROUND
        | WindowFlags::NO_TITLE_BAR
        | WindowFlags::NO_RESIZE
        | WindowFlags::NO_MOVE
        | WindowFlags::NO_COLLAPSE
        | WindowFlags::NO_SCROLLBAR;
    ui.window("oneshot-config")
        .position([PANEL_MARGIN, PANEL_MARGIN], Condition::Always)
        .size([PANEL_WIDTH, state.panel_height], Condition::Always)
        .flags(flags)
        .build(|| {
            draw_panel(ui, state, services, glass_rects, esc_consumed_by_capture);
        });
}

fn draw_panel(
    ui: &Ui,
    state: &mut ConfigUiState,
    services: &PlatformServices,
    glass_rects: &mut Vec<GlassRect>,
    esc_consumed_by_capture: bool,
) {
    // Header: title + close button. The window is not draggable: it
    // flies out anchored at the tray and stays put (see windows.rs).
    let close_w = 30.0f32;
    let header_pos = ui.cursor_pos();
    {
        let pos = ui.cursor_screen_pos();
        let size = [
            ui.calc_text_size("oneshot configure")[0] + unsafe { ui.style() }.item_spacing[0],
            ui.text_line_height(),
        ];
        let _c = push_controls(ui, light_at(services, pos, size));
        ui.text("oneshot");
        ui.same_line();
        ui.text_disabled("configure");
    }
    ui.set_cursor_pos([
        PANEL_WIDTH - close_w - unsafe { ui.style() }.window_padding[0],
        header_pos[1],
    ]);
    {
        let pos = ui.cursor_screen_pos();
        let _c = push_controls(ui, light_at(services, pos, [close_w, 24.0]));
        if ui.button_with_size("x", [close_w, 24.0]) {
            state.request_close = true;
        }
    }
    ui.set_cursor_pos([
        ui.cursor_pos()[0],
        header_pos[1] + 24.0 + unsafe { ui.style() }.item_spacing[1],
    ]);
    draw_separator(ui, services);

    // Hotkeys ------------------------------------------------------------
    {
        let pos = ui.cursor_screen_pos();
        let _c = push_controls(ui, light_at(services, pos, ui.calc_text_size("Hotkeys")));
        ui.text("Hotkeys");
    }
    if state.capturing_row >= 0 {
        // Live feedback: held modifiers appear as you press them, so
        // ctrl+alt+shift+... builds up visibly before the main key.
        let pending = pending_modifiers_text(ui, services);
        let hint = if pending.is_empty() {
            "Press keys. Esc cancels, Backspace clears.".to_string()
        } else {
            format!("{pending}…")
        };
        let color = accent_at(
            ui,
            services,
            [1.0, 0.70, 0.35, 1.0],
            [0.80, 0.35, 0.05, 1.0],
            &hint.clone(),
        );
        ui.text_colored(color, &hint);
    }

    let mut any_invalid = false;
    let mut any_nonempty = false;
    let mut remove_index: i32 = -1;
    let row_input_w = 244.0f32;
    let row_button_h = ui.frame_height();
    for i in 0..state.hotkey_rows.len() {
        let capturing = state.capturing_row == i as i32;
        let _id = ui.push_id_int(i as i32);

        ui.set_next_item_width(row_input_w);
        {
            let pos = ui.cursor_screen_pos();
            let _c = push_controls(ui, light_at(services, pos, [row_input_w, row_button_h]));
            let hint = if capturing { "press keys..." } else { "ctrl+alt+shift+s" };
            let mut builder = ui.input_text("##hotkey", &mut state.hotkey_rows[i]).hint(hint);
            if capturing {
                builder = builder.read_only(true);
            }
            builder.build();
        }
        ui.same_line();
        {
            let label = if capturing { "..." } else { "Record" };
            let size = [64.0f32, row_button_h];
            let pos = ui.cursor_screen_pos();
            let _c = push_controls(ui, light_at(services, pos, size));
            if ui.button_with_size(label, size) {
                state.capturing_row = if capturing { -1 } else { i as i32 };
            }
        }
        if state.hotkey_rows.len() > 1 {
            ui.same_line();
            let size = small_button_size(ui, "Remove");
            let pos = ui.cursor_screen_pos();
            let _c = push_controls(ui, light_at(services, pos, size));
            if ui.button_with_size("Remove", size) {
                remove_index = i as i32;
            }
        }

        let spec = trim(&state.hotkey_rows[i]).to_string();
        if !spec.is_empty() {
            any_nonempty = true;
            if let Err(error) = parse_hotkey(&spec) {
                any_invalid = true;
                let color = accent_at(
                    ui,
                    services,
                    [1.0, 0.45, 0.40, 1.0],
                    [0.85, 0.15, 0.10, 1.0],
                    &error.clone(),
                );
                ui.text_colored(color, &error);
            }
        }
    }
    if remove_index >= 0 {
        state.hotkey_rows.remove(remove_index as usize);
        if state.capturing_row == remove_index {
            state.capturing_row = -1;
        } else if state.capturing_row > remove_index {
            state.capturing_row -= 1;
        }
    }
    if state.hotkey_rows.len() < 4 {
        let size = small_button_size(ui, "+ Add hotkey");
        let pos = ui.cursor_screen_pos();
        let _c = push_controls(ui, light_at(services, pos, size));
        if ui.button_with_size("+ Add hotkey", size) {
            state.hotkey_rows.push(String::new());
            // Recording straight away: the click-click-press flow is
            // the point of the button.
            state.capturing_row = state.hotkey_rows.len() as i32 - 1;
        }
    }

    ui.spacing();
    draw_separator(ui, services);

    // Save directory -----------------------------------------------------
    {
        let pos = ui.cursor_screen_pos();
        let _c = push_controls(
            ui,
            light_at(services, pos, ui.calc_text_size("Save directory")),
        );
        ui.text("Save directory");
    }
    ui.set_next_item_width(300.0);
    {
        let pos = ui.cursor_screen_pos();
        let _c = push_controls(ui, light_at(services, pos, [300.0, ui.frame_height()]));
        #[cfg(windows)]
        let hint = r"C:\Users\you\Pictures\Screenshots";
        #[cfg(not(windows))]
        let hint = "/home/you/Pictures/Screenshots";
        ui.input_text("##savedir", &mut state.save_dir).hint(hint).build();
    }
    ui.same_line();
    {
        let size = small_button_size(ui, "Browse...");
        let pos = ui.cursor_screen_pos();
        let _c = push_controls(ui, light_at(services, pos, size));
        if ui.button_with_size("Browse...", size) {
            if let Some(browse) = &services.browse_save_dir {
                let mut current = state.save_dir.clone();
                if browse(&mut current) {
                    state.save_dir = current;
                }
            }
        }
    }

    ui.spacing();
    #[cfg(windows)]
    let autostart_label = "Start with Windows";
    #[cfg(not(windows))]
    let autostart_label = "Start on login (systemd --user)";
    draw_checkbox(ui, services, autostart_label, &mut state.autostart);
    draw_checkbox(ui, services, "Check for updates daily", &mut state.check_updates);
    if !state.check_updates {
        #[cfg(windows)]
        let hint = "Off hides the Check for updates button and tray item.";
        #[cfg(not(windows))]
        let hint = "Update checks are Windows-only; ignored on Linux.";
        let pos = ui.cursor_screen_pos();
        let _c = push_controls(ui, light_at(services, pos, ui.calc_text_size(hint)));
        ui.text_disabled(hint);
    }
    ui.spacing();
    draw_update_controls(ui, state, services);

    draw_recent_screenshots(ui, state, services);

    // Liquid-glass tuning, tucked under a collapsed tree node so the
    // common path stays short. Defaults: blur 25, refraction 8,
    // dispersion 0.63, tint 0 (see GlassStyle in oneshot_common).
    draw_separator(ui, services);
    {
        let pos = ui.cursor_screen_pos();
        let size = [ui.content_region_avail()[0], ui.text_line_height()];
        let _c = push_controls(ui, light_at(services, pos, size));
        state.glass_open = ui.collapsing_header("Liquid glass", TreeNodeFlags::empty());
    }
    if state.glass_open {
        draw_slider(ui, services, "Blur radius", &mut state.glass.blur_radius_px, GlassStyle::BLUR_RADIUS_PX_RANGE.0, GlassStyle::BLUR_RADIUS_PX_RANGE.1, "%.0f px");
        draw_slider(ui, services, "Refraction", &mut state.glass.refraction_px, GlassStyle::REFRACTION_PX_RANGE.0, GlassStyle::REFRACTION_PX_RANGE.1, "%.0f px");
        draw_slider(ui, services, "Dispersion", &mut state.glass.dispersion, GlassStyle::DISPERSION_RANGE.0, GlassStyle::DISPERSION_RANGE.1, "%.2f");
        draw_slider(ui, services, "Tint", &mut state.glass.tint_alpha, GlassStyle::TINT_ALPHA_RANGE.0, GlassStyle::TINT_ALPHA_RANGE.1, "%.2f");
    }
    // panel_height is measured from the drawn content at the end of
    // the frame (below), so expanded sections (glass sliders, the
    // recent-screenshots strip) grow the window upward from the
    // bottom anchor while the buttons keep their screen position.

    if !state.status_error.is_empty() {
        let msg = state.status_error.clone();
        let color = accent_at(
            ui,
            services,
            [1.0, 0.45, 0.40, 1.0],
            [0.85, 0.15, 0.10, 1.0],
            &msg,
        );
        ui.text_colored(color, &msg);
    }

    draw_separator(ui, services);
    {
        let pos = ui.cursor_screen_pos();
        let _c = push_controls(ui, light_at(services, pos, [110.0, 28.0]));
        if ui.button_with_size("Save", [110.0, 28.0]) {
            if any_invalid || !any_nonempty {
                state.status_error = if any_nonempty {
                    "Fix the hotkey above, then Save.".to_string()
                } else {
                    "Add at least one hotkey, then Save.".to_string()
                };
            } else if let Some(apply) = &services.apply_and_save {
                let settings = state.build_settings();
                match apply(&settings) {
                    Ok(()) => state.request_close = true,
                    Err(error) => state.status_error = error,
                }
            }
        }
    }
    ui.same_line();
    {
        let pos = ui.cursor_screen_pos();
        let _c = push_controls(ui, light_at(services, pos, [110.0, 28.0]));
        if ui.button_with_size("Cancel", [110.0, 28.0]) {
            state.request_close = true;
        }
    }

    // Esc closes the panel (but not while recording a hotkey, not on
    // the frame where Escape cancelled recording, not while the
    // cancelled Escape is still travelling through the message
    // queue, and not while a text field is capturing keys).
    // No-repeat matters: with the default, is_key_pressed stays true
    // on every frame the key is held.
    if state.suppress_escape_close
        && !esc_consumed_by_capture
        && !ui.is_key_down(Key::Escape)
    {
        state.suppress_escape_close = false;
    }
    if ui.is_window_focused()
        && !ui.io().want_capture_keyboard
        && state.capturing_row < 0
        && !esc_consumed_by_capture
        && !state.suppress_escape_close
        && ui.is_key_pressed_no_repeat(Key::Escape)
    {
        state.request_close = true;
    }

    // Measure the content we just drew (cursor sits below the Cancel
    // button) plus the window's bottom padding. The platform
    // resizes to this height from the next frame on.
    state.panel_height = ui.cursor_pos()[1] + unsafe { ui.style() }.window_padding[1] + 2.0;

    glass_rects.push(GlassRect {
        min: ui.window_pos(),
        size: ui.window_size(),
        radius: PANEL_RADIUS,
    });
}

fn draw_update_controls(ui: &Ui, state: &mut ConfigUiState, services: &PlatformServices) {
    let busy = state.updater.checking || state.updater.downloading;
    let has_update = state.updater.available.is_some();
    let show_check = state.check_updates;

    let version_text = format!(
        "Version {}",
        oneshot_common::update::current_version_str()
    );
    {
        let pos = ui.cursor_screen_pos();
        let _c = push_controls(
            ui,
            light_at(services, pos, ui.calc_text_size(&version_text)),
        );
        ui.text(&version_text);
    }
    if show_check {
        ui.same_line();
        let label = if state.updater.checking {
            "Checking..."
        } else {
            "Check for updates"
        };
        let width = small_button_size(ui, "Check for updates")[0]
            .max(small_button_size(ui, "Checking...")[0]);
        let size = [width, ui.frame_height()];
        let pos = ui.cursor_screen_pos();
        let _c = push_controls(ui, light_at(services, pos, size));
        let clicked = {
            let _disabled = ui.begin_disabled(busy);
            ui.button_with_size(label, size)
        };
        if clicked && !busy {
            state.updater.start_check();
        }
    }
    ui.same_line();
    let update_label = if state.updater.downloading {
        "Updating..."
    } else {
        "Update"
    };
    let width = small_button_size(ui, "Updating...")[0]
        .max(small_button_size(ui, "Update")[0]);
    let size = [width, ui.frame_height()];
    let pos = ui.cursor_screen_pos();
    let _c = push_controls(ui, light_at(services, pos, size));
    let clicked = {
        let _disabled = ui.begin_disabled(busy || !has_update);
        ui.button_with_size(update_label, size)
    };
    if clicked && !busy && state.updater.available.is_some() {
        state.updater.start_install();
    }

    if !state.updater.status.is_empty() {
        let status = state.updater.status.clone();
        match state.updater.status_kind {
            StatusKind::Info => {
                let pos = ui.cursor_screen_pos();
                let _c = push_controls(
                    ui,
                    light_at(services, pos, ui.calc_text_size(&status)),
                );
                ui.text_disabled(&status);
            }
            StatusKind::Available => {
                let color = accent_at(
                    ui,
                    services,
                    [0.45, 0.75, 1.0, 1.0],
                    [0.10, 0.35, 0.80, 1.0],
                    &status,
                );
                ui.text_colored(color, &status);
            }
            StatusKind::Success => {
                let color = accent_at(
                    ui,
                    services,
                    [0.45, 0.85, 0.50, 1.0],
                    [0.15, 0.50, 0.20, 1.0],
                    &status,
                );
                ui.text_colored(color, &status);
            }
            StatusKind::Error => {
                let color = accent_at(
                    ui,
                    services,
                    [1.0, 0.45, 0.40, 1.0],
                    [0.85, 0.15, 0.10, 1.0],
                    &status,
                );
                ui.text_colored(color, &status);
            }
        }
    }
}

fn draw_checkbox(ui: &Ui, services: &PlatformServices, label: &str, value: &mut bool) {
    let pos = ui.cursor_screen_pos();
    let size = [
        ui.calc_text_size(label)[0] + ui.frame_height(),
        ui.text_line_height_with_spacing(),
    ];
    let _c = push_controls(ui, light_at(services, pos, size));
    ui.checkbox(label, value);
}

fn draw_slider(
    ui: &Ui,
    services: &PlatformServices,
    label: &str,
    value: &mut f32,
    lo: f32,
    hi: f32,
    format: &str,
) {
    let pos = ui.cursor_screen_pos();
    let size = [ui.content_region_avail()[0], ui.frame_height()];
    let _c = push_controls(ui, light_at(services, pos, size));
    ui.slider_config(label, lo, hi)
        .display_format(format)
        .build(value);
}
