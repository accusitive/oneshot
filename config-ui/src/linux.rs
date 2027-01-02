//! Linux backend: a normal X11 window (via winit's x11rb backend,
//! like the daemon) with an OpenGL context (via glutin/glow),
//! rendering the same ImGui panel as the Windows build
//! (`ui_config.rs`).
//!
//! What it deliberately does not do: the Windows version refracts a
//! live DXGI desktop-duplication capture behind its glass panel;
//! there is no equivalent "capture the desktop behind this window"
//! path here, so the panel backdrop is a flat translucent rounded
//! rect instead. The glass sliders still persist (see
//! `GlassStyle`) and alpha the panel; everything else — hotkeys,
//! save dir, autostart (systemd --user), update toggle — is fully
//! functional, and Save tells a running daemon to reload
//! immediately (SIGUSR1, see the daemon's linux backend).
//!
//! Hotkey recording polls physical key state through a dedicated
//! x11rb connection (`query_keymap`), the analogue of the Windows
//! build's GetAsyncKeyState poll: a combo the daemon grabbed
//! globally never reaches the window as a key event, but its key
//! bits are visible here. Without an X connection (or for keys with
//! no keycode mapping) it falls back to the winit-tracked pressed
//! set.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::Arc;

use glutin::config::{Config, ConfigTemplateBuilder};
use glutin::context::{
    ContextAttributesBuilder, NotCurrentGlContext, PossiblyCurrentContext, PossiblyCurrentGlContext,
};
use glutin::display::{GetGlDisplay, GlDisplay};
use glow::HasContext;
use glutin::surface::{
    GlSurface, Surface, SurfaceAttributesBuilder, SwapInterval, WindowSurface,
};
use glutin_winit::{DisplayBuilder, GlWindow};
use imgui::{DrawCmd, DrawData, FontAtlas, Key, TextureId, Ui};
use winit::event::{ElementState, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{Window, WindowAttributes};
use winit::raw_window_handle::HasWindowHandle;

use x11rb::connection::Connection;
use x11rb::protocol::xproto::*;
use x11rb::rust_connection::RustConnection;

use crate::config_file::{self, Settings};
use oneshot_common::GlassStyle;
use crate::ui_config::{GlassRect, PlatformServices, PANEL_HEIGHT_COLLAPSED, PANEL_MARGIN, PANEL_WIDTH};
use crate::{Args, Backend, FrameOutcome};

// ---------------------------------------------------------------------------
// Folder dialog + clipboard/reveal helpers (external tools, like the
// daemon's save dialog). Clipboard copies go through the standard
// external holders (wl-copy / xclip), detached so the selection
// survives this short-lived window — the same trick the daemon
// avoids by staying resident. Copy runs on the worker thread, so
// spawning/waiting for the intermediate child here never blocks UI.

enum DialogResult {
    Path(String),
    Cancelled,
    Unavailable,
}

fn run_dialog(argv: &[String]) -> DialogResult {
    let Some((prog, args)) = argv.split_first() else {
        return DialogResult::Unavailable;
    };
    match Command::new(prog).args(args).stdin(Stdio::null()).output() {
        Err(_) => DialogResult::Unavailable, // not installed (exec failed)
        Ok(out) => match out.status.code() {
            Some(0) => {
                let text = String::from_utf8_lossy(&out.stdout);
                let first = text.lines().next().unwrap_or("").trim();
                if first.is_empty() {
                    DialogResult::Cancelled
                } else {
                    DialogResult::Path(first.to_string())
                }
            }
            Some(127) => DialogResult::Unavailable,
            _ => DialogResult::Cancelled,
        },
    }
}

fn browse_for_folder(io: &mut String) -> bool {
    let attempts: Vec<Vec<String>> = vec![
        vec![
            "zenity".to_string(),
            "--file-selection".to_string(),
            "--directory".to_string(),
            "--title=Save directory".to_string(),
            format!("--filename={io}"),
        ],
        vec![
            "kdialog".to_string(),
            "--getexistingdirectory".to_string(),
            io.clone(),
        ],
    ];
    for argv in &attempts {
        match run_dialog(argv) {
            DialogResult::Path(chosen) => {
                *io = chosen;
                return true;
            }
            DialogResult::Cancelled => return false,
            DialogResult::Unavailable => continue,
        }
    }
    false // no dialog helper installed; the field is editable
}

/// Is `name` an executable on PATH?
fn find_on_path(name: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let is_exec = |p: &Path| {
        std::fs::metadata(p)
            .map(|m| m.is_file() && (m.permissions().mode() & 0o111) != 0)
            .unwrap_or(false)
    };
    if name.contains('/') {
        return is_exec(Path::new(name));
    }
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    for dir in std::env::split_paths(&path) {
        let dir = if dir.as_os_str().is_empty() {
            PathBuf::from(".")
        } else {
            dir
        };
        if is_exec(&dir.join(name)) {
            return true;
        }
    }
    false
}

/// Spawn a helper detached in its own process group with stdin from
/// `stdin_file` (or /dev/null) and stdout/stderr discarded. The
/// child is not waited on: when this process exits it is reparented
/// and keeps holding the clipboard selection (the role the C++
/// version's double-fork played).
fn spawn_detached(argv: &[&str], stdin_file: Option<&Path>) -> bool {
    use std::os::unix::process::CommandExt;
    let Some((prog, args)) = argv.split_first() else {
        return false;
    };
    let stdin: Stdio = match stdin_file {
        Some(f) => match std::fs::File::open(f) {
            Ok(file) => Stdio::from(file),
            Err(_) => return false,
        },
        None => Stdio::null(),
    };
    Command::new(prog)
        .args(args.iter().copied())
        .stdin(stdin)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .is_ok()
}

fn copy_png_to_clipboard(path: &Path) -> Result<(), String> {
    let mut attempts: Vec<Vec<&str>> = Vec::new();
    if std::env::var("WAYLAND_DISPLAY").map(|v| !v.is_empty()).unwrap_or(false) {
        attempts.push(vec!["wl-copy", "--type", "image/png"]);
    }
    if std::env::var("DISPLAY").map(|v| !v.is_empty()).unwrap_or(false) {
        attempts.push(vec!["xclip", "-selection", "clipboard", "-t", "image/png"]);
    }
    for argv in &attempts {
        if find_on_path(argv[0]) && spawn_detached(argv, Some(path)) {
            return Ok(());
        }
    }
    Err("Install wl-clipboard or xclip to copy images.".to_string())
}

fn reveal_in_file_manager(path: &Path) -> Result<(), String> {
    let dir = path.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| PathBuf::from("."));
    let dir = if dir.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        dir
    };
    if find_on_path("xdg-open") && spawn_detached(&["xdg-open", &dir.to_string_lossy()], None) {
        return Ok(());
    }
    Err("Couldn't open the file manager.".to_string())
}

