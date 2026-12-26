//! One calibrated time axis, shared by both tracks, annotations and hit testing.
use crate::{
    model::*,
    theme::{palette, Palette},
};
use std::{fs::File, path::Path};
use windows::{
    core::{w, Error, Interface, Result, PCWSTR},
    Win32::{
        Foundation::{E_FAIL, HMODULE, HWND},
        Graphics::{
            Direct2D::{Common::*, *},
            Direct3D::*,
            Direct3D11::*,
            DirectWrite::*,
            Dxgi::{Common::*, *},
        },
    },
};
use windows_numerics::Vector2;

type Color = D2D1_COLOR_F;
type Rect = D2D_RECT_F;
fn rect(left: f32, top: f32, right: f32, bottom: f32) -> Rect {
    Rect {
        left,
        top,
        right,
        bottom,
    }
}
fn pt(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}
fn alpha(c: Color, a: f32) -> Color {
    Color { a, ..c }
}
fn width(r: Rect) -> f32 {
    r.right - r.left
}
fn height(r: Rect) -> f32 {
    r.bottom - r.top
}
fn band(r: Rect, y: f32, h: f32) -> Rect {
    rect(r.left, y, r.right, y + h)
}
fn inset(r: Rect, d: f32) -> Rect {
    rect(r.left + d, r.top, r.right - d, r.bottom)
}
fn x_at(r: Rect, sec: f64) -> f32 {
    r.left + width(r) * ((sec + 30.) / 40.) as f32
}
#[cfg(test)]
fn sec_at(r: Rect, x: f32) -> f64 {
    40. * f64::from((x - r.left) / width(r)) - 30.
}

pub struct RenderResult {
    pub hit_rects: Vec<HitRect>,
    pub drum_rect: (f32, f32, f32, f32),
}

struct Layout {
    header: [Rect; 10],
    drum: Rect,
    cpu: Rect,
    handles: Rect,
    cols: [Rect; 3],
    footer: Rect,
    compact: bool,
}

fn compute_layout(w: f32, h: f32) -> Layout {
    let compact = w < 1060. || h < 660.;
    let pad = if w < 960. { 10. } else { 18. };
    let gap = if w < 960. { 4. } else { 8. };
    let sizes = if w < 960. {
        [62., 160., 108., 54., 66., 27., 27., 72., 67., 53.]
    } else if w < 1130. {
        [68., 184., 127., 80., 76., 32., 32., 84., 80., 64.]
    } else {
        [74., 190., 140., 188., 82., 34., 34., 89., 86., 74.]
    };
    let mut x = pad;
    let mut header = [Rect::default(); 10];
    for (i, sz) in sizes.into_iter().enumerate() {
        if i == 4 {
            x = w - pad - sizes[4..].iter().sum::<f32>() - gap * 5.;
        }
        header[i] = rect(x, 9., x + sz, 39.);
        x += sz + gap;
    }
    // Allow three lines of evidence above a two-line source caption at minimum size.
    let base = h - (h * 0.32).max(184.).round();
    let drum = rect(pad, 48., w - pad, base - 8.);
    let left = pad + 50.;
    let right = w - pad - 24.;
    let top = drum.top + 32.;
    let bottom = drum.bottom - 45.;
    let split = top + ((bottom - top - 32.) * 0.55).round();
    let cpu = rect(left, top, right, split);
    let handles = rect(left, split + 32., right, bottom);
    let footer = rect(pad, h - if compact { 44. } else { 48. }, w - pad, h - 3.);
    let a = pad + (w - pad * 2.) * if w < 880. { 0.312 } else { 0.335 };
    let b = pad + (w - pad * 2.) * 0.702;
    let end = footer.top - 5.;
    let cols = [
        rect(pad, base, a - 7., end),
        rect(a + 7., base, b - 7., end),
        rect(b + 7., base, w - pad, end),
    ];
    Layout {
        header,
        drum,
        cpu,
        handles,
        cols,
        footer,
        compact,
    }
}

struct Fonts {
    brand: IDWriteTextFormat,
    title: IDWriteTextFormat,
    key: IDWriteTextFormat,
    body: IDWriteTextFormat,
    small: IDWriteTextFormat,
    mono: IDWriteTextFormat,
}
impl Fonts {
    fn new(compact: bool) -> Result<Self> {
        unsafe {
            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let mut collection = None;
            dw.GetSystemFontCollection(&mut collection, false)?;
            let (mut index, mut found) = (0, Default::default());
            collection.ok_or_else(Error::empty)?.FindFamilyName(
                w!("Cascadia Mono"),
                &mut index,
                &mut found,
            )?;
            let mono = if found.as_bool() {
                w!("Cascadia Mono")
            } else {
                w!("Consolas")
            };
            let ui = w!("Segoe UI");
            let mk = |family: PCWSTR, size, weight, wrap: bool| -> Result<IDWriteTextFormat> {
                let f = dw.CreateTextFormat(
                    family,
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!("en-US"),
                )?;
                f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                if !wrap {
                    f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                }
                let sign = dw.CreateEllipsisTrimmingSign(&f)?;
                f.SetTrimming(
                    &DWRITE_TRIMMING {
                        granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                        ..Default::default()
                    },
                    &sign,
                )?;
                Ok(f)
            };
            let s = if compact { 0. } else { 1.5 };
            Ok(Self {
                brand: mk(ui, 18. + s, DWRITE_FONT_WEIGHT_BOLD, false)?,
                title: mk(ui, 13. + s * 2., DWRITE_FONT_WEIGHT_BOLD, true)?,
                key: mk(ui, 11. + s, DWRITE_FONT_WEIGHT_SEMI_BOLD, false)?,
                body: mk(ui, 11. + s, DWRITE_FONT_WEIGHT_NORMAL, true)?,
                small: mk(ui, 10.5 + s, DWRITE_FONT_WEIGHT_NORMAL, false)?,
                mono: mk(mono, 10.5 + s, DWRITE_FONT_WEIGHT_NORMAL, false)?,
            })
        }
    }
}

pub struct SeismographRenderer {
    device: ID3D11Device,
    immediate: ID3D11DeviceContext,
    swap: IDXGISwapChain1,
    dc: ID2D1DeviceContext,
    brush: Option<ID2D1SolidColorBrush>,
    fonts: [Fonts; 2],
    size: (u32, u32),
    suspended: bool,
}

fn device(driver: D3D_DRIVER_TYPE) -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    let (mut dev, mut ctx) = (None, None);
    unsafe {
        D3D11CreateDevice(
            None,
            driver,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut dev),
            None,
            Some(&mut ctx),
        )?;
    }
    Ok((dev.ok_or_else(Error::empty)?, ctx.ok_or_else(Error::empty)?))
}

