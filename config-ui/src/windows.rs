//! Windows backend: a borderless Win32 window (via winit) with a
//! D3D11 swapchain that refracts the real desktop behind the glass
//! panel (DXGI Desktop Duplication), plus the hand-written DX11
//! ImGui renderer, OLE drag-out, clipboard, and folder picker.
//!
//! How the "real backdrop" works:
//!   * DXGI Desktop Duplication (`IDXGIOutputDuplication`) captures
//!     the whole output each time the desktop changes. We copy that
//!     frame into a "clean desktop" texture that the background and
//!     glass shaders sample.
//!   * Primary path (Windows 10 2004+):
//!     `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)` makes DWM
//!     exclude our window from duplication frames entirely. The
//!     capture is then always the clean desktop behind us — no
//!     masking, no stale regions, videos behind the glass update
//!     every frame, and capture timing vs. window moves does not
//!     matter. (Side effect: screenshot/capture tools cannot see
//!     this window.)
//!   * Fallback (older Windows): composite the capture masking out
//!     our own window rect (prevents feedback), and periodically
//!     move the window off-screen for one capture to refresh the
//!     masked region.
//!   * Per frame we draw: (1) the clean desktop texture,
//!     window-aligned, so the window appears see-through; (2) one
//!     glass quad per UI panel, sampling the same texture with
//!     blur + edge refraction + dispersion (HLSL port of the SDF
//!     shader in imgui-liquid-glass); (3) ImGui.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Arc;

use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::core::{Interface, HRESULT, PCWSTR};
use windows::Win32::Foundation::{
    DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS,
    DV_E_FORMATETC, E_INVALIDARG, E_NOINTERFACE, E_NOTIMPL, GlobalFree, HANDLE, HGLOBAL,
    HMODULE, HWND,
    OLE_E_ADVISENOTSUPPORTED, POINT, RECT,
};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST, ID3DBlob,
};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, IDataObject, IDataObject_Vtbl, IEnumFORMATETC_Vtbl,
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, DVASPECT_CONTENT,
    FORMATETC, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
};
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Ole::{
    CF_DIB, CF_HDROP, DoDragDrop, DROPEFFECT, DROPEFFECT_COPY, IDropSource,
    IDropSource_Vtbl, OleInitialize, OleUninitialize,
};
use windows::Win32::System::SystemServices::MK_LBUTTON;
use windows::Win32::System::Threading::Sleep;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

// IIDs for the hand-vtabled drag-out objects.
const IID_IUNKNOWN: windows::core::GUID =
    windows::core::GUID::from_u128(0x00000000_0000_0000_c000_000000000046);
const IID_IDATAOBJECT: windows::core::GUID =
    windows::core::GUID::from_u128(0x0000010e_0000_0000_c000_000000000046);
const IID_IENUMFORMATETC: windows::core::GUID =
    windows::core::GUID::from_u128(0x0000010f_0000_0000_c000_000000000046);
const IID_IDROPSOURCE: windows::core::GUID =
    windows::core::GUID::from_u128(0x00000105_0000_0000_c000_000000000046);
// windows 0.62 has no DATA_E_FORMATETC constant; value is the
// documented HRESULT for this code.
const DATA_E_FORMATETC: HRESULT = HRESULT(0x80040065u32 as i32);

use imgui::{DrawCmd, DrawData, FontAtlas, Key, TextureId};

use crate::config_file::{self, Settings};
use oneshot_common::{wide, GlassStyle};
use crate::recent_screenshots::decode_png_file_to_rgba;
use crate::ui_config::{GlassRect, PlatformServices, PANEL_MARGIN};
use crate::{Args, Backend, FrameOutcome};

fn log(msg: &str) {
    use windows::core::PCSTR;
    let mut buf = format!("oneshot-config: {msg}\n");
    buf.push('\0');
    unsafe {
        windows::Win32::System::Diagnostics::Debug::OutputDebugStringA(PCSTR(
            buf.as_ptr(),
        ));
    }
    if let Ok(path) = std::env::var("ONESHOT_CONFIG_LOG") {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
            let _ = writeln!(f, "{msg}");
        }
    }
}

/// Show a fatal-init message box, for use when the
/// window/swapchain cannot be created at all.
pub fn fatal_dialog(message: &str) {
    use windows::core::w;
    let msg_wide = wide(message);
    unsafe {
        let _ = MessageBoxW(None, PCWSTR(msg_wide.as_ptr()), w!("oneshot-config"), MB_ICONERROR);
    }
}

