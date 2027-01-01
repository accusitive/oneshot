// oneshot-config: the settings window launched from the tray's
// Configure... item. A borderless Win32/D3D11 window that looks
// transparent and refracts the real desktop behind its one glass panel
// (adapted from the ../imguiglass proof of concept).
//
// How the "real backdrop" works:
//   * DXGI Desktop Duplication (IDXGIOutputDuplication) captures the whole
//     output each time the desktop changes. We copy that frame into a
//     "clean desktop" texture that the background and glass shaders sample.
//   * Primary path (Windows 10 2004+): SetWindowDisplayAffinity(
//     WDA_EXCLUDEFROMCAPTURE) makes DWM exclude our window from duplication
//     frames entirely. The capture is then always the clean desktop behind
//     us -- no masking, no stale regions, videos behind the glass update
//     every frame, and capture timing vs. window moves does not matter.
//     (Side effect: screenshot/capture tools cannot see this window.)
//   * Fallback (older Windows): composite the capture masking out our own
//     window rect (prevents feedback), and periodically move the window
//     off-screen for one capture to refresh the masked region.
//   * Per frame we draw: (1) the clean desktop texture, window-aligned, so
//     the window appears see-through; (2) one glass quad per UI panel,
//     sampling the same texture with blur + edge refraction + dispersion
//     (HLSL port of the SDF shader in imgui-liquid-glass); (3) ImGui.
//
// The window is not draggable; it stays where the anchor placed it,
// on the monitor nearest that point (whose output we capture).
// Usage: oneshot-config [--anchor-x=N --anchor-y=N] [--frames=N]
// Anchors are the tray-menu click point; the window flies out beside
// the tray icon, clamped to that monitor's work area. --frames=N is
// a smoke-test mode that exits after N frames.

#include <windows.h>
#include <d3d11.h>
#include <d3dcompiler.h>
#include <dxgi1_2.h>
#include <wrl/client.h>

#include <shellapi.h>
#include <shobjidl.h>

#include <algorithm>
#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <fstream>
#include <string>
#include <unordered_map>
#include <vector>

#include "imgui.h"
#include "backends/imgui_impl_dx11.h"
#include "backends/imgui_impl_win32.h"
#include "config_file.hpp"
#include "ui_config.hpp"

using Microsoft::WRL::ComPtr;

extern IMGUI_IMPL_API LRESULT ImGui_ImplWin32_WndProcHandler(HWND, UINT, WPARAM, LPARAM);

namespace {

void Log(const char *fmt, ...) {
    char buf[1024];
    va_list args;
    va_start(args, fmt);
    vsnprintf(buf, sizeof(buf), fmt, args);
    va_end(args);
    OutputDebugStringA(buf);
    OutputDebugStringA("\n");
}

[[noreturn]] void Fatal(const char *what, HRESULT hr) {
    char buf[512];
    snprintf(buf, sizeof(buf), "%s failed (HRESULT 0x%08lX)", what,
             static_cast<unsigned long>(hr));
    MessageBoxA(nullptr, buf, "oneshot-config", MB_ICONERROR);
    Log("FATAL: %s", buf);
    PostQuitMessage(1);
    throw 1; // caught in wWinMain
}

// ---------------------------------------------------------------- shaders
const char *kFullscreenVS = R"HLSL(
void main(uint id : SV_VertexID, out float4 pos : SV_Position, out float2 uv : TEXCOORD0) {
    pos = (id == 0) ? float4(-1, -1, 0, 1) : (id == 1) ? float4(3, -1, 0, 1) : float4(-1, 3, 0, 1);
    float2 p = pos.xy;
    uv = float2(p.x * 0.5 + 0.5, 1.0 - (p.y * 0.5 + 0.5));
}
)HLSL";

// Picks the new desktop frame, except inside our own window rect where the
// previous clean frame is kept (prevents feedback of our own window).
const char *kCompositePS = R"HLSL(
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
)HLSL";

// Sharp see-through background: clean desktop, window-aligned.
const char *kBackgroundPS = R"HLSL(
Texture2D tClean : register(t0);
SamplerState s : register(s0);
cbuffer CB : register(b0) { float4 uCleanRectUV; float4 uPad; }
float4 main(float4 pos : SV_Position, float2 uv : TEXCOORD0) : SV_Target {
    float2 duv = uCleanRectUV.xy + uv * uCleanRectUV.zw;
    return tClean.Sample(s, duv);
}
)HLSL";

const char *kGlassVS = R"HLSL(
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
)HLSL";

// HLSL port of src/ui/widget/effects/glass/shaders/{opengl,vulkan}/liquid_glass.frag
// from SoyBeanMilkx/imgui-liquid-glass: SDF rounded rect, edge refraction with
// circle-map displacement, chromatic dispersion, tint, edge highlight, shadow.
const char *kGlassPS = R"HLSL(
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
)HLSL";

bool CompileShader(const char *src, const char *entry, const char *target,
                   ComPtr<ID3DBlob> &out) {
    ComPtr<ID3DBlob> err;
    HRESULT hr = D3DCompile(src, strlen(src), nullptr, nullptr, nullptr, entry,
                            target, D3DCOMPILE_ENABLE_STRICTNESS, 0, &out, &err);
    if (FAILED(hr)) {
        Log("shader compile failed (%s): %s", entry,
            err ? static_cast<const char *>(err->GetBufferPointer()) : "?");
        return false;
    }
    return true;
}

// ------------------------------------------------------------------- app
struct alignas(16) GlassCBData {
    float rect[4];
    float radii[4];
    float cleanRectUV[4];
    float windowSize[4];
    float params1[4];
    float params2[4];
    float params3[4];
    float pad[4];
};
struct alignas(16) SimpleCBData {
    float a[4];
    float b[4];
};
struct Vtx {
    float x, y;
};

class App {
  public:
    HWND hwnd = nullptr;
    ComPtr<ID3D11Device> device;
    ComPtr<ID3D11DeviceContext> context;
    ComPtr<IDXGIFactory2> factory;
    ComPtr<IDXGISwapChain1> swapChain;
    ComPtr<ID3D11RenderTargetView> backRTV;
    UINT clientW = 0, clientH = 0;    // current swapchain size
    UINT pendingW = 0, pendingH = 0;  // deferred resize target (0 = none)

    // Desktop capture state
    ComPtr<IDXGIOutput1> output1;
    ComPtr<IDXGIOutputDuplication> duplication;
    LONG outLeft = 0, outTop = 0;
    UINT outW = 0, outH = 0;
    ComPtr<ID3D11Texture2D> captureTex;
    ComPtr<ID3D11ShaderResourceView> captureSRV;
    ComPtr<ID3D11Texture2D> cleanTex[2];
    ComPtr<ID3D11ShaderResourceView> cleanSRV[2];
    ComPtr<ID3D11RenderTargetView> cleanRTV[2];
    int cleanCurrent = 0;
    bool texturesReady = false;
    DXGI_FORMAT captureFormat = DXGI_FORMAT_UNKNOWN;
    UINT captureW = 0, captureH = 0;

    // Pipeline objects
    ComPtr<ID3D11VertexShader> fsVS, glassVS;
    ComPtr<ID3D11PixelShader> compositePS, backgroundPS, glassPS;
    ComPtr<ID3D11Buffer> simpleCB, glassCB, quadVB, quadIB;
    ComPtr<ID3D11SamplerState> linearClamp;
    ComPtr<ID3D11BlendState> blendOff, blendOn;
    ComPtr<ID3D11RasterizerState> rasterNoCull;
    ComPtr<ID3D11InputLayout> glassLayout;

    GlassStyle glass; // synced from the UI state every frame
    bool excludeFromCapture = false; // SetWindowDisplayAffinity succeeded
    bool allowCapture = false;       // ONESHOT_GLASS_ALLOW_CAPTURE=1

    // Backdrop-luminance sampling for per-widget contrast inversion:
    // mapped staging copies (ping-pong pair) of one mip level of the
    // clean texture. A copy is submitted one frame and mapped with
    // DO_NOT_WAIT on a later frame (mapping in the same call it was
    // submitted would almost always still be in flight); the previous
    // sample stays readable throughout. Refreshed every third frame.
    ComPtr<ID3D11Texture2D> sampleStaging[2];
    const uint8_t *samplePtr[2] = {nullptr, nullptr};
    int sampleActive = -1;  // slot luminance queries read, or -1
    int samplePending = -1; // slot with a copy in flight, or -1
    UINT samplePitch = 0, sampleW = 0, sampleH = 0;
    UINT sampleTick = 0; // frames since the last fresh sample
    DXGI_FORMAT sampleFormat = DXGI_FORMAT_UNKNOWN;
    bool sampleBGRA = true;
    ULONGLONG lastHideRefreshMs = 0;
    long frameCount = 0;
    long frameLimit = -1; // --frames=N for smoke tests