// ---------------------------------------------------------------------------
// OpenGL ImGui renderer (port of imgui_impl_opengl3 over glow).

const VS_SRC: &str = "#version 330 core\n\
    uniform mat4 ProjMtx;\n\
    in vec2 Position;\n\
    in vec2 UV;\n\
    in vec4 Color;\n\
    out vec2 Frag_UV;\n\
    out vec4 Frag_Color;\n\
    void main() { Frag_UV = UV; Frag_Color = Color; gl_Position = ProjMtx * vec4(Position.xy, 0, 1); }\n";

const FS_SRC: &str = "#version 330 core\n\
    uniform sampler2D Texture;\n\
    in vec2 Frag_UV;\n\
    in vec4 Frag_Color;\n\
    out vec4 Out_Color;\n\
    void main() { Out_Color = Frag_Color * texture(Texture, Frag_UV.st); }\n";

struct GlRenderer {
    gl: Rc<glow::Context>,
    program: glow::Program,
    tex_uniform: glow::UniformLocation,
    proj_uniform: glow::UniformLocation,
    vao: glow::VertexArray,
    default_vao: glow::VertexArray,
    vbo: glow::Buffer,
    ebo: glow::Buffer,
    vbo_capacity: usize, // bytes
    ebo_capacity: usize, // bytes
    textures: HashMap<usize, glow::Texture>,
    font_texture_id: Option<TextureId>,
}

unsafe fn compile_shader(gl: &glow::Context, ty: u32, src: &str) -> Result<glow::Shader, String> {
    let shader = gl.create_shader(ty).map_err(|e| e.to_string())?;
    gl.shader_source(shader, src);
    gl.compile_shader(shader);
    if !gl.get_shader_compile_status(shader) {
        let log = gl.get_shader_info_log(shader);
        gl.delete_shader(shader);
        return Err(format!("shader compile failed: {log}"));
    }
    Ok(shader)
}

