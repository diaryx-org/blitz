//! The materials `--blitz-glass` names (glass.rs): iOS 26's Liquid Glass, as
//! [UiUi](https://github.com/ktiays/UiUi) records it.
//!
//! A material is a recipe: from the shorter side of the glass, whether the page is light or
//! dark, and how tinted or how far lifted it is, every length and color its shader draws with.
//! The recipes are UiUi's `GlassMaterialProvider`, and the way their colors become matrices is
//! `glassBackgroundRender` in IPR, the renderer under it. Both are MIT, copyright (c) 2025-2026
//! ktiays: `LICENSE-UIUI` beside this crate's manifest.

use std::f64::consts::PI;

/// How many numbers a material is to the renderer. `Material::LEN` in vello_gpu.
pub(crate) const VALUES: usize = 72;

/// What `--blitz-glass` names.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Material {
    kind: Kind,
    dark: bool,
    /// How tinted a pane is, from 0 (clear) through 0.5 (the system's own) to 1; or how far a
    /// lens has lifted, from 0 (not there) to 1.
    amount: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Regular,
    Clear,
    Control,
    Slider,
}

fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

/// A number that follows the tint in two straight lines: at 0, at 0.5 and at 1.
fn tinting(clear: f64, standard: f64, tinted: f64, tint: f64) -> f64 {
    let end = if tint < 0.5 { clear } else { tinted };
    lerp(standard, end, (2.0 * tint - 1.0).abs())
}

/// The rows of a 3x4 matrix, for unpremultiplied RGB and one: Rec. 709 luma mapped so that
/// white is `white` and black is `black`, chroma scaled by `saturation`, then `fill`, a grey
/// and its opacity, over that.
fn transfer(white: f64, black: f64, saturation: f64, fill: (f64, f64)) -> [[f64; 4]; 3] {
    const LUMA: [f64; 3] = [0.2126, 0.7152, 0.0722];
    let keep = 1.0 - fill.1;
    std::array::from_fn(|row| {
        std::array::from_fn(|column| {
            if column == 3 {
                keep * black + fill.0 * fill.1
            } else {
                let own = if row == column { saturation } else { 0.0 };
                keep * (own + LUMA[column] * (white - black - saturation))
            }
        })
    })
}

impl Material {
    /// `regular|clear|control|slider [light|dark] [<amount>]`.
    pub(crate) fn parse(value: &str) -> Option<Self> {
        let mut words = value.split_whitespace();
        let kind = match words.next()? {
            "regular" => Kind::Regular,
            "clear" => Kind::Clear,
            "control" => Kind::Control,
            "slider" => Kind::Slider,
            _ => return None,
        };
        let mut material = Self {
            kind,
            dark: false,
            amount: match kind {
                Kind::Regular | Kind::Clear => 0.5,
                Kind::Control | Kind::Slider => 1.0,
            },
        };
        for word in words {
            match word {
                "light" => material.dark = false,
                "dark" => material.dark = true,
                _ => material.amount = word.parse::<f64>().ok()?.clamp(0.0, 1.0),
            }
        }
        Some(material)
    }

    /// The standard deviation, in CSS pixels, of the blur the material mixes into what it
    /// shows, which the renderer makes before the glass: `None` for one with no such blur.
    pub(crate) fn frost(&self) -> Option<f64> {
        match self.kind {
            Kind::Regular => Some(16.0),
            Kind::Clear if self.amount > 0.5 => Some(16.0),
            _ => None,
        }
    }

    /// How far the shadow reaches past the glass, in CSS pixels.
    pub(crate) fn spill(&self, short: f64) -> f64 {
        match self.kind {
            Kind::Regular => 2.0 * lerp(4.0, 24.0, large(short)) + 8.0,
            // The hairline round the glass, and a lens's ring.
            Kind::Clear => 3.0,
            Kind::Control | Kind::Slider => 3.0 * 3.0 + 8.0,
        }
    }

    /// Everything the shader needs for glass whose shorter side is `short` CSS pixels, at
    /// `scale` device pixels to each: lengths in device pixels. In the order the table on
    /// vello_gpu's `Material` gives.
    pub(crate) fn values(&self, short: f64, scale: f64) -> [f32; VALUES] {
        let recipe = match self.kind {
            Kind::Regular => self.regular(short, scale),
            Kind::Clear => self.clear(short, scale),
            Kind::Control | Kind::Slider => self.lens(short),
        };
        recipe.values(short, scale, self.frost().is_some())
    }

