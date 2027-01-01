//! 1:1 port of RustyFiles HyperGlass (`glass.hlsl` + 9-level Jimenez blur pyramid + DXGI Desktop Duplication).
//!
//! Optical model & shader adapted from `gelenmedya/rustyfiles` (MIT License) and
//! `tomacco/amazing-glass` (MIT License, (c) 2026 Ivan Tomac), integrated into Smooth (GPL-3.0-only).
//!
//! Renders physical Snell's-law bevel refraction, Catmull-Rom/anisotropic rim sampling, 9-level
//! Jimenez blur pyramid frost, saturation/contrast/luma grading, directional `-135°` specular rim
//! highlight, and inner dark bevel line into per-surface DirectComposition swap chains.
use crate::glass::Shape;
use crate::painter::Bitmap;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::rc::Rc;
use std::time::{Duration, Instant};
use windows::core::*;
use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig, DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SDR_WHITE_LEVEL, DISPLAYCONFIG_SOURCE_DEVICE_NAME, QDC_ONLY_ACTIVE_PATHS,
};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::WinRT::Composition::ICompositorInterop;
use windows::UI::Composition::*;

const SHADER_SRC: &str = include_str!("glass.hlsl");
const MAX_LEVELS: u32 = 9;
const MAX_LENSES: usize = 8;
const RIM_BOUND_BELOW: f32 = 160.0;
const RIM_SHARE_MAX: f32 = 1.0 / 3.0;

/// User-configurable HyperGlass sliders (0..=100), matching RustyFiles `settings.toml` 1:1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HyperParams {
    pub frost: f32,
    pub refraction: f32,
    pub saturation: f32,
    pub tint: f32,
    pub surface: f32,
    /// `0.0` = regular HyperGlass, `1.0` = RustyFiles creamy Acrylic blur + micro-noise.
    pub acrylic: f32,
}

/// The kind of surface HyperGlass is drawing behind.
///
/// RustyFiles does not put one universal veil over every piece of glass: dock islands use the raw
/// optical result, application surfaces have theme washes, and popup glass has a fixed veil. Keep
/// that distinction explicit so the optical shader and the application surface stay independent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HyperSurface {
    /// An independent piece of the bar/dock: no application wash follows the shader.
    Bar,
    /// A large application surface. RustyFiles puts its window wash and, inside it, its content
    /// wash over HyperGlass.
    #[default]
    Window,
    /// Menus, popovers and similar glass. RustyFiles uses its popup glass tokens here.
    Menu,
}

/// One solid veil drawn over the raw HyperGlass result by DirectComposition.
///
/// When RustyFiles has two consecutive solid washes, they are folded into this single
/// source-over veil. Alpha blending is associative, so this is mathematically equivalent to the
/// two-layer result in the compositor's blending space while requiring only the existing tint
/// visual in Smooth.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct GlassWash {
    pub rgb: [f32; 3],
    pub alpha: f32,
}

impl Default for HyperParams {
    fn default() -> Self {
        Self::RUSTY_DEFAULT
    }
}

impl HyperParams {
    /// Exact shipped defaults from RustyFiles `rf-glass/src/lib.rs` (`LookParams::DEFAULT`) and `HG_DEFAULT`.
    pub const RUSTY_DEFAULT: Self = Self { frost: 52.0, refraction: 67.0, saturation: 62.0, tint: 50.0, surface: 50.0, acrylic: 0.0 };

    pub fn clamped(self) -> Self {
        let c = |v: f32, d: f32| if v.is_finite() { v.clamp(0.0, 100.0) } else { d };
        Self {
            frost: c(self.frost, Self::RUSTY_DEFAULT.frost),
            refraction: c(self.refraction, Self::RUSTY_DEFAULT.refraction),
            saturation: c(self.saturation, Self::RUSTY_DEFAULT.saturation),
            tint: c(self.tint, Self::RUSTY_DEFAULT.tint),
            surface: c(self.surface, Self::RUSTY_DEFAULT.surface),
            acrylic: if self.acrylic.is_finite() { self.acrylic.clamp(0.0, 1.0) } else { 0.0 },
        }
    }
}

/// Exact `glass_washes` from RustyFiles `crates/rf-app/src/theme.rs`:
/// returns `(window_wash_alpha, content_wash_alpha)` for a `0..=100` surface coverage slider.
pub fn glass_washes(dark: bool, surface: f32) -> (f32, f32) {
    let ((w50, c50), (w100, c100)) = if dark { ((0.18, 0.22), (0.40, 0.45)) } else { ((0.20, 0.35), (0.30, 0.50)) };
    let v = if surface.is_finite() { surface.clamp(0.0, 100.0) } else { 50.0 };
    let lerp = |a: f32, b: f32, t: f32| a * (1.0 - t) + b * t;
    if v <= 50.0 {
        let t = v / 50.0;
        (lerp(0.0, w50, t), lerp(0.0, c50, t))
    } else {
        let t = (v - 50.0) / 50.0;
        (lerp(w50, w100, t), lerp(c50, c100, t))
    }
}