impl SeismographRenderer {
    pub fn new(hwnd: HWND, width: u32, height: u32) -> Result<Self> {
        let (device, immediate) =
            device(D3D_DRIVER_TYPE_HARDWARE).or_else(|_| device(D3D_DRIVER_TYPE_WARP))?;
        let size = (width.max(16), height.max(16));
        unsafe {
            let dx: IDXGIDevice = device.cast()?;
            let factory: IDXGIFactory2 = dx.GetAdapter()?.GetParent()?;
            let swap = factory.CreateSwapChainForHwnd(
                &device,
                hwnd,
                &DXGI_SWAP_CHAIN_DESC1 {
                    Width: size.0,
                    Height: size.1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                    BufferCount: 2,
                    Scaling: DXGI_SCALING_STRETCH,
                    SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                    AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                    ..Default::default()
                },
                None,
                None,
            )?;
            let d2: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dc = d2
                .CreateDevice(&dx)?
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            Ok(Self {
                device,
                immediate,
                swap,
                dc,
                brush: None,
                fonts: [Fonts::new(false)?, Fonts::new(true)?],
                size,
                suspended: width < 16 || height < 16,
            })
        }
    }

    pub fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        self.suspended = width < 16 || height < 16;
        if self.suspended || self.size == (width, height) {
            return Ok(());
        }
        self.discard_cached_resources();
        unsafe {
            self.swap.ResizeBuffers(
                2,
                width,
                height,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_SWAP_CHAIN_FLAG(0),
            )?;
        }
        self.size = (width, height);
        Ok(())
    }

    pub fn discard_cached_resources(&mut self) {
        self.brush = None;
        unsafe {
            self.dc.SetTarget(None);
            self.immediate.Flush();
        }
    }

    fn ensure_target(&mut self) -> Result<()> {
        if self.brush.is_some() {
            return Ok(());
        }
        unsafe {
            let surface: IDXGISurface = self.swap.GetBuffer(0)?;
            let target = self.dc.CreateBitmapFromDxgiSurface(
                &surface,
                Some(&D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_IGNORE,
                    },
                    dpiX: 96.,
                    dpiY: 96.,
                    bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                    ..Default::default()
                }),
            )?;
            self.brush = Some(self.dc.CreateSolidColorBrush(&Color::default(), None)?);
            self.dc.SetTarget(&target);
        }
        Ok(())
    }

    pub fn render(
        &mut self,
        view: &ViewState<'_>,
        capture_png: Option<&Path>,
    ) -> Result<RenderResult> {
        if self.suspended {
            return Ok(RenderResult {
                hit_rects: vec![],
                drum_rect: (0., 0., 1., 1.),
            });
        }
        self.ensure_target()?;
        let (w, h) = (self.size.0 as f32, self.size.1 as f32);
        // main.rs converts physical mouse positions to window DIPs before hit testing.
        let dpi =
            unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(self.swap.GetHwnd()?).max(96) }
                as f32
                / 96.;
        let scale = (w / 1320.)
            .min(h / 820.)
            .min(1.6)
            .max(dpi)
            .min(w / 760.)
            .min(h / 480.);
        let hit_scale = scale / dpi;
        let l = compute_layout(w / scale, h / scale);
        let p = palette(view.theme);
        let mut c = Canvas {
            dc: &self.dc,
            brush: self.brush.as_ref().ok_or_else(Error::empty)?,
            f: &self.fonts[l.compact as usize],
            p,
            hits: Vec::with_capacity(13),
        };
        unsafe {
            self.dc.SetDpi(96. * scale, 96. * scale);
            self.dc.BeginDraw();
            self.dc.Clear(Some(&p.bg));
        }
        c.header(&l, view);
        c.drum(&l, view);
        c.evidence(&l, view);
        let plot = rect(l.cpu.left, l.drum.top, l.cpu.right, l.drum.bottom);
        c.hit(plot, HitAction::ScrubDrum);
        for hit in &mut c.hits {
            hit.left *= hit_scale;
            hit.right *= hit_scale;
            hit.top *= hit_scale;
            hit.bottom *= hit_scale;
        }
        unsafe {
            self.dc.EndDraw(None, None)?;
        }
        // FLIP_DISCARD invalidates the contents of buffer 0 at Present.
        if let Some(path) = capture_png {
            self.capture(path)?;
        }
        unsafe {
            self.swap.Present(1, DXGI_PRESENT(0)).ok()?;
        }
        Ok(RenderResult {
            hit_rects: c.hits,
            drum_rect: (
                plot.left * hit_scale,
                plot.top * hit_scale,
                plot.right * hit_scale,
                plot.bottom * hit_scale,
            ),
        })
    }

    fn capture(&self, path: &Path) -> Result<()> {
        struct Mapped<'a>(&'a ID3D11DeviceContext, &'a ID3D11Texture2D);
        impl Drop for Mapped<'_> {
            fn drop(&mut self) {
                unsafe {
                    self.0.Unmap(self.1, 0);
                }
            }
        }
        let (w, h) = self.size;
        let stride = w as usize * 4;
        let mut pixels = vec![0; stride * h as usize];
        // The staging resource exists only for this explicit capture, never in tray.
        unsafe {
            let back: ID3D11Texture2D = self.swap.GetBuffer(0)?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            back.GetDesc(&mut desc);
            desc.Usage = D3D11_USAGE_STAGING;
            desc.BindFlags = 0;
            desc.MiscFlags = 0;
            desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            let mut staging = None;
            self.device
                .CreateTexture2D(&desc, None, Some(&mut staging))?;
            let staging = staging.ok_or_else(Error::empty)?;
            self.immediate.CopyResource(&staging, &back);
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            self.immediate
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
            let _guard = Mapped(&self.immediate, &staging);
            if map.pData.is_null() || map.RowPitch < w * 4 {
                return Err(Error::new(E_FAIL, "Invalid mapped backbuffer"));
            }
            for (y, row) in pixels.chunks_exact_mut(stride).enumerate() {
                let start = map.pData.cast::<u8>().add(y * map.RowPitch as usize);
                row.copy_from_slice(std::slice::from_raw_parts(start, stride));
                for px in row.as_chunks_mut::<4>().0 {
                    px.swap(0, 2);
                    px[3] = 255;
                }
            }
        }
        let mut enc = png::Encoder::new(
            File::create(path).map_err(|e| Error::new(E_FAIL, e.to_string()))?,
            w,
            h,
        );
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header()
            .and_then(|mut writer| {
                writer.write_image_data(&pixels)?;
                writer.finish()
            })
            .map_err(|e| Error::new(E_FAIL, e.to_string()))
    }
}