impl GlRenderer {
    fn new(gl: Rc<glow::Context>) -> Result<Self, String> {
        unsafe {
            let vs = compile_shader(&gl, glow::VERTEX_SHADER, VS_SRC)?;
            let fs = compile_shader(&gl, glow::FRAGMENT_SHADER, FS_SRC)?;
            let program = gl.create_program().map_err(|e| e.to_string())?;
            gl.attach_shader(program, vs);
            gl.attach_shader(program, fs);
            gl.link_program(program);
            gl.delete_shader(vs);
            gl.delete_shader(fs);
            if !gl.get_program_link_status(program) {
                let log = gl.get_program_info_log(program);
                gl.delete_program(program);
                return Err(format!("program link failed: {log}"));
            }
            let tex_uniform = gl
                .get_uniform_location(program, "Texture")
                .ok_or_else(|| "no Texture uniform".to_string())?;
            let proj_uniform = gl
                .get_uniform_location(program, "ProjMtx")
                .ok_or_else(|| "no ProjMtx uniform".to_string())?;

            let vao = gl.create_vertex_array().map_err(|e| e.to_string())?;
            let default_vao = gl.create_vertex_array().map_err(|e| e.to_string())?;
            let vbo = gl.create_buffer().map_err(|e| e.to_string())?;
            let ebo = gl.create_buffer().map_err(|e| e.to_string())?;

            gl.bind_vertex_array(Some(vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
            gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(ebo));
            let pos_loc = gl.get_attrib_location(program, "Position").unwrap_or(0);
            let uv_loc = gl.get_attrib_location(program, "UV").unwrap_or(1);
            let col_loc = gl.get_attrib_location(program, "Color").unwrap_or(2);
            gl.enable_vertex_attrib_array(pos_loc);
            gl.vertex_attrib_pointer_f32(pos_loc, 2, glow::FLOAT, false, 20, 0);
            gl.enable_vertex_attrib_array(uv_loc);
            gl.vertex_attrib_pointer_f32(uv_loc, 2, glow::FLOAT, false, 20, 8);
            gl.enable_vertex_attrib_array(col_loc);
            gl.vertex_attrib_pointer_f32(col_loc, 4, glow::UNSIGNED_BYTE, true, 20, 16);
            gl.bind_vertex_array(None);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, None);

            Ok(GlRenderer {
                gl,
                program,
                tex_uniform,
                proj_uniform,
                vao,
                default_vao,
                vbo,
                ebo,
                vbo_capacity: 0,
                ebo_capacity: 0,
                textures: HashMap::new(),
                font_texture_id: None,
            })
        }
    }

    fn create_font_texture(&mut self, fonts: &mut FontAtlas) {
        let tex = fonts.build_rgba32_texture();
        let (w, h, data) = (tex.width as i32, tex.height as i32, tex.data.to_vec());
        drop(tex);
        if let Some(id) = self.create_texture_raw(w, h, &data) {
            fonts.tex_id = id;
            self.font_texture_id = Some(id);
        }
    }