/// The veil RustyFiles effectively places over raw HyperGlass for `surface`.
///
/// The dark and light window/content colours and both alpha curves come from RustyFiles'
/// `Palette::{dark, light}` and `glass_washes`. Popup glass has its own fixed tokens
/// (`popup::GLASS_DARK` / `popup::GLASS_LIGHT`) and deliberately does not follow the surface
/// slider. Bar islands have no veil at all.
pub(crate) fn surface_wash(dark: bool, surface: HyperSurface, coverage: f32) -> Option<GlassWash> {
    match surface {
        HyperSurface::Bar => None,
        HyperSurface::Menu => Some(if dark { GlassWash { rgb: [0.0; 3], alpha: 0.28 } } else { GlassWash { rgb: [1.0; 3], alpha: 0.45 } }),
        HyperSurface::Window => {
            let (window_alpha, content_alpha) = glass_washes(dark, coverage);
            if window_alpha <= 0.0 && content_alpha <= 0.0 {
                return None;
            }
            let (window_rgb, content_rgb) = if dark { (32.0 / 255.0, 20.0 / 255.0) } else { (243.0 / 255.0, 1.0) };
            let alpha = window_alpha + content_alpha * (1.0 - window_alpha);
            let rgb = (window_alpha * (1.0 - content_alpha) * window_rgb + content_alpha * content_rgb) / alpha;
            Some(GlassWash { rgb: [rgb; 3], alpha })
        }
    }
}

fn piece(v: f32, at: f32, lo: f32, def: f32, hi: f32) -> f32 {
    if v <= at {
        def + (def - lo) * (v / at - 1.0)
    } else {
        def + (hi - def) * ((v - at) / (100.0 - at))
    }
}

#[derive(Clone, Copy, Debug)]
struct Look {
    depth: f32,
    bezel: f32,
    max_bezel: f32,
    zoom: f32,
    dispersion: f32,
    blur: f32,
    saturate: f32,
    lum: f32,
    contrast: f32,
    tint: [f32; 4],
    rim: f32,
    rim_width: f32,
    shade: f32,
    light: f32,
    rim_frost: f32,
}

impl Look {
    /// Exact `Look::regular` optical constants from RustyFiles `rf-glass/src/gpu.rs`.
    fn regular(dark: bool, p: HyperParams) -> Self {
        let p = p.clamped();
        let d = HyperParams::RUSTY_DEFAULT;
        let (tint_alpha, lum) = if dark { (piece(p.tint, d.tint, 0.0, 0.10, 0.20), piece(p.tint, d.tint, 1.0, 0.80, 0.60)) } else { (piece(p.tint, d.tint, 0.0, 0.70, 0.92), 1.0) };
        Self {
            depth: piece(p.refraction, d.refraction, 0.0, 1.6, 2.4),
            bezel: 0.421,
            max_bezel: 44.0,
            zoom: 1.0,
            dispersion: 0.0,
            blur: piece(p.frost, d.frost, 0.0, 10.351, 20.0),
            saturate: piece(p.saturation, d.saturation, 1.0, 2.252, 3.0),
            lum,
            contrast: if dark { 1.0 } else { 0.9 },
            tint: if dark { [20.0 / 255.0, 20.0 / 255.0, 24.0 / 255.0, tint_alpha] } else { [1.0, 1.0, 1.0, tint_alpha] },
            rim: 0.25,
            rim_width: 0.3,
            shade: 0.03,
            light: -135.0,
            rim_frost: 0.12,
        }
    }

    fn sized(self, short_side_css: f32) -> Self {
        if short_side_css.is_nan() || short_side_css >= RIM_BOUND_BELOW {
            return self;
        }
        Self { bezel: self.bezel.min(RIM_SHARE_MAX), ..self }
    }
}

/// Constant buffer mirroring `cbuffer CB : register(b0)` in `glass.hlsl` field by field.
#[repr(C)]
#[derive(Clone, Copy)]
struct Cb {
    win: [f32; 4],
    reg: [f32; 4],
    shape: [f32; 4],
    a: [f32; 4],
    b: [f32; 4],
    c: [f32; 4],
    d: [f32; 4],
    tint: [f32; 4],
    pass: [f32; 4],
    ext: [f32; 4],
    sub: [f32; 4],
    opt: [f32; 4],
    lens_a: [f32; 4],
    lens_b: [f32; 4],
    lens_c: [f32; 4],
    lens_t: [f32; 4],
    lens: [[f32; 4]; 3 * MAX_LENSES],
    rim_edge: [f32; 4],
    clip: [f32; 4],
    effect: [f32; 4],
    ear: [f32; 4],
}

impl Default for Cb {
    fn default() -> Self {
        Self {
            win: [0.0; 4],
            reg: [0.0; 4],
            shape: [0.0; 4],
            a: [0.0; 4],
            b: [0.0; 4],
            c: [0.0; 4],
            d: [0.0; 4],
            tint: [0.0; 4],
            pass: [0.0; 4],
            ext: [0.0; 4],
            sub: [0.0; 4],
            opt: [0.0; 4],
            lens_a: [0.0; 4],
            lens_b: [0.0; 4],
            lens_c: [0.0; 4],
            lens_t: [0.0; 4],
            lens: [[0.0; 4]; 3 * MAX_LENSES],
            rim_edge: [1.0; 4],
            clip: [-1.0; 4],
            effect: [1.0, 0.0, 0.0, 0.0],
            ear: [0.0; 4],
        }
    }
}