struct Canvas<'a> {
    dc: &'a ID2D1DeviceContext,
    brush: &'a ID2D1SolidColorBrush,
    f: &'a Fonts,
    p: Palette,
    hits: Vec<HitRect>,
}
impl Canvas<'_> {
    fn hit(&mut self, r: Rect, action: HitAction) {
        self.hits.push(HitRect {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
            action,
        })
    }
    fn ink(&self, c: Color) -> &ID2D1SolidColorBrush {
        unsafe { self.brush.SetColor(&c) }
        self.brush
    }
    fn fill(&self, r: Rect, c: Color) {
        unsafe {
            self.dc.FillRectangle(&r, self.ink(c));
        }
    }
    fn keycap(&self, r: Rect, c: Color, edge: Color) {
        let rr = D2D1_ROUNDED_RECT {
            rect: r,
            radiusX: 5.,
            radiusY: 5.,
        };
        unsafe {
            self.dc.FillRoundedRectangle(&rr, self.ink(c));
            self.dc.DrawRoundedRectangle(&rr, self.ink(edge), 1., None);
        }
    }
    fn line(&self, a: Vector2, b: Vector2, c: Color, w: f32) {
        unsafe {
            self.dc.DrawLine(a, b, self.ink(c), w, None);
        }
    }
    fn dot(&self, x: f32, y: f32, r: f32, c: Color) {
        unsafe {
            self.dc.FillEllipse(
                &D2D1_ELLIPSE {
                    point: pt(x, y),
                    radiusX: r,
                    radiusY: r,
                },
                self.ink(c),
            );
        }
    }
    fn text(
        &self,
        s: &str,
        r: Rect,
        f: &IDWriteTextFormat,
        c: Color,
        align: DWRITE_TEXT_ALIGNMENT,
    ) {
        if width(r) <= 0. || height(r) <= 0. {
            return;
        }
        let utf: Vec<u16> = s.encode_utf16().collect();
        unsafe {
            let _ = f.SetTextAlignment(align);
            self.dc.DrawText(
                &utf,
                f,
                &r,
                self.ink(c),
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }
    fn label(&self, s: &str, r: Rect, f: &IDWriteTextFormat, c: Color) {
        self.text(s, r, f, c, DWRITE_TEXT_ALIGNMENT_LEADING)
    }
    fn center(&self, s: &str, r: Rect, f: &IDWriteTextFormat, c: Color) {
        self.text(s, r, f, c, DWRITE_TEXT_ALIGNMENT_CENTER)
    }
    fn right(&self, s: &str, r: Rect, f: &IDWriteTextFormat, c: Color) {
        self.text(s, r, f, c, DWRITE_TEXT_ALIGNMENT_TRAILING)
    }
    fn header(&mut self, l: &Layout, v: &ViewState<'_>) {
        let (p, f, h) = (self.p, self.f, l.header);
        self.label("MILNE", h[0], &f.brand, p.text_primary);
        let tag = if matches!(v.strip.source, StripSource::Empty) && !v.armed {
            "STANDBY".into()
        } else {
            v.strip.source.plate_tag()
        };
        self.keycap(band(h[1], 14., 20.), p.bg, p.grid_major);
        self.center(&tag, h[1], &f.mono, p.text_muted);
        let led = if v.armed { p.ok_green } else { p.text_muted };
        let arm = if v.armed {
            format!(
                "ARM {:.0}s / {:.0}s",
                v.ring_filled_sec, v.ring_capacity_sec
            )
        } else {
            "STANDBY".into()
        };
        let trigger = if width(h[3]) >= 180. {
            "MARK (Ctrl+Alt+Shift+L)"
        } else {
            "MARK"
        };
        let theme = if v.theme == ThemeMode::Dark {
            "LIGHT"
        } else {
            "DARK"
        };
        for (i, (action, label)) in [
            (HitAction::ToggleArm, arm.as_str()),
            (HitAction::TriggerMark, trigger),
            (HitAction::CycleSpecimen, "SAMPLES"),
            (HitAction::PrevMark, "←"),
            (HitAction::NextMark, "→"),
            (HitAction::ToggleBaselineOverlay, "BASELINE"),
            (HitAction::CaptureBaseline, "SET BASE"),
            (HitAction::ToggleTheme, theme),
        ]
        .into_iter()
        .enumerate()
        {
            if matches!(action, HitAction::PrevMark | HitAction::NextMark) && v.mark_history_len < 2
            {
                continue;
            }
            let mut r = h[i + 2];
            self.hit(r, action);
            let (bg, edge, fg) = match action {
                HitAction::TriggerMark => (p.brass_needle, p.brass_needle, p.bg),
                HitAction::ToggleBaselineOverlay if v.show_baseline_overlay => {
                    (alpha(p.trace_handle, 0.12), p.trace_handle, p.text_primary)
                }
                _ => (p.surface, p.border, p.text_primary),
            };
            self.keycap(r, bg, edge);
            if action == HitAction::ToggleArm {
                self.dot(r.left + 13., 24., 7., alpha(led, 0.14));
                self.dot(r.left + 13., 24., 3.4, led);
                let frac = (v.ring_filled_sec / v.ring_capacity_sec.max(1.)).clamp(0., 1.) as f32;
                self.fill(
                    rect(
                        r.left + 5.,
                        36.,
                        r.left + 5. + frac * (width(r) - 10.),
                        37.5,
                    ),
                    led,
                );
                r.left += 18.;
            }
            self.center(label, r, &f.key, fg);
        }
    }
}

#[derive(Clone, Copy)]
struct Axis {
    r: Rect,
    low: f32,
    high: f32,
}
impl Axis {
    fn y(self, n: f32) -> f32 {
        self.r.bottom - (n - self.low) / (self.high - self.low) * height(self.r)
    }
}
// An uncaptured baseline may have been padded to the strip length with zeros.
fn baseline_peak(values: &[f32]) -> Option<f32> {
    values
        .iter()
        .copied()
        .filter(|n| n.is_finite() && *n > 0.001)
        .reduce(f32::max)
}

fn nearest(times: &[f64], t: f64, interval_ms: u32) -> Option<usize> {
    times
        .iter()
        .enumerate()
        .filter_map(|(i, x)| {
            let d = (x - t).abs();
            (d <= interval_ms as f64 / 2000. + 0.001).then_some((i, d))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(i, _)| i)
}
fn sample<T: Copy>(values: &[Option<T>], idx: Option<usize>) -> Option<T> {
    values.get(idx?).copied().flatten()
}
fn time_label(t: f64) -> String {
    if t.abs() < 0.05 {
        "t = 0.0s".into()
    } else {
        format!("t = {t:+.1}s")
    }
}

impl Canvas<'_> {
    fn grid(&self, axis: Axis, cpu: bool) {
        let (p, r) = (self.p, axis.r);
        for i in 0..=160 {
            let x = x_at(r, -30. + i as f64 / 4.).round() + 0.5;
            let major = i % 20 == 0;
            self.line(
                pt(x, r.top),
                pt(x, r.bottom),
                if major { p.grid_major } else { p.grid_minor },
                if i % 4 == 0 { 1. } else { 0.5 },
            );
        }
        let steps = if cpu { 4 } else { 2 };
        for i in 0..=steps * 5 {
            let n = axis.low + (axis.high - axis.low) * i as f32 / (steps * 5) as f32;
            let y = axis.y(n).round() + 0.5;
            let major = i % 5 == 0;
            self.line(
                pt(r.left, y),
                pt(r.right, y),
                if major { p.grid_major } else { p.grid_minor },
                if major { 1. } else { 0.6 },
            );
            if major
                && (height(r) >= 96. || !cpu || i % 10 == 0)
                && (cpu || n == 0. || (axis.y(0.) - y).abs() >= 14.)
            {
                let s = if cpu {
                    format!("{n:.0}%")
                } else if n == 0. {
                    "0".into()
                } else {
                    format!("{n:+.0}")
                };
                self.right(
                    &s,
                    rect(r.left - 49., y - 9., r.left - 6., y + 9.),
                    &self.f.mono,
                    p.text_muted,
                );
            }
        }
        if !cpu {
            let y = axis.y(0.);
            self.line(pt(r.left, y), pt(r.right, y), p.border, 1.5);
            if axis.low < 0. && axis.low != -axis.high {
                self.right(
                    "0",
                    rect(r.left - 49., y - 9., r.left - 6., y + 9.),
                    &self.f.mono,
                    p.text_muted,
                );
            }
        }
    }

    fn hatch(&self, r: Rect, end: f32, show_label: bool) {
        if end <= r.left + 1. {
            return;
        }
        let blank = Rect { right: end, ..r };
        self.fill(blank, alpha(self.p.bg, 0.84));
        let mut x = r.left - height(r);
        while x < end {
            let a = x.max(r.left);
            let b = (x + height(r)).min(end);
            self.line(
                pt(a, r.bottom - (a - x)),
                pt(b, r.bottom - (b - x)),
                self.p.grid_minor,
                1.,
            );
            x += 10.;
        }
        if show_label && width(blank) >= 72. {
            let label = if width(blank) > 175. {
                "Unrecorded (ring armed later)"
            } else {
                "Unrecorded"
            };
            self.center(label, blank, &self.f.small, self.p.text_muted);
        }
    }

    fn stroke(&self, a: Vector2, b: Vector2, color: Color, selected: bool) {
        if selected {
            self.line(a, b, alpha(color, 0.13), 6.);
        }
        self.line(a, b, color, if selected { 2.4 } else { 1.4 });
    }
    fn series(
        &self,
        axis: Axis,
        s: &SuspectSeries,
        steps: bool,
        c: Color,
        bold: bool,
        v: &ViewState<'_>,
    ) {
        let mut prev: Option<(f64, Vector2)> = None;
        let dt = v.strip.sample_interval_ms;
        let cursor = nearest(&s.rel_secs, v.scrub_sec, dt);
        for (i, &t) in s.rel_secs.iter().enumerate() {
            let value = if steps {
                sample(&s.handle_delta, Some(i)).map(|n| n as f32)
            } else {
                sample(&s.core_pct, Some(i))
            };
            let Some(n) = value.filter(|n| n.is_finite() && (-30.0..=10.0).contains(&t)) else {
                prev = None;
                continue;
            };
            let q = pt(x_at(axis.r, t), axis.y(n));
            if let Some((_, a)) = prev.filter(|(last, _)| t - *last <= dt as f64 * 0.0016) {
                if steps {
                    let elbow = pt(q.X, a.Y);
                    self.stroke(a, elbow, c, bold);
                    self.stroke(elbow, q, c, bold);
                } else {
                    self.stroke(a, q, c, bold);
                }
            } else {
                self.dot(q.X, q.Y, 1.5, c);
            }
            if Some(i) == cursor {
                self.dot(q.X, q.Y, 5., self.p.paper);
                self.dot(q.X, q.Y, 3.4, c);
            }
            prev = Some((t, q));
        }
    }
    fn ghost(&self, axis: Axis, v: &ViewState<'_>, start: f64) {
        let mut prev: Option<(f64, Vector2)> = None;
        for (&time, &n) in v.strip.rel_secs.iter().zip(&v.strip.baseline_core_pct) {
            let t = time + v.baseline_shift_sec;
            if !(start..=10.).contains(&t) || !n.is_finite() {
                prev = None;
                continue;
            }
            let b = pt(x_at(axis.r, t), axis.y(n));
            if let Some((_, a)) =
                prev.filter(|(last, _)| t - *last <= v.strip.sample_interval_ms as f64 * 0.0016)
            {
                let count = ((b.X - a.X).hypot(b.Y - a.Y) / 6.).ceil() as usize;
                for j in 0..count {
                    let k = j as f32 / count as f32;
                    self.dot(
                        a.X + (b.X - a.X) * k,
                        a.Y + (b.Y - a.Y) * k,
                        1.15,
                        self.p.baseline_ghost,
                    );
                }
            }
            prev = Some((t, b));
        }
    }
    fn drum(&self, l: &Layout, v: &ViewState<'_>) {
        let (s, p, f, r) = (v.strip, self.p, self.f, l.drum);
        let mark = x_at(l.cpu, 0.);
        self.fill(r, p.paper);
        unsafe {
            self.dc.DrawRectangle(&r, self.ink(p.border), 1., None);
        }
        self.fill(
            rect(mark, l.cpu.top, l.cpu.right, l.handles.bottom),
            alpha(p.brass_needle, 0.055),
        );
        let mut traces: Vec<_> = s
            .suspects
            .iter()
            .enumerate()
            .filter(|(_, a)| a.state == ObservationState::Observed)
            .take(3)
            .collect();
        if let Some(i) = v.selected_suspect {
            if let Some(a) = s
                .suspects
                .get(i)
                .filter(|a| a.state == ObservationState::Observed)
            {
                if !traces.iter().any(|(j, _)| *j == i) {
                    traces.truncate(2);
                    traces.push((i, a));
                }
            }
        }
        let mut peak = 100_f32;
        let (mut lo, mut hi) = (0_f32, 64_f32);
        for (_, a) in &traces {
            for &n in a.core_pct.iter().flatten() {
                peak = peak.max(n);
            }
            for &n in a.handle_delta.iter().flatten() {
                lo = lo.min(n as f32);
                hi = hi.max(n as f32);
            }
        }
        let baseline = if v.show_baseline_overlay {
            baseline_peak(&s.baseline_core_pct)
        } else {
            None
        };
        if let Some(n) = baseline {
            peak = peak.max(n);
        }
        let cpu = Axis {
            r: l.cpu,
            low: 0.,
            high: (peak / 100.).ceil() * 100.,
        };
        let handles = Axis {
            r: l.handles,
            low: if lo < 0. {
                -(-lo).log2().ceil().exp2()
            } else {
                0.
            },
            high: hi.log2().ceil().exp2(),
        };
        let start = s.rel_secs.first().copied().unwrap_or(0.).clamp(-30., 0.);
        for (axis, upper) in [(cpu, true), (handles, false)] {
            self.grid(axis, upper);
            self.hatch(axis.r, x_at(axis.r, start), upper);
        }
        if baseline.is_some() {
            self.ghost(cpu, v, start);
        }
        let legend_x = l.cpu.left + if l.compact { 80. } else { 103. };
        self.label(
            "SINGLE-CORE CPU (%)",
            rect(r.left + 10., r.top, legend_x - 1., l.cpu.top - 2.),
            &f.key,
            p.text_primary,
        );
        let slot = ((mark - 52. - legend_x) / traces.len().max(1) as f32).min(185.);
        let colors = match s.verdict {
            VerdictKind::SustainedHandleClimb => [p.trace_handle, p.trace_primary, p.trace_mem],
            VerdictKind::SingleCoreSpike => [p.trace_alert, p.trace_primary, p.trace_mem],
            VerdictKind::PrivateMemClimb => [p.trace_mem, p.trace_primary, p.trace_handle],
            _ => [p.trace_primary, p.trace_mem, p.trace_handle],
        };
        let scrub = x_at(l.cpu, v.scrub_sec.clamp(-30., 10.));
        for track in [l.cpu, l.handles] {
            let mut y = track.top;
            while y < track.bottom {
                self.line(
                    pt(scrub, y),
                    pt(scrub, (y + 4.).min(track.bottom)),
                    p.text_muted,
                    1.,
                );
                y += 7.;
            }
        }
        // Keep the legend order stable, but paint the selected series above coincident lines.
        let mut layers = [2, 1, 0];
        layers.sort_by_key(|&j| {
            traces
                .get(j)
                .is_some_and(|&(i, _)| Some(i) == v.selected_suspect)
        });
        for j in layers {
            let Some(&(idx, a)) = traces.get(j) else {
                continue;
            };
            let x = legend_x + slot * j as f32;
            let tag = rect(x, r.top + 5., x + slot - 5., l.cpu.top - 6.);
            let bold = Some(idx) == v.selected_suspect;
            let c = colors[j];
            if bold {
                self.keycap(tag, p.surface, p.grid_major);
            }
            self.dot(x + 9., r.top + 15.5, 3., c);
            self.label(
                &a.name,
                Rect {
                    left: x + 17.,
                    ..tag
                },
                &f.small,
                if bold { p.text_primary } else { p.text_muted },
            );
            self.series(cpu, a, false, c, bold, v);
            let handle_color = [p.trace_handle, p.trace_primary, p.trace_mem][j];
            self.series(handles, a, true, handle_color, bold, v);
        }
        let mid = band(l.handles, l.cpu.bottom + 8., 16.);
        let pill_x = scrub.clamp(l.cpu.left + 46., l.cpu.right - 46.);
        let label_x = if pill_x < l.cpu.left + 300. {
            pill_x + 56.
        } else {
            r.left + 10.
        };
        self.label(
            "HANDLE DELTA (Δ) & STAIRCASE",
            rect(label_x, mid.top - 2., label_x + 250., mid.bottom + 2.),
            &f.key,
            p.trace_handle,
        );
        let pill = rect(pill_x - 45., mid.top - 2., pill_x + 45., mid.bottom + 2.);
        self.keycap(pill, p.text_primary, p.text_primary);
        self.center(&time_label(v.scrub_sec), pill, &f.mono, p.bg);
        if v.show_baseline_overlay && baseline.is_none() {
            // Keep the legend intact even at 760 px; use the clear side of the cursor.
            let end = if pill.right > mid.right - 104. {
                pill.left - 8.
            } else {
                mid.right
            };
            self.right(
                "No baseline set",
                rect(end - 96., mid.top, end, mid.bottom),
                &f.small,
                p.text_muted,
            );
        }
        for track in [l.cpu, l.handles] {
            self.line(
                pt(mark, track.top - 3.),
                pt(mark, track.bottom + 3.),
                p.brass_needle,
                2.2,
            );
        }
        for i in 0..8 {
            let d = i as f32;
            self.fill(
                rect(
                    mark - 8. + d,
                    l.cpu.top - 7. + d,
                    mark + 8. - d,
                    l.cpu.top - 6. + d,
                ),
                p.brass_needle,
            );
        }
        self.center(
            "t = 0 · MARK",
            rect(mark - 49., r.top, mark + 49., l.cpu.top - 7.),
            &f.key,
            p.brass_needle,
        );
        let tail = rect(
            (mark + 50.).max(r.right - 154.),
            r.top + 5.,
            r.right - 8.,
            l.cpu.top - 6.,
        );
        if s.tail_pending {
            self.keycap(tail, alpha(p.warn_amber, 0.08), alpha(p.warn_amber, 0.5));
            self.center(
                &format!("Tailing +{:.0}s...", s.post_window_sec),
                tail,
                &f.small,
                p.warn_amber,
            );
        } else if !s.rel_secs.is_empty() {
            self.keycap(tail, p.surface, p.grid_major);
            self.center(
                &format!("Captured to +{:.1}s", s.post_window_sec),
                tail,
                &f.small,
                p.text_muted,
            );
        }
        self.rail(l, s);
    }
    fn rail(&self, l: &Layout, s: &MarkStrip) {
        let (p, r) = (self.p, l.handles);
        for i in -30..=10 {
            let x = x_at(r, i as f64);
            let major = i % 5 == 0;
            let tick = if major { 6. } else { 3. };
            let ink = if i == 0 {
                p.brass_needle
            } else if major {
                p.text_muted
            } else {
                p.border
            };
            self.line(pt(x, l.cpu.top), pt(x, l.cpu.top + tick), ink, 1.);
            self.line(pt(x, r.bottom + 18.), pt(x, r.bottom + 18. + tick), ink, 1.);
            if major {
                let label = if i > 0 {
                    format!("+{i}s")
                } else {
                    format!("{i}s")
                };
                self.center(
                    &label,
                    rect(x - 23., r.bottom + 24., x + 23., l.drum.bottom),
                    &self.f.mono,
                    ink,
                );
            }
        }
        let y = r.bottom + 10.;
        let mut sleep = None;
        for e in &s.events {
            if !(-30.0..=10.).contains(&e.rel_sec) {
                continue;
            }
            let x = x_at(r, e.rel_sec);
            let c = match e.severity {
                EventSeverity::Error => p.err_red,
                EventSeverity::Warning => p.warn_amber,
                EventSeverity::SleepWake => {
                    sleep = Some(x);
                    p.text_muted
                }
                EventSeverity::Info => p.trace_mem,
            };
            for d in -4_i32..=4 {
                let a = (5 - d.abs()) as f32;
                let h = y + d as f32;
                self.fill(rect(x - a, h, x + a, h + 1.), c);
            }
        }
        if let Some(x) = sleep {
            // The diamond is already drawn at the event's exact time.
            let a = if x > r.right - 79. { x - 79. } else { x + 7. };
            self.center(
                "Sleep/Wake",
                rect(a, y - 8., a + 72., y + 8.),
                &self.f.small,
                p.text_muted,
            );
        }
    }
    fn evidence(&mut self, l: &Layout, v: &ViewState<'_>) {
        let (s, p, f) = (v.strip, self.p, self.f);
        let [a, b, c] = l.cols;
        for col in [b, c] {
            self.line(
                pt(col.left - 7., col.top),
                pt(col.left - 7., col.bottom),
                p.grid_major,
                1.,
            );
        }
        let color = match s.verdict {
            VerdictKind::SingleCoreSpike | VerdictKind::KernelOrDisplayEvent => p.err_red,
            VerdictKind::SustainedHandleClimb => p.trace_handle,
            VerdictKind::PrivateMemClimb => p.trace_mem,
            VerdictKind::InconclusiveSubSample => p.warn_amber,
            VerdictKind::CalmBaseline => p.ok_green,
        };
        let standby = matches!(s.source, StripSource::Empty);
        let (badge, ink) = if standby {
            ("NO MARK YET", p.text_muted)
        } else {
            (s.verdict.badge(), color)
        };
        let tag = rect(
            a.left,
            a.top + 2.,
            a.left + if l.compact { 165. } else { 195. },
            a.top + 26.,
        );
        self.keycap(tag, alpha(ink, 0.09), alpha(ink, 0.55));
        self.center(badge, tag, &f.key, ink);
        let title = band(a, tag.bottom + 2., (height(a) * 0.19).min(43.));
        self.label(&s.headline, title, &f.title, p.text_primary);
        let detail = if standby {
            "Press Ctrl+Alt+Shift+L when you feel a stutter."
        } else {
            &s.detail
        };
        let caption_h = if standby {
            0.
        } else if width(a) < 316. {
            31.
        } else {
            24.
        };
        let caption = band(a, a.bottom - caption_h, caption_h);
        self.label(
            detail,
            rect(a.left, title.bottom, a.right, caption.top),
            &f.body,
            p.text_muted,
        );
        if !standby {
            self.label(&s.source.display_label(), caption, &f.body, p.text_muted);
        }
        self.table(b, v);
        self.hardware(c, s);
        let mut note = l.footer;
        self.fill(note, p.surface);
        self.fill(
            Rect {
                right: note.left + 3.,
                ..note
            },
            p.warn_amber,
        );
        if let Some(msg) = v.notice {
            let toast = rect(
                note.right - (width(note) * 0.3).min(380.),
                note.top + 3.,
                note.right - 3.,
                note.bottom - 3.,
            );
            self.keycap(toast, p.paper, p.border);
            self.center(msg, inset(toast, 6.), &f.body, p.text_primary);
            note.right = toast.left;
        }
        let standby_note;
        let honesty = if standby {
            standby_note = format!(
                "Access denied: {} processes · 1 Hz sampling can miss sub-second spikes.",
                v.live_access_denied_count
            );
            &standby_note
        } else {
            &s.honesty_note
        };
        self.label(honesty, inset(note, 11.), &f.body, p.text_primary);
    }
    fn table(&mut self, r: Rect, v: &ViewState<'_>) {
        let (p, f, s) = (self.p, self.f, v.strip);
        let row_h = ((height(r) - 33.) / 5.).min(32.);
        let narrow = width(r) < 345.;
        let cols = |row: Rect| {
            // Reserve 20 monospace glyphs and padding; the abbreviated handle heading
            // leaves a little extra space for the CPU heading on compact strips.
            let first = row.left + (width(row) * 0.425).max(132.);
            let unit = (row.right - first) / 3.;
            let cpu_end = first + unit + if narrow { 5. } else { 0. };
            [
                Rect {
                    left: row.left + 4.,
                    right: first - 2.,
                    ..row
                },
                Rect {
                    left: first,
                    right: cpu_end - 3.,
                    ..row
                },
                Rect {
                    left: cpu_end,
                    right: first + 2. * unit - 3.,
                    ..row
                },
                Rect {
                    left: first + 2. * unit,
                    right: row.right - 4.,
                    ..row
                },
            ]
        };
        let heads = cols(band(r, r.top, row_h));
        self.label("Process", heads[0], &f.key, p.text_muted);
        for (i, name) in [
            "1-Core %",
            if narrow { "Δ Hdl" } else { "Δ Handles" },
            "Δ RAM",
        ]
        .into_iter()
        .enumerate()
        {
            self.right(name, heads[i + 1], &f.key, p.text_muted);
        }
        for (i, a) in s.suspects.iter().take(4).enumerate() {
            let row = band(r, r.top + (i + 1) as f32 * row_h, row_h - 1.);
            self.hit(row, HitAction::SelectSuspect(i));
            if Some(i) == v.selected_suspect {
                self.fill(row, p.grid_minor);
                self.fill(
                    Rect {
                        right: row.left + 2.,
                        ..row
                    },
                    p.brass_needle,
                );
            }
            let boxes = cols(row);
            self.label(&a.name, boxes[0], &f.mono, p.text_primary);
            let index = if a.state == ObservationState::Observed {
                nearest(&a.rel_secs, v.scrub_sec, s.sample_interval_ms)
            } else {
                None
            };
            let vals = [
                sample(&a.core_pct, index).map(|n| format!("{n:.1}")),
                sample(&a.handle_delta, index).map(|n| format!("{n:+}")),
                sample(&a.mem_delta_mib, index).map(|n| format!("{n:+.1}")),
            ];
            for (j, val) in vals.iter().enumerate() {
                self.right(
                    val.as_deref().unwrap_or("—"),
                    boxes[j + 1],
                    &f.mono,
                    [p.text_primary, p.trace_handle, p.trace_mem][j],
                );
            }
        }
        let count = if matches!(s.source, StripSource::Empty) {
            v.live_access_denied_count
        } else {
            s.max_access_denied_count
        };
        let foot = Rect {
            top: r.top + row_h * 5.,
            ..r
        };
        if count > 0 {
            let name = s
                .protected_names
                .first()
                .map(|n| format!(" ({n}…)"))
                .unwrap_or_default();
            self.label(
                &format!("{count} protected processes{name} · Access denied — never zeroed"),
                foot,
                &f.body,
                p.warn_amber,
            );
        } else {
            self.label("Δ RAM in MiB · — no sample", foot, &f.small, p.text_muted);
        }
    }
    fn hardware(&self, r: Rect, s: &MarkStrip) {
        let (p, f, hw) = (self.p, self.f, &s.hardware);
        let row_h = ((height(r) - 9.) / 7.).min(26.);
        for (i, name) in ["WER", "WerKernel", "System", "App"].iter().enumerate() {
            let state = channel_state(name, &s.channels, hw.wer_disabled);
            let color = match state {
                ChannelState::Clean => p.ok_green,
                ChannelState::EventsFound => p.trace_mem,
                ChannelState::Disabled | ChannelState::AccessDenied => p.warn_amber,
                ChannelState::Unavailable => p.text_muted,
            };
            let row = band(r, r.top + i as f32 * row_h, row_h);
            self.dot(r.left + 5., row.top + row_h / 2., 3., color);
            self.label(
                name,
                Rect {
                    left: r.left + 15.,
                    right: r.left + 95.,
                    ..row
                },
                &f.key,
                p.text_primary,
            );
            self.right(
                state.label(),
                Rect {
                    left: r.left + 95.,
                    ..row
                },
                &f.small,
                color,
            );
        }
        let top = r.top + 4. * row_h + 2.;
        self.line(pt(r.left, top), pt(r.right, top), p.grid_major, 1.);
        let display = hw
            .displays
            .first()
            .map(DisplayPathSnapshot::format_short)
            .unwrap_or_else(|| hw.display_status.clone());
        self.label(&display, band(r, top, row_h), &f.mono, p.text_primary);
        let info = band(r, top + row_h, row_h * 2.);
        if let Some(g) = preferred_gpu(&hw.gpus) {
            let label = gpu_label(g);
            self.label(&label, info, &f.body, p.text_primary);
            if let Some(free) = g.free_mib.filter(|_| g.floor_mib > 0) {
                let bar = band(r, info.bottom + 1., 4.);
                self.fill(bar, p.grid_major);
                let ratio = (free as f32 / g.floor_mib as f32).min(1.);
                self.fill(
                    Rect {
                        right: r.left + width(r) * ratio,
                        ..bar
                    },
                    if free < g.floor_mib {
                        p.warn_amber
                    } else {
                        p.ok_green
                    },
                );
            }
        } else {
            self.label(&hw.gpu_status, info, &f.body, p.text_muted);
        }
    }
}

fn channel_state(
    row: &str,
    channels: &[ChannelHealth],
    wer_disabled: Option<bool>,
) -> ChannelState {
    let entry = channels.iter().find(|c| match c.name.as_str() {
        "Microsoft-Windows-WerKernel/Operational" => row == "WerKernel",
        "Application" => row == "App",
        name => name == row,
    });
    match (entry, row, wer_disabled) {
        (Some(c), _, _) => c.state,
        (None, "WER", Some(true)) => ChannelState::Disabled,
        (None, "WER", Some(false)) => ChannelState::Clean,
        _ => ChannelState::Unavailable,
    }
}

fn preferred_gpu(gpus: &[GpuVramSnapshot]) -> Option<&GpuVramSnapshot> {
    gpus.iter()
        .find(|g| g.display_active == Some(true))
        .or_else(|| gpus.iter().find(|g| g.index == 1))
        .or_else(|| gpus.first())
}

fn group(n: u32) -> String {
    if n < 1000 {
        n.to_string()
    } else {
        format!("{},{:03}", group(n / 1000), n % 1000)
    }
}
fn gpu_label(g: &GpuVramSnapshot) -> String {
    let id = g.index;
    let Some(free) = g.free_mib.map(group) else {
        return format!("GPU {id}: VRAM unavailable");
    };
    if let Some(short) = g.shortfall_mib().filter(|&n| n > 0) {
        return format!(
            "GPU {id}: {free} MiB free · {} MiB under {} MiB floor",
            group(short),
            group(g.floor_mib)
        );
    }
    let total = g.total_mib.map(group).unwrap_or_else(|| "—".into());
    let status = if g.floor_mib == 0 { "" } else { " · OK" };
    format!("GPU {id}: {free} / {total} MiB free{status}")
}

#[cfg(test)]
mod tests {
    use super::*;
    const SIZES: [(f32, f32); 6] = [
        (760., 480.),
        (960., 540.),
        (1130., 720.),
        (1280., 800.),
        (1920., 1080.),
        (2560., 1440.),
    ];
    #[test]
    fn layout_has_disjoint_controls_tracks_and_columns() {
        for (w, h) in SIZES {
            let l = compute_layout(w, h);
            let mut regions = l.header.to_vec();
            regions.extend(l.cols);
            regions.extend([l.drum, l.footer]);
            for (i, &r) in regions.iter().enumerate() {
                assert!(
                    width(r) > 0.
                        && height(r) > 0.
                        && r.left >= 0.
                        && r.top >= 0.
                        && r.right <= w
                        && r.bottom <= h
                );
                for b in &regions[..i] {
                    assert!(
                        r.left > b.right
                            || r.right < b.left
                            || r.top > b.bottom
                            || r.bottom < b.top,
                        "{w}×{h}: {r:?} vs {b:?}"
                    );
                }
            }
            assert!(
                l.cpu.top > l.drum.top
                    && l.handles.bottom < l.drum.bottom
                    && l.cpu.bottom < l.handles.top
            );
            for r in [l.cpu, l.handles] {
                assert!(height(r) > 54. && r.left > l.drum.left && r.right < l.drum.right);
            }
        }
    }
    #[test]
    fn synchronized_round_trip() {
        for (w, h) in SIZES {
            let l = compute_layout(w, h);
            for i in -300..=100 {
                let sec = i as f64 / 10.;
                let x = x_at(l.cpu, sec);
                assert_eq!(x, x_at(l.handles, sec));
                assert!((sec_at(l.cpu, x) - sec).abs() < 1e-5);
            }
        }
    }
    #[test]
    fn missing_ticks_are_not_zero_or_carried_forward() {
        let times = [-3., -2., 0.];
        let values = [Some(42), None, Some(0)];
        for sec in [-30., -2., -1., 1.] {
            assert_eq!(sample(&values, nearest(&times, sec, 1000)), None);
        }
        assert_eq!(sample(&values, nearest(&times, 0.1, 1000)), Some(0));
    }
    #[test]
    fn wer_fallback_is_separate_from_kernel_log() {
        use ChannelState::*;
        let mut channels = vec![ChannelHealth {
            name: "Microsoft-Windows-WerKernel/Operational".into(),
            state: EventsFound,
            detail: String::new(),
        }];
        for (flag, expected) in [
            (Some(false), Clean),
            (Some(true), Disabled),
            (None, Unavailable),
        ] {
            assert_eq!(channel_state("WER", &channels, flag), expected);
            assert_eq!(channel_state("WerKernel", &channels, flag), EventsFound);
        }
        channels.push(ChannelHealth {
            name: "WER".into(),
            state: AccessDenied,
            detail: String::new(),
        });
        assert_eq!(channel_state("WER", &channels, Some(false)), AccessDenied);
        assert_eq!(channel_state("WerKernel", &[], Some(false)), Unavailable);
    }

    #[test]
    fn uncaptured_baseline_has_no_peak() {
        assert_eq!(baseline_peak(&[]), None);
        assert_eq!(baseline_peak(&[0., 0.001, -1.]), None);
        assert_eq!(baseline_peak(&[0., 0.002, 0.]), Some(0.002));
    }

    #[test]
    fn active_display_precedes_gpu_one_then_first() {
        let gpus = [2, 0, 1, 3].map(|index| GpuVramSnapshot {
            index,
            display_active: Some(index == 2),
            free_mib: None,
            total_mib: None,
            floor_mib: 6144,
        });
        let selected = |list: &[GpuVramSnapshot]| preferred_gpu(list).map(|g| g.index);
        assert_eq!(selected(&gpus), Some(2));
        assert_eq!(selected(&gpus[1..]), Some(1));
        assert_eq!(selected(&gpus[3..]), Some(3));
        assert_eq!(selected(&[]), None);
    }

    #[test]
    fn vram_floor_is_not_total_capacity() {
        let mut g = GpuVramSnapshot {
            index: 1,
            display_active: None,
            free_mib: Some(2964),
            total_mib: Some(24576),
            floor_mib: 6144,
        };
        assert_eq!(
            gpu_label(&g),
            "GPU 1: 2,964 MiB free · 3,180 MiB under 6,144 MiB floor"
        );
        g.free_mib = Some(6144);
        assert_eq!(gpu_label(&g), "GPU 1: 6,144 / 24,576 MiB free · OK");
        g.floor_mib = 0;
        assert_eq!(gpu_label(&g), "GPU 1: 6,144 / 24,576 MiB free");
        g.total_mib = None;
        assert_eq!(gpu_label(&g), "GPU 1: 6,144 / — MiB free");
        g.free_mib = None;
        assert_eq!(gpu_label(&g), "GPU 1: VRAM unavailable");
    }
    // Opt-in native readback check; normal library tests need neither a desktop nor disk I/O.
    #[test]
    #[ignore = "requires a Win32 desktop and a DXGI device"]
    fn native_specimen_readback() -> Result<()> {
        use windows::Win32::UI::WindowsAndMessaging::*;
        let dir = Path::new("target/.visual-qa");
        std::fs::create_dir_all(dir).unwrap();
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                None,
                WS_POPUP,
                0,
                0,
                1280,
                800,
                None,
                None,
                None,
                None,
            )?
        };
        let mut renderer = SeismographRenderer::new(hwnd, 0, 0)?;
        for (w, h, theme, kind, file) in [
            (
                760,
                480,
                ThemeMode::Dark,
                SpecimenKind::SingleCorePeg,
                "milne-760.png",
            ),
            (
                1280,
                800,
                ThemeMode::Light,
                SpecimenKind::StaircaseHandleClimb,
                "milne-1280.png",
            ),
            (
                1920,
                1080,
                ThemeMode::Dark,
                SpecimenKind::CalmWithProtectedBlindSpot,
                "milne-1920.png",
            ),
            (
                760,
                480,
                ThemeMode::Light,
                SpecimenKind::SubSecondBlindPulse,
                "milne-pending.png",
            ),
        ] {
            let mut strip = crate::analysis::build_specimen(kind);
            let pending = kind == SpecimenKind::SubSecondBlindPulse;
            if pending {
                strip = crate::analysis::build_mark_strip(
                    strip.source,
                    strip.mark_utc_ms,
                    1000,
                    strip.ticks[19..34].to_vec(),
                    30.,
                    Vec::new(),
                    strip.events,
                    strip.channels,
                    strip.hardware,
                    true,
                );
            }
            let v = ViewState {
                theme,
                armed: !pending,
                ring_filled_sec: 30.,
                ring_capacity_sec: 30.,
                live_access_denied_count: 14,
                strip: &strip,
                scrub_sec: -4.,
                show_baseline_overlay: true,
                baseline_shift_sec: 0.,
                selected_suspect: Some(0),
                mark_history_pos: 0,
                mark_history_len: 2,
                notice: pending.then_some("Marked · Recording tail"),
            };
            renderer.resize(w, h)?;
            let path = dir.join(file);
            let result = renderer.render(&v, Some(&path))?;
            assert!(result
                .hit_rects
                .iter()
                .any(|r| r.action == HitAction::ScrubDrum));
            let reader = png::Decoder::new(std::io::BufReader::new(File::open(path).unwrap()))
                .read_info()
                .unwrap();
            assert_eq!(reader.info().size(), (w, h));
            renderer.discard_cached_resources();
            renderer.render(&v, None)?;
            renderer.resize(0, 0)?;
            assert!(renderer.render(&v, None)?.hit_rects.is_empty());
        }
        drop(renderer);
        unsafe {
            DestroyWindow(hwnd)?;
        }
        Ok(())
    }
}