    fn create_texture_raw(&mut self, w: i32, h: i32, rgba: &[u8]) -> Option<TextureId> {
        if w <= 0 || h <= 0 {
            return None;
        }
        unsafe {
            let gl = &self.gl;
            let texture = gl.create_texture().ok()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                w,
                h,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(rgba)),
            );
            gl.bind_texture(glow::TEXTURE_2D, None);
            let id = TextureId::from(texture.0.get() as usize);
            self.textures.insert(texture.0.get() as usize, texture);
            Some(id)
        }
    }

    fn destroy_texture(&mut self, id: TextureId) {
        if let Some(tex) = self.textures.remove(&id.id()) {
            unsafe { self.gl.delete_texture(tex) };
        }
    }

    fn texture_for(&self, id: TextureId) -> Option<glow::Texture> {
        self.textures.get(&id.id()).copied().or_else(|| {
            if Some(id) == self.font_texture_id {
                self.textures.get(&id.id()).copied()
            } else {
                None
            }
        })
    }

    fn render(&mut self, draw_data: &DrawData) {
        if draw_data.total_vtx_count <= 0 || draw_data.total_idx_count <= 0 {
            return;
        }
        let gl = self.gl.clone();
        unsafe {
            // Grow buffers when needed (streaming uploads below).
            let vtx_bytes =
                draw_data.total_vtx_count as usize * std::mem::size_of::<imgui::DrawVert>();
            let idx_bytes =
                draw_data.total_idx_count as usize * std::mem::size_of::<imgui::DrawIdx>();
            if vtx_bytes > self.vbo_capacity {
                let mut cap = self.vbo_capacity.max(5000 * std::mem::size_of::<imgui::DrawVert>());
                while cap < vtx_bytes {
                    cap *= 3 / 2;
                }
                gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.vbo));
                gl.buffer_data_size(glow::ARRAY_BUFFER, cap as i32, glow::DYNAMIC_DRAW);
                self.vbo_capacity = cap;
            }
            if idx_bytes > self.ebo_capacity {
                let mut cap = self.ebo_capacity.max(10000 * std::mem::size_of::<imgui::DrawIdx>());
                while cap < idx_bytes {
                    cap *= 3 / 2;
                }
                gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(self.ebo));
                gl.buffer_data_size(glow::ELEMENT_ARRAY_BUFFER, cap as i32, glow::DYNAMIC_DRAW);
                self.ebo_capacity = cap;
            }
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.vbo));
            gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(self.ebo));
            let mut vtx_off = 0i32;
            let mut idx_off = 0i32;
            for list in draw_data.draw_lists() {
                let vbuf = list.vtx_buffer();
                let bytes = bytemuck_cast(vbuf);
                gl.buffer_sub_data_u8_slice(glow::ARRAY_BUFFER, vtx_off, bytes);
                vtx_off += bytes.len() as i32;
                let ibuf = list.idx_buffer();
                let bytes = bytemuck_cast(ibuf);
                gl.buffer_sub_data_u8_slice(glow::ELEMENT_ARRAY_BUFFER, idx_off, bytes);
                idx_off += bytes.len() as i32;
            }
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, None);

            let fb_w = (draw_data.display_size[0] * draw_data.framebuffer_scale[0]).round() as i32;
            let fb_h = (draw_data.display_size[1] * draw_data.framebuffer_scale[1]).round() as i32;
            gl.viewport(0, 0, fb_w.max(1), fb_h.max(1));
            gl.enable(glow::BLEND);
            gl.blend_equation(glow::FUNC_ADD);
            gl.blend_func(glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA);
            gl.disable(glow::CULL_FACE);
            gl.disable(glow::DEPTH_TEST);
            gl.enable(glow::SCISSOR_TEST);
            gl.active_texture(glow::TEXTURE0);

            let (l, t) = (draw_data.display_pos[0], draw_data.display_pos[1]);
            let (r, b) = (l + draw_data.display_size[0], t + draw_data.display_size[1]);
            #[rustfmt::skip]
            let m: [f32; 16] = [
                2.0/(r-l), 0.0, 0.0, 0.0,
                0.0, 2.0/(t-b), 0.0, 0.0,
                0.0, 0.0, 1.0, 0.0,
                (l+r)/(l-r), (t+b)/(b-t), 0.0, 1.0,
            ];
            gl.use_program(Some(self.program));
            gl.uniform_matrix_4_f32_slice(Some(&self.proj_uniform), false, &m);
            gl.bind_vertex_array(Some(self.vao));

            let scale = draw_data.framebuffer_scale;
            let mut global_idx = 0usize;
            let mut global_vtx = 0usize;
            for list in draw_data.draw_lists() {
                for cmd in list.commands() {
                    if let DrawCmd::Elements { count, cmd_params } = cmd {
                        let clip = cmd_params.clip_rect;
                        let x = ((clip[0] - l) * scale[0]).max(0.0) as i32;
                        let y = (fb_h as f32 - (clip[3] - t) * scale[1]).max(0.0) as i32;
                        let w = (((clip[2] - clip[0]) * scale[0]) as i32).max(0);
                        let h = (((clip[3] - clip[1]) * scale[1]) as i32).max(0);
                        gl.scissor(x, y, w, h);
                        let tex = self.texture_for(cmd_params.texture_id);
                        gl.bind_texture(glow::TEXTURE_2D, tex);
                        gl.uniform_1_i32(Some(&self.tex_uniform), 0);
                        let offset = ((global_idx + cmd_params.idx_offset)
                            * std::mem::size_of::<imgui::DrawIdx>()) as i32;
                        gl.draw_elements(
                            glow::TRIANGLES,
                            count as i32,
                            glow::UNSIGNED_SHORT,
                            offset,
                        );
                    }
                }
                global_idx += list.idx_buffer().len();
                global_vtx += list.vtx_buffer().len();
            }
            let _ = global_vtx;

            gl.disable(glow::SCISSOR_TEST);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.bind_vertex_array(Some(self.default_vao));
            gl.use_program(None);
            gl.active_texture(glow::TEXTURE0);
        }
    }
}

/// Reinterpret a draw buffer as bytes (DrawVert/DrawIdx are plain
/// data repr(C) structs, matching the GL vertex layout).
fn bytemuck_cast<T: Copy>(slice: &[T]) -> &[u8] {
    unsafe {
        std::slice::from_raw_parts(
            slice.as_ptr() as *const u8,
            slice.len() * std::mem::size_of::<T>(),
        )
    }
}

// ---------------------------------------------------------------------------
// Physical key polling (XQueryKeymap over a dedicated connection)