    bool Init(HWND h, POINT anchor) {
        hwnd = h;
        HRESULT hr = D3D11CreateDevice(nullptr, D3D_DRIVER_TYPE_HARDWARE, nullptr,
                                       D3D11_CREATE_DEVICE_BGRA_SUPPORT, nullptr, 0,
                                       D3D11_SDK_VERSION, &device, nullptr, &context);
        if (FAILED(hr)) Fatal("D3D11CreateDevice", hr);

        hr = CreateDXGIFactory1(IID_PPV_ARGS(&factory));
        if (FAILED(hr)) Fatal("CreateDXGIFactory1", hr);

        // The output nearest the anchor (tray) point, so the glass
        // samples the right monitor; first enumerated as fallback.
        ComPtr<IDXGIOutput> output;
        {
            ComPtr<IDXGIOutput> first;
            long bestDist2 = -1;
            for (UINT ai = 0;; ai++) {
                ComPtr<IDXGIAdapter1> adapter;
                if (factory->EnumAdapters1(ai, &adapter) == DXGI_ERROR_NOT_FOUND) break;
                for (UINT oi = 0;; oi++) {
                    ComPtr<IDXGIOutput> candidate;
                    if (adapter->EnumOutputs(oi, &candidate) == DXGI_ERROR_NOT_FOUND) break;
                    if (!first) first = candidate;
                    DXGI_OUTPUT_DESC d{};
                    candidate->GetDesc(&d);
                    const RECT &r = d.DesktopCoordinates;
                    const long dx = anchor.x < r.left ? r.left - anchor.x
                                      : anchor.x >= r.right ? anchor.x - r.right : 0;
                    const long dy = anchor.y < r.top ? r.top - anchor.y
                                      : anchor.y >= r.bottom ? anchor.y - r.bottom : 0;
                    const long dist2 = dx * dx + dy * dy;
                    if (bestDist2 < 0 || dist2 < bestDist2) {
                        bestDist2 = dist2;
                        output = candidate;
                    }
                    if (dist2 == 0) break;
                }
                if (bestDist2 == 0) break;
            }
            if (!output) output = first;
        }
        if (!output) Fatal("EnumOutputs", DXGI_ERROR_NOT_FOUND);
        DXGI_OUTPUT_DESC odesc{};
        output->GetDesc(&odesc);
        outLeft = odesc.DesktopCoordinates.left;
        outTop = odesc.DesktopCoordinates.top;
        outW = static_cast<UINT>(odesc.DesktopCoordinates.right - odesc.DesktopCoordinates.left);
        outH = static_cast<UINT>(odesc.DesktopCoordinates.bottom - odesc.DesktopCoordinates.top);
        hr = output.As(&output1);
        if (FAILED(hr)) Fatal("Query IDXGIOutput1", hr);
        if (FAILED(RecreateDuplication())) Log("initial DuplicateOutput failed; will retry");

        RECT rc{};
        GetClientRect(hwnd, &rc);
        clientW = static_cast<UINT>(std::max<LONG>(rc.right - rc.left, 1));
        clientH = static_cast<UINT>(std::max<LONG>(rc.bottom - rc.top, 1));
        DXGI_SWAP_CHAIN_DESC1 sd{};
        sd.Width = clientW;
        sd.Height = clientH;
        sd.Format = DXGI_FORMAT_B8G8R8A8_UNORM; // pass-through, no gamma conversion
        sd.SampleDesc.Count = 1;
        sd.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT;
        sd.BufferCount = 2;
        sd.SwapEffect = DXGI_SWAP_EFFECT_FLIP_DISCARD;
        hr = factory->CreateSwapChainForHwnd(device.Get(), hwnd, &sd, nullptr, nullptr, &swapChain);
        if (FAILED(hr)) Fatal("CreateSwapChainForHwnd", hr);
        if (FAILED(RecreateBackRTV())) Fatal("CreateRenderTargetView", hr);

        return CreatePipeline();
    }

    HRESULT RecreateBackRTV() {
        backRTV.Reset();
        ComPtr<ID3D11Texture2D> back;
        HRESULT hr = swapChain->GetBuffer(0, IID_PPV_ARGS(&back));
        if (FAILED(hr)) return hr;
        return device->CreateRenderTargetView(back.Get(), nullptr, &backRTV);
    }

    void OnResize(UINT w, UINT h) {
        // The window is positioned (SetWindowPos) before Init creates
        // the swapchain; WM_SIZE arrives synchronously for that move.
        if (!swapChain) {
            clientW = w;
            clientH = h;
            return;
        }
        if (w == 0 || h == 0) return;
        if (w == clientW && h == clientH) {
            pendingW = pendingH = 0;
            return;
        }
        // Defer: ResizeBuffers mid-frame (WM_SIZE can arrive from our
        // own SetWindowPos between draw and present) fails with
        // INVALID_CALL while a present is still queued. The loop
        // applies it at the top of the next iteration instead, where
        // a failure simply retries next frame -- clientW/clientH keep
        // describing the swapchain until a resize actually lands, so
        // rendering can never stretch a stale-size surface.
        pendingW = w;
        pendingH = h;
    }

    // Apply a deferred resize, if any. Returns false on device loss.
    bool ApplyPendingResize() {
        if (pendingW == 0 || (pendingW == clientW && pendingH == clientH)) {
            pendingW = pendingH = 0;
            return true;
        }
        context->OMSetRenderTargets(0, nullptr, nullptr);
        backRTV.Reset(); // must release the backbuffer reference first
        context->Flush();
        HRESULT hr = swapChain->ResizeBuffers(0, pendingW, pendingH,
                                              DXGI_FORMAT_B8G8R8A8_UNORM, 0);
        if (FAILED(hr)) {
            if (hr == DXGI_ERROR_DEVICE_REMOVED || hr == DXGI_ERROR_DEVICE_RESET) {
                Log("swapchain device lost 0x%08lX", hr);
                return false;
            }
            return true; // try again next frame
        }
        if (FAILED(RecreateBackRTV())) {
            Log("CreateRenderTargetView after resize failed");
            return true; // pending stays set: retry whole resize next frame
        }
        clientW = pendingW;
        clientH = pendingH;
        pendingW = pendingH = 0;
        return true;
    }

    HRESULT RecreateDuplication() {
        duplication.Reset();
        return output1->DuplicateOutput(device.Get(), &duplication);
    }

    // Keep a mapped mip-level copy of the clean desktop available for
    // BackdropLuminance(). Copies are submitted into the idle slot and
    // mapped (DO_NOT_WAIT) on a later call -- once the GPU has had a
    // frame to reach them -- while the previous slot stays readable.
    // Returns false when no sample is available yet (capture format
    // isn't plain 8-bit UNORM, or nothing has been sampled so far).
    bool BeginBackdropSample() {
        auto haveSample = [&] { return sampleActive >= 0 && samplePtr[sampleActive]; };

        // Finish a copy submitted on an earlier frame, if it landed.
        if (samplePending >= 0) {
            D3D11_MAPPED_SUBRESOURCE ms{};
            const HRESULT mapHr =
                context->Map(sampleStaging[samplePending].Get(), 0, D3D11_MAP_READ,
                             D3D11_MAP_FLAG_DO_NOT_WAIT, &ms);
            if (SUCCEEDED(mapHr)) {
                if (sampleActive >= 0 && sampleActive != samplePending &&
                    samplePtr[sampleActive]) {
                    context->Unmap(sampleStaging[sampleActive].Get(), 0);
                    samplePtr[sampleActive] = nullptr;
                }
                samplePtr[samplePending] = static_cast<const uint8_t *>(ms.pData);
                samplePitch = ms.RowPitch;
                sampleActive = samplePending;
                samplePending = -1;
                sampleTick = 0;
            }
            // Still in flight: keep reading the previous sample.
            return haveSample();
        }

        if (haveSample() && ++sampleTick % 3 != 0) return true; // reuse mapped sample
        if (!texturesReady || !cleanTex[cleanCurrent]) return haveSample();
        ID3D11Texture2D *src = cleanTex[cleanCurrent].Get();
        D3D11_TEXTURE2D_DESC desc{};
        src->GetDesc(&desc);
        if (desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM &&
            desc.Format != DXGI_FORMAT_R8G8B8A8_UNORM)
            return haveSample();
        UINT level = desc.Width > 3000 ? 5 : 4;
        if (desc.MipLevels == 0) return haveSample();
        if (level >= desc.MipLevels) level = desc.MipLevels - 1;
        const UINT mw = std::max(1u, desc.Width >> level);
        const UINT mh = std::max(1u, desc.Height >> level);

        if (sampleW != mw || sampleH != mh || sampleFormat != desc.Format) {
            // Size/format changed (or first sample): recreate both
            // slots so the shared dims always match the active slot.
            for (int i = 0; i < 2; i++) {
                if (samplePtr[i]) {
                    context->Unmap(sampleStaging[i].Get(), 0);
                    samplePtr[i] = nullptr;
                }
                sampleStaging[i].Reset();
            }
            sampleActive = -1;
            samplePending = -1;
            sampleW = mw;
            sampleH = mh;
            sampleFormat = desc.Format;
            sampleBGRA = desc.Format == DXGI_FORMAT_B8G8R8A8_UNORM;
        }
        const int target = sampleActive == 0 ? 1 : 0;
        if (!sampleStaging[target]) {
            D3D11_TEXTURE2D_DESC sd{};
            sd.Width = mw;
            sd.Height = mh;
            sd.MipLevels = 1;
            sd.ArraySize = 1;
            sd.Format = desc.Format;
            sd.SampleDesc.Count = 1;
            sd.Usage = D3D11_USAGE_STAGING;
            sd.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
            if (FAILED(device->CreateTexture2D(&sd, nullptr, &sampleStaging[target])))
                return haveSample();
        }
        if (samplePtr[target]) { // idle slot still mapped from before
            context->Unmap(sampleStaging[target].Get(), 0);
            samplePtr[target] = nullptr;
        }
        const D3D11_BOX box{0, 0, 0, mw, mh, 1};
        context->CopySubresourceRegion(sampleStaging[target].Get(), 0, 0, 0, 0, src, level,
                                       &box);
        samplePending = target; // mapped on a later call, not this one
        return haveSample();
    }

