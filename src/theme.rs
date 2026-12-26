use crate::model::ThemeMode;
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;

#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub bg: D2D1_COLOR_F,
    pub surface: D2D1_COLOR_F,
    pub paper: D2D1_COLOR_F,
    pub grid_minor: D2D1_COLOR_F,
    pub grid_major: D2D1_COLOR_F,
    pub border: D2D1_COLOR_F,
    pub text_primary: D2D1_COLOR_F,
    pub text_muted: D2D1_COLOR_F,
    pub brass_needle: D2D1_COLOR_F,
    pub trace_primary: D2D1_COLOR_F,
    pub trace_alert: D2D1_COLOR_F,
    pub trace_handle: D2D1_COLOR_F,
    pub trace_mem: D2D1_COLOR_F,
    pub baseline_ghost: D2D1_COLOR_F,
    pub ok_green: D2D1_COLOR_F,
    pub warn_amber: D2D1_COLOR_F,
    pub err_red: D2D1_COLOR_F,
    pub menu_bg_colorref: u32,
    pub menu_hot_colorref: u32,
    pub menu_text_colorref: u32,
    pub menu_seam_colorref: u32,
}

fn rgba(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
}

fn rgb(hex: u32) -> D2D1_COLOR_F {
    rgba((hex >> 16) as u8, (hex >> 8) as u8, hex as u8, 1.0)
}

// Win32 stores the red byte first, unlike the printed RGB swatches.
fn colorref(rgb: u32) -> u32 {
    rgb.swap_bytes() >> 8
}

pub fn palette(mode: ThemeMode) -> Palette {
    let pick = |night, paper| match mode {
        ThemeMode::Dark => night,
        ThemeMode::Light => paper,
    };
    let bg = pick(0x111419, 0xf5f1e8);
    let ink = pick(0xeceff4, 0x1a1e24);
    let major = pick(0x2e3746, 0xd4c9b5);
    let minor = pick(0x222933, 0xe7e0d2);
    let muted = rgb(pick(0x9aa5b4, 0x5a6676));
    Palette {
        bg: rgb(bg),
        surface: rgb(pick(0x1c222b, 0xede7db)),
        paper: rgb(pick(0x161b22, 0xfaf7f0)),
        grid_minor: rgb(minor),
        grid_major: rgb(major),
        border: rgb(pick(0x414c5a, 0xb6ab96)),
        text_primary: rgb(ink),
        text_muted: muted,
        brass_needle: rgb(pick(0xe09f3e, 0xb56b27)),
        trace_primary: rgb(ink),
        trace_alert: rgb(pick(0xf05d5e, 0xc53528)),
        trace_handle: rgb(pick(0x38b2ac, 0x167a75)),
        trace_mem: rgb(pick(0x8b9ef5, 0x4c5bae)),
        baseline_ghost: D2D1_COLOR_F { a: 0.42, ..muted },
        ok_green: rgb(pick(0x4ade80, 0x176838)),
        warn_amber: rgb(pick(0xfbbf24, 0x895410)),
        err_red: rgb(pick(0xf87171, 0xc53528)),
        menu_bg_colorref: colorref(bg),
        menu_hot_colorref: colorref(major),
        menu_text_colorref: colorref(ink),
        menu_seam_colorref: colorref(minor),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(c: D2D1_COLOR_F) -> f32 {
        let linear = |v: f32| {
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b)
    }

    #[test]
    fn contrast_on_both_drums() {
        let dark = palette(ThemeMode::Dark);
        let light = palette(ThemeMode::Light);
        assert!(luminance(dark.paper) < luminance(light.paper));
        for p in [dark, light] {
            for (color, minimum) in [
                (p.text_primary, 10.),
                (p.text_muted, 4.5),
                (p.trace_handle, 3.),
                (p.trace_alert, 3.),
                (p.brass_needle, 3.),
            ] {
                let a = luminance(color) + 0.05;
                let b = luminance(p.paper) + 0.05;
                assert!(a.max(b) / a.min(b) >= minimum);
            }
            assert_eq!(p.baseline_ghost.a, 0.42);
        }
    }

    #[test]
    fn menu_bytes_match_d2d() {
        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            let p = palette(mode);
            for (value, c) in [
                (p.menu_bg_colorref, p.bg),
                (p.menu_hot_colorref, p.grid_major),
                (p.menu_text_colorref, p.text_primary),
                (p.menu_seam_colorref, p.grid_minor),
            ] {
                assert_eq!(
                    value.to_le_bytes(),
                    [
                        (c.r * 255.).round() as u8,
                        (c.g * 255.).round() as u8,
                        (c.b * 255.).round() as u8,
                        0
                    ]
                );
            }
        }
    }
}