type D3DCompileFn = unsafe extern "system" fn(*const c_void, usize, *const u8, *const c_void, *const c_void, *const u8, *const u8, u32, u32, *mut Option<ID3DBlob>, *mut Option<ID3DBlob>) -> HRESULT;

unsafe fn load_d3dcompile() -> Result<D3DCompileFn> {
    let lib = LoadLibraryW(w!("d3dcompiler_47.dll"))?;
    let proc = GetProcAddress(lib, s!("D3DCompile")).ok_or_else(Error::from_thread)?;
    Ok(std::mem::transmute::<unsafe extern "system" fn() -> isize, D3DCompileFn>(proc))
}

unsafe fn compile_shader(func: D3DCompileFn, entry: &str, target: &str) -> Result<Vec<u8>> {
    let mut blob: Option<ID3DBlob> = None;
    let mut err: Option<ID3DBlob> = None;
    let entry_c = std::ffi::CString::new(entry).unwrap();
    let target_c = std::ffi::CString::new(target).unwrap();
    let hr = func(
        SHADER_SRC.as_ptr() as *const c_void,
        SHADER_SRC.len(),
        c"glass.hlsl".as_ptr().cast(),
        std::ptr::null(),
        std::ptr::null(),
        entry_c.as_ptr().cast(),
        target_c.as_ptr().cast(),
        1 << 15, // D3DCOMPILE_OPTIMIZATION_LEVEL3
        0,
        &mut blob,
        &mut err,
    );
    if hr.is_err() {
        return Err(Error::from_hresult(hr));
    }
    let blob = blob.ok_or_else(Error::empty)?;
    let bytes = std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize());
    Ok(bytes.to_vec())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Rotation {
    #[default]
    Identity,
    Deg90,
    Deg180,
    Deg270,
}

impl Rotation {
    fn from_dxgi(r: DXGI_MODE_ROTATION) -> Self {
        if r == DXGI_MODE_ROTATION_ROTATE90 {
            Self::Deg90
        } else if r == DXGI_MODE_ROTATION_ROTATE180 {
            Self::Deg180
        } else if r == DXGI_MODE_ROTATION_ROTATE270 {
            Self::Deg270
        } else {
            Self::Identity
        }
    }
    fn code(self) -> f32 {
        match self {
            Self::Identity => 0.0,
            Self::Deg90 => 1.0,
            Self::Deg180 => 2.0,
            Self::Deg270 => 3.0,
        }
    }
    fn swaps_axes(self) -> bool {
        matches!(self, Self::Deg90 | Self::Deg270)
    }
}

fn sdr_white_level(out: &IDXGIOutput) -> f32 {
    const FALLBACK: f32 = 2.5;
    unsafe {
        let Ok(desc) = out.GetDesc() else { return FALLBACK };
        let device = String::from_utf16_lossy(&desc.DeviceName);
        let device = device.trim_end_matches('\0');
        let (mut np, mut nm) = (0u32, 0u32);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm).is_err() {
            return FALLBACK;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
        if QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None).is_err() {
            return FALLBACK;
        }
        for p in paths.iter().take(np as usize) {
            let mut name = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                    size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                    adapterId: p.sourceInfo.adapterId,
                    id: p.sourceInfo.id,
                },
                ..Default::default()
            };
            if DisplayConfigGetDeviceInfo(&mut name.header) != 0 {
                continue;
            }
            let gdi = String::from_utf16_lossy(&name.viewGdiDeviceName);
            if !gdi.trim_end_matches('\0').eq_ignore_ascii_case(device) {
                continue;
            }
            let mut white = DISPLAYCONFIG_SDR_WHITE_LEVEL {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
                    size: size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32,
                    adapterId: p.targetInfo.adapterId,
                    id: p.targetInfo.id,
                },
                ..Default::default()
            };
            if DisplayConfigGetDeviceInfo(&mut white.header) == 0 && white.SDRWhiteLevel >= 1000 {
                return white.SDRWhiteLevel as f32 / 1000.0;
            }
            return FALLBACK;
        }
        FALLBACK
    }
}

unsafe fn tex2d(dev: &ID3D11Device, w: u32, h: u32, mips: u32, fmt: DXGI_FORMAT, bind: u32) -> Result<ID3D11Texture2D> {
    let mut t = None;
    dev.CreateTexture2D(
        &D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: mips,
            ArraySize: 1,
            Format: fmt,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: bind,
            ..Default::default()
        },
        None,
        Some(&mut t),
    )?;
    t.ok_or_else(Error::empty)
}

unsafe fn rtv_mip(dev: &ID3D11Device, t: &ID3D11Texture2D, fmt: DXGI_FORMAT, mip: u32) -> Result<ID3D11RenderTargetView> {
    let mut v = None;
    dev.CreateRenderTargetView(
        t,
        Some(&D3D11_RENDER_TARGET_VIEW_DESC { Format: fmt, ViewDimension: D3D11_RTV_DIMENSION_TEXTURE2D, Anonymous: D3D11_RENDER_TARGET_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_RTV { MipSlice: mip } } }),
        Some(&mut v),
    )?;
    v.ok_or_else(Error::empty)
}

