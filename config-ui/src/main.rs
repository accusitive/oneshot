//! oneshot-config: the settings window.
//!
//! A single Dear ImGui panel (see `ui_config.rs`) over a winit
//! window. The platform backends (`windows.rs`, `linux.rs`) supply
//! the renderer (D3D11 + DXGI glass on Windows, OpenGL with a flat
//! backdrop on Linux) and the OS services the panel needs.
//!
//! Usage: `oneshot-config [--anchor-x=N --anchor-y=N] [--frames=N]`
//! Anchors are the tray-menu click point (Windows flies the window
//! out beside the tray icon; Linux accepts and ignores them for
//! call-site parity). `--frames=N` is a smoke-test mode: render N
//! frames, then exit 0.

#![cfg_attr(windows, windows_subsystem = "windows")]

mod config_file;
mod recent_screenshots;
mod ui_config;
mod updater;

#[cfg(windows)]
mod windows;
#[cfg(target_os = "linux")]
mod linux;

use std::time::Duration;

use imgui::{Context, DrawData, FontAtlas, Ui};
use imgui_winit_support::{HiDpiMode, WinitPlatform};
use winit::application::ApplicationHandler;
use winit::event::{Event, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::window::{Window, WindowAttributes, WindowId};

use oneshot_common::GlassStyle;
use ui_config::{draw_config_ui, GlassRect, PlatformServices};

#[derive(Debug, Clone)]
pub struct Args {
    pub frames: i64,
    pub anchor_x: i32,
    pub anchor_y: i32,
    /// Update the tray daemon already discovered, forwarded via
    /// `--update-version` / `--update-sha256` so the configurator's
    /// Update button mirrors the tray menu without a re-check.
    pub pending_update: Option<oneshot_common::update::UpdateInfo>,
}

fn parse_args<I: Iterator<Item = String>>(args: I) -> Args {
    let mut out = Args {
        frames: -1,
        anchor_x: -1,
        anchor_y: -1,
        pending_update: None,
    };
    let mut update_version: Option<String> = None;
    let mut update_sha256: Option<String> = None;
    for a in args {
        if let Some(v) = a.strip_prefix("--frames=") {
            out.frames = v.parse().unwrap_or(-1);
        } else if let Some(v) = a.strip_prefix("--anchor-x=") {
            out.anchor_x = v.parse().unwrap_or(-1);
        } else if let Some(v) = a.strip_prefix("--anchor-y=") {
            out.anchor_y = v.parse().unwrap_or(-1);
        } else if let Some(v) = a.strip_prefix("--update-version=") {
            update_version = Some(v.to_string());
        } else if let Some(v) = a.strip_prefix("--update-sha256=") {
            update_sha256 = Some(v.to_string());
        }
        // --anchor-x/--anchor-y accepted and ignored on Linux (see header).
    }
    if let (Some(v), Some(sha)) = (update_version, update_sha256) {
        if sha.len() == 64 && sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            if let Some(version) = oneshot_common::update::parse_version(&v) {
                out.pending_update = Some(oneshot_common::update::UpdateInfo {
                    version,
                    version_str: format!("{}.{}.{}", version.0, version.1, version.2),
                    sha256: sha.to_ascii_lowercase(),
                });
            }
        }
    }
    out
}

#[derive(Debug, PartialEq)]
pub enum FrameOutcome {
    Ok,
    Occluded,
    Slow,
    DeviceLost,
}

/// A platform backend: window creation, renderer, OS services.
pub trait Backend: Sized + 'static {
    fn window_attributes(&self) -> WindowAttributes;
    fn create_window(
        &mut self,
        event_loop: &ActiveEventLoop,
        attrs: WindowAttributes,
    ) -> Result<Window, String>;
    /// After the window exists: build the renderer, start capture,
    /// show + focus the window.
    fn after_window_created(&mut self, window: &Window) -> Result<(), String>;
    /// Upload the font atlas texture (and set its TextureId).
    fn prepare_renderer(&mut self, fonts: &mut FontAtlas);
    fn services(&mut self, window: &Window) -> PlatformServices;
    /// Top-of-frame platform work (resize, capture, GL current).
    fn begin_frame(&mut self, window: &Window) -> FrameOutcome;
    /// Inside-frame hook after the panel is drawn but before
    /// `ui.render()` (Linux draws its flat backdrop here).
    fn before_render(&mut self, ui: &Ui, glass_rects: &[GlassRect], glass: &GlassStyle);
    fn render(
        &mut self,
        window: &Window,
        draw_data: &DrawData,
        glass_rects: &[GlassRect],
        glass: &GlassStyle,
    ) -> FrameOutcome;
    fn apply_panel_height(&mut self, window: &Window, panel_height: f32);
    /// Side channel for platform event bookkeeping (Linux key-state
    /// tracking fallback). Default: nothing.
    fn on_window_event(&mut self, _event: &WindowEvent) {}
    fn shutdown(&mut self) {}
    fn fatal(msg: &str) {
        eprintln!("oneshot-config: {msg}");
    }
}