const XK_F1: Keysym = 0xFFBE;
const XK_PRINT: Keysym = 0xFF61;
const XK_INSERT: Keysym = 0xFF63;
const XK_DELETE: Keysym = 0xFFFF;
const XK_HOME: Keysym = 0xFF50;
const XK_END: Keysym = 0xFF57;
const XK_ESCAPE: Keysym = 0xFF1B;
const XK_BACKSPACE: Keysym = 0xFF08;
const XK_SHIFT_L: Keysym = 0xFFE1;
const XK_SHIFT_R: Keysym = 0xFFE2;
const XK_CONTROL_L: Keysym = 0xFFE3;
const XK_CONTROL_R: Keysym = 0xFFE4;
const XK_ALT_L: Keysym = 0xFFE9;
const XK_ALT_R: Keysym = 0xFFEA;
const XK_SUPER_L: Keysym = 0xFFEB;
const XK_SUPER_R: Keysym = 0xFFEC;

fn key_offset(base: Key, offset: u32) -> Key {
    unsafe { std::mem::transmute::<u32, Key>(base as u32 + offset) }
}

struct KeyPoller {
    conn: Option<RustConnection>,
    /// ImGuiKey discriminant -> X keycodes producing it.
    keycodes: HashMap<u32, Vec<Keycode>>,
    /// Winit-tracked pressed set (fallback when X is unavailable or
    /// a key has no keycode mapping).
    pressed: Rc<RefCell<HashSet<Key>>>,
}

impl KeyPoller {
    fn new(pressed: Rc<RefCell<HashSet<Key>>>) -> Self {
        let (conn, keycodes) = match RustConnection::connect(None) {
            Ok((conn, _screen)) => {
                let map = build_keycode_map(&conn);
                (Some(conn), map)
            }
            Err(_) => (None, HashMap::new()),
        };
        KeyPoller {
            conn,
            keycodes,
            pressed,
        }
    }

    fn key_down(&self, key: Key) -> bool {
        if let Some(conn) = &self.conn {
            if let Some(kcs) = self.keycodes.get(&(key as u32)) {
                if !kcs.is_empty() {
                    return query_keymap_down(conn, kcs);
                }
            }
        }
        self.pressed.borrow().contains(&key)
    }
}

fn build_keycode_map(conn: &RustConnection) -> HashMap<u32, Vec<Keycode>> {
    let mut map: HashMap<u32, Vec<Keycode>> = HashMap::new();
    let setup = conn.setup();
    let (min_kc, max_kc) = (setup.min_keycode, setup.max_keycode);
    let count = (max_kc as u16 - min_kc as u16 + 1) as u8;
    let Some(reply) = conn
        .get_keyboard_mapping(min_kc, count)
        .ok()
        .and_then(|c| c.reply().ok())
    else {
        return map;
    };
    let per = reply.keysyms_per_keycode as usize;
    if per == 0 {
        return map;
    }
    let add = |key: Key, sym: Keysym, map: &mut HashMap<u32, Vec<Keycode>>| {
        for (i, &ks) in reply.keysyms.iter().enumerate() {
            if ks == sym {
                map.entry(key as u32)
                    .or_default()
                    .push(min_kc + (i / per) as u8);
                break;
            }
        }
    };
    for i in 0..26u32 {
        add(key_offset(Key::A, i), (b'a' + i as u8) as Keysym, &mut map);
    }
    for i in 0..10u32 {
        add(key_offset(Key::Alpha0, i), (b'0' + i as u8) as Keysym, &mut map);
    }
    for i in 0..24u32 {
        add(key_offset(Key::F1, i), XK_F1 + i, &mut map);
    }
    add(Key::PrintScreen, XK_PRINT, &mut map);
    add(Key::Insert, XK_INSERT, &mut map);
    add(Key::Delete, XK_DELETE, &mut map);
    add(Key::Home, XK_HOME, &mut map);
    add(Key::End, XK_END, &mut map);
    add(Key::Escape, XK_ESCAPE, &mut map);
    add(Key::Backspace, XK_BACKSPACE, &mut map);
    add(Key::LeftCtrl, XK_CONTROL_L, &mut map);
    add(Key::RightCtrl, XK_CONTROL_R, &mut map);
    add(Key::LeftAlt, XK_ALT_L, &mut map);
    add(Key::RightAlt, XK_ALT_R, &mut map);
    add(Key::LeftShift, XK_SHIFT_L, &mut map);
    add(Key::RightShift, XK_SHIFT_R, &mut map);
    add(Key::LeftSuper, XK_SUPER_L, &mut map);
    add(Key::RightSuper, XK_SUPER_R, &mut map);
    map
}

