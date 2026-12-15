use std::{collections::HashMap, time::Duration};

use blit::{AnimationOptions, Easing, Tween, Ui};

use blit_gui::color::Color;

use crate::{
    Context,
    domain::{
        models::AlbumId,
        state::{PlayerState, State},
    },
};

/// oklch(0.667 0.182 252) bright blue, used when nothing is playing
pub const DEFAULT_ACCENT: Color = Color::rgb(0x29, 0x96, 0xff);
const ACCENT_TRANSITION: Duration = Duration::from_millis(150);

// OKLCH lightness levels for the theme variants
const BACKDROP_LIGHTNESS: f32 = 0.16;
const ROW_BG_LIGHTNESS: f32 = 0.36;
const ACCENT_DIM: f32 = 0.25;
const FG_LIGHTNESS: f32 = 0.9;
const FG_LIGHTNESS_VARIANT: f32 = 0.8;
/// chroma ceiling for cover accents. at a fixed OKLCH lightness the
/// sRGB gamut allows roughly 0.03 (cyan) to 0.11 (violet) at L=0.16,
/// and the Helmholtz-Kohlrausch effect makes higher-chroma hues look
/// brighter at equal lightness; capping bounds that drift. hues with
/// less gamut headroom (cyan) keep their boundary chroma.
pub const ACCENT_CHROMA: f32 = 0.06;

/// the accent a cover contributes: its hue only. lightness and chroma
/// are decided in `accent_at`, so every hue renders at the same
/// visual brightness.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CoverAccent {
    /// OKLCH hue in degrees
    pub hue: f32,
}

/// every accent-lightness variant the UI paints with, derived once per
/// frame from the animated accent (OKLCH chroma/hue extracted once)
#[derive(Clone, Copy)]
pub struct Theme {
    pub backdrop: Color,
    pub row_bg: Color,
    pub accent_dim: Color,
    pub fg: Color,
    pub fg_variant: Color,
}

impl Default for Theme {
    // the theme derived from DEFAULT_ACCENT (what widgets see before
    // the app publishes the first frame's animated theme)
    fn default() -> Self {
        let (_l, chroma, hue) = rgb_to_oklch(DEFAULT_ACCENT);
        Self {
            backdrop: oklch_to_rgb(BACKDROP_LIGHTNESS, chroma, hue),
            row_bg: oklch_to_rgb(ROW_BG_LIGHTNESS, chroma, hue),
            accent_dim: oklch_to_rgb(ACCENT_DIM, chroma, hue),
            fg: oklch_to_rgb(FG_LIGHTNESS, chroma, hue),
            fg_variant: oklch_to_rgb(FG_LIGHTNESS_VARIANT, chroma, hue),
        }
    }
}

/// accent cross-fade state: the fade itself is driven by blit
/// tweens in update (one per Lab component)
pub struct Animations;

impl Animations {
    pub fn new() -> Self {
        Self
    }

    /// advance the Lab accent cross-fade for this frame via blit
    /// tweens and derive the frame's Theme variants from it
    pub fn update(
        &mut self,
        ui: &mut Ui<'_, Context>,
        state: &State,
        accents: &HashMap<AlbumId, CoverAccent>,
    ) -> Theme {
        let target = rgb_to_lab(target_accent(state, accents));
        let tween = Tween::new(ACCENT_TRANSITION.as_secs_f32(), Easing::LINEAR);
        let options = |v: f32| AnimationOptions::new().initial(v).restart(true);
        let l = ui.animate(target.0, tween, options(target.0));
        let a = ui.animate(target.1, tween, options(target.1));
        let b = ui.animate(target.2, tween, options(target.2));
        let animated = lab_to_rgb(l, a, b);
        let (_lightness, chroma, hue) = rgb_to_oklch(animated);
        Theme {
            backdrop: oklch_to_rgb(BACKDROP_LIGHTNESS, chroma, hue),
            row_bg: oklch_to_rgb(ROW_BG_LIGHTNESS, chroma, hue),
            accent_dim: oklch_to_rgb(ACCENT_DIM, chroma, hue),
            fg: oklch_to_rgb(FG_LIGHTNESS, chroma, hue),
            fg_variant: oklch_to_rgb(FG_LIGHTNESS_VARIANT, chroma, hue),
        }
    }
}