struct App<B: Backend> {
    backend: Option<B>,
    args: Args,
    window: Option<Window>,
    context: Option<Context>,
    platform: Option<WinitPlatform>,
    state: Option<ui_config::ConfigUiState>,
    services: Option<PlatformServices>,
    glass_rects: Vec<GlassRect>,
    frames_rendered: i64,
    exit_code: i32,
    should_exit: bool,
    pace_sleep: Option<Duration>,
    started: bool,
}

impl<B: Backend> App<B> {
    fn new(backend: B, args: Args) -> Self {
        App {
            backend: Some(backend),
            args,
            window: None,
            context: None,
            platform: None,
            state: None,
            services: None,
            glass_rects: Vec::new(),
            frames_rendered: 0,
            exit_code: 0,
            should_exit: false,
            pace_sleep: None,
            started: false,
        }
    }

    fn fail(&mut self, event_loop: &ActiveEventLoop, msg: String) {
        B::fatal(&msg);
        self.exit_code = 1;
        event_loop.exit();
    }

    fn render_frame(&mut self) {
        if self.window.is_none() {
            return;
        }
        {
            let window = self.window.as_ref().unwrap();
            if matches!(
                self.backend.as_mut().unwrap().begin_frame(window),
                FrameOutcome::DeviceLost
            ) {
                self.should_exit = true;
                return;
            }
        }

        // Frame preparation (mouse repositioning from ImGui).
        {
            let window = self.window.as_ref().unwrap();
            let platform = self.platform.as_ref().unwrap();
            let io = self.context.as_mut().unwrap().io_mut();
            let _ = platform.prepare_frame(io, window);
        }

        let frame_outcome;
        {
            let ui = self.context.as_mut().unwrap().frame();
            let services = self.services.as_ref().unwrap();
            let state = self.state.as_mut().unwrap();
            draw_config_ui(&ui, state, services, &mut self.glass_rects);
            let glass = state.glass;
            let panel_height = state.panel_height;
            let glass_rects = &self.glass_rects;
            let window = self.window.as_ref().unwrap();
            let backend = self.backend.as_mut().unwrap();
            backend.before_render(&ui, glass_rects, &glass);
            backend.apply_panel_height(window, panel_height);
        }
        let draw_data = self.context.as_mut().unwrap().render();
        let glass = self.state.as_ref().unwrap().glass;
        let glass_rects = &self.glass_rects;
        let window = self.window.as_ref().unwrap();
        frame_outcome = self
            .backend
            .as_mut()
            .unwrap()
            .render(window, draw_data, glass_rects, &glass);

        match frame_outcome {
            FrameOutcome::Ok => self.pace_sleep = None,
            FrameOutcome::Occluded => {
                self.pace_sleep = Some(Duration::from_millis(8));
            }
            FrameOutcome::Slow => {
                self.pace_sleep = Some(Duration::from_millis(16));
            }
            FrameOutcome::DeviceLost => {
                self.should_exit = true;
            }
        }
        self.frames_rendered += 1;
        if self.args.frames > 0 && self.frames_rendered >= self.args.frames {
            self.should_exit = true;
        }
        if self
            .state
            .as_ref()
            .map(|s| s.request_close)
            .unwrap_or(false)
        {
            self.should_exit = true;
        }
    }
}

impl<B: Backend> ApplicationHandler for App<B> {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.started {
            return;
        }
        self.started = true;
        event_loop.set_control_flow(ControlFlow::Poll);

        let attrs = self.backend.as_ref().unwrap().window_attributes();
        let window = match self.backend.as_mut().unwrap().create_window(event_loop, attrs) {
            Ok(w) => w,
            Err(msg) => {
                self.fail(event_loop, msg);
                return;
            }
        };

        // Dear ImGui context. Physical-pixel coordinates everywhere:
        // Locked(1.0) keeps ImGui units == physical pixels (the
        // layout constants are pixel values, as in the C++ build
        // which ran Per-Monitor-V2 DPI aware).
        let mut context = Context::create();
        context.set_ini_filename(None::<std::path::PathBuf>);
        {
            let style_ptr =
                context.style_mut() as *mut imgui::Style as *mut imgui::sys::ImGuiStyle;
            unsafe { imgui::sys::igStyleColorsDark(style_ptr) };
        }
        ui_config::apply_glass_style(context.style_mut());
        let mut platform = WinitPlatform::new(&mut context);
        platform.attach_window(
            context.io_mut(),
            &window,
            HiDpiMode::Locked(1.0),
        );