pub fn init_process() {
    unsafe {
        // Physical-pixel coordinates everywhere (client rect ==
        // swapchain size).
        let _ = SetProcessDpiAwarenessContext(
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
        // For the folder picker (IFileDialog); harmless if already inited.
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
}

pub fn attach_parent_console() {
    unsafe {
        let _ = windows::Win32::System::Console::AttachConsole(
            windows::Win32::System::Console::ATTACH_PARENT_PROCESS,
        );
    }
}

// ---------------------------------------------------------------------------
// Shaders (HLSL, compiled at runtime with D3DCompile)

const FULLSCREEN_VS: &str = r"
void main(uint id : SV_VertexID, out float4 pos : SV_Position, out float2 uv : TEXCOORD0) {
    pos = (id == 0) ? float4(-1, -1, 0, 1) : (id == 1) ? float4(3, -1, 0, 1) : float4(-1, 3, 0, 1);
    float2 p = pos.xy;
    uv = float2(p.x * 0.5 + 0.5, 1.0 - (p.y * 0.5 + 0.5));
}
";

// Picks the new desktop frame, except inside our own window rect
// where the previous clean frame is kept (prevents feedback).
const COMPOSITE_PS: &str = r"
Texture2D tCapture : register(t0);
Texture2D tCleanOld : register(t1);
SamplerState s : register(s0);
cbuffer CB : register(b0) { float4 uMaskRectUV; float4 uParams; } // params.x = useMask
float4 main(float4 pos : SV_Position, float2 uv : TEXCOORD0) : SV_Target {
    if (uParams.x > 0.5) {
        float2 mn = uMaskRectUV.xy, mx = uMaskRectUV.xy + uMaskRectUV.zw;
        if (all(uv >= mn) && all(uv <= mx))
            return tCleanOld.Sample(s, uv);
    }
    return tCapture.Sample(s, uv);
}
";

// Sharp see-through background: clean desktop, window-aligned.
const BACKGROUND_PS: &str = r"
Texture2D tClean : register(t0);
SamplerState s : register(s0);
cbuffer CB : register(b0) { float4 uCleanRectUV; float4 uPad; }
float4 main(float4 pos : SV_Position, float2 uv : TEXCOORD0) : SV_Target {
    float2 duv = uCleanRectUV.xy + uv * uCleanRectUV.zw;
    return tClean.Sample(s, duv);
}
";

const GLASS_VS: &str = r"
struct GlassCB {
    float4 rect;        // min.xy max.zw, window pixels (y down)
    float4 radii;       // x = corner radius
    float4 cleanRectUV; // desktop-texture uv of the window's top-left + size
    float4 windowSize;  // xy, pixels
    float4 params1;     // blurLod, refractionHeight, refractionStrength, dispersion
    float4 params2;     // tint rgb, tintAlpha
    float4 params3;     // shadowStrength, highlightStrength, 0, 0
    float4 pad;
};
cbuffer CB : register(b0) { GlassCB g; }
void main(float2 p : POSITION, out float4 pos : SV_Position, out float2 pixel : TEXCOORD0) {
    pixel = p;
    pos = float4(p.x / g.windowSize.x * 2.0 - 1.0,
                 1.0 - p.y / g.windowSize.y * 2.0, 0.0, 1.0);
}
";

// HLSL port of src/ui/widget/effects/glass/shaders/{opengl,vulkan}/liquid_glass.frag
// from SoyBeanMilkx/imgui-liquid-glass: SDF rounded rect, edge
// refraction with circle-map displacement, chromatic dispersion,
// tint, edge highlight, shadow.
const GLASS_PS: &str = r"
struct GlassCB {
    float4 rect;
    float4 radii;
    float4 cleanRectUV;
    float4 windowSize;
    float4 params1;
    float4 params2;
    float4 params3;
    float4 pad;
};
cbuffer CB : register(b0) { GlassCB g; }
Texture2D tClean : register(t0);
SamplerState s : register(s0);

float sdRoundBox(float2 p, float2 b, float r) {
    float2 q = abs(p) - (b - float2(r, r));
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}
float sdAt(float2 p) {
    float2 c = (g.rect.xy + g.rect.zw) * 0.5;
    float2 b = (g.rect.zw - g.rect.xy) * 0.5;
    return sdRoundBox(p - c, b, g.radii.x);
}
float circleMap(float t) { return sqrt(saturate(1.0 - (1.0 - t) * (1.0 - t))); }

float4 main(float4 pos : SV_Position, float2 pixel : TEXCOORD0) : SV_Target {
    float sd = sdAt(pixel);

    // Gradient (outward normal) via finite differences.
    float e = 1.0;
    float gx = sdAt(pixel + float2(e, 0)) - sdAt(pixel - float2(e, 0));
    float gy = sdAt(pixel + float2(0, e)) - sdAt(pixel - float2(0, e));
    float2 grad = normalize(float2(gx, gy) + 1e-5);

    float2 uvScale = g.cleanRectUV.zw / g.windowSize.xy; // uv per pixel
    float2 baseUV = g.cleanRectUV.xy + pixel * uvScale;

    float blurLod = g.params1.x;
    float refrH = max(g.params1.y, 0.001);
    float refrStrength = g.params1.z;
    float dispersion = g.params1.w;

    // Edge refraction: displacement strongest at the rim, zero in the interior.
    float depth = 1.0 - clamp(-sd / refrH, 0.0, 1.0);
    float2 offsetPx = grad * (circleMap(depth) * refrStrength);
    // Chromatic dispersion: spread the displacement per channel.
    float2 dispUV = offsetPx * dispersion * uvScale;
    float2 sharpUV = baseUV + offsetPx * uvScale;
    float3 refracted;
    refracted.r = tClean.SampleLevel(s, sharpUV + dispUV, 0.5).r;
    refracted.g = tClean.SampleLevel(s, sharpUV, 0.5).g;
    refracted.b = tClean.SampleLevel(s, sharpUV - dispUV, 0.5).b;

    float3 blurred = tClean.SampleLevel(s, baseUV, blurLod).rgb;
    // Interior (deep inside) uses the blur; the rim band uses refraction.
    float rimWeight = 1.0 - smoothstep(0.65, 1.0, clamp(-sd / refrH, 0.0, 1.0));
    float3 col = lerp(blurred, refracted, rimWeight);

    // Rim darkening + top-left specular highlight on the edge band.
    col *= 1.0 - 0.16 * exp(-max(-sd, 0.0) / 3.0) * step(0.0, -sd);
    float edgeBand = exp(-abs(sd + 1.5) / 4.0);
    float nd = saturate(dot(grad, normalize(float2(-0.4, -1.0))));
    col += pow(nd, 2.0) * edgeBand * 0.30 * g.params3.y;

    // Tint, then mix with the transparent-drop-shadow outside the shape.
    col = lerp(col, g.params2.rgb, g.params2.w);
    float coverage = smoothstep(0.5, -0.5, sd);
    float shadowA = pow(saturate(1.0 - max(sd, 0.0) / 16.0), 2.0) * 0.20 * g.params3.x;
    float4 shadowCol = float4(0, 0, 0, shadowA);
    return lerp(shadowCol, float4(col, 1.0), coverage);
}
";

// D3D11 create helpers: windows 0.62 takes out-params
// (`Option<*mut Option<T>>`) and returns `Result<()>`, so wrap the
// pattern once here instead of at every call site.
#[allow(unused_unsafe)]
fn dev_create_buffer(
    device: &ID3D11Device,
    desc: &D3D11_BUFFER_DESC,
    init: Option<&D3D11_SUBRESOURCE_DATA>,
) -> Result<ID3D11Buffer, String> {
unsafe {
    let mut out: Option<ID3D11Buffer> = None;
    device
        .CreateBuffer(desc, init.map(|i| i as *const D3D11_SUBRESOURCE_DATA), Some(&mut out))
        .map_err(|e| format!("CreateBuffer: {e}"))?;
    out.ok_or_else(|| "CreateBuffer returned null".to_string())

}}

#[allow(unused_unsafe)]
fn dev_create_texture2d(
    device: &ID3D11Device,
    desc: &D3D11_TEXTURE2D_DESC,
    init: Option<&D3D11_SUBRESOURCE_DATA>,
) -> Result<ID3D11Texture2D, String> {
unsafe {
    let mut out: Option<ID3D11Texture2D> = None;
    device
        .CreateTexture2D(desc, init.map(|i| i as *const D3D11_SUBRESOURCE_DATA), Some(&mut out))
        .map_err(|e| format!("CreateTexture2D: {e}"))?;
    out.ok_or_else(|| "CreateTexture2D returned null".to_string())

}}

#[allow(unused_unsafe)]
fn dev_create_srv(
    device: &ID3D11Device,
    tex: &ID3D11Texture2D,
) -> Result<ID3D11ShaderResourceView, String> {
unsafe {
    let mut out: Option<ID3D11ShaderResourceView> = None;
    device
        .CreateShaderResourceView(tex, None, Some(&mut out))
        .map_err(|e| format!("CreateShaderResourceView: {e}"))?;
    out.ok_or_else(|| "CreateShaderResourceView returned null".to_string())

}}

#[allow(unused_unsafe)]
fn dev_create_rtv(
    device: &ID3D11Device,
    tex: &ID3D11Texture2D,
) -> Result<ID3D11RenderTargetView, String> {
unsafe {
    let mut out: Option<ID3D11RenderTargetView> = None;
    device
        .CreateRenderTargetView(tex, None, Some(&mut out))
        .map_err(|e| format!("CreateRenderTargetView: {e}"))?;
    out.ok_or_else(|| "CreateRenderTargetView returned null".to_string())

}}

#[allow(unused_unsafe)]
fn dev_create_vertex_shader(
    device: &ID3D11Device,
    bytes: &[u8],
) -> Result<ID3D11VertexShader, String> {
unsafe {
    let mut out: Option<ID3D11VertexShader> = None;
    device
        .CreateVertexShader(bytes, None::<&ID3D11ClassLinkage>, Some(&mut out))
        .map_err(|e| format!("CreateVertexShader: {e}"))?;
    out.ok_or_else(|| "CreateVertexShader returned null".to_string())

}}

#[allow(unused_unsafe)]
fn dev_create_pixel_shader(
    device: &ID3D11Device,
    bytes: &[u8],
) -> Result<ID3D11PixelShader, String> {
unsafe {
    let mut out: Option<ID3D11PixelShader> = None;
    device
        .CreatePixelShader(bytes, None::<&ID3D11ClassLinkage>, Some(&mut out))
        .map_err(|e| format!("CreatePixelShader: {e}"))?;
    out.ok_or_else(|| "CreatePixelShader returned null".to_string())

}}

#[allow(unused_unsafe)]
fn dev_create_input_layout(
    device: &ID3D11Device,
    descs: &[D3D11_INPUT_ELEMENT_DESC],
    bytes: &[u8],
) -> Result<ID3D11InputLayout, String> {
unsafe {
    let mut out: Option<ID3D11InputLayout> = None;
    device
        .CreateInputLayout(descs, bytes, Some(&mut out))
        .map_err(|e| format!("CreateInputLayout: {e}"))?;
    out.ok_or_else(|| "CreateInputLayout returned null".to_string())

}}

#[allow(unused_unsafe)]
fn dev_create_blend_state(
    device: &ID3D11Device,
    desc: &D3D11_BLEND_DESC,
) -> Result<ID3D11BlendState, String> {
unsafe {
    let mut out: Option<ID3D11BlendState> = None;
    device
        .CreateBlendState(desc, Some(&mut out))
        .map_err(|e| format!("CreateBlendState: {e}"))?;
    out.ok_or_else(|| "CreateBlendState returned null".to_string())

}}

#[allow(unused_unsafe)]
fn dev_create_sampler_state(
    device: &ID3D11Device,
    desc: &D3D11_SAMPLER_DESC,
) -> Result<ID3D11SamplerState, String> {
unsafe {
    let mut out: Option<ID3D11SamplerState> = None;
    device
        .CreateSamplerState(desc, Some(&mut out))
        .map_err(|e| format!("CreateSamplerState: {e}"))?;
    out.ok_or_else(|| "CreateSamplerState returned null".to_string())

}}

#[allow(unused_unsafe)]
fn dev_create_rasterizer_state(
    device: &ID3D11Device,
    desc: &D3D11_RASTERIZER_DESC,
) -> Result<ID3D11RasterizerState, String> {
unsafe {
    let mut out: Option<ID3D11RasterizerState> = None;
    device
        .CreateRasterizerState(desc, Some(&mut out))
        .map_err(|e| format!("CreateRasterizerState: {e}"))?;
    out.ok_or_else(|| "CreateRasterizerState returned null".to_string())

}}

#[allow(unused_unsafe)]
fn dev_create_depth_stencil_state(
    device: &ID3D11Device,
    desc: &D3D11_DEPTH_STENCIL_DESC,
) -> Result<ID3D11DepthStencilState, String> {
unsafe {
    let mut out: Option<ID3D11DepthStencilState> = None;
    device
        .CreateDepthStencilState(desc, Some(&mut out))
        .map_err(|e| format!("CreateDepthStencilState: {e}"))?;
    out.ok_or_else(|| "CreateDepthStencilState returned null".to_string())

}}

fn compile_shader(src: &str, entry: &str, target: &str) -> Result<ID3DBlob, String> {
    let mut blob: Option<ID3DBlob> = None;
    let mut err: Option<ID3DBlob> = None;
    let entry_c = std::ffi::CString::new(entry).unwrap();
    let target_c = std::ffi::CString::new(target).unwrap();
    let hr = unsafe {
        D3DCompile(
            src.as_ptr() as *const c_void,
            src.len(),
            windows::core::PCSTR::null(),
            None,
            None,
            windows::core::PCSTR(entry_c.as_ptr() as *const u8),
            windows::core::PCSTR(target_c.as_ptr() as *const u8),
            0x0800, // D3DCOMPILE_ENABLE_STRICTNESS
            0,
            &mut blob as *mut Option<ID3DBlob>,
            Some(&mut err as *mut Option<ID3DBlob>),
        )
    };
    match hr {
        Ok(()) => blob.ok_or_else(|| "D3DCompile produced no output".to_string()),
        Err(e) => {
            let detail = err
                .as_ref()
                .map(|b| unsafe {
                    let ptr = b.GetBufferPointer() as *const u8;
                    let len = b.GetBufferSize();
                    String::from_utf8_lossy(std::slice::from_raw_parts(ptr, len)).into_owned()
                })
                .unwrap_or_default();
            Err(format!("shader compile failed ({entry}): {detail} ({e})"))
        }
    }
}

// ---------------------------------------------------------------------------
// DX11 ImGui renderer (port of imgui_impl_dx11)

const IMGUI_VS: &str = r"
cbuffer vertexBuffer : register(b0) { float4x4 ProjectionMatrix; };
struct VS_INPUT {
    float2 pos : POSITION;
    float2 uv : TEXCOORD0;
    float4 col : COLOR0;
};
struct PS_INPUT {
    float4 pos : SV_POSITION;
    float2 uv : TEXCOORD0;
    float4 col : COLOR0;
};
PS_INPUT main(VS_INPUT input) {
    PS_INPUT output;
    output.pos = mul(ProjectionMatrix, float4(input.pos.xy, 0, 1));
    output.uv = input.uv;
    output.col = input.col;
    return output;
}
";

const IMGUI_PS: &str = r"
struct PS_INPUT {
    float4 pos : SV_POSITION;
    float2 uv : TEXCOORD0;
    float4 col : COLOR0;
};
sampler sampler0 : register(s0);
Texture2D texture0 : register(t0);
float4 main(PS_INPUT input) : SV_Target {
    return texture0.Sample(sampler0, input.uv) * input.col;
}
";

struct Dx11Renderer {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    vertex_shader: ID3D11VertexShader,
    pixel_shader: ID3D11PixelShader,
    input_layout: ID3D11InputLayout,
    vertex_buffer: Option<ID3D11Buffer>,
    vertex_buffer_size: usize,
    index_buffer: Option<ID3D11Buffer>,
    index_buffer_size: usize,
    constant_buffer: ID3D11Buffer,
    blend_state: ID3D11BlendState,
    rasterizer_state: ID3D11RasterizerState,
    depth_stencil_state: ID3D11DepthStencilState,
    sampler_state: ID3D11SamplerState,
    textures: HashMap<usize, (ID3D11Texture2D, ID3D11ShaderResourceView)>,
}

impl Dx11Renderer {
    fn new(device: ID3D11Device, context: ID3D11DeviceContext) -> Result<Self, String> {
        let vs_blob = compile_shader(IMGUI_VS, "main", "vs_5_0")?;
        let (vs_ptr, vs_len) =
            unsafe { (vs_blob.GetBufferPointer() as *const u8, vs_blob.GetBufferSize()) };
        let vs_bytes = unsafe { std::slice::from_raw_parts(vs_ptr, vs_len) };
        let vertex_shader = dev_create_vertex_shader(&device, vs_bytes)
            .map_err(|e| format!("CreateVertexShader: {e}"))?;
        let ps_blob = compile_shader(IMGUI_PS, "main", "ps_5_0")?;
        let (ps_ptr, ps_len) =
            unsafe { (ps_blob.GetBufferPointer() as *const u8, ps_blob.GetBufferSize()) };
        let ps_bytes = unsafe { std::slice::from_raw_parts(ps_ptr, ps_len) };
        let pixel_shader = dev_create_pixel_shader(&device, ps_bytes)
            .map_err(|e| format!("CreatePixelShader: {e}"))?;

        let layout_desc = [
            D3D11_INPUT_ELEMENT_DESC {
                SemanticName: windows::core::PCSTR(c"POSITION".as_ptr() as *const u8),
                SemanticIndex: 0,
                Format: DXGI_FORMAT_R32G32_FLOAT,
                InputSlot: 0,
                AlignedByteOffset: 0,
                InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                InstanceDataStepRate: 0,
            },
            D3D11_INPUT_ELEMENT_DESC {
                SemanticName: windows::core::PCSTR(c"TEXCOORD".as_ptr() as *const u8),
                SemanticIndex: 0,
                Format: DXGI_FORMAT_R32G32_FLOAT,
                InputSlot: 0,
                AlignedByteOffset: 8,
                InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                InstanceDataStepRate: 0,
            },
            D3D11_INPUT_ELEMENT_DESC {
                SemanticName: windows::core::PCSTR(c"COLOR".as_ptr() as *const u8),
                SemanticIndex: 0,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                InputSlot: 0,
                AlignedByteOffset: 16,
                InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                InstanceDataStepRate: 0,
            },
        ];
        let input_layout = dev_create_input_layout(&device, &layout_desc, vs_bytes)
            .map_err(|e| format!("CreateInputLayout: {e}"))?;

        let cb_desc = D3D11_BUFFER_DESC {
            ByteWidth: std::mem::size_of::<[[f32; 4]; 4]>() as u32,
            Usage: D3D11_USAGE_DYNAMIC,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
            ..Default::default()
        };
        let constant_buffer = dev_create_buffer(&device, &cb_desc, None)
            .map_err(|e| format!("CreateBuffer(constants): {e}"))?;

        let mut blend_desc = D3D11_BLEND_DESC {
            AlphaToCoverageEnable: false.into(),
            IndependentBlendEnable: false.into(),
            ..Default::default()
        };
        for rt in &mut blend_desc.RenderTarget {
            rt.BlendEnable = true.into();
            rt.SrcBlend = D3D11_BLEND_SRC_ALPHA;
            rt.DestBlend = D3D11_BLEND_INV_SRC_ALPHA;
            rt.BlendOp = D3D11_BLEND_OP_ADD;
            rt.SrcBlendAlpha = D3D11_BLEND_SRC_ALPHA;
            rt.DestBlendAlpha = D3D11_BLEND_INV_SRC_ALPHA;
            rt.BlendOpAlpha = D3D11_BLEND_OP_ADD;
            rt.RenderTargetWriteMask = D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8;
        }
        let blend_state = dev_create_blend_state(&device, &blend_desc)
            .map_err(|e| format!("CreateBlendState: {e}"))?;

        let rast_desc = D3D11_RASTERIZER_DESC {
            FillMode: D3D11_FILL_SOLID,
            CullMode: D3D11_CULL_NONE,
            ScissorEnable: true.into(),
            ..Default::default()
        };
        let rasterizer_state = dev_create_rasterizer_state(&device, &rast_desc)
            .map_err(|e| format!("CreateRasterizerState: {e}"))?;

        let ds_desc = D3D11_DEPTH_STENCIL_DESC {
            DepthEnable: false.into(),
            DepthWriteMask: D3D11_DEPTH_WRITE_MASK_ZERO,
            DepthFunc: D3D11_COMPARISON_ALWAYS,
            StencilEnable: false.into(),
            ..Default::default()
        };
        let depth_stencil_state = dev_create_depth_stencil_state(&device, &ds_desc)
            .map_err(|e| format!("CreateDepthStencilState: {e}"))?;

        let samp_desc = D3D11_SAMPLER_DESC {
            Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
            MipLODBias: 0.0,
            MaxAnisotropy: 1,
            ComparisonFunc: D3D11_COMPARISON_ALWAYS,
            MinLOD: 0.0,
            MaxLOD: f32::MAX,
            ..Default::default()
        };
        let sampler_state = dev_create_sampler_state(&device, &samp_desc)
            .map_err(|e| format!("CreateSamplerState: {e}"))?;

        Ok(Dx11Renderer {
            device,
            context,
            vertex_shader,
            pixel_shader,
            input_layout,
            vertex_buffer: None,
            vertex_buffer_size: 0,
            index_buffer: None,
            index_buffer_size: 0,
            constant_buffer,
            blend_state,
            rasterizer_state,
            depth_stencil_state,
            sampler_state,
            textures: HashMap::new(),
        })
    }

    fn create_font_texture(&mut self, fonts: &mut FontAtlas) {
        let tex = fonts.build_rgba32_texture();
        let (w, h, data) = (tex.width, tex.height, tex.data.to_vec());
        if let Some(id) = self.create_texture_raw(w, h, &data) {
            fonts.tex_id = id;
        }
    }

    fn create_texture_raw(
        &mut self,
        w: u32,
        h: u32,
        rgba: &[u8],
    ) -> Option<TextureId> {
        if w == 0 || h == 0 {
            return None;
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                ..Default::default()
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: rgba.as_ptr() as *const c_void,
            SysMemPitch: w * 4,
            SysMemSlicePitch: 0,
        };
        let texture = dev_create_texture2d(&self.device, &desc, Some(&init)).ok()?;
        let srv = dev_create_srv(&self.device, &texture)
            .ok()?;
        let id = TextureId::from(srv.as_raw() as usize);
        self.textures.insert(id.id(), (texture, srv));
        Some(id)
    }

    fn destroy_texture(&mut self, id: TextureId) {
        self.textures.remove(&id.id());
    }

    fn ensure_buffers(&mut self, vtx_total: usize, idx_total: usize) -> bool {
        if self.vertex_buffer.is_none() || self.vertex_buffer_size < vtx_total {
            let mut size = self.vertex_buffer_size.max(5000);
            while size < vtx_total {
                size *= 3 / 2;
            }
            let desc = D3D11_BUFFER_DESC {
                ByteWidth: (size * std::mem::size_of::<imgui::DrawVert>()) as u32,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_VERTEX_BUFFER.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                ..Default::default()
            };
            match dev_create_buffer(&self.device, &desc, None) {
                Ok(buf) => {
                    self.vertex_buffer = Some(buf);
                    self.vertex_buffer_size = size;
                }
                Err(_) => return false,
            }
        }
        if self.index_buffer.is_none() || self.index_buffer_size < idx_total {
            let mut size = self.index_buffer_size.max(10000);
            while size < idx_total {
                size *= 3 / 2;
            }
            let desc = D3D11_BUFFER_DESC {
                ByteWidth: (size * std::mem::size_of::<imgui::DrawIdx>()) as u32,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_INDEX_BUFFER.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                ..Default::default()
            };
            match dev_create_buffer(&self.device, &desc, None) {
                Ok(buf) => {
                    self.index_buffer = Some(buf);
                    self.index_buffer_size = size;
                }
                Err(_) => return false,
            }
        }
        true
    }

    #[allow(unused_unsafe)]
    fn render(&mut self, draw_data: &DrawData) {
    unsafe {
        if draw_data.total_vtx_count <= 0 || draw_data.total_idx_count <= 0 {
            return;
        }
        if !self.ensure_buffers(
            draw_data.total_vtx_count as usize,
            draw_data.total_idx_count as usize,
        ) {
            return;
        }
        let vb = self.vertex_buffer.as_ref().unwrap().clone();
        let ib = self.index_buffer.as_ref().unwrap().clone();

        // Upload all draw lists contiguously.
        unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            if self
                .context
                .Map(&vb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped as *mut D3D11_MAPPED_SUBRESOURCE))
                .is_err()
            {
                return;
            }
            let dst = mapped.pData as *mut u8;
            let mut vtx_offset_bytes = 0usize;
            for list in draw_data.draw_lists() {
                let buf = list.vtx_buffer();
                std::ptr::copy_nonoverlapping(
                    buf.as_ptr() as *const u8,
                    dst.add(vtx_offset_bytes),
                    std::mem::size_of_val(buf),
                );
                vtx_offset_bytes += std::mem::size_of_val(buf);
            }
            self.context.Unmap(&vb, 0);

            if self
                .context
                .Map(&ib, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped as *mut D3D11_MAPPED_SUBRESOURCE))
                .is_err()
            {
                return;
            }
            let dst = mapped.pData as *mut u8;
            let mut idx_offset_bytes = 0usize;
            for list in draw_data.draw_lists() {
                let buf = list.idx_buffer();
                std::ptr::copy_nonoverlapping(
                    buf.as_ptr() as *const u8,
                    dst.add(idx_offset_bytes),
                    std::mem::size_of_val(buf),
                );
                idx_offset_bytes += std::mem::size_of_val(buf);
            }
            self.context.Unmap(&ib, 0);
        }

        let ctx = &self.context;
        ctx.IASetInputLayout(Some(&self.input_layout));
        let vb_array = [Some(vb.clone())];
        let vb_strides = [std::mem::size_of::<imgui::DrawVert>() as u32];
        let vb_offsets = [0u32];
        ctx.IASetVertexBuffers(
            0,
            1,
            Some(vb_array.as_ptr()),
            Some(vb_strides.as_ptr()),
            Some(vb_offsets.as_ptr()),
        );
        ctx.IASetIndexBuffer(
            Some(&ib),
            if std::mem::size_of::<imgui::DrawIdx>() == 2 {
                DXGI_FORMAT_R16_UINT
            } else {
                DXGI_FORMAT_R32_UINT
            },
            0,
        );
        ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        ctx.VSSetShader(Some(&self.vertex_shader), None::<&[Option<ID3D11ClassInstance>]>);
        ctx.PSSetShader(Some(&self.pixel_shader), None::<&[Option<ID3D11ClassInstance>]>);
        ctx.PSSetSamplers(0, Some(&[Some(self.sampler_state.clone())]));
        ctx.VSSetConstantBuffers(0, Some(&[Some(self.constant_buffer.clone())]));
        ctx.OMSetBlendState(Some(&self.blend_state), None::<&[f32; 4]>, 0xFFFF_FFFF);
        ctx.OMSetDepthStencilState(Some(&self.depth_stencil_state), 0);
        ctx.RSSetState(Some(&self.rasterizer_state));

        // Projection matrix from display size/pos.
        let (l, t) = (draw_data.display_pos[0], draw_data.display_pos[1]);
        let (r, b) = (
            l + draw_data.display_size[0],
            t + draw_data.display_size[1],
        );
        let m: [[f32; 4]; 4] = [
            [2.0 / (r - l), 0.0, 0.0, 0.0],
            [0.0, 2.0 / (t - b), 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [(l + r) / (l - r), (t + b) / (b - t), 0.0, 1.0],
        ];
        unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            if self
                .context
                .Map(&self.constant_buffer, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped as *mut D3D11_MAPPED_SUBRESOURCE))
                .is_ok()
            {
                std::ptr::copy_nonoverlapping(
                    m.as_ptr() as *const u8,
                    mapped.pData as *mut u8,
                    std::mem::size_of::<[[f32; 4]; 4]>(),
                );
                self.context.Unmap(&self.constant_buffer, 0);
            }
        }

        let fb_scale = draw_data.framebuffer_scale;
        let mut global_idx_offset = 0usize;
        let mut global_vtx_offset = 0isize;
        for list in draw_data.draw_lists() {
            for cmd in list.commands() {
                if let DrawCmd::Elements { count, cmd_params } = cmd {
                    let clip = cmd_params.clip_rect;
                    let rect = RECT {
                        left: ((clip[0] - draw_data.display_pos[0]) * fb_scale[0]) as i32,
                        top: ((clip[1] - draw_data.display_pos[1]) * fb_scale[1]) as i32,
                        right: ((clip[2] - draw_data.display_pos[0]) * fb_scale[0]) as i32,
                        bottom: ((clip[3] - draw_data.display_pos[1]) * fb_scale[1]) as i32,
                    };
                    ctx.RSSetScissorRects(Some(&[rect]));
                    let srv = self
                        .textures
                        .get(&cmd_params.texture_id.id())
                        .map(|(_, s)| s.clone());
                    ctx.PSSetShaderResources(0, Some(&[srv]));
                    ctx.DrawIndexed(
                        count as u32,
                        (global_idx_offset + cmd_params.idx_offset) as u32,
                        (global_vtx_offset + cmd_params.vtx_offset as isize) as i32,
                    );
                }
            }
            global_idx_offset += list.idx_buffer().len();
            global_vtx_offset += list.vtx_buffer().len() as isize;
        }
        ctx.PSSetShaderResources(0, Some(&[None]));

    
    }}
}