unsafe fn srv_mip(dev: &ID3D11Device, t: &ID3D11Texture2D, fmt: DXGI_FORMAT, mip: u32, count: u32) -> Result<ID3D11ShaderResourceView> {
    let mut v = None;
    dev.CreateShaderResourceView(
        t,
        Some(&D3D11_SHADER_RESOURCE_VIEW_DESC {
            Format: fmt,
            ViewDimension: D3D_SRV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_SRV { MostDetailedMip: mip, MipLevels: count } },
        }),
        Some(&mut v),
    )?;
    v.ok_or_else(Error::empty)
}

/// Shared full-monitor 9-level Jimenez blur pyramid (`R10G10B10A2_UNORM`).
struct Pyramid {
    w: u32,
    h: u32,
    levels: u32,
    _tex: ID3D11Texture2D,
    rtv: Vec<ID3D11RenderTargetView>,
    srv: Vec<ID3D11ShaderResourceView>,
    full_srv: ID3D11ShaderResourceView,
}

impl Pyramid {
    unsafe fn new(dev: &ID3D11Device, w: u32, h: u32) -> Result<Self> {
        let fmt = DXGI_FORMAT_R10G10B10A2_UNORM;
        let levels = MAX_LEVELS.min(32 - w.min(h).max(1).leading_zeros()).max(1);
        let tex = tex2d(dev, w, h, levels, fmt, (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32)?;
        let mut rtv = Vec::with_capacity(levels as usize);
        let mut srv = Vec::with_capacity(levels as usize);
        for m in 0..levels {
            rtv.push(rtv_mip(dev, &tex, fmt, m)?);
            srv.push(srv_mip(dev, &tex, fmt, m, 1)?);
        }
        let full_srv = srv_mip(dev, &tex, fmt, 0, levels)?;
        Ok(Self { w, h, levels, _tex: tex, rtv, srv, full_srv })
    }
}

struct MonitorState {
    dup: Option<IDXGIOutputDuplication>,
    src_tex: Option<ID3D11Texture2D>,
    src_srv: Option<ID3D11ShaderResourceView>,
    src_fmt: DXGI_FORMAT,
    src_size: (u32, u32),
    hdr_white: Option<f32>,
    rotation: Rotation,
    pyramid: Option<Pyramid>,
    has_live_frame: bool,
    last_wall: Option<std::rc::Weak<Bitmap>>,
    next_retry: Instant,
    generation: u64,
}

impl MonitorState {
    fn new() -> Self {
        Self {
            dup: None,
            src_tex: None,
            src_srv: None,
            src_fmt: DXGI_FORMAT_UNKNOWN,
            src_size: (0, 0),
            hdr_white: None,
            rotation: Rotation::Identity,
            pyramid: None,
            has_live_frame: false,
            last_wall: None,
            next_retry: Instant::now(),
            generation: 0,
        }
    }
}

pub struct HyperGpu {
    dev: ID3D11Device,
    ctx: ID3D11DeviceContext,
    factory: IDXGIFactory2,
    vs: ID3D11VertexShader,
    ps_crop: ID3D11PixelShader,
    ps_down: ID3D11PixelShader,
    ps_glass: ID3D11PixelShader,
    cb: ID3D11Buffer,
    smp: ID3D11SamplerState,
    smp_ani: ID3D11SamplerState,
    monitors: HashMap<isize, MonitorState>,
}

thread_local! {
    static SHARED: RefCell<Option<Rc<RefCell<HyperGpu>>>> = const { RefCell::new(None) };
    static FAILED: RefCell<Option<Instant>> = const { RefCell::new(None) };
}

impl HyperGpu {
    pub fn shared() -> Option<Rc<RefCell<HyperGpu>>> {
        SHARED.with(|slot| {
            if let Some(g) = slot.borrow().as_ref() {
                return Some(g.clone());
            }
            let retry = FAILED.with(|f| f.borrow().is_none_or(|t| t.elapsed() > Duration::from_secs(5)));
            if !retry {
                return None;
            }
            match Self::create() {
                Ok(g) => {
                    let rc = Rc::new(RefCell::new(g));
                    *slot.borrow_mut() = Some(rc.clone());
                    FAILED.with(|f| *f.borrow_mut() = None);
                    Some(rc)
                }
                Err(_) => {
                    FAILED.with(|f| *f.borrow_mut() = Some(Instant::now()));
                    None
                }
            }
        })
    }

    pub fn close() {
        SHARED.with(|slot| {
            *slot.borrow_mut() = None;
        });
    }