fn query_keymap_down(conn: &RustConnection, keycodes: &[Keycode]) -> bool {
    let Some(reply) = conn
        .query_keymap()
        .ok()
        .and_then(|c| c.reply().ok())
    else {
        return false;
    };
    keycodes
        .iter()
        .any(|&kc| reply.keys[(kc / 8) as usize] & (1 << (kc % 8)) != 0)
}

/// winit physical key -> imgui Key (for the pressed-set fallback).
fn winit_code_to_key(code: KeyCode) -> Option<Key> {
    Some(match code {
        KeyCode::Escape => Key::Escape,
        KeyCode::Backspace => Key::Backspace,
        KeyCode::PrintScreen => Key::PrintScreen,
        KeyCode::Insert => Key::Insert,
        KeyCode::Delete => Key::Delete,
        KeyCode::Home => Key::Home,
        KeyCode::End => Key::End,
        KeyCode::ControlLeft => Key::LeftCtrl,
        KeyCode::ControlRight => Key::RightCtrl,
        KeyCode::AltLeft => Key::LeftAlt,
        KeyCode::AltRight => Key::RightAlt,
        KeyCode::ShiftLeft => Key::LeftShift,
        KeyCode::ShiftRight => Key::RightShift,
        KeyCode::SuperLeft => Key::LeftSuper,
        KeyCode::SuperRight => Key::RightSuper,
        KeyCode::KeyA => Key::A,
        KeyCode::KeyB => Key::B,
        KeyCode::KeyC => Key::C,
        KeyCode::KeyD => Key::D,
        KeyCode::KeyE => Key::E,
        KeyCode::KeyF => Key::F,
        KeyCode::KeyG => Key::G,
        KeyCode::KeyH => Key::H,
        KeyCode::KeyI => Key::I,
        KeyCode::KeyJ => Key::J,
        KeyCode::KeyK => Key::K,
        KeyCode::KeyL => Key::L,
        KeyCode::KeyM => Key::M,
        KeyCode::KeyN => Key::N,
        KeyCode::KeyO => Key::O,
        KeyCode::KeyP => Key::P,
        KeyCode::KeyQ => Key::Q,
        KeyCode::KeyR => Key::R,
        KeyCode::KeyS => Key::S,
        KeyCode::KeyT => Key::T,
        KeyCode::KeyU => Key::U,
        KeyCode::KeyV => Key::V,
        KeyCode::KeyW => Key::W,
        KeyCode::KeyX => Key::X,
        KeyCode::KeyY => Key::Y,
        KeyCode::KeyZ => Key::Z,
        KeyCode::Digit0 => Key::Alpha0,
        KeyCode::Digit1 => Key::Alpha1,
        KeyCode::Digit2 => Key::Alpha2,
        KeyCode::Digit3 => Key::Alpha3,
        KeyCode::Digit4 => Key::Alpha4,
        KeyCode::Digit5 => Key::Alpha5,
        KeyCode::Digit6 => Key::Alpha6,
        KeyCode::Digit7 => Key::Alpha7,
        KeyCode::Digit8 => Key::Alpha8,
        KeyCode::Digit9 => Key::Alpha9,
        KeyCode::F1 => Key::F1,
        KeyCode::F2 => Key::F2,
        KeyCode::F3 => Key::F3,
        KeyCode::F4 => Key::F4,
        KeyCode::F5 => Key::F5,
        KeyCode::F6 => Key::F6,
        KeyCode::F7 => Key::F7,
        KeyCode::F8 => Key::F8,
        KeyCode::F9 => Key::F9,
        KeyCode::F10 => Key::F10,
        KeyCode::F11 => Key::F11,
        KeyCode::F12 => Key::F12,
        KeyCode::F13 => key_offset(Key::F1, 12),
        KeyCode::F14 => key_offset(Key::F1, 13),
        KeyCode::F15 => key_offset(Key::F1, 14),
        KeyCode::F16 => key_offset(Key::F1, 15),
        KeyCode::F17 => key_offset(Key::F1, 16),
        KeyCode::F18 => key_offset(Key::F1, 17),
        KeyCode::F19 => key_offset(Key::F1, 18),
        KeyCode::F20 => key_offset(Key::F1, 19),
        KeyCode::F21 => key_offset(Key::F1, 20),
        KeyCode::F22 => key_offset(Key::F1, 21),
        KeyCode::F23 => key_offset(Key::F1, 22),
        KeyCode::F24 => key_offset(Key::F1, 23),
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Backend

pub struct LinuxBackend {
    gl_config: Option<Config>,
    surface: Option<Surface<WindowSurface>>,
    context: Option<PossiblyCurrentContext>,
    renderer: Option<Rc<RefCell<GlRenderer>>>,
    poller: Rc<RefCell<KeyPoller>>,
    last_size: (u32, u32),
}

impl LinuxBackend {
    pub fn new(_args: Args) -> Self {
        let pressed = Rc::new(RefCell::new(HashSet::new()));
        LinuxBackend {
            gl_config: None,
            surface: None,
            context: None,
            renderer: None,
            poller: Rc::new(RefCell::new(KeyPoller::new(pressed))),
            last_size: (0, 0),
        }
    }
}

impl Backend for LinuxBackend {
    fn window_attributes(&self) -> WindowAttributes {
        use winit::dpi::PhysicalSize;
        let win_w = (PANEL_WIDTH + 2.0 * PANEL_MARGIN) as u32;
        let win_h = (PANEL_HEIGHT_COLLAPSED + 2.0 * PANEL_MARGIN) as u32;
        WindowAttributes::default()
            .with_title("oneshot configure")
            .with_inner_size(PhysicalSize::new(win_w, win_h))
    }

    fn create_window(
        &mut self,
        event_loop: &ActiveEventLoop,
        attrs: WindowAttributes,
    ) -> Result<Window, String> {
        let display_builder = DisplayBuilder::new().with_window_attributes(Some(attrs));
        let template = ConfigTemplateBuilder::new()
            .with_transparency(false)
            .with_alpha_size(0)
            .with_depth_size(0)
            .with_stencil_size(0);
        let (window, config) = display_builder
            .build(event_loop, template, |mut configs| {
                configs.next().expect("no suitable GL config")
            })
            .map_err(|e| format!("could not create window/GL config: {e}"))?;
        self.gl_config = Some(config);
        window.ok_or_else(|| "window creation returned None".to_string())
    }

    fn after_window_created(&mut self, window: &Window) -> Result<(), String> {
        let config = self.gl_config.as_ref().expect("config set in create_window");
        let display = config.display();
        let surface_attrs = window
            .build_surface_attributes(SurfaceAttributesBuilder::<WindowSurface>::new())
            .map_err(|e| format!("surface attributes: {e}"))?;
        let surface = unsafe { display.create_window_surface(config, &surface_attrs) }
            .map_err(|e| format!("create_window_surface: {e}"))?;
        let handle = window
            .window_handle()
            .map_err(|e| format!("window handle: {e}"))?
            .as_raw();
        let context_attrs = ContextAttributesBuilder::new().build(Some(handle));
        let context = unsafe { display.create_context(config, &context_attrs) }
            .map_err(|e| format!("create_context: {e}"))?;
        let context = context
            .make_current(&surface)
            .map_err(|e| format!("make_current: {e}"))?;
        let _ = surface.set_swap_interval(
            &context,
            SwapInterval::Wait(NonZeroU32::new(1).unwrap()),
        );

        let gl = Rc::new(unsafe {
            glow::Context::from_loader_function(|name: &str| {
                let c_name = std::ffi::CString::new(name).unwrap_or_default();
                display.get_proc_address(&c_name) as *const c_void
            })
        });
        let renderer = GlRenderer::new(gl.clone()).map_err(|e| format!("GL renderer: {e}"))?;
        self.renderer = Some(Rc::new(RefCell::new(renderer)));
        self.surface = Some(surface);
        self.context = Some(context);
        self.last_size = (0, 0);
        Ok(())
    }

    fn prepare_renderer(&mut self, fonts: &mut FontAtlas) {
        if let Some(renderer) = &self.renderer {
            renderer.borrow_mut().create_font_texture(fonts);
        }
    }

    fn services(&mut self, _window: &Window) -> PlatformServices {
        let config_dir = oneshot_common::config_dir();
        let renderer_rc = self.renderer.clone();
        let poller = self.poller.clone();

        let create_texture = renderer_rc.as_ref().map(|r| {
            let r = r.clone();
            Rc::new(move |w: u32, h: u32, rgba: &[u8]| {
                r.borrow_mut().create_texture_raw(w as i32, h as i32, rgba)
            }) as Rc<dyn Fn(u32, u32, &[u8]) -> Option<TextureId>>
        });
        let destroy_texture = renderer_rc.as_ref().map(|r| {
            let r = r.clone();
            Rc::new(move |id: TextureId| r.borrow_mut().destroy_texture(id))
                as Rc<dyn Fn(TextureId)>
        });

        PlatformServices {
            // backdrop_luma intentionally unset: flat dark panel.
            backdrop_luma: None,
            browse_save_dir: Some(Rc::new(|io: &mut String| browse_for_folder(io))),
            apply_and_save: Some(Rc::new(move |s: &Settings| {
                config_file::apply_and_persist(s, &config_dir)
            })),
            key_down_async: Some(Rc::new(move |key: Key| poller.borrow().key_down(key))),
            create_texture,
            destroy_texture,
            copy_screenshot: Some(Arc::new(|path: &Path| copy_png_to_clipboard(path))),
            reveal_screenshot: Some(Rc::new(|path: &Path| reveal_in_file_manager(path))),
            drag_image_out: None,
        }
    }

    fn begin_frame(&mut self, window: &Window) -> FrameOutcome {
        let (Some(surface), Some(context)) = (&self.surface, &self.context) else {
            return FrameOutcome::DeviceLost;
        };
        if let Err(e) = context.make_current(surface) {
            eprintln!("oneshot-config: make_current failed: {e}");
            return FrameOutcome::DeviceLost;
        }
        let size = window.inner_size();
        if (size.width, size.height) != self.last_size && size.width > 0 && size.height > 0 {
            window.resize_surface(surface, context);
            self.last_size = (size.width, size.height);
        }
        // Leave the GL state clean for the clear in render paths:
        // scissor/depth off (the renderer re-enables what it needs
        // and disables scissor again when done).
        if let Some(renderer) = &self.renderer {
            let gl = &renderer.borrow().gl;
            unsafe {
                gl.disable(glow::SCISSOR_TEST);
                gl.disable(glow::DEPTH_TEST);
            }
        }
        FrameOutcome::Ok
    }

    fn before_render(&mut self, ui: &Ui, glass_rects: &[GlassRect], glass: &GlassStyle) {
        // Flat panel backdrop in place of the Windows glass pass.
        if let Some(r) = glass_rects.first() {
            let dl = ui.get_background_draw_list();
            let alpha = 0.96 - glass.tint_alpha * 0.4;
            let fill: imgui::ImColor32 =
                imgui::ImColor32::from_rgba_f32s(0.075, 0.085, 0.105, alpha);
            let border: imgui::ImColor32 = imgui::ImColor32::from_rgba_f32s(1.0, 1.0, 1.0, 0.18);
            let max = [r.min[0] + r.size[0], r.min[1] + r.size[1]];
            dl.add_rect(r.min, max, fill).filled(true).rounding(r.radius).build();
            dl.add_rect(r.min, max, border).rounding(r.radius).thickness(1.0).build();
        }
    }

    fn render(
        &mut self,
        _window: &Window,
        draw_data: &DrawData,
        _glass_rects: &[GlassRect],
        _glass: &GlassStyle,
    ) -> FrameOutcome {
        let Some(renderer) = &self.renderer else {
            return FrameOutcome::DeviceLost;
        };
        renderer.borrow_mut().render(draw_data);
        match (&self.surface, &self.context) {
            (Some(surface), Some(context)) => match surface.swap_buffers(context) {
                Ok(()) => FrameOutcome::Ok,
                Err(e) => {
                    eprintln!("oneshot-config: swap_buffers failed: {e}");
                    FrameOutcome::Slow
                }
            },
            _ => FrameOutcome::DeviceLost,
        }
    }

    fn apply_panel_height(&mut self, window: &Window, panel_height: f32) {
        // The platform window follows the panel height (the
        // "Liquid glass" tree expands/collapses it), as on Windows.
        let cur = window.inner_size();
        let want_h = (panel_height + 2.0 * PANEL_MARGIN + 0.5) as u32;
        if want_h != cur.height && want_h > 0 {
            let _ = window.request_inner_size(winit::dpi::PhysicalSize::new(cur.width, want_h));
        }
    }

    fn on_window_event(&mut self, event: &WindowEvent) {
        if let WindowEvent::KeyboardInput { event: key_event, .. } = event {
            if let PhysicalKey::Code(code) = key_event.physical_key {
                if let Some(key) = winit_code_to_key(code) {
                    let poller = self.poller.borrow();
                    let mut pressed = poller.pressed.borrow_mut();
                    match key_event.state {
                        ElementState::Pressed => {
                            pressed.insert(key);
                        }
                        ElementState::Released => {
                            pressed.remove(&key);
                        }
                    }
                }
            }
        }
    }

    fn shutdown(&mut self) {
        if let (Some(context), Some(surface)) = (self.context.take(), self.surface.take()) {
            let _ = context.make_not_current();
            let _ = surface;
        }
    }
}

// Keep NonZeroU32 referenced for the texture-name conversion above.
#[allow(dead_code)]
fn _unused(_: NonZeroU32) {}