// ---------------------------------------------------------------------------
// The glass app: D3D11 device, DXGI duplication, glass/background passes.

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct GlassCbData {
    rect: [f32; 4],
    radii: [f32; 4],
    clean_rect_uv: [f32; 4],
    window_size: [f32; 4],
    params1: [f32; 4],
    params2: [f32; 4],
    params3: [f32; 4],
    pad: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SimpleCbData {
    a: [f32; 4],
    b: [f32; 4],
}

struct Pipeline {
    fs_vs: ID3D11VertexShader,
    glass_vs: ID3D11VertexShader,
    composite_ps: ID3D11PixelShader,
    background_ps: ID3D11PixelShader,
    glass_ps: ID3D11PixelShader,
    simple_cb: ID3D11Buffer,
    glass_cb: ID3D11Buffer,
    quad_vb: ID3D11Buffer,
    quad_ib: ID3D11Buffer,
    linear_clamp: ID3D11SamplerState,
    blend_off: ID3D11BlendState,
    blend_on: ID3D11BlendState,
    raster_no_cull: ID3D11RasterizerState,
    glass_layout: ID3D11InputLayout,
}

struct GlassApp {
    hwnd: HWND,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    swap_chain: IDXGISwapChain1,
    back_rtv: Option<ID3D11RenderTargetView>,
    client_w: u32,
    client_h: u32,

    // Desktop capture state
    output1: IDXGIOutput1,
    duplication: Option<IDXGIOutputDuplication>,
    out_left: i32,
    out_top: i32,
    out_w: u32,
    out_h: u32,
    capture_tex: Option<ID3D11Texture2D>,
    capture_srv: Option<ID3D11ShaderResourceView>,
    clean_tex: [Option<ID3D11Texture2D>; 2],
    clean_srv: [Option<ID3D11ShaderResourceView>; 2],
    clean_rtv: [Option<ID3D11RenderTargetView>; 2],
    clean_current: usize,
    textures_ready: bool,
    capture_format: DXGI_FORMAT,
    capture_w: u32,
    capture_h: u32,

    // Pipeline objects
    fs_vs: ID3D11VertexShader,
    glass_vs: ID3D11VertexShader,
    composite_ps: ID3D11PixelShader,
    background_ps: ID3D11PixelShader,
    glass_ps: ID3D11PixelShader,
    simple_cb: ID3D11Buffer,
    glass_cb: ID3D11Buffer,
    quad_vb: ID3D11Buffer,
    quad_ib: ID3D11Buffer,
    linear_clamp: ID3D11SamplerState,
    blend_off: ID3D11BlendState,
    blend_on: ID3D11BlendState,
    raster_no_cull: ID3D11RasterizerState,
    glass_layout: ID3D11InputLayout,

    glass: GlassStyle, // synced from the UI state every frame
    exclude_from_capture: bool,
    allow_capture: bool,

    // Backdrop-luminance sampling (ping-pong staging copies of one
    // mip level of the clean texture).
    sample_staging: [Option<ID3D11Texture2D>; 2],
    sample_ptr: [*const u8; 2],
    sample_active: i32, // slot luminance queries read, or -1
    sample_pending: i32, // slot with a copy in flight, or -1
    sample_pitch: u32,
    sample_w: u32,
    sample_h: u32,
    sample_tick: u32,
    sample_format: DXGI_FORMAT,
    sample_bgra: bool,
    last_hide_refresh: Option<std::time::Instant>,
    /// Last successful desktop-frame composite (watchdog input).
    last_frame_at: Option<std::time::Instant>,
    /// Last forced duplication restart attempt (watchdog throttle).
    last_force_refresh: Option<std::time::Instant>,
    /// Last observed on-screen window rect, to restore position if a
    /// refresh ever strands the window off-screen.
    home_rect: Option<RECT>,
}

// DXGI error codes we branch on.
const DXGI_ERROR_WAIT_TIMEOUT: HRESULT = HRESULT(0x887A0027u32 as i32);
const DXGI_ERROR_ACCESS_LOST: HRESULT = HRESULT(0x887A0026u32 as i32);
const DXGI_ERROR_DEVICE_REMOVED: HRESULT = HRESULT(0x887A0005u32 as i32);
const DXGI_ERROR_DEVICE_RESET: HRESULT = HRESULT(0x887A0007u32 as i32);
const DXGI_STATUS_OCCLUDED: HRESULT = HRESULT(0x087A0001u32 as i32);

/// Wiggle the cursor 1px and back: produces a Desktop Duplication
/// frame even when the desktop itself is static, so a waiting
/// `AcquireNextFrame` can return the current desktop.
fn nudge_cursor() {
    unsafe {
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        let _ = SetCursorPos(p.x + 1, p.y);
        Sleep(10);
        let _ = SetCursorPos(p.x, p.y);
    }
}

impl GlassApp {
    #[allow(unused_unsafe)]
    fn init(
        hwnd: HWND,
        anchor: (i32, i32),
        client_w: u32,
        client_h: u32,
        exclude_from_capture: bool,
        allow_capture: bool,
    ) -> Result<Self, String> {
    unsafe {
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        unsafe {
            D3D11CreateDevice(
                None::<&IDXGIAdapter>,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map_err(|e| format!("D3D11CreateDevice failed ({e})"))?;
        }
        let device = device.unwrap();
        let context = context.unwrap();

        let factory: IDXGIFactory2 =
            CreateDXGIFactory1().map_err(|e| format!("CreateDXGIFactory1 failed ({e})"))?;

        // The output nearest the anchor (tray) point, so the glass
        // samples the right monitor; first enumerated as fallback.
        // With no anchor (-1,-1: standalone launch) pick the primary
        // output (the one containing the desktop origin) instead —
        // nearest-point logic would pick a neighbouring monitor 1px
        // closer to (-1,-1) and sample completely off-texture.
        let no_anchor = anchor.0 < 0 || anchor.1 < 0;
        let mut output: Option<IDXGIOutput> = None;
        {
            let mut first: Option<IDXGIOutput> = None;
            let mut best_dist2: i64 = -1;
            'outer: for ai in 0u32.. {
                let adapter: IDXGIAdapter1 = match factory.EnumAdapters1(ai) {
                    Ok(a) => a,
                    Err(_) => break,
                };
                for oi in 0u32.. {
                    let candidate: IDXGIOutput = match adapter.EnumOutputs(oi) {
                        Ok(o) => o,
                        Err(_) => break,
                    };
                    if first.is_none() {
                        first = Some(candidate.clone());
                    }
                    let desc = candidate.GetDesc().unwrap_or_default();
                    let r = desc.DesktopCoordinates;
                    if no_anchor {
                        if r.left <= 0 && 0 < r.right && r.top <= 0 && 0 < r.bottom {
                            output = Some(candidate);
                            break 'outer;
                        }
                        continue;
                    }
                    let dx = if anchor.0 < r.left {
                        (r.left - anchor.0) as i64
                    } else if anchor.0 >= r.right {
                        (anchor.0 - r.right) as i64
                    } else {
                        0
                    };
                    let dy = if anchor.1 < r.top {
                        (r.top - anchor.1) as i64
                    } else if anchor.1 >= r.bottom {
                        (anchor.1 - r.bottom) as i64
                    } else {
                        0
                    };
                    let dist2 = dx * dx + dy * dy;
                    if best_dist2 < 0 || dist2 < best_dist2 {
                        best_dist2 = dist2;
                        output = Some(candidate);
                    }
                    if dist2 == 0 {
                        break 'outer;
                    }
                }
            }
            if output.is_none() {
                output = first;
            }
        }
        let output = output.ok_or_else(|| "EnumOutputs failed".to_string())?;
        let odesc = output.GetDesc().map_err(|e| format!("GetDesc failed ({e})"))?;
        let (out_left, out_top) = (odesc.DesktopCoordinates.left, odesc.DesktopCoordinates.top);
        let out_w = (odesc.DesktopCoordinates.right - odesc.DesktopCoordinates.left) as u32;
        let out_h = (odesc.DesktopCoordinates.bottom - odesc.DesktopCoordinates.top) as u32;
        let output1: IDXGIOutput1 = output
            .cast()
            .map_err(|e| format!("Query IDXGIOutput1 failed ({e})"))?;

        let sd = DXGI_SWAP_CHAIN_DESC1 {
            Width: client_w.max(1),
            Height: client_h.max(1),
            Format: DXGI_FORMAT_B8G8R8A8_UNORM, // pass-through, no gamma conversion
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                ..Default::default()
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            ..Default::default()
        };
        let swap_chain = factory
            .CreateSwapChainForHwnd(&device, hwnd, &sd, None, None)
            .map_err(|e| format!("CreateSwapChainForHwnd failed ({e})"))?;
        let back_rtv = {
            let back: ID3D11Texture2D = swap_chain
                .GetBuffer(0)
                .map_err(|e| format!("GetBuffer failed ({e})"))?;
            dev_create_rtv(&device, &back)
                .map_err(|e| format!("CreateRenderTargetView failed ({e})"))?
        };
        let pipe = Self::create_pipeline(&device)?;
        let duplication = match output1.DuplicateOutput(&device) {
            Ok(d) => Some(d),
            Err(_) => {
                log("initial DuplicateOutput failed; will retry");
                None
            }
        };
        let mut home_rect = RECT::default();
        let home_rect = if GetWindowRect(hwnd, &mut home_rect).is_ok() && home_rect.left > -1000 {
            Some(home_rect)
        } else {
            None
        };
        Ok(GlassApp {
            hwnd,
            device,
            context,
            swap_chain,
            back_rtv: Some(back_rtv),
            client_w: client_w.max(1),
            client_h: client_h.max(1),
            output1,
            duplication,
            out_left,
            out_top,
            out_w,
            out_h,
            capture_tex: None,
            capture_srv: None,
            clean_tex: [None, None],
            clean_srv: [None, None],
            clean_rtv: [None, None],
            clean_current: 0,
            textures_ready: false,
            capture_format: DXGI_FORMAT_UNKNOWN,
            capture_w: 0,
            capture_h: 0,
            fs_vs: pipe.fs_vs,
            glass_vs: pipe.glass_vs,
            composite_ps: pipe.composite_ps,
            background_ps: pipe.background_ps,
            glass_ps: pipe.glass_ps,
            simple_cb: pipe.simple_cb,
            glass_cb: pipe.glass_cb,
            quad_vb: pipe.quad_vb,
            quad_ib: pipe.quad_ib,
            linear_clamp: pipe.linear_clamp,
            blend_off: pipe.blend_off,
            blend_on: pipe.blend_on,
            raster_no_cull: pipe.raster_no_cull,
            glass_layout: pipe.glass_layout,
            glass: GlassStyle::default(),
            exclude_from_capture,
            allow_capture,
            sample_staging: [None, None],
            sample_ptr: [std::ptr::null(), std::ptr::null()],
            sample_active: -1,
            sample_pending: -1,
            sample_pitch: 0,
            sample_w: 0,
            sample_h: 0,
            sample_tick: 0,
            sample_format: DXGI_FORMAT_UNKNOWN,
            sample_bgra: true,
            last_hide_refresh: None,
            last_frame_at: None,
            last_force_refresh: None,
            home_rect,
        })
    
    }}

    #[allow(unused_unsafe)]
    fn recreate_back_rtv(&self) -> Result<ID3D11RenderTargetView, String> {
    unsafe {
        let back: ID3D11Texture2D = self
            .swap_chain
            .GetBuffer(0)
            .map_err(|e| format!("GetBuffer failed ({e})"))?;
        dev_create_rtv(&self.device, &back)
            .map_err(|e| e.to_string())
    
    }}

    // Copy of the C++ deferred resize: logic applied at the top of
    // the frame (never mid-frame), retrying next frame on failure.
    #[allow(unused_unsafe)]
    fn apply_pending_resize(&mut self, want_w: u32, want_h: u32) -> bool {
    unsafe {
        if want_w == 0 || want_h == 0 || (want_w == self.client_w && want_h == self.client_h) {
            return true;
        }
        self.context.OMSetRenderTargets(None::<&[Option<ID3D11RenderTargetView>]>, None::<&ID3D11DepthStencilView>);
        self.back_rtv = None;
        self.context.Flush();
        match unsafe {
            self.swap_chain
                .ResizeBuffers(0, want_w, want_h, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SWAP_CHAIN_FLAG(0))
        } {
            Ok(()) => {}
            Err(e) => {
                let code = e.code();
                if code == DXGI_ERROR_DEVICE_REMOVED || code == DXGI_ERROR_DEVICE_RESET {
                    log(&format!("swapchain device lost {:#010X}", code.0));
                    return false;
                }
                // Try again next frame; restore the RTV (the buffer
                // kept its old size) so we can keep drawing.
                if let Ok(rtv) = self.recreate_back_rtv() {
                    self.back_rtv = Some(rtv);
                } else {
                    self.back_rtv = None;
                }
                return true;
            }
        }
        match self.recreate_back_rtv() {
            Ok(rtv) => {
                self.back_rtv = Some(rtv);
                self.client_w = want_w;
                self.client_h = want_h;
                true
            }
            Err(_) => {
                log("CreateRenderTargetView after resize failed");
                true // pending stays set (sizes differ): retry next frame
            }
        }
    
    }}

    #[allow(unused_unsafe)]
    fn recreate_duplication(&mut self) -> Result<(), String> {
    unsafe {
        self.duplication = None;
        let dup = self
            .output1
            .DuplicateOutput(&self.device)
            .map_err(|e| e.to_string())?;
        self.duplication = Some(dup);
        Ok(())
    
    }}

    fn create_pipeline(device: &ID3D11Device) -> Result<Pipeline, String> {
        let must = |src: &str, entry: &str, target: &str| -> Result<ID3DBlob, String> {
            compile_shader(src, entry, target)
        };
        let vs = must(FULLSCREEN_VS, "main", "vs_5_0")?;
        let (p, l) = unsafe { (vs.GetBufferPointer() as *const u8, vs.GetBufferSize()) };
        let fs_vs = dev_create_vertex_shader(device, unsafe { std::slice::from_raw_parts(p, l) })
            .map_err(|e| e.to_string())?;
        let vs = must(GLASS_VS, "main", "vs_5_0")?;
        let (p, l) = unsafe { (vs.GetBufferPointer() as *const u8, vs.GetBufferSize()) };
        let glass_vs_bytes = unsafe { std::slice::from_raw_parts(p, l) }.to_vec();
        let glass_vs = dev_create_vertex_shader(device, &glass_vs_bytes)
            .map_err(|e| e.to_string())?;
        let ps = must(COMPOSITE_PS, "main", "ps_5_0")?;
        let (p, l) = unsafe { (ps.GetBufferPointer() as *const u8, ps.GetBufferSize()) };
        let composite_ps = dev_create_pixel_shader(device, unsafe { std::slice::from_raw_parts(p, l) })
            .map_err(|e| e.to_string())?;
        let ps = must(BACKGROUND_PS, "main", "ps_5_0")?;
        let (p, l) = unsafe { (ps.GetBufferPointer() as *const u8, ps.GetBufferSize()) };
        let background_ps = dev_create_pixel_shader(device, unsafe { std::slice::from_raw_parts(p, l) })
            .map_err(|e| e.to_string())?;
        let ps = must(GLASS_PS, "main", "ps_5_0")?;
        let (p, l) = unsafe { (ps.GetBufferPointer() as *const u8, ps.GetBufferSize()) };
        let glass_ps = dev_create_pixel_shader(device, unsafe { std::slice::from_raw_parts(p, l) })
            .map_err(|e| e.to_string())?;

        let cb_desc = |byte_width: u32| D3D11_BUFFER_DESC {
            ByteWidth: byte_width,
            Usage: D3D11_USAGE_DYNAMIC,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
            ..Default::default()
        };
        let simple_cb = dev_create_buffer(
            device,
            &cb_desc(std::mem::size_of::<SimpleCbData>() as u32),
            None,
        )
        .map_err(|e| e.to_string())?;
        let glass_cb = dev_create_buffer(
            device,
            &cb_desc(std::mem::size_of::<GlassCbData>() as u32),
            None,
        )
        .map_err(|e| e.to_string())?;

        let vbd = D3D11_BUFFER_DESC {
            ByteWidth: (std::mem::size_of::<[f32; 2]>() * 4) as u32,
            Usage: D3D11_USAGE_DYNAMIC,
            BindFlags: D3D11_BIND_VERTEX_BUFFER.0 as u32,
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
            ..Default::default()
        };
        let quad_vb = dev_create_buffer(device, &vbd, None)
            .map_err(|e| e.to_string())?;

        let idx: [u32; 6] = [0, 1, 2, 0, 2, 3];
        let idata = D3D11_SUBRESOURCE_DATA {
            pSysMem: idx.as_ptr() as *const c_void,
            SysMemPitch: 0,
            SysMemSlicePitch: 0,
        };
        let ibd = D3D11_BUFFER_DESC {
            ByteWidth: std::mem::size_of::<[u32; 6]>() as u32,
            BindFlags: D3D11_BIND_INDEX_BUFFER.0 as u32,
            ..Default::default()
        };
        let quad_ib = dev_create_buffer(device, &ibd, Some(&idata))
            .map_err(|e| e.to_string())?;

        let layout = [D3D11_INPUT_ELEMENT_DESC {
            SemanticName: windows::core::PCSTR(c"POSITION".as_ptr() as *const u8),
            SemanticIndex: 0,
            Format: DXGI_FORMAT_R32G32_FLOAT,
            InputSlot: 0,
            AlignedByteOffset: 0,
            InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
            InstanceDataStepRate: 0,
        }];
        let glass_layout = dev_create_input_layout(device, &layout, &glass_vs_bytes)
            .map_err(|e| e.to_string())?;

        let sam = D3D11_SAMPLER_DESC {
            Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
            MaxLOD: f32::MAX,
            ..Default::default()
        };
        let linear_clamp = dev_create_sampler_state(device, &sam)
            .map_err(|e| e.to_string())?;

        let mut blend = D3D11_BLEND_DESC {
            IndependentBlendEnable: false.into(),
            ..Default::default()
        };
        for rt in &mut blend.RenderTarget {
            rt.BlendEnable = false.into();
            rt.RenderTargetWriteMask = D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8;
        }
        let blend_off = dev_create_blend_state(device, &blend)
            .map_err(|e| e.to_string())?;
        for rt in &mut blend.RenderTarget {
            rt.BlendEnable = true.into();
            rt.SrcBlend = D3D11_BLEND_SRC_ALPHA;
            rt.DestBlend = D3D11_BLEND_INV_SRC_ALPHA;
            rt.BlendOp = D3D11_BLEND_OP_ADD;
            rt.SrcBlendAlpha = D3D11_BLEND_SRC_ALPHA;
            rt.DestBlendAlpha = D3D11_BLEND_INV_SRC_ALPHA;
            rt.BlendOpAlpha = D3D11_BLEND_OP_ADD;
        }
        let blend_on = dev_create_blend_state(device, &blend)
            .map_err(|e| e.to_string())?;

        let rast = D3D11_RASTERIZER_DESC {
            CullMode: D3D11_CULL_NONE,
            FillMode: D3D11_FILL_SOLID,
            ..Default::default()
        };
        let raster_no_cull = dev_create_rasterizer_state(device, &rast)
            .map_err(|e| e.to_string())?;
        Ok(Pipeline { fs_vs, glass_vs, composite_ps, background_ps, glass_ps, simple_cb, glass_cb, quad_vb, quad_ib, linear_clamp, blend_off, blend_on, raster_no_cull, glass_layout })
    }

    // Window rect (screen coords) as uv offset+size inside the
    // output texture.
    #[allow(unused_unsafe)]
    fn window_uv_rect(&self, whole_window: bool) -> [f32; 4] {
    unsafe {
        unsafe {
            let r: RECT = if whole_window {
                let mut rect = RECT::default();
                let _ = GetWindowRect(self.hwnd, &mut rect);
                rect
            } else {
                let mut rect = RECT::default();
                let _ = GetClientRect(self.hwnd, &mut rect);
                let mut pt = POINT {
                    x: rect.left,
                    y: rect.top,
                };
                let _ = ClientToScreen(self.hwnd, &mut pt);
                let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
                RECT {
                    left: pt.x,
                    top: pt.y,
                    right: pt.x + w,
                    bottom: pt.y + h,
                }
            };
            [
                (r.left - self.out_left) as f32 / self.out_w as f32,
                (r.top - self.out_top) as f32 / self.out_h as f32,
                (r.right - r.left) as f32 / self.out_w as f32,
                (r.bottom - r.top) as f32 / self.out_h as f32,
            ]
        }
    
    }}

    #[allow(unused_unsafe)]
    fn ensure_capture_textures(&mut self, desc: &D3D11_TEXTURE2D_DESC) -> bool {
    unsafe {
        if self.textures_ready
            && desc.Width == self.capture_w
            && desc.Height == self.capture_h
            && desc.Format == self.capture_format
        {
            return true;
        }
        self.capture_tex = None;
        self.capture_srv = None;
        for i in 0..2 {
            self.clean_tex[i] = None;
            self.clean_srv[i] = None;
            self.clean_rtv[i] = None;
        }
        self.textures_ready = false;

        let mut td = *desc;
        td.BindFlags = D3D11_BIND_SHADER_RESOURCE.0 as u32;
        td.Usage = D3D11_USAGE_DEFAULT;
        td.CPUAccessFlags = 0;
        td.MipLevels = 1;
        td.MiscFlags = 0;
        td.ArraySize = 1;
        td.SampleDesc.Count = 1;
        td.SampleDesc.Quality = 0;
        let capture = match dev_create_texture2d(&self.device, &td, None) {
            Ok(t) => t,
            Err(_) => return false,
        };
        let capture_srv = match dev_create_srv(&self.device, &capture) {
            Ok(s) => s,
            Err(_) => return false,
        };
        self.capture_tex = Some(capture);
        self.capture_srv = Some(capture_srv);

        td.BindFlags = D3D11_BIND_SHADER_RESOURCE.0 as u32 | D3D11_BIND_RENDER_TARGET.0 as u32;
        td.MiscFlags = D3D11_RESOURCE_MISC_GENERATE_MIPS.0 as u32;
        td.MipLevels = 0; // full chain, for the blur-by-mip sampling
        for i in 0..2 {
            let tex = match dev_create_texture2d(&self.device, &td, None) {
                Ok(t) => t,
                Err(_) => return false,
            };
            let srv = match dev_create_srv(&self.device, &tex) {
                Ok(s) => s,
                Err(_) => return false,
            };
            let rtv = match dev_create_rtv(&self.device, &tex) {
                Ok(s) => s,
                Err(_) => return false,
            };
            self.clean_tex[i] = Some(tex);
            self.clean_srv[i] = Some(srv);
            self.clean_rtv[i] = Some(rtv);
        }
        self.capture_w = desc.Width;
        self.capture_h = desc.Height;
        self.capture_format = desc.Format;
        self.clean_current = 0;
        self.textures_ready = true;
        log(&format!(
            "capture textures {}x{} fmt={:?}",
            self.capture_w, self.capture_h, desc.Format
        ));
        true
    
    }}

    fn write_cb<T: Copy>(&self, buf: &ID3D11Buffer, data: &T) {
        unsafe {
            let mut ms = D3D11_MAPPED_SUBRESOURCE::default();
            if self
                .context
                .Map(buf, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut ms as *mut D3D11_MAPPED_SUBRESOURCE))
                .is_ok()
            {
                std::ptr::copy_nonoverlapping(
                    data as *const T as *const u8,
                    ms.pData as *mut u8,
                    std::mem::size_of::<T>(),
                );
                self.context.Unmap(buf, 0);
            }
        }
    }

    #[allow(unused_unsafe)]
    fn composite_captured(&mut self, masked: bool) {
    unsafe {
        let old_idx = self.clean_current;
        let new_idx = 1 - old_idx;
        let cb = SimpleCbData {
            a: self.window_uv_rect(true),
            b: [if masked { 1.0 } else { 0.0 }, 0.0, 0.0, 0.0],
        };

        let vp = D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: self.out_w as f32,
            Height: self.out_h as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        self.context.RSSetViewports(Some(&[vp]));
        let rtv = self.clean_rtv[new_idx].clone();
        self.context.OMSetRenderTargets(Some(&[rtv]), None::<&ID3D11DepthStencilView>);
        self.context.OMSetBlendState(Some(&self.blend_off), None::<&[f32; 4]>, 0xFFFF_FFFF);
        self.context.RSSetState(Some(&self.raster_no_cull));
        self.context.VSSetShader(Some(&self.fs_vs), None::<&[Option<ID3D11ClassInstance>]>);
        self.context.PSSetShader(Some(&self.composite_ps), None::<&[Option<ID3D11ClassInstance>]>);
        let srvs: [Option<ID3D11ShaderResourceView>; 2] = [
            self.capture_srv.clone(),
            self.clean_srv[old_idx].clone(),
        ];
        self.context.PSSetShaderResources(0, Some(&srvs[..]));
        self.context.PSSetSamplers(0, Some(&[Some(self.linear_clamp.clone())]));
        self.write_cb(&self.simple_cb, &cb);
        self.context
            .PSSetConstantBuffers(0, Some(&[Some(self.simple_cb.clone())]));
        self.context.Draw(3, 0);
        self.context.OMSetRenderTargets(None::<&[Option<ID3D11RenderTargetView>]>, None::<&ID3D11DepthStencilView>);
        self.context.PSSetShaderResources(0, Some(&[None, None]));
        if let Some(srv) = &self.clean_srv[new_idx] {
            self.context.GenerateMips(srv);
        }
        self.clean_current = new_idx;
    
    }}

    // Returns true if a new desktop frame was consumed.
    #[allow(unused_unsafe)]
    fn acquire_and_composite(&mut self, timeout_ms: u32, masked: bool) -> bool {
    unsafe {
        if self.duplication.is_none() && self.recreate_duplication().is_err() {
            return false;
        }
        let dup = self.duplication.clone().unwrap();
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        let hr = unsafe { dup.AcquireNextFrame(timeout_ms, &mut info, &mut resource) };
        match hr {
            Ok(()) => {}
            Err(e) => {
                let code = e.code();
                if code == DXGI_ERROR_WAIT_TIMEOUT {
                    return false; // desktop static
                }
                if code == DXGI_ERROR_ACCESS_LOST {
                    log("duplication ACCESS_LOST, recreating");
                    let _ = self.recreate_duplication();
                    return false;
                }
                log(&format!("AcquireNextFrame failed {:#010X}", code.0));
                return false;
            }
        }
        let mut composited = false;
        if let Some(res) = resource {
            if let Ok(frame_tex) = res.cast::<ID3D11Texture2D>() {
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                unsafe { frame_tex.GetDesc(&mut desc) };
                if self.ensure_capture_textures(&desc) {
                    if let Some(cap) = &self.capture_tex {
                        self.context.CopyResource(cap, &frame_tex);
                    }
                    self.composite_captured(masked);
                    composited = true;
                }
            }
        }
        let _ = dup.ReleaseFrame();
        if composited {
            self.last_frame_at = Some(std::time::Instant::now());
        }
        composited
    
    }}

    #[allow(unused_unsafe)]
    fn seed_clean_desktop(&mut self) {
    unsafe {
        // Window is still hidden here. Desktop Duplication only
        // delivers a frame when something on the desktop changes,
        // so nudge the cursor to force one if the first waits time
        // out. With WDA_EXCLUDEFROMCAPTURE the window is invisible
        // to capture anyway, so no hiding/masking tricks are needed.
        // The first frame after DuplicateOutput can be a stale or
        // black initial frame; consume and discard it so the seed
        // composite below uses a settled frame.
        let _ = self.acquire_and_composite(120, false);
        for _ in 0..12 {
            if self.acquire_and_composite(120, false) {
                log(&format!(
                    "clean desktop seeded (excludeFromCapture={})",
                    self.exclude_from_capture as i32
                ));
                return;
            }
            nudge_cursor();
        }
        log("WARNING: could not seed clean desktop capture");
    
    }}

    // Fallback path only (no WDA_EXCLUDEFROMCAPTURE): move the
    // window off-screen just long enough to capture one frame of
    // the desktop behind it, then move it back — all before the
    // next Present. Dispatch pending messages for a while targeted
    // at our own window (winit owns the loop; pumping other windows'
    // messages here could steal winit's internal wakeups).
    #[allow(unused_unsafe)]
    fn pump_messages_for(&self, ms: u32) {
    unsafe {
        let end = std::time::Instant::now() + std::time::Duration::from_millis(ms as u64);
        while std::time::Instant::now() < end {
            unsafe {
                let mut m = windows::Win32::UI::WindowsAndMessaging::MSG::default();
                while PeekMessageW(&mut m, Some(self.hwnd), 0, 0, PM_REMOVE).as_bool() {
                    if m.message == WM_QUIT {
                        PostQuitMessage(m.wParam.0 as i32);
                        return;
                    }
                    let _ = TranslateMessage(&m);
                    DispatchMessageW(&m);
                }
            }
            Sleep(1);
        }
    
    }}

    #[allow(unused_unsafe)]
    fn hide_refresh_capture(&mut self) {
    unsafe {
        // Self-heal a previously stranded off-screen window first
        // (a failed move-back below plus height-driven repositioning
        // in apply_panel_height can otherwise strand it there: the
        // toggle path below never restores position on success).
        let mut cur = RECT::default();
        if GetWindowRect(self.hwnd, &mut cur).is_ok() {
            if cur.left <= -1000 {
                if let Some(home) = self.home_rect {
                    let _ = SetWindowPos(
                        self.hwnd,
                        None,
                        home.left,
                        home.top,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                    self.pump_messages_for(10);
                }
            } else {
                self.home_rect = Some(cur);
            }
        }
        // Preferred refresh (fallback mode, incl. capturable windows):
        // briefly exclude this window from capture, take one clean
        // frame, then restore capturability. The window never leaves
        // the screen; it's only invisible to capture for the instant.
        if !self.exclude_from_capture
            && SetWindowDisplayAffinity(self.hwnd, WINDOW_DISPLAY_AFFINITY(0x11)).is_ok()
        {
            let mut got = self.acquire_and_composite(120, false);
            if !got {
                nudge_cursor();
                got = self.acquire_and_composite(120, false);
            }
            let _ = SetWindowDisplayAffinity(self.hwnd, WINDOW_DISPLAY_AFFINITY(0));
            if got {
                return;
            }
            // Exclusion didn't yield a frame; fall through to the
            // off-screen move below.
        }
        // Fallback refresh: move off-screen rather than hide — a
        // window outside the output rect cannot be captured.
        let mut wr = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.hwnd, &mut wr);
            let _ = SetWindowPos(
                self.hwnd,
                None,
                -10000,
                -10000,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        self.pump_messages_for(30); // let the move take effect in DWM
        // The first frame after hiding may still be a stale one
        // composed before the hide (it contains our window).
        let _got1 = self.acquire_and_composite(50, false);
        let got2 = self.acquire_and_composite(50, false);
        if !got2 {
            nudge_cursor();
            self.acquire_and_composite(50, false);
        }
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                None,
                wr.left,
                wr.top,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        self.pump_messages_for(10);
    
    }}

    #[allow(unused_unsafe)]
    fn draw_background(&self) {
    unsafe {
        if !self.textures_ready || self.back_rtv.is_none() {
            if let Some(rtv) = &self.back_rtv {
                let clear = [0.05f32, 0.05, 0.08, 1.0];
                self.context.ClearRenderTargetView(rtv, &clear);
            }
            return;
        }
        let cb = SimpleCbData {
            a: self.window_uv_rect(false),
            b: [0.0; 4],
        };
        let vp = D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: self.client_w as f32,
            Height: self.client_h as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        self.context.RSSetViewports(Some(&[vp]));
        self.context.OMSetRenderTargets(Some(std::slice::from_ref(&self.back_rtv)), None::<&ID3D11DepthStencilView>);
        self.context.OMSetBlendState(Some(&self.blend_off), None::<&[f32; 4]>, 0xFFFF_FFFF);
        self.context.RSSetState(Some(&self.raster_no_cull));
        self.context.VSSetShader(Some(&self.fs_vs), None::<&[Option<ID3D11ClassInstance>]>);
        self.context.PSSetShader(Some(&self.background_ps), None::<&[Option<ID3D11ClassInstance>]>);
        self.context
            .PSSetShaderResources(0, Some(&[self.clean_srv[self.clean_current].clone()]));
        self.context.PSSetSamplers(0, Some(&[Some(self.linear_clamp.clone())]));
        self.write_cb(&self.simple_cb, &cb);
        self.context
            .PSSetConstantBuffers(0, Some(&[Some(self.simple_cb.clone())]));
        self.context.Draw(3, 0);
        self.context.PSSetShaderResources(0, Some(&[None::<ID3D11ShaderResourceView>]));
    
    }}

    #[allow(unused_unsafe)]
    fn draw_glass(&self, rects: &[GlassRect]) {
    unsafe {
        if !self.textures_ready || rects.is_empty() {
            return;
        }
        self.context.OMSetBlendState(Some(&self.blend_on), None::<&[f32; 4]>, 0xFFFF_FFFF);
        self.context.VSSetShader(Some(&self.glass_vs), None::<&[Option<ID3D11ClassInstance>]>);
        self.context.PSSetShader(Some(&self.glass_ps), None::<&[Option<ID3D11ClassInstance>]>);
        self.context.IASetInputLayout(Some(&self.glass_layout));
        self.context
            .IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        self.context
            .IASetIndexBuffer(Some(&self.quad_ib), DXGI_FORMAT_R32_UINT, 0);
        self.context
            .PSSetShaderResources(0, Some(&[self.clean_srv[self.clean_current].clone()]));
        self.context.PSSetSamplers(0, Some(&[Some(self.linear_clamp.clone())]));
        self.context.VSSetConstantBuffers(0, Some(&[Some(self.glass_cb.clone())]));
        self.context.PSSetConstantBuffers(0, Some(&[Some(self.glass_cb.clone())]));

        let blur_lod = if self.glass.blur_radius_px <= 1.0 {
            0.0
        } else {
            self.glass.blur_radius_px.log2().clamp(0.0, 7.5)
        };
        let refr_height = (self.glass.refraction_px * 1.8).max(8.0);
        let client_uv = self.window_uv_rect(false);
        let margin = PANEL_MARGIN;

        for r in rects {
            let cb = GlassCbData {
                rect: [r.min[0], r.min[1], r.min[0] + r.size[0], r.min[1] + r.size[1]],
                radii: [r.radius, 0.0, 0.0, 0.0],
                clean_rect_uv: client_uv,
                window_size: [self.client_w as f32, self.client_h as f32, 0.0, 0.0],
                params1: [
                    blur_lod,
                    refr_height,
                    self.glass.refraction_px,
                    self.glass.dispersion,
                ],
                params2: [1.0, 1.0, 1.0, self.glass.tint_alpha],
                params3: [1.0, 1.0, 0.0, 0.0], // shadow, highlight
                ..Default::default()
            };

            let verts: [[f32; 2]; 4] = [
                [r.min[0] - margin, r.min[1] - margin],
                [r.min[0] + r.size[0] + margin, r.min[1] - margin],
                [r.min[0] + r.size[0] + margin, r.min[1] + r.size[1] + margin],
                [r.min[0] - margin, r.min[1] + r.size[1] + margin],
            ];
            unsafe {
                let mut ms = D3D11_MAPPED_SUBRESOURCE::default();
                if self
                    .context
                    .Map(&self.quad_vb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut ms as *mut D3D11_MAPPED_SUBRESOURCE))
                    .is_ok()
                {
                    std::ptr::copy_nonoverlapping(
                        verts.as_ptr() as *const u8,
                        ms.pData as *mut u8,
                        std::mem::size_of::<[[f32; 2]; 4]>(),
                    );
                    self.context.Unmap(&self.quad_vb, 0);
                }
            }
            self.write_cb(&self.glass_cb, &cb);
            let vb_array = [Some(self.quad_vb.clone())];
            let vb_strides = [std::mem::size_of::<[f32; 2]>() as u32];
            let vb_offsets = [0u32];
            self.context.IASetVertexBuffers(
                0,
                1,
                Some(vb_array.as_ptr()),
                Some(vb_strides.as_ptr()),
                Some(vb_offsets.as_ptr()),
            );
            self.context.DrawIndexed(6, 0, 0);
        }
        self.context.PSSetShaderResources(0, Some(&[None::<ID3D11ShaderResourceView>]));
    
    }}

    #[allow(unused_unsafe)]
    fn present(&self) -> FrameOutcome {
    unsafe {
        // DO_NOT_WAIT matters: a plain Present(1) can block
        // indefinitely while the window is fully occluded (e.g. the
        // daemon's capture overlay covering us), freezing the loop —
        // and with it hotkey capture polling — until the covering
        // window goes away, by which time the keys were pressed and
        // released unseen.
        fn present_raw(chain: &IDXGISwapChain1, sync: u32, flags: DXGI_PRESENT) -> HRESULT {
            unsafe {
                let vtbl = Interface::vtable(chain);
                (vtbl.base__.Present)(Interface::as_raw(chain), sync, flags)
            }
        }
        let mut hr = present_raw(&self.swap_chain, 1, DXGI_PRESENT_DO_NOT_WAIT);
        // DXGI_ERROR_WOULD_EXCEED_MAX_LATENCY is the only transient
        // failure expected here: retry the same rendered frame
        // until the next vsync instead of dropping it. This also
        // bounds how far the loop can run ahead of the GPU.
        for _attempt in 0..20 {
            if hr.is_ok() {
                break;
            }
            if hr == DXGI_ERROR_DEVICE_REMOVED || hr == DXGI_ERROR_DEVICE_RESET {
                break;
            }
            Sleep(1);
            hr = present_raw(&self.swap_chain, 1, DXGI_PRESENT_DO_NOT_WAIT);
        }
        if hr == DXGI_STATUS_OCCLUDED {
            FrameOutcome::Occluded
        } else if hr.is_err() {
            if hr == DXGI_ERROR_DEVICE_REMOVED || hr == DXGI_ERROR_DEVICE_RESET {
                log(&format!("swapchain device lost {:#010X}", hr.0));
                FrameOutcome::DeviceLost
            } else {
                FrameOutcome::Slow
            }
        } else {
            FrameOutcome::Ok
        }
    
    }}

    // Keep a mapped mip-level copy of the clean desktop available
    // for backdrop_luminance(). Copies are submitted into the idle
    // slot and mapped (DO_NOT_WAIT) on a later call — once the GPU
    // has had a frame to reach them — while the previous slot stays
    // readable.
    #[allow(unused_unsafe)]
    fn begin_backdrop_sample(&mut self) -> bool {
    unsafe {
        let have_sample = |app: &GlassApp| {
            app.sample_active >= 0 && !app.sample_ptr[app.sample_active as usize].is_null()
        };

        // Finish a copy submitted on an earlier frame, if it landed.
        if self.sample_pending >= 0 {
            let pending = self.sample_pending as usize;
            let staging = self.sample_staging[pending].clone().unwrap();
            let mut ms = D3D11_MAPPED_SUBRESOURCE::default();
            let map_hr = unsafe {
                self.context
                    .Map(&staging, 0, D3D11_MAP_READ, D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32, Some(&mut ms as *mut D3D11_MAPPED_SUBRESOURCE))
            };
            if map_hr.is_ok() {
                if self.sample_active >= 0
                    && self.sample_active != self.sample_pending
                    && !self.sample_ptr[self.sample_active as usize].is_null()
                {
                    let old = self.sample_staging[self.sample_active as usize]
                        .clone()
                        .unwrap();
                    self.context.Unmap(&old, 0);
                    self.sample_ptr[self.sample_active as usize] = std::ptr::null();
                }
                self.sample_ptr[pending] = ms.pData as *const u8;
                self.sample_pitch = ms.RowPitch;
                self.sample_active = self.sample_pending;
                self.sample_pending = -1;
                self.sample_tick = 0;
            }
            // Still in flight: keep reading the previous sample.
            return have_sample(self);
        }

        if have_sample(self) {
            self.sample_tick += 1;
            if self.sample_tick % 3 != 0 {
                return true; // reuse mapped sample
            }
        }
        if !self.textures_ready {
            return have_sample(self);
        }
        let Some(src) = self.clean_tex[self.clean_current].clone() else {
            return have_sample(self);
        };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { src.GetDesc(&mut desc) };
        if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM
            && desc.Format != DXGI_FORMAT_R8G8B8A8_UNORM
        {
            return have_sample(self);
        }
        let mut level = if desc.Width > 3000 { 5 } else { 4 };
        if desc.MipLevels == 0 {
            return have_sample(self);
        }
        if level >= desc.MipLevels {
            level = desc.MipLevels - 1;
        }
        let mw = (desc.Width >> level).max(1);
        let mh = (desc.Height >> level).max(1);

        if self.sample_w != mw || self.sample_h != mh || self.sample_format != desc.Format {
            // Size/format changed (or first sample): recreate both
            // slots so the shared dims always match the active slot.
            for i in 0..2 {
                if !self.sample_ptr[i].is_null() {
                    if let Some(s) = &self.sample_staging[i] {
                        self.context.Unmap(s, 0);
                    }
                    self.sample_ptr[i] = std::ptr::null();
                }
                self.sample_staging[i] = None;
            }
            self.sample_active = -1;
            self.sample_pending = -1;
            self.sample_w = mw;
            self.sample_h = mh;
            self.sample_format = desc.Format;
            self.sample_bgra = desc.Format == DXGI_FORMAT_B8G8R8A8_UNORM;
        }
        let target = if self.sample_active == 0 { 1 } else { 0 };
        if self.sample_staging[target].is_none() {
            let sd = D3D11_TEXTURE2D_DESC {
                Width: mw,
                Height: mh,
                MipLevels: 1,
                ArraySize: 1,
                Format: desc.Format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    ..Default::default()
                },
                Usage: D3D11_USAGE_STAGING,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                ..Default::default()
            };
            match dev_create_texture2d(&self.device, &sd, None) {
                Ok(t) => self.sample_staging[target] = Some(t),
                Err(_) => return have_sample(self),
            }
        }
        if !self.sample_ptr[target].is_null() {
            // idle slot still mapped from before
            if let Some(s) = &self.sample_staging[target] {
                self.context.Unmap(s, 0);
            }
            self.sample_ptr[target] = std::ptr::null();
        }
        let dst = self.sample_staging[target].clone().unwrap();
        let bx = D3D11_BOX {
            left: 0,
            top: 0,
            front: 0,
            right: mw,
            bottom: mh,
            back: 1,
        };
        self.context.CopySubresourceRegion(&dst, 0, 0, 0, 0, &src, level, Some(&bx));
        self.sample_pending = target as i32; // mapped on a later call, not this one
        have_sample(self)
    
    }}

    #[allow(unused_unsafe)]
    fn end_backdrop_sample(&mut self) {
    unsafe {
        for i in 0..2 {
            if !self.sample_ptr[i].is_null() {
                if let Some(s) = &self.sample_staging[i] {
                    self.context.Unmap(s, 0);
                }
                self.sample_ptr[i] = std::ptr::null();
            }
        }
        self.sample_active = -1;
        self.sample_pending = -1;
    
    }}

    // Mean sRGB luminance (0..1) of the clean desktop behind a rect
    // in client pixels. Texel counts at mip 4/5 are small, so
    // scanning the rect on the CPU is cheap.
    #[allow(unused_unsafe)]
    fn backdrop_luminance(&self, min: [f32; 2], size: [f32; 2]) -> f32 {
    unsafe {
        if self.sample_active < 0
            || self.sample_ptr[self.sample_active as usize].is_null()
            || self.sample_w == 0
            || self.client_w == 0
            || self.client_h == 0
        {
            return 0.0;
        }
        let base = self.sample_ptr[self.sample_active as usize];
        let cuv = self.window_uv_rect(false);
        let texel_x = |cx: f32| -> i32 {
            let u = cuv[0] + (cx / self.client_w as f32) * cuv[2];
            (u * self.sample_w as f32).floor() as i32
        };
        let texel_y = |cy: f32| -> i32 {
            let v = cuv[1] + (cy / self.client_h as f32) * cuv[3];
            (v * self.sample_h as f32).floor() as i32
        };
        let max_x = self.sample_w as i32 - 1;
        let max_y = self.sample_h as i32 - 1;
        let x0 = texel_x(min[0]).clamp(0, max_x);
        let x1 = texel_x(min[0] + size[0].max(1.0)).clamp(x0, max_x);
        let y0 = texel_y(min[1]).clamp(0, max_y);
        let y1 = texel_y(min[1] + size[1].max(1.0)).clamp(y0, max_y);
        let mut sum = 0.0f64;
        let mut count = 0i32;
        for y in y0..=y1 {
            let row = unsafe { base.add((y as usize) * (self.sample_pitch as usize)) };
            for x in x0..=x1 {
                let px = unsafe { std::slice::from_raw_parts(row.add((x as usize) * 4), 4) };
                let (r, g, b) = if self.sample_bgra {
                    (px[2], px[1], px[0])
                } else {
                    (px[0], px[1], px[2])
                };
                sum += (0.2126 * r as f64 + 0.7152 * g as f64 + 0.0722 * b as f64) / 255.0;
                count += 1;
            }
        }
        if count > 0 {
            (sum / count as f64) as f32
        } else {
            0.0
        }
    
    }}

    // Top-of-frame work: deferred resize, desktop capture, backdrop
    // sample. Returns false on device loss.
    #[allow(unused_unsafe)]
    fn begin_frame(&mut self, want_w: u32, want_h: u32) -> bool {
    unsafe {
        if !self.apply_pending_resize(want_w, want_h) {
            return false;
        }
        if self.exclude_from_capture {
            self.acquire_and_composite(8, false);
            // Watchdog: duplication only delivers frames on desktop
            // changes, and can wedge silently (no error, just
            // timeouts forever) leaving the glass showing the seed
            // frame. If nothing has composited for a while, restart
            // duplication and take the fresh full frame it delivers
            // on the next acquire. Throttled so a persistently
            // failing restart can't spin every frame.
            let stale = match self.last_frame_at {
                None => true,
                Some(t) => t.elapsed() > std::time::Duration::from_secs(2),
            };
            let due = match self.last_force_refresh {
                None => true,
                Some(t) => t.elapsed() > std::time::Duration::from_secs(1),
            };
            if stale && due {
                self.last_force_refresh = Some(std::time::Instant::now());
                let _ = self.recreate_duplication();
                self.acquire_and_composite(120, false);
            }
        } else {
            self.acquire_and_composite(0, true);
            // The masked region (our own window rect) only refreshes
            // on a capture that excludes this window; without this
            // it freezes at the seed frame. Refresh periodically even when the
            // window is capturable (allow_capture) — less often, so
            // it rarely interferes with a screenshot taken at that
            // instant, but never stale forever.
            let interval = if self.allow_capture { 2000 } else { 500 };
            let due = match self.last_hide_refresh {
                None => true,
                Some(t) => t.elapsed() > std::time::Duration::from_millis(interval),
            };
            if due {
                self.last_hide_refresh = Some(std::time::Instant::now());
                self.hide_refresh_capture();
            }
        }
        self.begin_backdrop_sample();
        true
    
    }}
}


