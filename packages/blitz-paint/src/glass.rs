//! Glass: panes an element's backdrop is seen through, as Blitz's own custom properties ask
//! for them.
//!
//! ```css
//! .pane {
//!   backdrop-filter: blur(2px) saturate(1.4);
//!   --blitz-glass: 16px 7px 0.9 0.06; /* refraction, bezel, highlight, dispersion */
//! }
//! ```
//!
//! The element's border box is a pane of glass, flat but for a bevel `bezel` wide inside its
//! edge. The bevel bends what is under the pane toward its middle, by up to `refraction` at
//! the edge, and its rim catches a light `highlight` bright, from 0 to 1 (0.6 if left out).
//! `dispersion`, 0 if left out, is how far red and blue part from green there, as a share of
//! the bend. A renderer that draws no glass draws the backdrop filter without it.
//!
//! Three more, each 0 if left out, are what is round the glass and its edge:
//! `<rim>`, a length, has the outermost pixels show what lies that far outside the pane;
//! `<bleed>`, a length, spreads the color round the pane into it that far; and `<shade>`, from
//! 0 to 1, darkens a hairline at the very edge, so that clear glass shows on a pale page.
//!
//! ```css
//! .group { --blitz-glass-group: 12px; }
//! .group > .pane { /* as above, with a background and a box-shadow */ }
//! ```
//!
//! An element with `--blitz-glass-group` makes one body of glass of its children: their
//! border boxes, wherever they are laid out and transformed to, joined where they come
//! within the given length of each other, as drops of water join: a neck grows between two
//! that near, and they are one outline once they touch. The glass is the first
//! child's: its `--blitz-glass`, its `backdrop-filter` and the widest of its outset box
//! shadows as the shadow under the whole body. Each child's background color is the tint of
//! its own part of the body, one running into the next where they join, so a pane lit while
//! it is pressed is lit alone. The children then draw no box of their own (no background,
//! border, shadow or backdrop), only what is in them. A renderer that draws no glass draws each child as it is styled, so the
//! same stylesheet gives separate panes there. At most [`MAX_PANES`] children are joined.
//!
//! Custom properties are inherited, so one a parent holds the same is taken as inherited,
//! not set: a pane's children are not panes, and a group's children are not groups.
//!
//! anyrender has no effect for glass, and its filter types are published, so glass travels
//! to the renderer as the last step of the backdrop filter in a primitive that cannot be
//! mistaken for itself: a convolution of no columns and no rows, whose values are the glass
//! ([`Glass::effect`]). anyrender_vello_gpu's `backdrop_lens` reads it back.

use anyrender::filters::convolution::ConvolutionKernel;
use anyrender::filters::{EdgeMode, FilterEffect};
use kurbo::{Rect, Vec2};
use style::Atom;
use style::properties::ComputedValues;

/// How many panes one group joins.
pub(crate) const MAX_PANES: usize = 16;

/// The value of a custom property, `--name`, if the element has one.
pub(crate) fn custom_property(styles: &ComputedValues, name: &str) -> Option<String> {
    let value = styles
        .custom_properties()
        .get_for_cssom(&Atom::from(name))?
        .to_variable_value();
    Some(value.css.trim().to_owned())
}

/// The first length of a custom property's value, in CSS pixels.
pub(crate) fn length(value: &str) -> Option<f64> {
    let first = value.split_whitespace().next()?;
    first.strip_suffix("px").unwrap_or(first).parse().ok()
}

/// `--blitz-glass`, in device pixels.
pub(crate) struct Glass {
    refraction: f64,
    bezel: f64,
    highlight: f64,
    dispersion: f64,
    rim: f64,
    bleed: f64,
    shade: f64,
}

/// One pane: a rounded rectangle in the coordinates of the layer the glass is pushed with,
/// and its tint over what shows through it, premultiplied. Only glass that melds draws the
/// tint: a pane alone draws its own background.
pub(crate) struct Pane {
    pub(crate) rect: Rect,
    pub(crate) radius: f64,
    pub(crate) tint: [f32; 4],
}

/// What joins a group's panes into one body, in device pixels; colors premultiplied.
pub(crate) struct Meld {
    pub(crate) smooth: f64,
    pub(crate) shadow_offset: Vec2,
    pub(crate) shadow_blur: f64,
    pub(crate) shadow: [f32; 4],
}

impl Glass {
    /// `<refraction> <bezel> [<highlight> [<dispersion> [<rim> [<bleed> [<shade>]]]]]`,
    /// lengths scaled to device pixels.
    pub(crate) fn parse(value: &str, scale: f64) -> Option<Self> {
        let numbers: Vec<f64> = value
            .split_whitespace()
            .map_while(|part| part.strip_suffix("px").unwrap_or(part).parse().ok())
            .collect();
        Some(Self {
            refraction: numbers.first()? * scale,
            bezel: numbers.get(1)? * scale,
            highlight: numbers.get(2).copied().unwrap_or(0.6),
            dispersion: numbers.get(3).copied().unwrap_or(0.0),
            rim: numbers.get(4).map_or(0.0, |rim| rim * scale),
            bleed: numbers.get(5).map_or(0.0, |bleed| bleed * scale),
            shade: numbers.get(6).copied().unwrap_or(0.0),
        })
    }

    /// The glass as a filter step: a convolution of no columns and no rows, whose values are
    ///
    /// ```text
    /// refraction bezel highlight dispersion rim bleed shade
    /// melds(0|1) smooth  shadow(dx dy blur  r g b a)
    /// then for each pane: x0 y0 x1 y1 radius  tint(r g b a)
    /// ```
    ///
    /// Keep in step with `backdrop_lens` in anyrender_vello_gpu.
    pub(crate) fn effect<I>(&self, panes: &[Pane], meld: Option<&Meld>) -> FilterEffect<I> {
        let mut values = vec![
            self.refraction as f32,
            self.bezel as f32,
            self.highlight as f32,
            self.dispersion as f32,
            self.rim as f32,
            self.bleed as f32,
            self.shade as f32,
        ];
        match meld {
            Some(meld) => {
                values.extend([1.0, meld.smooth as f32]);
                values.extend([
                    meld.shadow_offset.x as f32,
                    meld.shadow_offset.y as f32,
                    meld.shadow_blur as f32,
                ]);
                values.extend(meld.shadow);
            }
            None => values.extend([0.0; 9]),
        }
        for pane in panes.iter().take(MAX_PANES) {
            values.extend([
                pane.rect.x0 as f32,
                pane.rect.y0 as f32,
                pane.rect.x1 as f32,
                pane.rect.y1 as f32,
                pane.radius as f32,
            ]);
            values.extend(pane.tint);
        }
        FilterEffect::ConvolveMatrix(ConvolutionKernel {
            columns: 0,
            rows: 0,
            values,
            target_x: 0,
            target_y: 0,
            edge_mode: EdgeMode::None,
            divisor: 0.0,
            bias: 0.0,
            preserve_alpha: false,
        })
    }
}