    void EndBackdropSample() {
        for (int i = 0; i < 2; i++) {
            if (samplePtr[i]) {
                context->Unmap(sampleStaging[i].Get(), 0);
                samplePtr[i] = nullptr;
            }
        }
        sampleActive = -1;
        samplePending = -1;
    }

    // Mean sRGB luminance (0..1) of the clean desktop behind a rect in
    // client pixels. Texel counts at mip 4/5 are small, so scanning
    // the rect on the CPU is cheap.
    float BackdropLuminance(const ImVec2 &min, const ImVec2 &size) const {
        if (sampleActive < 0 || !samplePtr[sampleActive] || sampleW == 0 ||
            clientW == 0 || clientH == 0)
            return 0.0f;
        const uint8_t *base = samplePtr[sampleActive];
        float cuv[4];
        WindowUVRect(cuv, /*wholeWindow=*/false);
        auto texelX = [&](float cx) {
            const float u = cuv[0] + (cx / static_cast<float>(clientW)) * cuv[2];
            return static_cast<int>(std::floor(u * static_cast<float>(sampleW)));
        };
        auto texelY = [&](float cy) {
            const float v = cuv[1] + (cy / static_cast<float>(clientH)) * cuv[3];
            return static_cast<int>(std::floor(v * static_cast<float>(sampleH)));
        };
        const int x0 = std::clamp(texelX(min.x), 0, static_cast<int>(sampleW) - 1);
        const int x1 = std::clamp(texelX(min.x + std::max(size.x, 1.0f)), x0,
                                  static_cast<int>(sampleW) - 1);
        const int y0 = std::clamp(texelY(min.y), 0, static_cast<int>(sampleH) - 1);
        const int y1 = std::clamp(texelY(min.y + std::max(size.y, 1.0f)), y0,
                                  static_cast<int>(sampleH) - 1);
        double sum = 0.0;
        int count = 0;
        for (int y = y0; y <= y1; y++) {
            const uint8_t *row = base + static_cast<size_t>(y) * samplePitch;
            for (int x = x0; x <= x1; x++) {
                const uint8_t *px = row + static_cast<size_t>(x) * 4;
                const double r = px[sampleBGRA ? 2 : 0];
                const double g = px[1];
                const double b = px[sampleBGRA ? 0 : 2];
                sum += (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255.0;
                count++;
            }
        }
        return count ? static_cast<float>(sum / count) : 0.0f;
    }

    bool CreatePipeline() {
        ComPtr<ID3DBlob> vs, ps;
        auto must = [](bool ok) {
            if (!ok) Fatal("shader compile", E_FAIL);
            return true;
        };
        must(CompileShader(kFullscreenVS, "main", "vs_5_0", vs));
        device->CreateVertexShader(vs->GetBufferPointer(), vs->GetBufferSize(), nullptr, &fsVS);
        must(CompileShader(kGlassVS, "main", "vs_5_0", vs));
        device->CreateVertexShader(vs->GetBufferPointer(), vs->GetBufferSize(), nullptr, &glassVS);
        must(CompileShader(kCompositePS, "main", "ps_5_0", ps));
        device->CreatePixelShader(ps->GetBufferPointer(), ps->GetBufferSize(), nullptr, &compositePS);
        must(CompileShader(kBackgroundPS, "main", "ps_5_0", ps));
        device->CreatePixelShader(ps->GetBufferPointer(), ps->GetBufferSize(), nullptr, &backgroundPS);
        must(CompileShader(kGlassPS, "main", "ps_5_0", ps));
        device->CreatePixelShader(ps->GetBufferPointer(), ps->GetBufferSize(), nullptr, &glassPS);

        D3D11_BUFFER_DESC cbd{};
        cbd.ByteWidth = sizeof(SimpleCBData);
        cbd.Usage = D3D11_USAGE_DYNAMIC;
        cbd.BindFlags = D3D11_BIND_CONSTANT_BUFFER;
        cbd.CPUAccessFlags = D3D11_CPU_ACCESS_WRITE;
        if (FAILED(device->CreateBuffer(&cbd, nullptr, &simpleCB))) return false;
        cbd.ByteWidth = sizeof(GlassCBData);
        if (FAILED(device->CreateBuffer(&cbd, nullptr, &glassCB))) return false;

        D3D11_BUFFER_DESC vbd{};
        vbd.ByteWidth = sizeof(Vtx) * 4;
        vbd.Usage = D3D11_USAGE_DYNAMIC;
        vbd.BindFlags = D3D11_BIND_VERTEX_BUFFER;
        vbd.CPUAccessFlags = D3D11_CPU_ACCESS_WRITE;
        if (FAILED(device->CreateBuffer(&vbd, nullptr, &quadVB))) return false;

        const UINT idx[6] = {0, 1, 2, 0, 2, 3};
        D3D11_SUBRESOURCE_DATA idata{idx, 0, 0};
        D3D11_BUFFER_DESC ibd{};
        ibd.ByteWidth = sizeof(idx);
        ibd.BindFlags = D3D11_BIND_INDEX_BUFFER;
        if (FAILED(device->CreateBuffer(&ibd, &idata, &quadIB))) return false;

        D3D11_INPUT_ELEMENT_DESC layout[] = {
            {"POSITION", 0, DXGI_FORMAT_R32G32_FLOAT, 0, 0, D3D11_INPUT_PER_VERTEX_DATA, 0}};
        ComPtr<ID3DBlob> gvs;
        CompileShader(kGlassVS, "main", "vs_5_0", gvs);
        if (FAILED(device->CreateInputLayout(layout, 1, gvs->GetBufferPointer(),
                                             gvs->GetBufferSize(), &glassLayout)))
            return false;

        D3D11_SAMPLER_DESC sam{};
        sam.Filter = D3D11_FILTER_MIN_MAG_MIP_LINEAR;
        sam.AddressU = sam.AddressV = sam.AddressW = D3D11_TEXTURE_ADDRESS_CLAMP;
        sam.MaxLOD = D3D11_FLOAT32_MAX;
        device->CreateSamplerState(&sam, &linearClamp);

        D3D11_BLEND_DESC blend{};
        blend.IndependentBlendEnable = TRUE;
        for (auto &rt : blend.RenderTarget) {
            rt.BlendEnable = FALSE;
            rt.RenderTargetWriteMask = D3D11_COLOR_WRITE_ENABLE_ALL;
        }
        HRESULT hrOff = device->CreateBlendState(&blend, &blendOff);
        for (auto &rt : blend.RenderTarget) {
            rt.BlendEnable = TRUE;
            rt.SrcBlend = D3D11_BLEND_SRC_ALPHA;
            rt.DestBlend = D3D11_BLEND_INV_SRC_ALPHA;
            // NOTE: BlendOp/BlendOpAlpha must be set explicitly --
            // zero-initialized they are 0, but D3D11_BLEND_OP_ADD is 1 and
            // 0 is not a defined op, so CreateBlendState fails with
            // E_INVALIDARG (leaving blendOn null and glass margins
            // rendering opaque black). The disabled state above succeeds
            // either way because the op is ignored when blending is off.
            rt.BlendOp = D3D11_BLEND_OP_ADD;
            rt.SrcBlendAlpha = D3D11_BLEND_SRC_ALPHA;
            rt.DestBlendAlpha = D3D11_BLEND_INV_SRC_ALPHA;
            rt.BlendOpAlpha = D3D11_BLEND_OP_ADD;
        }
        HRESULT hrOn = device->CreateBlendState(&blend, &blendOn);
        if (FAILED(hrOff) || FAILED(hrOn))
            Log("WARNING: CreateBlendState off=0x%08lX on=0x%08lX",
                static_cast<unsigned long>(hrOff),
                static_cast<unsigned long>(hrOn));

        D3D11_RASTERIZER_DESC rast{};
        rast.CullMode = D3D11_CULL_NONE;
        rast.FillMode = D3D11_FILL_SOLID;
        device->CreateRasterizerState(&rast, &rasterNoCull);
        return true;
    }

    // Window rect (screen coords) as uv offset+size inside the output texture.
    void WindowUVRect(float out4[4], bool wholeWindow) const {
        RECT r{};
        if (wholeWindow) {
            GetWindowRect(hwnd, &r);
        } else {
            GetClientRect(hwnd, &r);
            POINT pt{r.left, r.top};
            ClientToScreen(hwnd, &pt);
            const LONG w = r.right - r.left, h = r.bottom - r.top;
            r = {pt.x, pt.y, pt.x + w, pt.y + h};
        }
        out4[0] = static_cast<float>(r.left - outLeft) / static_cast<float>(outW);
        out4[1] = static_cast<float>(r.top - outTop) / static_cast<float>(outH);
        out4[2] = static_cast<float>(r.right - r.left) / static_cast<float>(outW);
        out4[3] = static_cast<float>(r.bottom - r.top) / static_cast<float>(outH);
    }

    bool EnsureCaptureTextures(const D3D11_TEXTURE2D_DESC &desc) {
        if (texturesReady && desc.Width == captureW && desc.Height == captureH &&
            desc.Format == captureFormat)
            return true;
        captureTex.Reset(); captureSRV.Reset();
        for (int i = 0; i < 2; i++) {
            cleanTex[i].Reset(); cleanSRV[i].Reset(); cleanRTV[i].Reset();
        }
        texturesReady = false;

        D3D11_TEXTURE2D_DESC td = desc;
        td.BindFlags = D3D11_BIND_SHADER_RESOURCE;
        td.Usage = D3D11_USAGE_DEFAULT;
        td.CPUAccessFlags = 0;
        td.MipLevels = 1;
        td.MiscFlags = 0;
        td.ArraySize = 1;
        td.SampleDesc.Count = 1;
        td.SampleDesc.Quality = 0;
        if (FAILED(device->CreateTexture2D(&td, nullptr, &captureTex))) return false;
        if (FAILED(device->CreateShaderResourceView(captureTex.Get(), nullptr, &captureSRV)))
            return false;

        td.BindFlags = D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET;
        td.MiscFlags = D3D11_RESOURCE_MISC_GENERATE_MIPS;
        td.MipLevels = 0; // full chain, for the blur-by-mip sampling
        for (int i = 0; i < 2; i++) {
            if (FAILED(device->CreateTexture2D(&td, nullptr, &cleanTex[i]))) return false;
            if (FAILED(device->CreateShaderResourceView(cleanTex[i].Get(), nullptr, &cleanSRV[i])))
                return false;
            if (FAILED(device->CreateRenderTargetView(cleanTex[i].Get(), nullptr, &cleanRTV[i])))
                return false;
        }
        captureW = desc.Width;
        captureH = desc.Height;
        captureFormat = desc.Format;
        cleanCurrent = 0;
        texturesReady = true;
        Log("capture textures %ux%u fmt=%d", captureW, captureH, (int)captureFormat);
        return true;
    }

    template <typename T>
    void WriteCB(ComPtr<ID3D11Buffer> &buf, const T &data) {
        D3D11_MAPPED_SUBRESOURCE ms{};
        if (SUCCEEDED(context->Map(buf.Get(), 0, D3D11_MAP_WRITE_DISCARD, 0, &ms))) {
            memcpy(ms.pData, &data, sizeof(T));
            context->Unmap(buf.Get(), 0);
        }
    }

    void CompositeCaptured(bool masked) {
        const int oldIdx = cleanCurrent;
        const int newIdx = 1 - oldIdx;
        SimpleCBData cb{};
        WindowUVRect(cb.a, /*wholeWindow=*/true);
        cb.b[0] = masked ? 1.0f : 0.0f;

        D3D11_VIEWPORT vp{0, 0, static_cast<float>(outW), static_cast<float>(outH), 0, 1};
        context->RSSetViewports(1, &vp);
        context->OMSetRenderTargets(1, cleanRTV[newIdx].GetAddressOf(), nullptr);
        context->OMSetBlendState(blendOff.Get(), nullptr, 0xFFFFFFFF);
        context->RSSetState(rasterNoCull.Get());
        context->VSSetShader(fsVS.Get(), nullptr, 0);
        context->PSSetShader(compositePS.Get(), nullptr, 0);
        ID3D11ShaderResourceView *srvs[2] = {captureSRV.Get(), cleanSRV[oldIdx].Get()};
        context->PSSetShaderResources(0, 2, srvs);
        context->PSSetSamplers(0, 1, linearClamp.GetAddressOf());
        WriteCB(simpleCB, cb);
        context->PSSetConstantBuffers(0, 1, simpleCB.GetAddressOf());
        context->Draw(3, 0);
        context->OMSetRenderTargets(0, nullptr, nullptr);
        ID3D11ShaderResourceView *none[2] = {nullptr, nullptr};
        context->PSSetShaderResources(0, 2, none);
        context->GenerateMips(cleanSRV[newIdx].Get());
        cleanCurrent = newIdx;
    }

    // Returns true if a new desktop frame was consumed.
    bool AcquireAndComposite(UINT timeoutMs, bool masked) {
        if (!duplication) {
            if (FAILED(RecreateDuplication())) return false;
        }
        DXGI_OUTDUPL_FRAME_INFO info{};
        ComPtr<IDXGIResource> frameRes;
        HRESULT hr = duplication->AcquireNextFrame(timeoutMs, &info, &frameRes);
        if (hr == DXGI_ERROR_WAIT_TIMEOUT) return false; // desktop static
        if (hr == DXGI_ERROR_ACCESS_LOST) {
            Log("duplication ACCESS_LOST, recreating");
            RecreateDuplication();
            return false;
        }
        if (FAILED(hr)) {
            Log("AcquireNextFrame failed 0x%08lX", hr);
            return false;
        }
        ComPtr<ID3D11Texture2D> frameTex;
        hr = frameRes.As(&frameTex);
        if (SUCCEEDED(hr)) {
            D3D11_TEXTURE2D_DESC desc{};
            frameTex->GetDesc(&desc);
            if (EnsureCaptureTextures(desc)) {
                context->CopyResource(captureTex.Get(), frameTex.Get());
                CompositeCaptured(masked);
            }
        }
        duplication->ReleaseFrame();
        return true;
    }

    void SeedCleanDesktop() {
        // Window is still hidden here. Desktop Duplication only delivers a
        // frame when something on the desktop changes, so nudge the cursor
        // to force one if the first waits time out. With
        // WDA_EXCLUDEFROMCAPTURE the window is invisible to capture anyway,
        // so no hiding/masking tricks are needed at any point.
        for (int i = 0; i < 12; i++) {
            if (AcquireAndComposite(120, /*masked=*/false)) {
                Log("clean desktop seeded (excludeFromCapture=%d)",
                    excludeFromCapture ? 1 : 0);
                return;
            }
            POINT p{};
            GetCursorPos(&p);
            SetCursorPos(p.x + 1, p.y);
            Sleep(10);
            SetCursorPos(p.x, p.y);
        }
        Log("WARNING: could not seed clean desktop capture");
    }

    // Fallback path only (no WDA_EXCLUDEFROMCAPTURE): move the window
    // off-screen just long enough to capture one frame of the desktop
    // behind it, then move it back -- all before the next Present.
    // Dispatch pending messages for a while. Window visibility changes are
    // deferred until the message pump runs, so hide/show needs this before
    // DWM (and therefore Desktop Duplication) actually applies them.
    void PumpMessagesFor(DWORD ms) {
        const ULONGLONG end = GetTickCount64() + ms;
        while (GetTickCount64() < end) {
            MSG m{};
            while (PeekMessageW(&m, nullptr, 0, 0, PM_REMOVE)) {
                if (m.message == WM_QUIT) {
                    PostQuitMessage(static_cast<int>(m.wParam));
                    return;
                }
                TranslateMessage(&m);
                DispatchMessageW(&m);
            }
            Sleep(1);
        }
    }

    void HideRefreshCapture() {
        // Move off-screen rather than hide: DWM may keep a hidden
        // flip-model window's surface in Desktop Duplication output,
        // but a window outside the output rect cannot be captured.
        RECT wr{};
        GetWindowRect(hwnd, &wr);
        SetWindowPos(hwnd, nullptr, -10000, -10000, 0, 0,
                     SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        PumpMessagesFor(30); // let the move take effect in DWM
        // The first frame after hiding may still be a stale one composed
        // before the hide (it contains our window). Consume and discard
        // it, then capture the post-hide frame. If there was no stale
        // frame, the second acquire simply times out and the first
        // (already clean) capture stands.
        const bool got1 = AcquireAndComposite(50, /*masked=*/false);
        const bool got2 = AcquireAndComposite(50, /*masked=*/false);
        if (!got2) {
            POINT p{};
            GetCursorPos(&p);
            SetCursorPos(p.x + 1, p.y);
            Sleep(5);
            SetCursorPos(p.x, p.y);
            AcquireAndComposite(50, /*masked=*/false);
        }
        (void)got1;
        SetWindowPos(hwnd, nullptr, wr.left, wr.top, 0, 0,
                     SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        PumpMessagesFor(10);
    }

    void DrawBackground() {
        if (!texturesReady) {
            const float clear[4] = {0.05f, 0.05f, 0.08f, 1.0f};
            context->ClearRenderTargetView(backRTV.Get(), clear);
            return;
        }
        SimpleCBData cb{};
        WindowUVRect(cb.a, /*wholeWindow=*/false);
        D3D11_VIEWPORT vp{0, 0, static_cast<float>(clientW), static_cast<float>(clientH), 0, 1};
        context->RSSetViewports(1, &vp);
        context->OMSetRenderTargets(1, backRTV.GetAddressOf(), nullptr);
        context->OMSetBlendState(blendOff.Get(), nullptr, 0xFFFFFFFF);
        context->RSSetState(rasterNoCull.Get());
        context->VSSetShader(fsVS.Get(), nullptr, 0);
        context->PSSetShader(backgroundPS.Get(), nullptr, 0);
        ID3D11ShaderResourceView *srv = cleanSRV[cleanCurrent].Get();
        context->PSSetShaderResources(0, 1, &srv);
        context->PSSetSamplers(0, 1, linearClamp.GetAddressOf());
        WriteCB(simpleCB, cb);
        context->PSSetConstantBuffers(0, 1, simpleCB.GetAddressOf());
        context->Draw(3, 0);
        ID3D11ShaderResourceView *none = nullptr;
        context->PSSetShaderResources(0, 1, &none);
    }

    void DrawGlass(const std::vector<GlassRect> &rects) {
        if (!texturesReady || rects.empty()) return;
        context->OMSetBlendState(blendOn.Get(), nullptr, 0xFFFFFFFF);
        context->VSSetShader(glassVS.Get(), nullptr, 0);
        context->PSSetShader(glassPS.Get(), nullptr, 0);
        context->IASetInputLayout(glassLayout.Get());
        context->IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        context->IASetIndexBuffer(quadIB.Get(), DXGI_FORMAT_R32_UINT, 0);
        ID3D11ShaderResourceView *srv = cleanSRV[cleanCurrent].Get();
        context->PSSetShaderResources(0, 1, &srv);
        context->PSSetSamplers(0, 1, linearClamp.GetAddressOf());
        context->VSSetConstantBuffers(0, 1, glassCB.GetAddressOf());
        context->PSSetConstantBuffers(0, 1, glassCB.GetAddressOf());

        float blurLod = glass.blur_radius_px <= 1.0f
                            ? 0.0f
                            : std::clamp(std::log2(glass.blur_radius_px), 0.0f, 7.5f);
        float refrHeight = std::max(glass.refraction_px * 1.8f, 8.0f);

        float clientUV[4];
        WindowUVRect(clientUV, /*wholeWindow=*/false);

        const float margin = 24.0f;
        for (const GlassRect &r : rects) {
            GlassCBData cb{};
            cb.rect[0] = r.min.x; cb.rect[1] = r.min.y;
            cb.rect[2] = r.min.x + r.size.x; cb.rect[3] = r.min.y + r.size.y;
            cb.radii[0] = r.radius;
            for (int i = 0; i < 4; i++) cb.cleanRectUV[i] = clientUV[i];
            cb.windowSize[0] = static_cast<float>(clientW);
            cb.windowSize[1] = static_cast<float>(clientH);
            cb.params1[0] = blurLod;
            cb.params1[1] = refrHeight;
            cb.params1[2] = glass.refraction_px;
            cb.params1[3] = glass.dispersion;
            cb.params2[0] = cb.params2[1] = cb.params2[2] = 1.0f;
            cb.params2[3] = glass.tint_alpha;
            cb.params3[0] = 1.0f; // shadow strength
            cb.params3[1] = 1.0f; // highlight strength

            const Vtx verts[4] = {
                {r.min.x - margin, r.min.y - margin},
                {r.min.x + r.size.x + margin, r.min.y - margin},
                {r.min.x + r.size.x + margin, r.min.y + r.size.y + margin},
                {r.min.x - margin, r.min.y + r.size.y + margin},
            };
            D3D11_MAPPED_SUBRESOURCE ms{};
            if (SUCCEEDED(context->Map(quadVB.Get(), 0, D3D11_MAP_WRITE_DISCARD, 0, &ms))) {
                memcpy(ms.pData, verts, sizeof(verts));
                context->Unmap(quadVB.Get(), 0);
            }
            UINT stride = sizeof(Vtx), offset = 0;
            context->IASetVertexBuffers(0, 1, quadVB.GetAddressOf(), &stride, &offset);
            WriteCB(glassCB, cb);
            context->DrawIndexed(6, 0, 0);
        }
        ID3D11ShaderResourceView *none = nullptr;
        context->PSSetShaderResources(0, 1, &none);
    }
};

App g_app;

std::wstring Widen(const std::string &s) {
    if (s.empty()) return L"";
    const int n = MultiByteToWideChar(CP_ACP, 0, s.c_str(), -1, nullptr, 0);
    std::wstring wide(static_cast<size_t>(std::max(n - 1, 0)), L'\0');
    if (n > 1) MultiByteToWideChar(CP_ACP, 0, s.c_str(), -1, wide.data(), n);
    return wide;
}

std::string Narrow(const std::wstring &s) {
    if (s.empty()) return "";
    const int n = WideCharToMultiByte(CP_ACP, 0, s.c_str(), -1, nullptr, 0, nullptr, nullptr);
    std::string out(static_cast<size_t>(std::max(n - 1, 0)), '\0');
    if (n > 1) WideCharToMultiByte(CP_ACP, 0, s.c_str(), -1, out.data(), n, nullptr, nullptr);
    return out;
}

// Folder picker for the save-directory field (in/out ANSI path text).
bool BrowseForFolder(HWND hwnd, std::string &io) {
    ComPtr<IFileDialog> dlg;
    if (FAILED(CoCreateInstance(CLSID_FileOpenDialog, nullptr, CLSCTX_INPROC_SERVER,
                                IID_PPV_ARGS(&dlg))))
        return false;
    DWORD opts = 0;
    dlg->GetOptions(&opts);
    dlg->SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_NOCHANGEDIR);
    dlg->SetTitle(L"Choose a folder");
    if (!io.empty()) {
        ComPtr<IShellItem> item;
        if (SUCCEEDED(SHCreateItemFromParsingName(Widen(io).c_str(), nullptr,
                                                  IID_PPV_ARGS(&item))))
            dlg->SetFolder(item.Get());
    }
    if (FAILED(dlg->Show(hwnd))) return false;
    ComPtr<IShellItem> result;
    if (FAILED(dlg->GetResult(&result))) return false;
    PWSTR raw = nullptr;
    if (FAILED(result->GetDisplayName(SIGDN_FILESYSPATH, &raw))) return false;
    io = Narrow(raw);
    CoTaskMemFree(raw);
    return true;
}

// ---------------------------------------------------------------------------
// Recent-screenshot thumbnails: GPU textures uploaded on the UI
// thread from worker-decoded RGBA. ImGui's DX11 backend takes the
// shader-resource view as its texture id; the texture itself is kept
// alive in a map keyed by that view until destroy.

std::unordered_map<ID3D11ShaderResourceView *, ComPtr<ID3D11Texture2D>> g_thumbTextures;

ImTextureID CreateThumbTexture(int w, int h, const void *rgba) {
    D3D11_TEXTURE2D_DESC desc{};
    desc.Width = static_cast<UINT>(w);
    desc.Height = static_cast<UINT>(h);
    desc.MipLevels = 1;
    desc.ArraySize = 1;
    desc.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
    desc.SampleDesc.Count = 1;
    desc.Usage = D3D11_USAGE_DEFAULT;
    desc.BindFlags = D3D11_BIND_SHADER_RESOURCE;
    D3D11_SUBRESOURCE_DATA init{rgba, static_cast<UINT>(w) * 4, 0};
    ComPtr<ID3D11Texture2D> tex;
    if (FAILED(g_app.device->CreateTexture2D(&desc, &init, &tex))) return 0;
    ComPtr<ID3D11ShaderResourceView> srv;
    if (FAILED(g_app.device->CreateShaderResourceView(tex.Get(), nullptr, &srv)))
        return 0;
    ID3D11ShaderResourceView *raw = srv.Detach();
    g_thumbTextures[raw] = tex;
    return static_cast<ImTextureID>(reinterpret_cast<uintptr_t>(raw));
}

void DestroyThumbTexture(ImTextureID id) {
    auto *srv = reinterpret_cast<ID3D11ShaderResourceView *>(
        static_cast<uintptr_t>(id));
    if (!srv) return;
    g_thumbTextures.erase(srv); // releases the texture
    srv->Release();
}

// Decode the PNG and wrap it as a bottom-up CF_DIB in a movable
// global block (ownership passes to the caller). Shared by the
// clipboard copy and the drag-out data object.
HGLOBAL BuildPngDibHGlobal(const std::string &path, std::string &error) {
    int w = 0, h = 0;
    std::vector<uint8_t> rgba;
    if (!DecodePngFileToRgba(path, w, h, rgba, error)) return nullptr;
    const size_t stride = static_cast<size_t>(w) * 4;
    const size_t dibSize = sizeof(BITMAPINFOHEADER) + stride * static_cast<size_t>(h);
    HGLOBAL hDib = GlobalAlloc(GMEM_MOVEABLE, dibSize);
    if (!hDib) {
        error = "Couldn't allocate the clipboard image.";
        return nullptr;
    }
    auto *bih = static_cast<BITMAPINFOHEADER *>(GlobalLock(hDib));
    if (!bih) {
        GlobalFree(hDib);
        error = "Couldn't allocate the clipboard image.";
        return nullptr;
    }
    std::memset(bih, 0, sizeof(BITMAPINFOHEADER));
    bih->biSize = sizeof(BITMAPINFOHEADER);
    bih->biWidth = w;
    bih->biHeight = h; // positive: bottom-up rows, the classic CF_DIB layout
    bih->biPlanes = 1;
    bih->biBitCount = 32;
    bih->biCompression = BI_RGB;
    bih->biSizeImage = static_cast<DWORD>(stride * static_cast<size_t>(h));
    uint8_t *dst = reinterpret_cast<uint8_t *>(bih + 1);
    for (int y = 0; y < h; y++) {
        const uint8_t *srcRow = &rgba[static_cast<size_t>(y) * stride];
        uint8_t *dstRow = dst + static_cast<size_t>(h - 1 - y) * stride;
        for (int x = 0; x < w; x++) {
            dstRow[x * 4 + 0] = srcRow[x * 4 + 2]; // B
            dstRow[x * 4 + 1] = srcRow[x * 4 + 1]; // G
            dstRow[x * 4 + 2] = srcRow[x * 4 + 0]; // R
            dstRow[x * 4 + 3] = 255;
        }
    }
    GlobalUnlock(hDib);
    return hDib;
}

// Worker-thread clipboard copy: decode the PNG, build a bottom-up
// CF_DIB (the format every paste target understands) plus the raw
// bytes under the registered "PNG" format, then hand both to the
// system clipboard (which owns the memory after a successful set).
bool CopyPngToClipboard(const std::string &path, std::string &error) {
    HGLOBAL hDib = BuildPngDibHGlobal(path, error);
    if (!hDib) return false;

    HGLOBAL hPng = nullptr;
    const UINT pngFormat = RegisterClipboardFormatW(L"PNG");
    if (pngFormat) {
        std::ifstream in(path, std::ios::binary);
        std::vector<uint8_t> bytes((std::istreambuf_iterator<char>(in)),
                                   std::istreambuf_iterator<char>());
        hPng = bytes.empty() ? nullptr : GlobalAlloc(GMEM_MOVEABLE, bytes.size());
        if (hPng) {
            void *dst = GlobalLock(hPng);
            if (dst) {
                std::memcpy(dst, bytes.data(), bytes.size());
                GlobalUnlock(hPng);
            } else {
                GlobalFree(hPng);
                hPng = nullptr;
            }
        }
    }

    bool opened = false;
    for (int attempt = 0; attempt < 20 && !opened; attempt++) {
        opened = OpenClipboard(nullptr) != FALSE;
        if (!opened) Sleep(10); // another app holds the clipboard briefly
    }
    bool ok = false;
    if (opened) {
        EmptyClipboard();
        if (SetClipboardData(CF_DIB, hDib)) {
            ok = true; // system owns hDib now
            hDib = nullptr;
            if (pngFormat && hPng && !SetClipboardData(pngFormat, hPng)) {
                GlobalFree(hPng); // PNG is a bonus; DIB alone is fine
                hPng = nullptr;
            }
        }
        CloseClipboard();
    }
    if (hDib) GlobalFree(hDib);
    if (hPng) GlobalFree(hPng);
    if (!ok) error = "Couldn't copy the image to the clipboard.";
    return ok;
}

// Drag-out source: offers the screenshot as a file list (what
// chat apps and Explorer accept for a dropped image), the raw PNG
// bytes, and a CF_DIB. Image data is rendered only when the drop
// target asks for it (GetData), so starting the drag itself is
// just the file path -- no decode on the UI thread up front.
class ThumbFormatEnum : public IEnumFORMATETC {
  public:
    explicit ThumbFormatEnum(std::vector<FORMATETC> formats)
        : formats_(std::move(formats)) {}
    HRESULT STDMETHODCALLTYPE QueryInterface(REFIID riid, void **ppv) override {
        if (!ppv) return E_INVALIDARG;
        if (riid == IID_IUnknown || riid == IID_IEnumFORMATETC) {
            *ppv = static_cast<IEnumFORMATETC *>(this);
            AddRef();
            return S_OK;
        }
        *ppv = nullptr;
        return E_NOINTERFACE;
    }
    ULONG STDMETHODCALLTYPE AddRef() override {
        return static_cast<ULONG>(InterlockedIncrement(&refs_));
    }
    ULONG STDMETHODCALLTYPE Release() override {
        const ULONG n = static_cast<ULONG>(InterlockedDecrement(&refs_));
        if (n == 0) delete this;
        return n;
    }
    HRESULT STDMETHODCALLTYPE Next(ULONG count, FORMATETC *formats,
                                   ULONG *fetched) override {
        if (!formats) return E_INVALIDARG;
        ULONG done = 0;
        while (done < count && index_ < formats_.size()) {
            formats[done] = formats_[index_];
            formats[done].ptd = nullptr;
            done++;
            index_++;
        }
        if (fetched) *fetched = done;
        return done == count ? S_OK : S_FALSE;
    }
    HRESULT STDMETHODCALLTYPE Skip(ULONG count) override {
        if (count > formats_.size() - index_) {
            index_ = formats_.size();
            return S_FALSE;
        }
        index_ += count;
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE Reset() override {
        index_ = 0;
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE Clone(IEnumFORMATETC **ppv) override {
        if (!ppv) return E_INVALIDARG;
        auto *copy = new ThumbFormatEnum(formats_);
        copy->index_ = index_;
        *ppv = copy;
        return S_OK;
    }

  private:
    long refs_ = 1;
    size_t index_ = 0;
    std::vector<FORMATETC> formats_;
};

class ThumbDataObject : public IDataObject {
  public:
    explicit ThumbDataObject(std::string path) : path_(std::move(path)) {
        png_format_ = RegisterClipboardFormatW(L"PNG");
        formats_.push_back({CF_HDROP, nullptr, DVASPECT_CONTENT, -1, TYMED_HGLOBAL});
        if (png_format_ != 0) {
            formats_.push_back({static_cast<CLIPFORMAT>(png_format_), nullptr,
                                DVASPECT_CONTENT, -1, TYMED_HGLOBAL});
        }
        formats_.push_back({CF_DIB, nullptr, DVASPECT_CONTENT, -1, TYMED_HGLOBAL});
    }
    HRESULT STDMETHODCALLTYPE QueryInterface(REFIID riid, void **ppv) override {
        if (!ppv) return E_INVALIDARG;
        if (riid == IID_IUnknown || riid == IID_IDataObject) {
            *ppv = static_cast<IDataObject *>(this);
            AddRef();
            return S_OK;
        }
        *ppv = nullptr;
        return E_NOINTERFACE;
    }
    ULONG STDMETHODCALLTYPE AddRef() override {
        return static_cast<ULONG>(InterlockedIncrement(&refs_));
    }
    ULONG STDMETHODCALLTYPE Release() override {
        const ULONG n = static_cast<ULONG>(InterlockedDecrement(&refs_));
        if (n == 0) delete this;
        return n;
    }
    HRESULT STDMETHODCALLTYPE GetData(FORMATETC *fmt, STGMEDIUM *medium) override {
        // tymed 0 means "any storage medium" to some callers; we
        // always hand back global memory.
        if (!fmt || !medium || fmt->dwAspect != DVASPECT_CONTENT ||
            (fmt->tymed != 0 && fmt->tymed != TYMED_HGLOBAL) || fmt->ptd != nullptr)
            return DV_E_FORMATETC;
        HGLOBAL block = nullptr;
        if (fmt->cfFormat == CF_HDROP) {
            block = BuildDropFiles();
        } else if (fmt->cfFormat == CF_DIB) {
            std::string error;
            block = BuildPngDibHGlobal(path_, error);
        } else if (png_format_ != 0 && fmt->cfFormat == png_format_) {
            block = BuildPngBytes();
        }
        if (!block) return DV_E_FORMATETC;
        medium->tymed = TYMED_HGLOBAL;
        medium->hGlobal = block;
        medium->pUnkForRelease = nullptr;
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE GetDataHere(FORMATETC *, STGMEDIUM *) override {
        return DATA_E_FORMATETC;
    }
    HRESULT STDMETHODCALLTYPE QueryGetData(FORMATETC *fmt) override {
        if (!fmt || fmt->dwAspect != DVASPECT_CONTENT ||
            (fmt->tymed != 0 && (fmt->tymed & TYMED_HGLOBAL) == 0))
            return DV_E_FORMATETC;
        for (const FORMATETC &f : formats_)
            if (f.cfFormat == fmt->cfFormat) return S_OK;
        return DV_E_FORMATETC;
    }
    HRESULT STDMETHODCALLTYPE GetCanonicalFormatEtc(FORMATETC *, FORMATETC *) override {
        return DATA_E_FORMATETC;
    }
    HRESULT STDMETHODCALLTYPE SetData(FORMATETC *, STGMEDIUM *, BOOL) override {
        return E_NOTIMPL;
    }
    HRESULT STDMETHODCALLTYPE EnumFormatEtc(DWORD direction,
                                            IEnumFORMATETC **ppv) override {
        if (!ppv) return E_INVALIDARG;
        if (direction != DATADIR_GET) return E_NOTIMPL;
        *ppv = new ThumbFormatEnum(formats_);
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE DAdvise(FORMATETC *, DWORD, IAdviseSink *,
                                      DWORD *) override {
        return OLE_E_ADVISENOTSUPPORTED;
    }
    HRESULT STDMETHODCALLTYPE DUnadvise(DWORD) override { return OLE_E_ADVISENOTSUPPORTED; }
    HRESULT STDMETHODCALLTYPE EnumDAdvise(IEnumSTATDATA **) override {
        return OLE_E_ADVISENOTSUPPORTED;
    }

  private:
    HGLOBAL BuildDropFiles() {
        // The DROPFILES header (shlobj_core.h; spelled out here to
        // avoid pulling in all of shlobj.h): offset, point, then the
        // fNC/fWide flags -- 20 bytes, unchanged for decades.
        struct DropFilesHeader {
            DWORD pFiles;
            POINT pt;
            BOOL fNC;
            BOOL fWide;
        };
        const std::wstring wide = Widen(path_);
        const size_t bytes = sizeof(DropFilesHeader) + (wide.size() + 2) * sizeof(wchar_t);
        HGLOBAL block = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes);
        if (!block) return nullptr;
        auto *files = static_cast<DropFilesHeader *>(GlobalLock(block));
        if (!files) {
            GlobalFree(block);
            return nullptr;
        }
        files->pFiles = sizeof(DropFilesHeader);
        files->fWide = TRUE;
        // pt stays {0,0}; the zero-filled tail gives the required
        // double-null termination after the path's own null.
        std::memcpy(reinterpret_cast<uint8_t *>(files) + sizeof(DropFilesHeader),
                    wide.c_str(), wide.size() * sizeof(wchar_t));
        GlobalUnlock(block);
        return block;
    }
    HGLOBAL BuildPngBytes() {
        std::ifstream in(path_, std::ios::binary);
        std::vector<uint8_t> bytes((std::istreambuf_iterator<char>(in)),
                                   std::istreambuf_iterator<char>());
        if (bytes.empty()) return nullptr;
        HGLOBAL block = GlobalAlloc(GMEM_MOVEABLE, bytes.size());
        if (!block) return nullptr;
        void *dst = GlobalLock(block);
        if (!dst) {
            GlobalFree(block);
            return nullptr;
        }
        std::memcpy(dst, bytes.data(), bytes.size());
        GlobalUnlock(block);
        return block;
    }

    long refs_ = 1;
    std::string path_;
    UINT png_format_ = 0;
    std::vector<FORMATETC> formats_;
};

// Minimal drop source: standard cancel-on-Esc / drop-on-release
// continuation, default cursor feedback.
class ThumbDropSource : public IDropSource {
  public:
    HRESULT STDMETHODCALLTYPE QueryInterface(REFIID riid, void **ppv) override {
        if (!ppv) return E_INVALIDARG;
        if (riid == IID_IUnknown || riid == IID_IDropSource) {
            *ppv = static_cast<IDropSource *>(this);
            AddRef();
            return S_OK;
        }
        *ppv = nullptr;
        return E_NOINTERFACE;
    }
    ULONG STDMETHODCALLTYPE AddRef() override {
        return static_cast<ULONG>(InterlockedIncrement(&refs_));
    }
    ULONG STDMETHODCALLTYPE Release() override {
        const ULONG n = static_cast<ULONG>(InterlockedDecrement(&refs_));
        if (n == 0) delete this;
        return n;
    }
    HRESULT STDMETHODCALLTYPE QueryContinueDrag(BOOL escaped,
                                                DWORD keyState) override {
        if (escaped) return DRAGDROP_S_CANCEL;
        if ((keyState & MK_LBUTTON) == 0) return DRAGDROP_S_DROP;
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE GiveFeedback(DWORD) override {
        return DRAGDROP_S_USEDEFAULTCURSORS;
    }

  private:
    long refs_ = 1;
};

// Runs the native OLE drag loop for one screenshot file. Called on
// the UI thread from the thumbnail's drag detection; returns when
// the drag ends (dropped or cancelled). The drag loop pumps its own
// messages, so the window just sits still until then -- standard
// native-drag behavior.
void BeginExternalImageDrag(const std::string &path) {
    // DoDragDrop needs OLE initialized on this thread. wWinMain
    // initializes COM at startup, but something in the process
    // balances that away again (observed: DoDragDrop then fails
    // with CO_E_NOTINITIALIZED), so initialize here too --
    // OleInitialize is S_FALSE when already in, and we only pair
    // an uninitialize with an S_OK.
    const HRESULT initHr = OleInitialize(nullptr);
    auto *obj = new ThumbDataObject(path);
    auto *src = new ThumbDropSource();
    DWORD effect = DROPEFFECT_NONE;
    DoDragDrop(obj, src, DROPEFFECT_COPY, &effect);
    src->Release();
    obj->Release();
    if (initHr == S_OK) OleUninitialize();
}

bool RevealInExplorer(const std::string &path, std::string &error) {
    const std::wstring args = L"/select,\"" + Widen(path) + L"\"";
    const HINSTANCE rc = ShellExecuteW(nullptr, L"open", L"explorer.exe", args.c_str(),
                                       nullptr, SW_SHOWDEFAULT);
    if (reinterpret_cast<INT_PTR>(rc) <= 32) {
        error = "Couldn't open Explorer.";
        return false;
    }
    return true;
}

LRESULT CALLBACK WndProc(HWND hwnd, UINT msg, WPARAM wp, LPARAM lp) {
    if (ImGui_ImplWin32_WndProcHandler(hwnd, msg, wp, lp)) return TRUE;
    switch (msg) {
        case WM_SIZE:
            g_app.OnResize(LOWORD(lp), HIWORD(lp));
            return 0;
        case WM_DESTROY:
            PostQuitMessage(0);
            return 0;
    }
    return DefWindowProcW(hwnd, msg, wp, lp);
}

} // namespace

int WINAPI wWinMain(HINSTANCE hInstance, HINSTANCE, PWSTR, int) {
    // Physical-pixel coordinates everywhere (client rect == swapchain size).
    SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    // For the folder picker (IFileDialog); harmless if already inited.
    CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED);

    // --frames=N: smoke-test mode, exits after N frames.
    // --anchor-x=/--anchor-y=: tray click point the window flies out from.
    long frameLimit = -1;
    int anchorX = -1, anchorY = -1;
    {
        int argc = 0;
        LPWSTR *argv = CommandLineToArgvW(GetCommandLineW(), &argc);
        for (int i = 1; i < argc && argv; i++) {
            std::wstring a = argv[i];
            auto valueAfter = [&a](const wchar_t *prefix) -> long {
                const std::wstring p = prefix;
                return a.rfind(p, 0) == 0 ? wcstol(a.c_str() + p.size(), nullptr, 10) : 0;
            };
            if (a.rfind(L"--frames=", 0) == 0) frameLimit = valueAfter(L"--frames=");
            if (a.rfind(L"--anchor-x=", 0) == 0) anchorX = static_cast<int>(valueAfter(L"--anchor-x="));
            if (a.rfind(L"--anchor-y=", 0) == 0) anchorY = static_cast<int>(valueAfter(L"--anchor-y="));
        }
        if (argv) LocalFree(argv);
    }

    WNDCLASSEXW wc{sizeof(wc)};
    wc.lpfnWndProc = WndProc;
    wc.hInstance = hInstance;
    wc.lpszClassName = L"OneShot.Config";
    wc.hCursor = LoadCursor(nullptr, IDC_ARROW);
    wc.hbrBackground = reinterpret_cast<HBRUSH>(COLOR_WINDOW + 1);
    RegisterClassExW(&wc);

    // Borderless flyout (WS_POPUP: no title bar, no frame to resize),
    // tool-window + topmost like a tray popup. The glass panel sits
    // kPanelMargin inside the window so its drop shadow has room.
    const int windowW = static_cast<int>(kPanelWidth + 2 * kPanelMargin);
    const int windowH = static_cast<int>(kPanelHeightCollapsed + 2 * kPanelMargin);
    bool anchoredBelow = false; // window hangs below the anchor (top taskbar)
    HWND hwnd = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_TOPMOST, wc.lpszClassName,
                                L"oneshot-config", WS_POPUP | WS_CLIPCHILDREN, 0, 0,
                                windowW, windowH, nullptr, nullptr, hInstance, nullptr);
    if (!hwnd) return 1;

    // Position beside the tray icon: centred on the anchor (tray click)
    // point and just above it -- or just below it when the taskbar is
    // at the top -- clamped inside that monitor's work area.
    {
        POINT anchor{anchorX, anchorY};
        const HMONITOR monitor =
            (anchorX >= 0 || anchorY >= 0)
                ? MonitorFromPoint(anchor, MONITOR_DEFAULTTONEAREST)
                : MonitorFromPoint(POINT{0, 0}, MONITOR_DEFAULTTOPRIMARY);
        RECT work{0, 0, windowW, windowH};
        MONITORINFO mi{sizeof(mi)};
        if (GetMonitorInfoW(monitor, &mi)) {
            work = mi.rcWork;
            if (anchorX < 0 && anchorY < 0) anchor = {work.right, work.bottom};
        }
        long x = anchor.x - windowW / 2;
        long y = anchor.y - windowH - 16;
        if (y < work.top + 8) {
            y = anchor.y + 16;
            anchoredBelow = true;
        }
        x = std::clamp(x, static_cast<long>(work.left) + 8,
                       std::max(static_cast<long>(work.left) + 8,
                                static_cast<long>(work.right) - windowW - 8));
        y = std::clamp(y, static_cast<long>(work.top) + 8,
                       std::max(static_cast<long>(work.top) + 8,
                                static_cast<long>(work.bottom) - windowH - 8));
        SetWindowPos(hwnd, nullptr, static_cast<int>(x), static_cast<int>(y), windowW,
                     windowH, SWP_NOZORDER | SWP_NOACTIVATE);
    }

    // Exclude this window from DXGI Desktop Duplication / screen capture
    // (Windows 10 2004+; 0x11 == WDA_EXCLUDEFROMCAPTURE). The capture then
    // always shows the clean desktop behind us. Screenshot tools will no
    // longer be able to see this window -- including oneshot captures of
    // the config window itself; that is expected. ONESHOT_GLASS_ALLOW_
    // CAPTURE=1 opts out (for screenshots/sharing): external captures
    // can see the window, and the backdrop uses the masked fallback.
    bool allowCapture = false;
    // std::getenv, not _dupenv_s: the latter is UCRT-only and missing
    // from the old MSVCRT that Ubuntu's MinGW-w64 targets.
    if (const char *ac = std::getenv("ONESHOT_GLASS_ALLOW_CAPTURE")) {
        allowCapture = ac[0] && ac[0] != '0';
    }
    g_app.allowCapture = allowCapture;
    g_app.excludeFromCapture =
        !allowCapture && SUCCEEDED(SetWindowDisplayAffinity(hwnd, 0x11));
    Log("SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE): %s",
        g_app.excludeFromCapture ? "ok"
                                 : allowCapture ? "skipped (ONESHOT_GLASS_ALLOW_CAPTURE)"
                                                : "unsupported, using masked fallback");

    try {
        if (!g_app.Init(hwnd, POINT{anchorX, anchorY})) return 1;
    } catch (int) {
        return 1;
    }
    g_app.frameLimit = frameLimit;

    IMGUI_CHECKVERSION();
    ImGui::CreateContext();
    ImGui::GetIO().IniFilename = nullptr; // fixed layout; don't litter the cwd
    ImGui::StyleColorsDark();
    ImGui_ImplWin32_Init(hwnd);
    ImGui_ImplDX11_Init(g_app.device.Get(), g_app.context.Get());

    // Settings + platform actions for the panel.
    const std::string configDir = ConfigFilePath();
    ConfigUiState ui;
    ui.InitFromSettings(LoadSettings(configDir));
    g_app.glass = ui.glass;
    ui.backdrop_luma = [](const ImVec2 &min, const ImVec2 &size) {
        return g_app.BackdropLuminance(min, size);
    };
    ui.browse_save_dir = [hwnd](std::string &io) { return BrowseForFolder(hwnd, io); };
    ui.apply_and_save = [&configDir](const Settings &s, std::string &error) {
        return ApplyAndPersist(s, configDir, error);
    };
    // Physical key polling for hotkey recording (see ui_config.cpp):
    // a combo the daemon grabbed globally never reaches this window,
    // but GetAsyncKeyState still sees it held.
    ui.key_down_async = [](int key) {
        int vk = 0;
        const ImGuiKey k = static_cast<ImGuiKey>(key);
        switch (k) {
            case ImGuiKey_Escape: vk = VK_ESCAPE; break;
            case ImGuiKey_Backspace: vk = VK_BACK; break;
            case ImGuiKey_PrintScreen: vk = VK_SNAPSHOT; break;
            case ImGuiKey_Insert: vk = VK_INSERT; break;
            case ImGuiKey_Delete: vk = VK_DELETE; break;
            case ImGuiKey_Home: vk = VK_HOME; break;
            case ImGuiKey_End: vk = VK_END; break;
            case ImGuiKey_LeftCtrl: case ImGuiKey_RightCtrl: vk = VK_CONTROL; break;
            case ImGuiKey_LeftAlt: case ImGuiKey_RightAlt: vk = VK_MENU; break;
            case ImGuiKey_LeftShift: case ImGuiKey_RightShift: vk = VK_SHIFT; break;
            case ImGuiKey_LeftSuper: vk = VK_LWIN; break;
            case ImGuiKey_RightSuper: vk = VK_RWIN; break;
            default:
                if (k >= ImGuiKey_A && k <= ImGuiKey_Z)
                    vk = 'A' + (k - ImGuiKey_A);
                else if (k >= ImGuiKey_0 && k <= ImGuiKey_9)
                    vk = '0' + (k - ImGuiKey_0);
                else if (k >= ImGuiKey_F1 && k <= ImGuiKey_F24)
                    vk = VK_F1 + (k - ImGuiKey_F1);
                break;
        }
        return vk != 0 && (GetAsyncKeyState(vk) & 0x8000) != 0;
    };
    // Recent-screenshots services: textures here on the UI thread,
    // clipboard preparation on the worker thread (CopyPngToClipboard
    // does its own decode + clipboard calls).
    ui.create_texture = [](int w, int h, const void *rgba) {
        return CreateThumbTexture(w, h, rgba);
    };
    ui.destroy_texture = [](ImTextureID id) { DestroyThumbTexture(id); };
    ui.copy_screenshot = [](const std::string &p, std::string &error) {
        return CopyPngToClipboard(p, error);
    };
    ui.recent.SetCopyFn(ui.copy_screenshot);
    ui.reveal_screenshot = [](const std::string &p, std::string &error) {
        return RevealInExplorer(p, error);
    };
    ui.drag_image_out = [](const std::string &p) { BeginExternalImageDrag(p); };

    // Seed the clean desktop texture while hidden, then show the window.
    g_app.SeedCleanDesktop();
    ShowWindow(hwnd, SW_SHOW);
    SetForegroundWindow(hwnd);
    UpdateWindow(hwnd);

    std::vector<GlassRect> glassRects;
    MSG msg{};
    bool running = true;
    while (running) {
        while (PeekMessageW(&msg, nullptr, 0, 0, PM_REMOVE)) {
            if (msg.message == WM_QUIT) running = false;
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if (!running) break;
        if (!g_app.ApplyPendingResize()) break;

        // Refresh the clean desktop capture every frame. With
        // WDA_EXCLUDEFROMCAPTURE the window never appears in it, so capture
        // unmasked (videos behind the glass stay live). Short wait so a
        // just-changed desktop frame is picked up this frame; on a static
        // desktop this simply times out and we reuse the last frame.
        // Fallback: masked capture keeps our own window out of the
        // backdrop. Skip the periodic off-screen hide-refresh when the
        // user opted into being capturable (screenshots/sharing):
        // moving the window off-screen for a frame could make that
        // very screenshot miss the window, and a stale masked region
        // is harmless for a still.
        if (g_app.excludeFromCapture) {
            g_app.AcquireAndComposite(8, /*masked=*/false);
        } else {
            g_app.AcquireAndComposite(0, /*masked=*/true);
            if (!g_app.allowCapture) {
                const ULONGLONG now = GetTickCount64();
                if (now - g_app.lastHideRefreshMs > 500) {
                    g_app.lastHideRefreshMs = now;
                    g_app.HideRefreshCapture();
                }
            }
        }

        ImGui_ImplDX11_NewFrame();
        ImGui_ImplWin32_NewFrame();
        ImGui::NewFrame();
        g_app.BeginBackdropSample(); // mapped for BackdropLuminance() (every 3rd frame; reused between)
        draw_config_ui(ui, glassRects);
        // Grow/shrink with the "Liquid glass" tree node, keeping the
        // edge nearest the tray fixed so the panel flies out from (and
        // back into) the anchor point.
        {
            const int desiredH =
                static_cast<int>(ui.panel_height + 2 * kPanelMargin + 0.5f);
            RECT wr{};
            if (GetWindowRect(hwnd, &wr) && wr.bottom - wr.top != desiredH) {
                const int newTop = anchoredBelow ? wr.top : wr.bottom - desiredH;
                SetWindowPos(hwnd, nullptr, wr.left, newTop, wr.right - wr.left,
                             desiredH, SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
        g_app.glass = ui.glass; // sliders edit it live
        ImGui::Render();

        // Desktop backdrop -> glass panels -> ImGui widgets on top.
        g_app.DrawBackground();
        g_app.DrawGlass(glassRects);
        ImGui_ImplDX11_RenderDrawData(ImGui::GetDrawData());
        // DO_NOT_WAIT matters: a plain Present(1) can block indefinitely
        // while the window is fully occluded (e.g. the daemon's capture
        // overlay covering us), freezing the loop -- and with it hotkey
        // capture polling -- until the covering window goes away, by
        // which time the keys were pressed and released unseen.
        HRESULT hr = g_app.swapChain->Present(1, DXGI_PRESENT_DO_NOT_WAIT);
        // DXGI_ERROR_WOULD_EXCEED_MAX_LATENCY ("too early for vsync";
        // not named in older SDK headers) is the only transient failure
        // expected here: retry the same rendered frame until the next
        // vsync instead of dropping it. This also bounds how far the
        // loop can run ahead of the GPU: without it, dropped frames'
        // work piles up in the GPU queue until the next successful
        // present (or the backdrop Map) stalls for seconds.
        for (int attempt = 0;
             FAILED(hr) && hr != DXGI_ERROR_DEVICE_REMOVED &&
             hr != DXGI_ERROR_DEVICE_RESET && attempt < 20;
             attempt++) {
            Sleep(1);
            hr = g_app.swapChain->Present(1, DXGI_PRESENT_DO_NOT_WAIT);
        }
        if (hr == DXGI_STATUS_OCCLUDED) {
            Sleep(8); // covered: stay alive (and polling) at a low rate
        } else if (FAILED(hr)) {
            if (hr == DXGI_ERROR_DEVICE_REMOVED || hr == DXGI_ERROR_DEVICE_RESET) {
                Log("swapchain device lost 0x%08lX", hr);
                break;
            }
            Sleep(16); // still failing: pace to vsync rate while the queue drains
        }

        if (ui.request_close) {
            Log("config window closed");
            break;
        }
        if (++g_app.frameCount >= frameLimit && frameLimit > 0) {
            Log("smoke test: %ld frames done", g_app.frameCount);
            break;
        }
    }

    g_app.EndBackdropSample(); // unmap the last reused sample, if any
    ui.recent.Stop();          // join the worker before its callbacks die
    ui.ReleaseRecentTextures();
    ImGui_ImplDX11_Shutdown();
    ImGui_ImplWin32_Shutdown();
    ImGui::DestroyContext();
    return 0;
}