fn target_accent(state: &State, accents: &HashMap<AlbumId, CoverAccent>) -> Color {
    let id = match state.player_state {
        PlayerState::Playing(id) | PlayerState::Paused(id) => id,
        PlayerState::Idle => return DEFAULT_ACCENT,
    };
    let Some(song) = state.library.song(id) else {
        return DEFAULT_ACCENT;
    };
    match accents.get(&song.album) {
        Some(accent) => accent_at(BACKDROP_LIGHTNESS, accent.hue),
        None => DEFAULT_ACCENT,
    }
}

/// the accent color for `hue` (degrees) at `lightness`: fixed chroma,
/// reduced by `oklch_to_rgb` until it fits the sRGB gamut
fn accent_at(lightness: f32, hue: f32) -> Color {
    oklch_to_rgb(lightness, ACCENT_CHROMA, hue.to_radians())
}

// (OKLCH lightness, chroma, hue in radians) of an sRGB color;
// standard Ottosson matrices for the sRGB working space
#[allow(clippy::excessive_precision)]
pub(crate) fn rgb_to_oklch(c: Color) -> (f32, f32, f32) {
    let to_lin = |v: u8| srgb_to_linear(v as f32 / 255.0);
    let (r, g, b) = (to_lin(c.red), to_lin(c.green), to_lin(c.blue));
    let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt();
    let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt();
    let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt();
    let lightness = 0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s;
    let a = 1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s;
    let b_ = 0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s;
    (lightness, a.hypot(b_), b_.atan2(a))
}