// ---------------------------------------------------------------------------
// Folder picker (IFileDialog), clipboard, drag-out, reveal.

fn browse_for_folder(hwnd: HWND, io: &mut String) -> bool {
    use windows::core::PCWSTR;
    unsafe {
        let dlg: IFileDialog = match CoCreateInstance(
            &FileOpenDialog,
            None,
            CLSCTX_INPROC_SERVER,
        ) {
            Ok(d) => d,
            Err(_) => return false,
        };
        let opts = dlg.GetOptions().unwrap_or_default();
        let _ = dlg.SetOptions(
            opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_NOCHANGEDIR,
        );
        let _ = dlg.SetTitle(&windows::core::HSTRING::from("Choose a folder"));
        if !io.is_empty() {
            let wide = wide(io);
            if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(
                PCWSTR(wide.as_ptr()),
                None,
            ) {
                // SetFolder takes the item by Param<IShellItem>.
                let _ = dlg.SetFolder(&item);
            }
        }
        if dlg.Show(Some(hwnd)).is_err() {
            return false;
        }
        let Ok(result) = dlg.GetResult() else {
            return false;
        };
        let Ok(name) = result.GetDisplayName(SIGDN_FILESYSPATH) else {
            return false;
        };
        match name.to_string() {
            Ok(s) => *io = s,
            Err(_) => return false,
        }
        true
    }
}