    fn create() -> Result<Self> {
        unsafe {
            let compile_fn = load_d3dcompile()?;
            let mut dev = None;
            let mut ctx = None;
            let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
            if D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, Some(&levels), D3D11_SDK_VERSION, Some(&mut dev), None, Some(&mut ctx)).is_err()
            {
                D3D11CreateDevice(None, D3D_DRIVER_TYPE_WARP, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, Some(&levels), D3D11_SDK_VERSION, Some(&mut dev), None, Some(&mut ctx))?;
            }
            let dev = dev.ok_or_else(Error::empty)?;
            let ctx = ctx.ok_or_else(Error::empty)?;
            let dxgi_dev: IDXGIDevice = dev.cast()?;
            let adapter = dxgi_dev.GetAdapter()?;
            let factory: IDXGIFactory2 = adapter.GetParent()?;

            let vs_bc = compile_shader(compile_fn, "VSMain", "vs_5_0")?;
            let crop_bc = compile_shader(compile_fn, "PSCrop", "ps_5_0")?;
            let down_bc = compile_shader(compile_fn, "PSDown", "ps_5_0")?;
            let glass_bc = compile_shader(compile_fn, "PSGlass", "ps_5_0")?;

            let mut vs = None;
            let mut ps_crop = None;
            let mut ps_down = None;
            let mut ps_glass = None;
            dev.CreateVertexShader(&vs_bc, None, Some(&mut vs))?;
            dev.CreatePixelShader(&crop_bc, None, Some(&mut ps_crop))?;
            dev.CreatePixelShader(&down_bc, None, Some(&mut ps_down))?;
            dev.CreatePixelShader(&glass_bc, None, Some(&mut ps_glass))?;

            let mut cb = None;
            dev.CreateBuffer(
                &D3D11_BUFFER_DESC { ByteWidth: size_of::<Cb>() as u32, Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32, ..Default::default() },
                None,
                Some(&mut cb),
            )?;

            let mk_smp = |filter: D3D11_FILTER, aniso: u32| -> Result<ID3D11SamplerState> {
                let mut s = None;
                dev.CreateSamplerState(
                    &D3D11_SAMPLER_DESC {
                        Filter: filter,
                        AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                        AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                        AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                        MaxAnisotropy: aniso,
                        ComparisonFunc: D3D11_COMPARISON_NEVER,
                        MaxLOD: f32::MAX,
                        ..Default::default()
                    },
                    Some(&mut s),
                )?;
                s.ok_or_else(Error::empty)
            };
            let smp = mk_smp(D3D11_FILTER_MIN_MAG_MIP_LINEAR, 1)?;
            let smp_ani = mk_smp(D3D11_FILTER_ANISOTROPIC, 16)?;

            Ok(Self {
                dev,
                ctx,
                factory,
                vs: vs.ok_or_else(Error::empty)?,
                ps_crop: ps_crop.ok_or_else(Error::empty)?,
                ps_down: ps_down.ok_or_else(Error::empty)?,
                ps_glass: ps_glass.ok_or_else(Error::empty)?,
                cb: cb.ok_or_else(Error::empty)?,
                smp,
                smp_ani,
                monitors: HashMap::new(),
            })
        }
    }