    /// Smaller than 64 points and larger than 160 are two materials, mixed between.
    fn regular(&self, m: f64, scale: f64) -> Recipe {
        let (dark, tint) = (self.dark, self.amount);
        let t = large(m);
        let either = |light: f64, night: f64| if dark { night } else { light };
        let frost = tinting(0.675, 0.9, 0.9, tint);
        let bleed_opacity = either(0.5, 0.8) * t;
        Recipe {
            inner: ((m / 2.0).min(60.0), (m / 4.0).min(20.0)),
            outer: ((m / 4.0).max(16.0), (m / 5.0).max(16.0)),
            outer_opacity: 0.6,
            blur: 5.0,
            blur_middle: 0.8 * t,
            blur_edge: 0.4 * t,
            fill_darken: either(0.0, frost),
            fill_lighten: either(frost, 0.0),
            fill: tint,
            face: transfer(
                either(1.03, 1.125),
                either(0.4, 0.125),
                either(1.2, 1.3),
                (
                    either(1.0, tinting(0.125, 0.0, 0.125, tint)),
                    either(tinting(0.0, 0.2, 0.5, tint), tinting(0.0, 0.0, 0.5, tint)),
                ),
            ),
            most_luma: either(
                0.94,
                lerp(
                    0.6,
                    tinting(0.45, 0.35, 0.35, tint),
                    ((m - 64.0) / 40.0).clamp(0.0, 1.0),
                ),
            ),
            beneath: either(1.0, 0.1),
            bleed: 0.35 * m,
            bleed_opacity,
            bleed_darkens: !dark,
            bleed_face: transfer(
                either(1.0, 0.5),
                either(0.9, 0.125),
                either(1.2, 1.0),
                (0.0, 0.0),
            ),
            ovalization: if bleed_opacity > 0.0 { 0.5 } else { 0.0 },
            ring: (4.0, 5.0, 8.0, 0.06),
            ring_mask: 1.0,
            shadow: (lerp(0.04, either(0.4, 0.6), t), lerp(4.0, 24.0, t), 8.0),
            shadow_alpha: 0.3,
            light_spread: either(106.0, 75.0),
            ..Recipe::pane(scale)
        }
    }

    /// Glass over a picture: little blur, more bend, no shadow.
    fn clear(&self, m: f64, scale: f64) -> Recipe {
        let tint = self.amount;
        Recipe {
            inner: ((0.65 * m).min(60.0), (0.36 * m).min(20.0)),
            outer: (0.2 * m, 0.125 * m),
            blur: tinting(0.0, 0.75, 0.75, tint),
            blur_middle: 1.0,
            blur_edge: 0.5,
            fill: tinting(0.0, 0.0, 1.0, tint),
            face: transfer(1.08, 0.125, 1.06, (0.0, 0.0)),
            beneath: if self.dark { 0.1 } else { 1.0 },
            light_spread: 75.0,
            ..Recipe::pane(scale)
        }
    }

    /// What a switch's knob, a slider's thumb (`slider`) or a bar's choice (`control`) lifts
    /// into: from nothing, by the amount.
    fn lens(&self, m: f64) -> Recipe {
        let up = self.amount;
        let control = self.kind == Kind::Control;
        let either = |control_s: f64, sliders: f64| if control { control_s } else { sliders };
        Recipe {
            inner: (
                (either(0.15, 0.3) * m).min(60.0) * up,
                (either(0.1, 0.18) * m).min(20.0) * up,
            ),
            face: transfer(1.0, either(0.0, 0.1) * up, 1.0, (0.0, 0.0)),
            beneath: if self.dark { 0.1 } else { 1.0 },
            ring: (
                4.0 * up,
                lerp(1.0, 3.0, up),
                8.0 * up,
                either(0.1, if self.dark { 0.4 } else { 0.15 }) * up,
            ),
            ring_mask: 1.0 - up,
            light_amount: lerp(0.4, 0.5, up),
            light_spread: lerp(75.0, 120.0, up),
            light_bias: -0.3,
            light_width: 2.0 * up,
            highlight: up,
            aberration: either(m / 19.0, 0.0) * up,
            aberration_angle: lerp(PI / 2.0, -PI / 12.0, up),
            inner_shadow: (3.0 * up, 7.0 * up, 0.06 * up),
            ..Recipe::default()
        }
    }
}

/// How large a pane is as `regular` counts it: 0 to 64 points, 1 from 160.
fn large(short: f64) -> f64 {
    ((short - 64.0) / 96.0).clamp(0.0, 1.0)
}

/// A resolved material, lengths in CSS pixels.
#[derive(Default)]
struct Recipe {
    /// How far the bevel bends what is under it toward the middle at the very edge, and how far
    /// in it runs.
    inner: (f64, f64),
    /// The same outward: what the last pixel before the edge shows, `outer_opacity` of it.
    outer: (f64, f64),
    outer_opacity: f64,
    /// The blur of what shows through, half its deviation, and how much of it there is in the
    /// middle and near the edge.
    blur: f64,
    blur_middle: f64,
    blur_edge: f64,
    /// The frost: how much of it darkens, lightens, and covers what shows through.
    fill_darken: f64,
    fill_lighten: f64,
    fill: f64,
    face: [[f64; 4]; 3],
    most_luma: f64,
    /// The grey glass stands on where the page has painted nothing.
    beneath: f64,
    /// The color round the glass, spread into it.
    bleed: f64,
    bleed_opacity: f64,
    bleed_darkens: bool,
    bleed_face: [[f64; 4]; 3],
    /// How far the way out turns from the edge's own toward an ellipse's.
    ovalization: f64,
    /// A shadow in a ring: its width, blur, offset down and opacity; and whether only inside.
    ring: (f64, f64, f64, f64),
    ring_mask: f64,
    /// Its opacity, radius and offset down, black at `shadow_alpha`.
    shadow: (f64, f64, f64),
    shadow_alpha: f64,
    /// The hairline outside the edge, strongest at the sides: `light_width` device pixels.
    light_amount: f64,
    light_spread: f64,
    light_bias: f64,
    light_width: f64,
    /// The light inside the edge, at the top and the bottom.
    highlight: f64,
    aberration: f64,
    aberration_angle: f64,
    /// Radius, offset down, opacity.
    inner_shadow: (f64, f64, f64),
}