/// Decode the PNG and wrap it as a bottom-up CF_DIB in a movable
/// global block (ownership passes to the caller).
fn build_png_dib_hglobal(path: &Path) -> Result<HGLOBAL, String> {
    let (w, h, rgba) = decode_png_file_to_rgba(path)?;
    let stride = w as usize * 4;
    let dib_size = std::mem::size_of::<BITMAPINFOHEADER>() + stride * h as usize;
    let block = unsafe { GlobalAlloc(GMEM_MOVEABLE, dib_size) }
        .map_err(|_| "Couldn't allocate the clipboard image.".to_string())?;
    let lock = unsafe { GlobalLock(block) };
    if lock.is_null() {
        let _ = unsafe { GlobalFree(Some(block)) };
        return Err("Couldn't allocate the clipboard image.".to_string());
    }
    unsafe {
        let bih = lock as *mut BITMAPINFOHEADER;
        std::ptr::write_bytes(bih as *mut u8, 0, std::mem::size_of::<BITMAPINFOHEADER>());
        (*bih).biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        (*bih).biWidth = w as i32;
        (*bih).biHeight = h as i32; // positive: bottom-up rows, classic CF_DIB
        (*bih).biPlanes = 1;
        (*bih).biBitCount = 32;
        (*bih).biCompression = BI_RGB.0;
        (*bih).biSizeImage = (stride * h as usize) as u32;
        let dst = (bih as *mut u8).add(std::mem::size_of::<BITMAPINFOHEADER>());
        for y in 0..h as usize {
            let src_row = &rgba[y * stride..(y + 1) * stride];
            let dst_row = dst.add((h as usize - 1 - y) * stride);
            for x in 0..w as usize {
                let s = &src_row[x * 4..x * 4 + 4];
                let d = std::slice::from_raw_parts_mut(dst_row.add(x * 4), 4);
                d[0] = s[2]; // B
                d[1] = s[1]; // G
                d[2] = s[0]; // R
                d[3] = 255;
            }
        }
        let _ = GlobalUnlock(block);
    }
    Ok(block)
}