    unsafe fn run_pass(&self, ps: &ID3D11PixelShader, rtv: &ID3D11RenderTargetView, w: u32, h: u32, srv: &ID3D11ShaderResourceView, cb: &Cb) {
        self.ctx.PSSetShaderResources(0, Some(&[None]));
        self.ctx.UpdateSubresource(&self.cb, 0, None, cb as *const Cb as *const c_void, 0, 0);
        self.ctx.OMSetBlendState(None, None, u32::MAX);
        self.ctx.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None::<&ID3D11DepthStencilView>);
        self.ctx.RSSetViewports(Some(&[D3D11_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: w as f32, Height: h as f32, MinDepth: 0.0, MaxDepth: 1.0 }]));
        self.ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        self.ctx.IASetInputLayout(None);
        self.ctx.VSSetShader(&self.vs, None);
        self.ctx.PSSetShader(ps, None);
        self.ctx.PSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
        self.ctx.PSSetShaderResources(0, Some(&[Some(srv.clone())]));
        self.ctx.PSSetSamplers(0, Some(&[Some(self.smp.clone()), Some(self.smp_ani.clone())]));
        self.ctx.Draw(3, 0);
    }

    unsafe fn unbind(&self) {
        self.ctx.PSSetShaderResources(0, Some(&[None]));
        self.ctx.OMSetRenderTargets(None, None::<&ID3D11DepthStencilView>);
    }

    unsafe fn rebuild_pyramid(&self, mon: &mut MonitorState) -> Result<()> {
        let Some(src_srv) = mon.src_srv.clone() else { return Ok(()) };
        let (sw, sh) = mon.src_size;
        let (dw, dh) = if mon.rotation.swaps_axes() { (sh, sw) } else { (sw, sh) };
        if dw == 0 || dh == 0 {
            return Ok(());
        }
        if mon.pyramid.as_ref().is_none_or(|p| p.w != dw || p.h != dh) {
            mon.pyramid = Some(Pyramid::new(&self.dev, dw, dh)?);
        }
        let pyr = mon.pyramid.as_ref().unwrap();
        let (hdr_flag, hdr_white) = match mon.hdr_white {
            Some(w) => (1.0, w),
            None => (0.0, 1.0),
        };
        let mut cb = Cb { reg: [0.0, 0.0, dw as f32, dh as f32], pass: [mon.rotation.code(), 0.0, 0.0, 0.0], opt: [0.0, 0.0, hdr_flag, hdr_white], ..Default::default() };
        self.run_pass(&self.ps_crop, &pyr.rtv[0], dw, dh, &src_srv, &cb);

        let (mut pw, mut ph) = (dw, dh);
        for m in 1..pyr.levels as usize {
            let (nw, nh) = ((pw >> 1).max(1), (ph >> 1).max(1));
            cb.pass = [1.0 / pw as f32, 1.0 / ph as f32, nw as f32, nh as f32];
            self.run_pass(&self.ps_down, &pyr.rtv[m], nw, nh, &pyr.srv[m - 1], &cb);
            (pw, ph) = (nw, nh);
        }
        self.unbind();
        mon.generation = mon.generation.wrapping_add(1).max(1);
        Ok(())
    }

    unsafe fn open_dup(&self, hmon: isize) -> Option<(IDXGIOutputDuplication, Option<f32>, Rotation)> {
        let dxgi_dev: IDXGIDevice = self.dev.cast().ok()?;
        let adapter = dxgi_dev.GetAdapter().ok()?;
        let mut idx = 0u32;
        while let Ok(out) = adapter.EnumOutputs(idx) {
            idx += 1;
            let Ok(desc) = out.GetDesc() else { continue };
            if desc.Monitor.0 as isize != hmon {
                continue;
            }
            let rot = Rotation::from_dxgi(desc.Rotation);
            if let Ok(o5) = out.cast::<IDXGIOutput5>() {
                if let Ok(d) = o5.DuplicateOutput1(&self.dev, 0, &[DXGI_FORMAT_B8G8R8A8_UNORM]) {
                    return Some((d, None, rot));
                }
            }
            if let Ok(o1) = out.cast::<IDXGIOutput1>() {
                if let Ok(d) = o1.DuplicateOutput(&self.dev) {
                    let white = sdr_white_level(&out);
                    return Some((d, Some(white), rot));
                }
            }
            return None;
        }
        None
    }

    /// Non-blocking poll of DXGI Desktop Duplication for `hmon`.
    /// Returns `true` only when a new desktop frame (or initial wallpaper fallback) updated the pyramid.
    pub fn poll_monitor(&mut self, hmon: isize, fallback_wall: Option<&Rc<Bitmap>>) -> bool {
        let mut need_rebuild = false;
        let mut device_lost = false;
        let now = Instant::now();

        let mut mon = self.monitors.remove(&hmon).unwrap_or_else(MonitorState::new);
        unsafe {
            if mon.dup.is_none() && now >= mon.next_retry {
                if let Some((dup, hdr_hint, rot)) = self.open_dup(hmon) {
                    mon.dup = Some(dup);
                    mon.hdr_white = hdr_hint;
                    mon.rotation = rot;
                } else {
                    mon.next_retry = now + Duration::from_millis(800);
                }
            }

            if let Some(dup) = mon.dup.as_ref() {
                let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
                let mut res: Option<IDXGIResource> = None;
                match dup.AcquireNextFrame(0, &mut info, &mut res) {
                    Ok(()) => {
                        let got_present = info.LastPresentTime != 0 || !mon.has_live_frame;
                        if got_present {
                            if let Some(tex) = res.and_then(|r| r.cast::<ID3D11Texture2D>().ok()) {
                                let mut desc = D3D11_TEXTURE2D_DESC::default();
                                tex.GetDesc(&mut desc);
                                let fmt = desc.Format;
                                let sz = (desc.Width, desc.Height);
                                let is_hdr = fmt == DXGI_FORMAT_R16G16B16A16_FLOAT;
                                if !is_hdr {
                                    mon.hdr_white = None;
                                }
                                if mon.src_tex.is_none() || mon.src_size != sz || mon.src_fmt != fmt {
                                    if let Ok(copy_tex) = tex2d(&self.dev, sz.0, sz.1, 1, fmt, D3D11_BIND_SHADER_RESOURCE.0 as u32) {
                                        if let Ok(copy_srv) = srv_mip(&self.dev, &copy_tex, fmt, 0, 1) {
                                            mon.src_tex = Some(copy_tex);
                                            mon.src_srv = Some(copy_srv);
                                            mon.src_size = sz;
                                            mon.src_fmt = fmt;
                                        }
                                    }
                                }
                                if let Some(dst) = mon.src_tex.as_ref() {
                                    self.ctx.CopyResource(dst, &tex);
                                    mon.has_live_frame = true;
                                    need_rebuild = true;
                                }
                            }
                        }
                        let _ = dup.ReleaseFrame();
                    }
                    Err(e) => {
                        let code = e.code();
                        if code == DXGI_ERROR_WAIT_TIMEOUT {
                            // Static desktop: zero GPU work.
                        } else if matches!(code, DXGI_ERROR_DEVICE_REMOVED | DXGI_ERROR_DEVICE_RESET) {
                            device_lost = true;
                        } else {
                            // ACCESS_LOST (lock screen / UAC / mode change): drop dup and retry soon.
                            mon.dup = None;
                            mon.next_retry = now + Duration::from_millis(350);
                        }
                    }
                }
            }

            // Before the first live DXGI frame arrives (or when DXGI is unavailable), seed from wallpaper.
            if !mon.has_live_frame {
                if let Some(wall) = fallback_wall {
                    let same = mon.last_wall.as_ref().and_then(|w| w.upgrade()).is_some_and(|prev| Rc::ptr_eq(&prev, wall));
                    if !same && wall.w > 0 && wall.h > 0 && wall.bgra.len() >= (wall.w * wall.h * 4) as usize {
                        let fmt = DXGI_FORMAT_B8G8R8A8_UNORM;
                        if mon.src_tex.is_none() || mon.src_size != (wall.w, wall.h) || mon.src_fmt != fmt {
                            if let Ok(t) = tex2d(&self.dev, wall.w, wall.h, 1, fmt, D3D11_BIND_SHADER_RESOURCE.0 as u32) {
                                if let Ok(s) = srv_mip(&self.dev, &t, fmt, 0, 1) {
                                    mon.src_tex = Some(t);
                                    mon.src_srv = Some(s);
                                    mon.src_size = (wall.w, wall.h);
                                    mon.src_fmt = fmt;
                                }
                            }
                        }
                        if let Some(dst) = mon.src_tex.as_ref() {
                            self.ctx.UpdateSubresource(dst, 0, None, wall.bgra.as_ptr() as *const c_void, wall.w * 4, 0);
                            mon.hdr_white = None;
                            mon.rotation = Rotation::Identity;
                            mon.last_wall = Some(Rc::downgrade(wall));
                            need_rebuild = true;
                        }
                    }
                }
            }

            if need_rebuild && !device_lost && self.rebuild_pyramid(&mut mon).is_err() {
                device_lost = true;
            }
        }

        if device_lost {
            self.monitors.clear();
            return false;
        }
        self.monitors.insert(hmon, mon);
        need_rebuild
    }

    pub fn generation(&self, hmon: isize) -> u64 {
        self.monitors.get(&hmon).map_or(0, |m| m.generation)
    }

    fn pyramid(&self, hmon: isize) -> Option<(ID3D11ShaderResourceView, u32, u32)> {
        let p = self.monitors.get(&hmon)?.pyramid.as_ref()?;
        Some((p.full_srv.clone(), p.w, p.h))
    }
}