        if let Err(msg) = self
            .backend
            .as_mut()
            .unwrap()
            .after_window_created(&window)
        {
            self.context = Some(context);
            self.platform = Some(platform);
            self.window = Some(window);
            self.fail(event_loop, msg);
            return;
        }
        self.backend
            .as_mut()
            .unwrap()
            .prepare_renderer(context.fonts());

        // Settings + platform actions for the panel.
        let services = self.backend.as_mut().unwrap().services(&window);
        let mut state = ui_config::ConfigUiState::new();
        state.init_from_settings(config_file::load_settings(&oneshot_common::config_dir()));
        if let Some(info) = self.args.pending_update.clone() {
            state.updater.set_available(info);
        }
        if let Some(copy) = &services.copy_screenshot {
            state.recent.set_copy_fn(copy.clone());
        }
        self.services = Some(services);
        self.state = Some(state);
        self.context = Some(context);
        self.platform = Some(platform);
        self.window = Some(window);
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::CloseRequested => {
                event_loop.exit();
                return;
            }
            WindowEvent::RedrawRequested => {
                self.render_frame();
                if self.should_exit {
                    event_loop.exit();
                }
                return;
            }
            _ => {}
        }
        if let Some(backend) = self.backend.as_mut() {
            backend.on_window_event(&event);
        }
        // Forward the event to ImGui's winit platform glue. It takes
        // the legacy `Event` wrapper; construct it around the event
        // we own.
        let ev = Event::<()>::WindowEvent { window_id, event };
        if let (Some(platform), Some(context), Some(window)) = (
            self.platform.as_mut(),
            self.context.as_mut(),
            self.window.as_ref(),
        ) {
            platform.handle_event(context.io_mut(), window, &ev);
        }
    }

    fn about_to_wait(&mut self, _event_loop: &ActiveEventLoop) {
        if let Some(d) = self.pace_sleep.take() {
            std::thread::sleep(d);
        }
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        // Join the worker before its callbacks die; release the
        // thumbnail textures while the renderer is still alive.
        if let Some(state) = self.state.as_mut() {
            state.recent.stop();
            if let Some(services) = &self.services {
                state.release_recent_textures(services);
            }
        }
        if let Some(backend) = self.backend.as_mut() {
            backend.shutdown();
        }
        self.services = None;
        self.state = None;
        self.platform = None;
        self.context = None;
        self.window = None;
    }
}

fn real_main() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help") {
        #[cfg(windows)]
        windows::attach_parent_console();
        #[cfg(windows)]
        print!(
            "oneshot-config [--anchor-x=N --anchor-y=N] [--frames=N]\n\
             Settings window for oneshot; writes \
             %LOCALAPPDATA%\\oneshot\\config.ini\n\
             and tells a running daemon to reload.\n"
        );
        #[cfg(not(windows))]
        print!(
            "oneshot-config [--frames=N]\n\
             Settings window for oneshot; writes \
             ~/.config/oneshot/config.ini\n\
             and tells a running daemon to reload.\n"
        );
        return 0;
    }
    let parsed = parse_args(args.into_iter());

    #[cfg(windows)]
    {
        windows::init_process();
        return run_with(windows::WindowsBackend::new(parsed.clone()), parsed);
    }
    #[cfg(target_os = "linux")]
    {
        return run_with(linux::LinuxBackend::new(parsed.clone()), parsed);
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        eprintln!("oneshot-config: this platform is not supported yet (Windows and X11/Linux are the initial targets)");
        1
    }
}

fn run_with<B: Backend>(backend: B, args: Args) -> i32 {
    let event_loop = match EventLoop::new() {
        Ok(el) => el,
        Err(e) => {
            #[cfg(target_os = "linux")]
            eprintln!(
                "oneshot-config: failed to create the event loop ({e}) \
                 (no display? oneshot needs an X11 session)"
            );
            #[cfg(windows)]
            windows::fatal_dialog(&format!(
                "oneshot-config: failed to create the event loop ({e})"
            ));
            #[cfg(not(any(windows, target_os = "linux")))]
            eprintln!("oneshot-config: failed to create the event loop ({e})");
            return 1;
        }
    };
    let mut app = App::new(backend, args);
    match event_loop.run_app(&mut app) {
        Ok(()) => app.exit_code,
        Err(e) => {
            eprintln!("oneshot-config: event loop error: {e}");
            1
        }
    }
}

fn main() {
    std::process::exit(real_main());
}