fn build_png_bytes_hglobal(path: &Path) -> Option<HGLOBAL> {
    let bytes = std::fs::read(path).ok()?;
    if bytes.is_empty() {
        return None;
    }
    let block = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) }.ok()?;
    let lock = unsafe { GlobalLock(block) };
    if lock.is_null() {
        let _ = unsafe { GlobalFree(Some(block)) };
        return None;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), lock as *mut u8, bytes.len());
        let _ = GlobalUnlock(block);
    }
    Some(block)
}

/// Worker-thread clipboard copy: decode the PNG, build a bottom-up
/// CF_DIB (the format every paste target understands) plus the raw
/// bytes under the registered "PNG" format, then hand both to the
/// system clipboard (which owns the memory after a successful set).
fn copy_png_to_clipboard(path: &Path) -> Result<(), String> {
    let mut hdib = build_png_dib_hglobal(path)?;
    let png_format = unsafe { RegisterClipboardFormatW(windows::core::w!("PNG")) };
    let mut hpng = if png_format != 0 {
        build_png_bytes_hglobal(path)
    } else {
        None
    };

    let mut opened = false;
    for _ in 0..20 {
        opened = unsafe { OpenClipboard(None) }.is_ok();
        if opened {
            break;
        }
        unsafe { Sleep(10) }; // another app holds the clipboard briefly
    }
    let mut ok = false;
    if opened {
        unsafe {
            let _ = EmptyClipboard();
            if SetClipboardData(CF_DIB.0 as u32, Some(HANDLE(hdib.0))).is_ok() {
                ok = true; // system owns hdib now
                hdib = HGLOBAL(std::ptr::null_mut());
                if let Some(png_block) = hpng.take() {
                    if SetClipboardData(png_format, Some(HANDLE(png_block.0))).is_err() {
                        let _ = GlobalFree(Some(png_block)); // PNG is a bonus
                    }
                }
            }
            let _ = CloseClipboard();
        }
    }
    if !hdib.is_invalid() {
        let _ = unsafe { GlobalFree(Some(hdib)) };
    }
    if let Some(p) = hpng {
        let _ = unsafe { GlobalFree(Some(p)) };
    }
    if ok {
        Ok(())
    } else {
        Err("Couldn't copy the image to the clipboard.".to_string())
    }
}