/// Per-surface DirectComposition swap chain rendered by `PSGlass` from the shared monitor pyramid.
pub struct HyperLens {
    gpu: Rc<RefCell<HyperGpu>>,
    pub visual: SpriteVisual,
    swap: IDXGISwapChain1,
    rtv: Option<ID3D11RenderTargetView>,
    size: (u32, u32),
}

impl HyperLens {
    pub fn new(compositor: &Compositor, gpu: Rc<RefCell<HyperGpu>>, w: u32, h: u32) -> Result<Self> {
        let (w, h) = (w.clamp(4, 3840), h.clamp(4, 2160));
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: w,
            Height: h,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
            Scaling: DXGI_SCALING_STRETCH,
            ..Default::default()
        };
        unsafe {
            let g = gpu.borrow();
            let swap = g.factory.CreateSwapChainForComposition(&g.dev, &desc, None)?;
            let back: ID3D11Texture2D = swap.GetBuffer(0)?;
            let mut rtv = None;
            g.dev.CreateRenderTargetView(&back, None, Some(&mut rtv))?;
            let rtv = rtv.ok_or_else(Error::empty)?;
            let surface = compositor.cast::<ICompositorInterop>()?.CreateCompositionSurfaceForSwapChain(&swap)?;
            let brush = compositor.CreateSurfaceBrushWithSurface(&surface)?;
            brush.SetStretch(CompositionStretch::Fill)?;
            let visual = compositor.CreateSpriteVisual()?;
            visual.SetBrush(&brush)?;
            visual.SetIsVisible(false)?;
            drop(g);
            Ok(Self { gpu, visual, swap, rtv: Some(rtv), size: (w, h) })
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render(&mut self, hmon: isize, shape: Shape, goal: (f32, f32), still: bool, params: HyperParams, scale: f32, dark: bool) -> Result<bool> {
        let pixels = |w: f32, h: f32| ((w.round() as u32).clamp(4, 3840), (h.round() as u32).clamp(4, 2160));
        let (now_px, goal_px) = (pixels(shape.rect.w, shape.rect.h), pixels(goal.0, goal.1));
        let there = now_px == goal_px && still;
        let (rw, rh) = if there { goal_px } else { (goal_px.0.max(self.size.0), goal_px.1.max(self.size.1)) };

        let g = self.gpu.borrow();
        let Some((pyr_srv, pyr_w, pyr_h)) = g.pyramid(hmon) else {
            return Ok(false);
        };

        unsafe {
            if self.size != (rw, rh) {
                g.unbind();
                self.rtv = None;
                self.swap.ResizeBuffers(0, rw, rh, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SWAP_CHAIN_FLAG(0))?;
                let back: ID3D11Texture2D = self.swap.GetBuffer(0)?;
                let mut rtv = None;
                g.dev.CreateRenderTargetView(&back, None, Some(&mut rtv))?;
                self.rtv = Some(rtv.ok_or_else(Error::empty)?);
                self.size = (rw, rh);
            }

            let s = scale.max(0.5);
            let rect_w = if there { rw as f32 } else { shape.rect.w.max(4.0) };
            let rect_h = if there { rh as f32 } else { shape.rect.h.max(4.0) };
            let short_css = rect_w.min(rect_h) / s;
            let look = Look::regular(dark, params).sized(short_css);

            let cb = Cb {
                win: [rw as f32, rh as f32, pyr_w as f32, pyr_h as f32],
                reg: [shape.rect.x, shape.rect.y, rect_w, rect_h],
                shape: [(rect_w / (2.0 * s)).max(1e-3), (rect_h / (2.0 * s)).max(1e-3), shape.radius / s, s],
                a: [look.depth, look.bezel, look.max_bezel, look.zoom],
                b: [look.dispersion, look.blur, look.saturate, look.lum],
                c: [look.contrast, look.rim, look.rim_width, look.shade],
                d: [look.light, 0.0, 0.0, 0.0],
                tint: look.tint,
                pass: [0.0; 4],
                ext: [0.0; 4],
                sub: [0.0; 4],
                opt: [0.0, look.rim_frost, 0.0, 0.0],
                rim_edge: [1.0; 4],
                clip: [-1.0; 4],
                effect: [1.0, params.acrylic.clamp(0.0, 1.0), 0.0, 0.0],
                ..Cb::default()
            };

            let rtv = self.rtv.as_ref().ok_or_else(Error::empty)?;
            g.run_pass(&g.ps_glass, rtv, rw, rh, &pyr_srv, &cb);
            g.unbind();
            let hr = self.swap.Present(0, DXGI_PRESENT(0));
            drop(g);
            if matches!(hr, DXGI_ERROR_DEVICE_REMOVED | DXGI_ERROR_DEVICE_RESET) {
                HyperGpu::close();
                return Err(Error::from_hresult(hr));
            }
            Ok(true)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(got: f32, want: f32) {
        assert!((got - want).abs() < 1e-6, "got {got}, want {want}");
    }

    #[test]
    fn rusty_surface_curves_keep_their_documented_endpoints() {
        for (dark, half, full) in [(true, (0.18, 0.22), (0.40, 0.45)), (false, (0.20, 0.35), (0.30, 0.50))] {
            assert_eq!(glass_washes(dark, 0.0), (0.0, 0.0));
            let at_half = glass_washes(dark, 50.0);
            let at_full = glass_washes(dark, 100.0);
            for (got, want) in [at_half.0, at_half.1, at_full.0, at_full.1].into_iter().zip([half.0, half.1, full.0, full.1]) {
                close(got, want);
            }
            assert_eq!(glass_washes(dark, 100.0), glass_washes(dark, 1000.0));
            assert_eq!(glass_washes(dark, f32::NAN), glass_washes(dark, 50.0));
        }
    }

    #[test]
    fn bar_islands_stay_raw_hyperglass_at_every_coverage() {
        for dark in [false, true] {
            for coverage in [0.0, 50.0, 100.0] {
                assert_eq!(surface_wash(dark, HyperSurface::Bar, coverage), None);
            }
        }
    }

    #[test]
    fn popup_glass_uses_rustyfiles_fixed_glass_tokens() {
        let dark = surface_wash(true, HyperSurface::Menu, 0.0).unwrap();
        assert_eq!(dark.rgb, [0.0; 3]);
        close(dark.alpha, 0.28);
        assert_eq!(surface_wash(true, HyperSurface::Menu, 100.0), Some(dark));

        let light = surface_wash(false, HyperSurface::Menu, 0.0).unwrap();
        assert_eq!(light.rgb, [1.0; 3]);
        close(light.alpha, 0.45);
        assert_eq!(surface_wash(false, HyperSurface::Menu, 100.0), Some(light));
    }

    #[test]
    fn window_glass_folds_rustyfiles_window_and_content_washes_without_changing_them() {
        // Dark, Surface 50: #202020 @ 0.18 followed by #141414 @ 0.22.
        let (aw, ac) = (0.18_f32, 0.22_f32);
        let alpha = aw + ac * (1.0 - aw);
        let rgb = (aw * (1.0 - ac) * (32.0 / 255.0) + ac * (20.0 / 255.0)) / alpha;
        let dark = surface_wash(true, HyperSurface::Window, 50.0).unwrap();
        close(dark.alpha, alpha);
        for channel in dark.rgb {
            close(channel, rgb);
        }

        // Light, Surface 50: #F3F3F3 @ 0.20 followed by white @ 0.35.
        let (aw, ac) = (0.20_f32, 0.35_f32);
        let alpha = aw + ac * (1.0 - aw);
        let rgb = (aw * (1.0 - ac) * (243.0 / 255.0) + ac) / alpha;
        let light = surface_wash(false, HyperSurface::Window, 50.0).unwrap();
        close(light.alpha, alpha);
        for channel in light.rgb {
            close(channel, rgb);
        }
    }

    #[test]
    fn zero_window_coverage_leaves_the_raw_shader_and_high_coverage_grows_monotonically() {
        for dark in [false, true] {
            assert_eq!(surface_wash(dark, HyperSurface::Window, 0.0), None);
            let mut previous = 0.0;
            for coverage in (10..=100).step_by(10) {
                let alpha = surface_wash(dark, HyperSurface::Window, coverage as f32).unwrap().alpha;
                assert!(alpha >= previous, "{dark} {coverage}: {alpha} < {previous}");
                previous = alpha;
            }
            assert!(previous > 0.35);
        }
    }
}