// sRGB color at the given OKLCH coordinates. Chroma is reduced
// (lightness and hue preserved) until the color fits the sRGB
// gamut, since saturated accents leave it at extreme lightness.
fn oklch_to_rgb(lightness: f32, chroma: f32, hue: f32) -> Color {
    let chroma = if oklch_in_gamut(lightness, chroma, hue) {
        chroma
    } else {
        let (mut lo, mut hi) = (0.0, chroma);
        for _ in 0..16 {
            let mid = (lo + hi) / 2.0;
            if oklch_in_gamut(lightness, mid, hue) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        lo
    };
    let (r, g, b) = oklch_to_linear(lightness, chroma, hue);
    let channel = |v: f32| (linear_to_srgb(v.clamp(0.0, 1.0)) * 255.0).round() as u8;
    Color::rgb(channel(r), channel(g), channel(b))
}

/// chroma as a fraction (0..=1) of the sRGB gamut maximum at this
/// color's lightness and hue: a saturation that, unlike raw OKLCH
/// chroma, is comparable across hues and lightnesses
pub(crate) fn chroma_fraction(color: Color) -> f32 {
    let (lightness, chroma, hue) = rgb_to_oklch(color);
    let max = oklch_max_chroma(lightness, hue);
    if max <= f32::EPSILON {
        0.0
    } else {
        chroma / max
    }
}

// largest OKLCH chroma fitting the sRGB gamut at this lightness/hue
fn oklch_max_chroma(lightness: f32, hue: f32) -> f32 {
    let (mut lo, mut hi) = (0.0, 0.4);
    for _ in 0..24 {
        let mid = (lo + hi) / 2.0;
        if oklch_in_gamut(lightness, mid, hue) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    lo
}

fn oklch_in_gamut(lightness: f32, chroma: f32, hue: f32) -> bool {
    let (r, g, b) = oklch_to_linear(lightness, chroma, hue);
    (-0.0001..=1.0001).contains(&r)
        && (-0.0001..=1.0001).contains(&g)
        && (-0.0001..=1.0001).contains(&b)
}

// linear-light sRGB channels for OKLCH coordinates (may leave 0..=1)
#[allow(clippy::excessive_precision)]
fn oklch_to_linear(lightness: f32, chroma: f32, hue: f32) -> (f32, f32, f32) {
    let a = chroma * hue.cos();
    let b_ = chroma * hue.sin();
    let l = lightness + 0.3963377774 * a + 0.2158037573 * b_;
    let m = lightness - 0.1055613458 * a - 0.0638541728 * b_;
    let s = lightness - 0.0894841775 * a - 1.2914855480 * b_;
    let (l, m, s) = (l * l * l, m * m * m, s * s * s);
    (
        4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s,
        -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s,
        -0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s,
    )
}

// (L*, a*, b*) of an sRGB color (CIE L*a*b*, D65)
#[allow(clippy::excessive_precision)]
fn rgb_to_lab(c: Color) -> (f32, f32, f32) {
    const KAPPA: f32 = 903.2962962;
    const EPSILON: f32 = 0.0088564516;
    let to_lin = |v: u8| srgb_to_linear(v as f32 / 255.0);
    let (r, g, b) = (to_lin(c.red), to_lin(c.green), to_lin(c.blue));
    // linear sRGB -> XYZ (D65), Yn = 1
    let (x, y, z) = (
        0.4123907993 * r + 0.3575843395 * g + 0.1804807884 * b,
        0.2126390059 * r + 0.7151686788 * g + 0.0721923152 * b,
        0.0193308187 * r + 0.1191947798 * g + 0.9505321522 * b,
    );
    let f = |t: f32| {
        if t > EPSILON {
            t.cbrt()
        } else {
            (KAPPA * t + 16.0) / 116.0
        }
    };
    let (fx, fy, fz) = (f(x / 0.95047), f(y), f(z / 1.08883));
    (116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz))
}

// CIE L*a*b* (D65) -> sRGB color (channels hard-clipped to gamut)
#[allow(clippy::excessive_precision)]
fn lab_to_rgb(lightness: f32, a: f32, b: f32) -> Color {
    const KAPPA: f32 = 903.2962962;
    const EPSILON: f32 = 0.0088564516;
    let fy = (lightness + 16.0) / 116.0;
    let finv = |t: f32| {
        if t.powi(3) > EPSILON {
            t.powi(3)
        } else {
            (116.0 * t - 16.0) / KAPPA
        }
    };
    let x = finv(fy + a / 500.0) * 0.95047;
    let y = if lightness > KAPPA * EPSILON {
        fy.powi(3)
    } else {
        lightness / KAPPA
    };
    let z = finv(fy - b / 200.0) * 1.08883;
    // XYZ -> linear sRGB (D65)
    let (r, g, b_) = (
        3.2409699419 * x - 1.5373831776 * y - 0.4986107603 * z,
        -0.9692436363 * x + 1.8759675015 * y + 0.0415174902 * z,
        0.0556300797 * x - 0.2039769589 * y + 1.0569715142 * z,
    );
    let channel = |v: f32| (linear_to_srgb(v.clamp(0.0, 1.0)) * 255.0).round() as u8;
    Color::rgb(channel(r), channel(g), channel(b_))
}

fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb(c: f32) -> f32 {
    if c <= 0.0031308 {
        12.92 * c
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn channels(c: Color) -> (i32, i32, i32) {
        (c.red as i32, c.green as i32, c.blue as i32)
    }

    fn hue_diff(a: f32, b: f32) -> f32 {
        (a - b + 180.0).rem_euclid(360.0) - 180.0
    }

    #[test]
    fn oklch_roundtrip_preserves_colors() {
        for rgb in [
            Color::rgb(237, 92, 20),
            Color::rgb(6, 13, 25),
            Color::rgb(128, 128, 128),
            Color::rgb(71, 71, 235),
            Color::WHITE,
            Color::BLACK,
        ] {
            let (l, c, h) = rgb_to_oklch(rgb);
            let back = oklch_to_rgb(l, c, h);
            let (a, b) = (channels(rgb), channels(back));
            assert!(
                (a.0 - b.0).abs() <= 1 && (a.1 - b.1).abs() <= 1 && (a.2 - b.2).abs() <= 1,
                "{rgb:?} roundtripped to {back:?}"
            );
        }
    }
    #[test]
    fn accent_brightness_is_hue_independent() {
        // every hue must land on the theme's backdrop lightness, with
        // chroma capped: that is what keeps apparent brightness equal
        // across hues instead of only equal on paper
        let mut lightnesses = Vec::new();
        for step in 0..36 {
            let hue = step as f32 * 10.0;
            let accent = accent_at(BACKDROP_LIGHTNESS, hue);
            let (l, c, _h) = rgb_to_oklch(accent);
            assert!((l - BACKDROP_LIGHTNESS).abs() < 0.01, "hue {hue}: L {l}");
            assert!(c <= ACCENT_CHROMA + 0.01, "hue {hue}: chroma {c}");
            lightnesses.push(l);
        }
        let max = lightnesses.iter().copied().fold(f32::MIN, f32::max);
        let min = lightnesses.iter().copied().fold(f32::MAX, f32::min);
        assert!(max - min < 0.02, "lightness spread {min}..{max}");
    }

    #[test]
    fn lab_roundtrip_preserves_colors() {
        for rgb in [
            Color::rgb(200, 0, 0),
            Color::rgb(0, 0, 200),
            Color::rgb(237, 92, 20),
            Color::WHITE,
            Color::BLACK,
        ] {
            let (l, a, b) = rgb_to_lab(rgb);
            assert_eq!(lab_to_rgb(l, a, b), rgb, "{rgb:?} via Lab");
        }
    }
}