fn reveal_in_explorer(path: &Path) -> Result<(), String> {
    let args = wide(&format!("/select,\"{}\"", path.display()));
    let rc = unsafe {
        ShellExecuteW(
            None,
            windows::core::w!("open"),
            windows::core::w!("explorer.exe"),
            PCWSTR(args.as_ptr()),
            PCWSTR::null(),
            SW_SHOWDEFAULT,
        )
    };
    if (rc.0 as isize) <= 32 {
        Err("Couldn't open Explorer.".to_string())
    } else {
        Ok(())
    }
}

// Drag-out source: offers the screenshot as a file list (what chat
// apps and Explorer accept for a dropped image), the raw PNG bytes,
// and a CF_DIB. Image data is rendered only when the drop target
// asks for it (GetData), so starting the drag itself is just the
// file path — no decode on the UI thread up front. The COM objects
// below are hand-vtabled (the `windows` crate ABI: an interface
// pointer addresses a struct whose first field is the vtable).

#[repr(C)]
struct ThumbDataObject {
    vtbl: *const IDataObject_Vtbl,
    refs: AtomicI32,
    path: std::path::PathBuf,
    png_format: u32,
    formats: Vec<FORMATETC>,
}

#[repr(C)]
struct ThumbFormatEnum {
    vtbl: *const IEnumFORMATETC_Vtbl,
    refs: AtomicI32,
    formats: Vec<FORMATETC>,
    index: usize,
}

#[repr(C)]
struct ThumbDropSource {
    vtbl: *const IDropSource_Vtbl,
    refs: AtomicI32,
}

type IUnknownVTable = windows::core::IUnknown_Vtbl;

unsafe extern "system" fn unknown_query_interface(
    this: *mut c_void,
    riid: *const windows::core::GUID,
    ppv: *mut *mut c_void,
    iid: windows::core::GUID,
) -> HRESULT {
    let _ = this;
    if ppv.is_null() {
        return E_INVALIDARG;
    }
    unsafe {
        if *riid == IID_IUNKNOWN || *riid == iid {
            *ppv = this;
            return HRESULT(0); // S_OK
        }
        *ppv = std::ptr::null_mut();
    }
    E_NOINTERFACE
}

unsafe extern "system" fn incref(refs: &AtomicI32) -> u32 {
    (refs.fetch_add(1, Ordering::SeqCst) + 1) as u32
}

unsafe extern "system" fn dataobj_query_interface(
    this: *mut c_void,
    riid: *const windows::core::GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    unsafe {
        unknown_query_interface(
            this,
            riid,
            ppv,
            IID_IDATAOBJECT,
        )
    }
}
unsafe extern "system" fn dataobj_addref(this: *mut c_void) -> u32 {
    let obj = unsafe { &*(this as *const ThumbDataObject) };
    incref(&obj.refs)
}
unsafe extern "system" fn dataobj_release(this: *mut c_void) -> u32 {
    let obj = this as *mut ThumbDataObject;
    let prev = unsafe { &*obj }.refs.fetch_sub(1, Ordering::SeqCst) - 1;
    if prev == 0 {
        drop(unsafe { Box::from_raw(obj) });
        return 0;
    }
    prev as u32
}

unsafe extern "system" fn dataobj_get_data(
    this: *mut c_void,
    pformatetc: *const FORMATETC,
    pmedium: *mut STGMEDIUM,
) -> HRESULT {
    // tymed 0 means "any storage medium" to some callers; we always
    // hand back global memory.
    if pformatetc.is_null() || pmedium.is_null() {
        return E_INVALIDARG;
    }
    let obj = unsafe { &*(this as *const ThumbDataObject) };
    let fmt = unsafe { &*pformatetc };
    if fmt.dwAspect != DVASPECT_CONTENT.0
        || (fmt.tymed != 0 && fmt.tymed != (TYMED_HGLOBAL.0 as u32))
        || !fmt.ptd.is_null()
    {
        return DV_E_FORMATETC;
    }
    let block: Option<HGLOBAL> = if fmt.cfFormat == CF_HDROP.0 {
        build_drop_files_block(&obj.path)
    } else if fmt.cfFormat == CF_DIB.0 {
        build_png_dib_hglobal(&obj.path).ok()
    } else if obj.png_format != 0 && fmt.cfFormat as u32 == obj.png_format {
        build_png_bytes_hglobal(&obj.path)
    } else {
        None
    };
    let Some(block) = block else {
        return DV_E_FORMATETC;
    };
    unsafe {
        (*pmedium).tymed = TYMED_HGLOBAL.0 as u32;
        (*pmedium).u = STGMEDIUM_0 { hGlobal: block };
        (*pmedium).pUnkForRelease = std::mem::ManuallyDrop::new(None);
    }
    HRESULT(0)
}

unsafe extern "system" fn formatetc_query_interface(
    this: *mut c_void,
    riid: *const windows::core::GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    unsafe {
        unknown_query_interface(
            this,
            riid,
            ppv,
            IID_IENUMFORMATETC,
        )
    }
}
unsafe extern "system" fn formatetc_addref(this: *mut c_void) -> u32 {
    let obj = unsafe { &*(this as *const ThumbFormatEnum) };
    incref(&obj.refs)
}
unsafe extern "system" fn formatetc_release(this: *mut c_void) -> u32 {
    let obj = this as *mut ThumbFormatEnum;
    let prev = unsafe { &*obj }.refs.fetch_sub(1, Ordering::SeqCst) - 1;
    if prev == 0 {
        drop(unsafe { Box::from_raw(obj) });
        return 0;
    }
    prev as u32
}

unsafe extern "system" fn formatetc_next(
    this: *mut c_void,
    celt: u32,
    rgelt: *mut FORMATETC,
    pceltfetched: *mut u32,
) -> HRESULT {
    let obj = unsafe { &mut *(this as *mut ThumbFormatEnum) };
    let mut done = 0u32;
    while done < celt && obj.index < obj.formats.len() {
        unsafe {
            *rgelt.add(done as usize) = obj.formats[obj.index];
        }
        obj.index += 1;
        done += 1;
    }
    if !pceltfetched.is_null() {
        unsafe { *pceltfetched = done };
    }
    if done == celt {
        HRESULT(0)
    } else {
        HRESULT(1) // S_FALSE
    }
}
unsafe extern "system" fn formatetc_skip(this: *mut c_void, celt: u32) -> HRESULT {
    let obj = unsafe { &mut *(this as *mut ThumbFormatEnum) };
    if (celt as usize) > obj.formats.len() - obj.index {
        obj.index = obj.formats.len();
        return HRESULT(1);
    }
    obj.index += celt as usize;
    HRESULT(0)
}
unsafe extern "system" fn formatetc_reset(this: *mut c_void) -> HRESULT {
    let obj = unsafe { &mut *(this as *mut ThumbFormatEnum) };
    obj.index = 0;
    HRESULT(0)
}
unsafe extern "system" fn formatetc_clone(
    this: *mut c_void,
    ppenum: *mut *mut c_void,
) -> HRESULT {
    if ppenum.is_null() {
        return E_INVALIDARG;
    }
    let obj = unsafe { &*(this as *const ThumbFormatEnum) };
    let copy = Box::new(ThumbFormatEnum {
        vtbl: obj.vtbl,
        refs: AtomicI32::new(1),
        formats: obj.formats.clone(),
        index: obj.index,
    });
    unsafe { *ppenum = Box::into_raw(copy) as *mut c_void };
    HRESULT(0)
}

unsafe extern "system" fn dropsrc_query_interface(
    this: *mut c_void,
    riid: *const windows::core::GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    unsafe {
        unknown_query_interface(
            this,
            riid,
            ppv,
            IID_IDROPSOURCE,
        )
    }
}
unsafe extern "system" fn dropsrc_addref(this: *mut c_void) -> u32 {
    let obj = unsafe { &*(this as *const ThumbDropSource) };
    incref(&obj.refs)
}
unsafe extern "system" fn dropsrc_release(this: *mut c_void) -> u32 {
    let obj = this as *mut ThumbDropSource;
    let prev = unsafe { &*obj }.refs.fetch_sub(1, Ordering::SeqCst) - 1;
    if prev == 0 {
        drop(unsafe { Box::from_raw(obj) });
        return 0;
    }
    prev as u32
}

unsafe extern "system" fn dataobj_get_data_here(
    _this: *mut c_void,
    _pformatetc: *const FORMATETC,
    _pmedium: *mut STGMEDIUM,
) -> HRESULT {
    DATA_E_FORMATETC
}

unsafe extern "system" fn dataobj_query_get_data(
    this: *mut c_void,
    pformatetc: *const FORMATETC,
) -> HRESULT {
    if pformatetc.is_null() {
        return E_INVALIDARG;
    }
    let obj = unsafe { &*(this as *const ThumbDataObject) };
    let fmt = unsafe { &*pformatetc };
    if fmt.dwAspect != DVASPECT_CONTENT.0
        || (fmt.tymed != 0 && (fmt.tymed & (TYMED_HGLOBAL.0 as u32)) == 0)
    {
        return DV_E_FORMATETC;
    }
    if obj.formats.iter().any(|f| f.cfFormat == fmt.cfFormat) {
        HRESULT(0)
    } else {
        DV_E_FORMATETC
    }
}

unsafe extern "system" fn dataobj_get_canonical(
    _this: *mut c_void,
    _pformatetc: *const FORMATETC,
    _pformatetc_out: *mut FORMATETC,
) -> HRESULT {
    DATA_E_FORMATETC
}

unsafe extern "system" fn dataobj_set_data(
    _this: *mut c_void,
    _pformatetc: *const FORMATETC,
    _pmedium: *const STGMEDIUM,
    _f_release: windows::core::BOOL,
) -> HRESULT {
    E_NOTIMPL
}

unsafe extern "system" fn dataobj_enum_format_etc(
    this: *mut c_void,
    direction: u32,
    ppenum: *mut *mut c_void,
) -> HRESULT {
    // DATADIR_GET is 1; DATADIR_SET is not offered.
    if direction != 1 {
        return E_NOTIMPL;
    }
    if ppenum.is_null() {
        return E_INVALIDARG;
    }
    let obj = unsafe { &*(this as *const ThumbDataObject) };
    let e = Box::new(ThumbFormatEnum {
        vtbl: &FORMATENUM_VTBL,
        refs: AtomicI32::new(1),
        formats: obj.formats.clone(),
        index: 0,
    });
    unsafe { *ppenum = Box::into_raw(e) as *mut c_void };
    HRESULT(0)
}

unsafe extern "system" fn dataobj_dadvise(
    _this: *mut c_void,
    _pformatetc: *const FORMATETC,
    _flags: u32,
    _sink: *mut c_void,
    _connection: *mut u32,
) -> HRESULT {
    OLE_E_ADVISENOTSUPPORTED
}

unsafe extern "system" fn dataobj_dunadvise(_this: *mut c_void, _connection: u32) -> HRESULT {
    OLE_E_ADVISENOTSUPPORTED
}

unsafe extern "system" fn dataobj_enum_dadvise(
    _this: *mut c_void,
    _ppenum: *mut *mut c_void,
) -> HRESULT {
    OLE_E_ADVISENOTSUPPORTED
}

unsafe extern "system" fn dropsrc_query_continue_drag(
    _this: *mut c_void,
    f_escape: windows::core::BOOL,
    key_state: windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS,
) -> HRESULT {
    if f_escape.as_bool() {
        return DRAGDROP_S_CANCEL;
    }
    if (key_state.0 & MK_LBUTTON.0) == 0 {
        return DRAGDROP_S_DROP;
    }
    HRESULT(0)
}

unsafe extern "system" fn dropsrc_give_feedback(_this: *mut c_void, _effect: DROPEFFECT) -> HRESULT {
    DRAGDROP_S_USEDEFAULTCURSORS
}

const DATAOBJ_VTBL: IDataObject_Vtbl = IDataObject_Vtbl {
    base__: IUnknownVTable {
        QueryInterface: dataobj_query_interface,
        AddRef: dataobj_addref,
        Release: dataobj_release,
    },
    GetData: dataobj_get_data,
    GetDataHere: dataobj_get_data_here,
    QueryGetData: dataobj_query_get_data,
    GetCanonicalFormatEtc: dataobj_get_canonical,
    SetData: dataobj_set_data,
    EnumFormatEtc: dataobj_enum_format_etc,
    DAdvise: dataobj_dadvise,
    DUnadvise: dataobj_dunadvise,
    EnumDAdvise: dataobj_enum_dadvise,
};

const FORMATENUM_VTBL: IEnumFORMATETC_Vtbl = IEnumFORMATETC_Vtbl {
    base__: IUnknownVTable {
        QueryInterface: formatetc_query_interface,
        AddRef: formatetc_addref,
        Release: formatetc_release,
    },
    Next: formatetc_next,
    Skip: formatetc_skip,
    Reset: formatetc_reset,
    Clone: formatetc_clone,
};

const DROPSRC_VTBL: IDropSource_Vtbl = IDropSource_Vtbl {
    base__: IUnknownVTable {
        QueryInterface: dropsrc_query_interface,
        AddRef: dropsrc_addref,
        Release: dropsrc_release,
    },
    QueryContinueDrag: dropsrc_query_continue_drag,
    GiveFeedback: dropsrc_give_feedback,
};

fn build_drop_files_block(path: &Path) -> Option<HGLOBAL> {
    // DROPFILES header: offset, point, fNC/fWide flags (20 bytes).
    #[repr(C)]
    struct DropFilesHeader {
        p_files: u32,
        pt: POINT,
        fnc: i32,
        f_wide: i32,
    }
    let wide_path = wide(&path.to_string_lossy());
    let header_size = std::mem::size_of::<DropFilesHeader>();
    let bytes = header_size + (wide_path.len() + 1) * 2;
    let block = unsafe { GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes) }.ok()?;
    let lock = unsafe { GlobalLock(block) };
    if lock.is_null() {
        let _ = unsafe { GlobalFree(Some(block)) };
        return None;
    }
    unsafe {
        let files = lock as *mut DropFilesHeader;
        (*files).p_files = header_size as u32;
        (*files).f_wide = 1;
        std::ptr::copy_nonoverlapping(
            wide_path.as_ptr() as *const u8,
            (files as *mut u8).add(header_size),
            (wide_path.len() - 1) * 2,
        );
        let _ = GlobalUnlock(block);
    }
    Some(block)
}