impl Recipe {
    /// What is the same for every pane.
    fn pane(scale: f64) -> Self {
        let fine = scale > 2.0;
        Self {
            most_luma: 1.0,
            light_amount: 0.4,
            light_bias: if fine { -0.3 } else { -0.25 },
            light_width: if fine { 1.6 } else { 1.0 },
            highlight: 1.0,
            ..Self::default()
        }
    }

    fn values(&self, short: f64, scale: f64, frosted: bool) -> [f32; VALUES] {
        let spread = lerp(80.0, 90.0, ((short - 96.0) / 96.0).clamp(0.0, 1.0)).to_radians();
        let [f0, f1, f2] = self.face;
        let [b0, b1, b2] = self.bleed_face;
        let most_luma = if self.most_luma > 0.0 {
            self.most_luma
        } else {
            1.0
        };
        let s = scale;
        let texels: [[f64; 4]; VALUES / 4] = [
            [
                self.inner.0 * s,
                self.inner.1 * s,
                self.outer.0 * s,
                self.outer.1 * s,
            ],
            [
                self.fill_darken,
                self.fill_lighten,
                self.fill,
                self.outer_opacity,
            ],
            // A blur's deviation is twice what the recipe calls its radius.
            [
                2.0 * self.blur * s,
                self.blur_middle,
                self.blur_edge,
                short / 2.0 * s,
            ],
            f0,
            f1,
            f2,
            [
                most_luma,
                s,
                self.light_bias,
                self.light_spread.to_radians().cos(),
            ],
            [
                self.bleed * s,
                self.bleed_opacity,
                f64::from(u8::from(self.bleed_darkens)),
                self.beneath,
            ],
            b0,
            b1,
            b2,
            [
                self.ring.0 * s,
                self.ring.1 * s,
                self.ring.2 * s,
                self.ring.3,
            ],
            [
                self.ring_mask,
                self.shadow.0 * self.shadow_alpha,
                self.shadow.1 * s,
                self.shadow.2 * s,
            ],
            [
                self.highlight,
                spread.cos(),
                (0.65 * spread).cos(),
                self.ovalization,
            ],
            [
                self.aberration * s,
                self.aberration_angle.cos(),
                self.aberration_angle.sin(),
                14.0 * s,
            ],
            [
                self.inner_shadow.0 * s,
                self.inner_shadow.1 * s,
                self.inner_shadow.2,
                self.light_width,
            ],
            [
                self.light_amount,
                if frosted { 1.0 } else { 0.0 },
                self.bleed.min(40.0) * s,
                0.0,
            ],
            [0.0; 4],
        ];
        let mut values = [0.0; VALUES];
        for (value, from) in values.iter_mut().zip(texels.iter().flatten()) {
            *value = *from as f32;
        }
        values
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_material_is_read_from_its_words() {
        let read = |value| Material::parse(value);
        assert_eq!(read("regular"), read("regular light 0.5"));
        assert_eq!(read("control dark 0.25").unwrap().amount, 0.25);
        assert!(read("control dark").unwrap().dark);
        assert_eq!(read("16px 9px 1 0.06"), None);
        assert_eq!(read("regular brown"), None);
    }

    /// White stays near white by day and a black page is lifted to a grey, as the recipe says.
    #[test]
    fn a_light_pane_lifts_black_and_keeps_white() {
        let m = transfer(1.03, 0.4, 1.2, (1.0, 0.2));
        for row in m {
            assert!((row[0] + row[1] + row[2] + row[3] - (1.03 * 0.8 + 0.2)).abs() < 1e-9);
            assert!((row[3] - (0.4 * 0.8 + 0.2)).abs() < 1e-9);
        }
    }

    /// A lens not lifted at all changes nothing of what is under it.
    #[test]
    fn a_lens_at_rest_is_not_there() {
        let v = Material::parse("control light 0")
            .unwrap()
            .values(72.0, 2.0);
        assert_eq!(&v[0..4], &[0.0; 4]);
        for (row, at) in [12, 16, 20].into_iter().enumerate() {
            for column in 0..4 {
                let want = if row == column { 1.0 } else { 0.0 };
                assert!((v[at + column] - want).abs() < 1e-6);
            }
        }
        assert_eq!((v[47], v[52], v[56], v[62]), (0.0, 0.0, 0.0, 0.0));
    }
}