/// Runs the native OLE drag loop for one screenshot file. Called on
/// the UI thread from the thumbnail's drag detection; returns when
/// the drag ends (dropped or cancelled). The drag loop pumps its own
/// messages, so the window just sits still until then — standard
/// native-drag behavior.
fn begin_external_image_drag(path: &Path) {
    // DoDragDrop needs OLE initialized on this thread. wWinMain
    // initializes COM at startup, but something in the process
    // balances that away again (observed: DoDragDrop then fails
    // with CO_E_NOTINITIALIZED), so initialize here too —
    // OleInitialize is S_FALSE when already in, and we only pair an
    // uninitialize with an S_OK.
    let ole_initialized_here = unsafe { OleInitialize(None) }.is_ok();
    let png_format = unsafe { RegisterClipboardFormatW(windows::core::w!("PNG")) };
    let mut formats: Vec<FORMATETC> = vec![FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: (TYMED_HGLOBAL.0 as u32),
    }];
    if png_format != 0 {
        formats.push(formatetc_helper(png_format));
    }
    formats.push(formatetc_helper(CF_DIB.0 as u32));
    let obj = Box::new(ThumbDataObject {
        vtbl: &DATAOBJ_VTBL,
        refs: AtomicI32::new(1),
        path: path.to_path_buf(),
        png_format,
        formats,
    });
    let src = Box::new(ThumbDropSource {
        vtbl: &DROPSRC_VTBL,
        refs: AtomicI32::new(1),
    });
    let data_obj = unsafe { IDataObject::from_raw(Box::into_raw(obj) as *mut c_void) };
    let drop_source = unsafe { IDropSource::from_raw(Box::into_raw(src) as *mut c_void) };
    let mut effect = DROPEFFECT(0);
    let _ = unsafe {
        DoDragDrop(
            &data_obj,
            &drop_source,
            DROPEFFECT_COPY,
            &mut effect as *mut DROPEFFECT,
        )
    };
    drop(data_obj);
    drop(drop_source);
    if ole_initialized_here {
        unsafe { OleUninitialize() };
    }
}

fn formatetc_helper(format: u32) -> FORMATETC {
    FORMATETC {
        cfFormat: format as u16,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: (TYMED_HGLOBAL.0 as u32),
    }
}

// ---------------------------------------------------------------------------
// Physical key polling (GetAsyncKeyState)

fn key_down_async(key: Key) -> bool {
    let vk = vk_for(key);
    if vk == 0 {
        return false;
    }
    unsafe { (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 }
}

fn vk_for(key: Key) -> u16 {
    let v = key as u32;
    let a = Key::A as u32;
    if (a..a + 26).contains(&v) {
        return ('A' as u32 + (v - a)) as u16;
    }
    let z0 = Key::Alpha0 as u32;
    if (z0..z0 + 10).contains(&v) {
        return ('0' as u32 + (v - z0)) as u16;
    }
    let f1 = Key::F1 as u32;
    if (f1..f1 + 24).contains(&v) {
        return (VK_F1.0 as u32 + (v - f1)) as u16;
    }
    match key {
        Key::Escape => VK_ESCAPE.0,
        Key::Backspace => VK_BACK.0,
        Key::PrintScreen => VK_SNAPSHOT.0,
        Key::Insert => VK_INSERT.0,
        Key::Delete => VK_DELETE.0,
        Key::Home => VK_HOME.0,
        Key::End => VK_END.0,
        Key::LeftCtrl | Key::RightCtrl => VK_CONTROL.0,
        Key::LeftAlt | Key::RightAlt => VK_MENU.0,
        Key::LeftShift | Key::RightShift => VK_SHIFT.0,
        Key::LeftSuper => VK_LWIN.0,
        Key::RightSuper => VK_RWIN.0,
        _ => 0,
    }
}

// ---------------------------------------------------------------------------
// Backend

pub struct WindowsBackend {
    args: Args,
    hwnd: HWND,
    anchored_below: bool,
    glass: Option<Rc<RefCell<GlassApp>>>,
    renderer: Option<Rc<RefCell<Dx11Renderer>>>,
    allow_capture: bool,
    position: (i32, i32),
}

impl WindowsBackend {
    pub fn new(args: Args) -> Self {
        let window_w = (crate::ui_config::PANEL_WIDTH + 2.0 * crate::ui_config::PANEL_MARGIN) as i32;
        let window_h =
            (crate::ui_config::PANEL_HEIGHT_COLLAPSED + 2.0 * crate::ui_config::PANEL_MARGIN)
                as i32;
        // Position beside the tray icon: centred on the anchor (tray
        // click) point and just above it — or just below it when the
        // taskbar is at the top — clamped inside that monitor's work
        // area.
        let (anchor_x, anchor_y) = (args.anchor_x, args.anchor_y);
        let mut anchored_below = false;
        unsafe {
            let mut anchor = POINT {
                x: anchor_x,
                y: anchor_y,
            };
            let monitor = if anchor_x >= 0 || anchor_y >= 0 {
                MonitorFromPoint(anchor, MONITOR_DEFAULTTONEAREST)
            } else {
                MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY)
            };
            let mut work = RECT {
                left: 0,
                top: 0,
                right: window_w,
                bottom: window_h,
            };
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(monitor, &mut mi).as_bool() {
                work = mi.rcWork;
                if anchor_x < 0 && anchor_y < 0 {
                    anchor = POINT {
                        x: work.right,
                        y: work.bottom,
                    };
                }
            }
            let mut x = anchor.x - window_w / 2;
            let mut y = anchor.y - window_h - 16;
            if y < work.top + 8 {
                y = anchor.y + 16;
                anchored_below = true;
            }
            let max_x = (work.right - window_w - 8).max(work.left + 8);
            let max_y = (work.bottom - window_h - 8).max(work.top + 8);
            x = x.clamp(work.left + 8, max_x);
            y = y.clamp(work.top + 8, max_y);
            WindowsBackend {
                args,
                hwnd: HWND::default(),
                anchored_below,
                glass: None,
                renderer: None,
                allow_capture: false,
                position: (x, y),
            }
        }
    }

    fn hwnd_of(window: &winit::window::Window) -> HWND {
        if let Ok(handle) = window.window_handle() {
            if let RawWindowHandle::Win32(h) = handle.as_raw() {
                return HWND(h.hwnd.get() as *mut c_void);
            }
        }
        HWND::default()
    }
}

impl Backend for WindowsBackend {
    fn window_attributes(&self) -> winit::window::WindowAttributes {
        use winit::dpi::{PhysicalPosition, PhysicalSize};
        use winit::window::WindowAttributes;
        let window_w =
            (crate::ui_config::PANEL_WIDTH + 2.0 * crate::ui_config::PANEL_MARGIN) as u32;
        let window_h =
            (crate::ui_config::PANEL_HEIGHT_COLLAPSED + 2.0 * crate::ui_config::PANEL_MARGIN)
                as u32;
        WindowAttributes::default()
            .with_title("oneshot configure")
            .with_inner_size(PhysicalSize::new(window_w, window_h))
            .with_position(PhysicalPosition::new(self.position.0, self.position.1))
            .with_decorations(false)
            .with_window_level(winit::window::WindowLevel::AlwaysOnTop)
            .with_visible(false)
    }

    fn create_window(
        &mut self,
        event_loop: &winit::event_loop::ActiveEventLoop,
        attrs: winit::window::WindowAttributes,
    ) -> Result<winit::window::Window, String> {
        event_loop
            .create_window(attrs)
            .map_err(|e| format!("create_window failed: {e}"))
    }

    fn after_window_created(
        &mut self,
        window: &winit::window::Window,
    ) -> Result<(), String> {
        let hwnd = Self::hwnd_of(window);
        self.hwnd = hwnd;
        // Exclude this window from DXGI Desktop Duplication / screen
        // capture (Windows 10 2004+; 0x11 == WDA_EXCLUDEFROMCAPTURE).
        // The capture then always shows the clean desktop behind us.
        // ONESHOT_GLASS_ALLOW_CAPTURE=1 opts out (for screenshots/
        // sharing): external captures can see the window, and the
        // backdrop uses the masked fallback.
        let allow_capture = match std::env::var("ONESHOT_GLASS_ALLOW_CAPTURE") {
            Ok(v) => !v.is_empty() && !v.starts_with('0'),
            Err(_) => false,
        };
        self.allow_capture = allow_capture;
        let exclude = !allow_capture
            && unsafe { SetWindowDisplayAffinity(hwnd, WINDOW_DISPLAY_AFFINITY(0x11)) }.is_ok();
        log(&format!(
            "SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE): {}",
            if exclude {
                "ok"
            } else if allow_capture {
                "skipped (ONESHOT_GLASS_ALLOW_CAPTURE)"
            } else {
                "unsupported, using masked fallback"
            }
        ));

        let size = window.inner_size();
        let (anchor_x, anchor_y) = (self.args.anchor_x, self.args.anchor_y);
        let app = GlassApp::init(
            hwnd,
            (anchor_x, anchor_y),
            size.width,
            size.height,
            exclude,
            allow_capture,
        )?;
        let renderer = Dx11Renderer::new(app.device.clone(), app.context.clone())?;
        self.renderer = Some(Rc::new(RefCell::new(renderer)));
        let glass_rc = Rc::new(RefCell::new(app));
        self.glass = Some(glass_rc.clone());

        // Seed the clean desktop texture while hidden, then show.
        glass_rc.borrow_mut().seed_clean_desktop();
        window.set_visible(true);
        window.focus_window();
        Ok(())
    }

    fn prepare_renderer(&mut self, fonts: &mut FontAtlas) {
        if let Some(renderer) = &self.renderer {
            renderer.borrow_mut().create_font_texture(fonts);
        }
    }

    fn services(&mut self, _window: &winit::window::Window) -> PlatformServices {
        let hwnd = self.hwnd;
        let glass_rc = self.glass.clone();
        let renderer_rc = self.renderer.clone();
        let config_dir = oneshot_common::config_dir();

        let backdrop_luma = glass_rc.as_ref().map(|g| {
            let g = g.clone();
            Rc::new(move |min: [f32; 2], size: [f32; 2]| {
                g.borrow().backdrop_luminance(min, size)
            }) as Rc<dyn Fn([f32; 2], [f32; 2]) -> f32>
        });

        let create_texture = renderer_rc.as_ref().map(|r| {
            let r = r.clone();
            Rc::new(move |w: u32, h: u32, rgba: &[u8]| r.borrow_mut().create_texture_raw(w, h, rgba))
                as Rc<dyn Fn(u32, u32, &[u8]) -> Option<TextureId>>
        });
        let destroy_texture = renderer_rc.as_ref().map(|r| {
            let r = r.clone();
            Rc::new(move |id: TextureId| r.borrow_mut().destroy_texture(id))
                as Rc<dyn Fn(TextureId)>
        });

        PlatformServices {
            backdrop_luma,
            browse_save_dir: Some(Rc::new(move |io: &mut String| {
                browse_for_folder(hwnd, io)
            })),
            apply_and_save: Some(Rc::new(move |s: &Settings| {
                config_file::apply_and_persist(s, &config_dir)
            })),
            key_down_async: Some(Rc::new(key_down_async)),
            create_texture,
            destroy_texture,
            copy_screenshot: Some(Arc::new(|path: &Path| copy_png_to_clipboard(path))),
            reveal_screenshot: Some(Rc::new(|path: &Path| reveal_in_explorer(path))),
            drag_image_out: Some(Rc::new(|path: &Path| begin_external_image_drag(path))),
        }
    }

    fn begin_frame(&mut self, window: &winit::window::Window) -> FrameOutcome {
        let _ = window;
        // The platform window follows the panel height; resize +
        // capture + backdrop sample happen at the top of the frame.
        let size = window.inner_size();
        if let Some(g) = &self.glass {
            let mut g = g.borrow_mut();
            if !g.begin_frame(size.width, size.height) {
                return FrameOutcome::DeviceLost;
            }
        }
        FrameOutcome::Ok
    }

    fn before_render(&mut self, _ui: &imgui::Ui, _glass_rects: &[GlassRect], _glass: &GlassStyle) {}

    fn render(
        &mut self,
        _window: &winit::window::Window,
        draw_data: &DrawData,
        glass_rects: &[GlassRect],
        glass: &GlassStyle,
    ) -> FrameOutcome {
        let outcome = if let Some(g) = &self.glass {
            let mut g = g.borrow_mut();
            g.glass = *glass;
            g.draw_background();
            g.draw_glass(glass_rects);
            FrameOutcome::Ok
        } else {
            FrameOutcome::Ok
        };
        if let Some(r) = &self.renderer {
            r.borrow_mut().render(draw_data);
        }
        if let Some(g) = &self.glass {
            let g = g.borrow();
            match g.present() {
                FrameOutcome::Ok => outcome,
                other => other,
            }
        } else {
            outcome
        }
    }

    fn apply_panel_height(&mut self, _window: &winit::window::Window, panel_height: f32) {
        // Grow/shrink with the "Liquid glass" tree node, keeping the
        // edge nearest the tray fixed so the panel flies out from
        // (and back into) the anchor point.
        let desired_h = (panel_height + 2.0 * PANEL_MARGIN + 0.5) as i32;
        unsafe {
            let mut wr = RECT::default();
            if GetWindowRect(self.hwnd, &mut wr).is_ok() {
                // Off-screen hide-refresh position: don't reposition
                // from there (it would strand the window off-screen);
                // the refresh path restores the home rect.
                if wr.left <= -1000 {
                    return;
                }
                if wr.bottom - wr.top != desired_h {
                    let new_top = if self.anchored_below {
                        wr.top
                    } else {
                        wr.bottom - desired_h
                    };
                    let _ = SetWindowPos(
                        self.hwnd,
                        None,
                        wr.left,
                        new_top,
                        wr.right - wr.left,
                        desired_h,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
        }
    }

    fn shutdown(&mut self) {
        if let Some(g) = &self.glass {
            g.borrow_mut().end_backdrop_sample();
        }
    }

    fn fatal(msg: &str) {
        fatal_dialog(&format!("oneshot-config: {msg}"));
    }
}

