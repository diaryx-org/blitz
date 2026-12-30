// Copyright 2026 the Vello Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! GPU filter encoding and executable pass planning.

use crate::copy::GpuCopyInstance;
use crate::schedule::round::{FilterOp, Seen};
use crate::util::pack_u16_pair;
use alloc::vec::Vec;
use bytemuck::{Pod, Zeroable};
use vello_common::filter::drop_shadow::DropShadow;
use vello_common::filter::flood::Flood;
use vello_common::filter::gaussian_blur::{
    DecimationAxes, DecimationSizer, GaussianBlur, MAX_KERNEL_SIZE, decimation_levels,
};
use vello_common::filter::offset::Offset;
use vello_common::filter::{FilterData, PreparedFilter};
use vello_common::filter_effects::EdgeMode;
use vello_common::filter_effects::{Filter, FilterPrimitive};
use vello_common::geometry::{RectU16, SizeU16};
use vello_common::util::RetainVec;

/// How much transparent padding to reserve for filter layers within the image. Needed so
/// that the various shader programs can assume transparent pixels on the outside, making
/// the code significantly easier since we don't need to special-case border pixels. Since we
/// do use checked accesses for the offset filter, the bottleneck is formed by the gaussian blur
/// convolution.
///
/// Keep this in sync with `FILTER_ATLAS_PADDING` in `filter.wesl`!
#[expect(clippy::cast_possible_truncation, reason = "safe in this case")]
pub(crate) const FILTER_ATLAS_PADDING: u16 = MAX_KERNEL_SIZE as u16 / 2;

// Note: Keep these variables and struct layouts in sync with `filter.wesl`!

// Since we store in RGBA32 texture.
const BYTES_PER_TEXEL: usize = 16;
const FILTER_SIZE_BYTES: usize = 64;
const FILTER_SIZE_U32: usize = FILTER_SIZE_BYTES / 4;
const COMPOSITE_ORIGINAL_SHIFT: u32 = 13;
const COMPOSITE_ORIGINAL_MASK: u32 = 1 << COMPOSITE_ORIGINAL_SHIFT;
/// PATCH(diaryx): set in the header when a color matrix follows the filter's own record.
/// Bit 20, the first the blur parameters leave free.
const HAS_COLOR_MATRIX_MASK: u32 = 1 << 20;
/// PATCH(diaryx): the texel, counted from a filter's own record, where its color matrix begins.
///
/// Keep this in sync with `COLOR_MATRIX_TEXEL` in `filter.wesl`!
const COLOR_MATRIX_TEXEL: u32 = 4;
/// PATCH(diaryx): set in the header when a lens follows the filter's own record and its color
/// matrix, if it has one.
const HAS_LENS_MASK: u32 = 1 << 21;
/// PATCH(diaryx): set beside [`HAS_LENS_MASK`] when the lens is a [`Material`], which has a
/// pass of its own.
const HAS_GLASS_MASK: u32 = 1 << 22;

const _: () = assert!(
    COLOR_MATRIX_TEXEL as usize * BYTES_PER_TEXEL == FILTER_SIZE_BYTES,
    "the color matrix must start right after the filter's own record"
);
const _: () = assert!(
    size_of::<GpuColorMatrix>() == 2 * FILTER_SIZE_BYTES,
    "a color matrix takes two filter records"
);
const _: () = assert!(
    pack_header_with_gaussian_params(31, 3, 15, 3, 15, 3)
        & (COMPOSITE_ORIGINAL_MASK | HAS_COLOR_MATRIX_MASK | HAS_LENS_MASK | HAS_GLASS_MASK)
        == 0,
    "Gaussian filter parameters overlap the has_color_matrix, has_lens or has_glass bit"
);

const _: () = assert!(
    size_of::<GpuFilterData>() == FILTER_SIZE_BYTES,
    "memory size of filters need to match"
);
const _: () = assert!(
    size_of::<GpuOffset>() == FILTER_SIZE_BYTES,
    "memory size of filters need to match"
);
const _: () = assert!(
    size_of::<GpuFlood>() == FILTER_SIZE_BYTES,
    "memory size of filters need to match"
);
const _: () = assert!(
    size_of::<GpuDropShadow>() == FILTER_SIZE_BYTES,
    "memory size of filters need to match"
);
const _: () = assert!(
    size_of::<GpuGaussianBlur>() == FILTER_SIZE_BYTES,
    "memory size of filters need to match"
);

pub(crate) mod filter_type {
    pub(crate) const OFFSET: u32 = 0;
    pub(crate) const FLOOD: u32 = 1;
    pub(crate) const GAUSSIAN_BLUR: u32 = 2;
    pub(crate) const DROP_SHADOW: u32 = 3;
    /// PATCH(diaryx): no filter of its own, only a color matrix.
    pub(crate) const COLOR_MATRIX: u32 = 4;
}

pub(crate) mod edge_mode {
    pub(crate) const DUPLICATE: u32 = 0;
    pub(crate) const WRAP: u32 = 1;
    pub(crate) const MIRROR: u32 = 2;
    pub(crate) const NONE: u32 = 3;
}

pub(crate) mod pass_kind {
    pub(crate) const COPY: u32 = 0;
    pub(crate) const FLOOD: u32 = 1;
    pub(crate) const OFFSET: u32 = 2;
    pub(crate) const DOWNSCALE: u32 = 3;
    pub(crate) const BLUR_H: u32 = 4;
    pub(crate) const BLUR_V: u32 = 5;
    pub(crate) const UPSCALE: u32 = 6;
    pub(crate) const COMPOSITE_DROP_SHADOW: u32 = 7;
    pub(crate) const COLORIZE: u32 = 8;
    pub(crate) const DOWNSCALE_X: u32 = 9;
    pub(crate) const DOWNSCALE_Y: u32 = 10;
    pub(crate) const UPSCALE_X: u32 = 11;
    pub(crate) const UPSCALE_Y: u32 = 12;
    /// PATCH(diaryx): apply the filter's color matrix.
    pub(crate) const COLOR_MATRIX: u32 = 13;
    /// PATCH(diaryx): refract the source through the filter's lens.
    pub(crate) const LENS: u32 = 14;
    /// PATCH(diaryx): draw the filter's lens as a material of glass over the source.
    pub(crate) const GLASS: u32 = 15;
    /// PATCH(diaryx): downscale both axes twice, for the frost of glass.
    pub(crate) const QUARTER: u32 = 16;
}

pub(crate) fn edge_mode_to_gpu(mode: EdgeMode) -> u32 {
    match mode {
        EdgeMode::Duplicate => edge_mode::DUPLICATE,
        EdgeMode::Wrap => edge_mode::WRAP,
        EdgeMode::Mirror => edge_mode::MIRROR,
        EdgeMode::None => edge_mode::NONE,
    }
}

fn pack_header(filter_type: u32) -> u32 {
    debug_assert!(filter_type <= 31, "filter_type must fit in 5 bits");

    filter_type
}

/// Packs the header of a filter that blurs, with the decimation count and the number
/// of linear taps of each axis.
const fn pack_header_with_gaussian_params(
    filter_type: u32,
    edge_mode: u32,
    n_decimations_x: u32,
    n_linear_taps_x: u32,
    n_decimations_y: u32,
    n_linear_taps_y: u32,
) -> u32 {
    debug_assert!(filter_type <= 31, "filter_type must fit in 5 bits");
    debug_assert!(edge_mode <= 3, "edge_mode must fit in 2 bits");
    debug_assert!(n_decimations_x <= 15, "n_decimations_x must fit in 4 bits");
    debug_assert!(n_linear_taps_x <= 3, "n_linear_taps_x must fit in 2 bits");
    debug_assert!(n_decimations_y <= 15, "n_decimations_y must fit in 4 bits");
    debug_assert!(n_linear_taps_y <= 3, "n_linear_taps_y must fit in 2 bits");

    filter_type
        | (edge_mode << 5)
        | (n_decimations_x << 7)
        | (n_linear_taps_x << 11)
        | (n_decimations_y << 14)
        | (n_linear_taps_y << 18)
}

const _: () = assert!(
    pack_header_with_gaussian_params(31, 3, 15, 3, 15, 3) & COMPOSITE_ORIGINAL_MASK == 0,
    "Gaussian filter parameters overlap the composite_original bit"
);

// To a large degree, the vello_gpu implementation of gaussian blur follows the one in vello_cpu.
// However, we apply a specific optimization, where instead of averaging and weighting each sample
// one after the other, we use linear sampling to sample two pixels at once, and adjust the
// weights accordingly so the gaussian blur filter is still valid. See
// https://www.rastergrid.com/blog/2010/09/efficient-gaussian-blur-with-linear-sampling/
// for more information.

/// Maximum number of linear-sampling tap pairs per side.
const MAX_TAPS_PER_SIDE: usize = (MAX_KERNEL_SIZE / 2).div_ceil(2);

/// A linear-sampling kernel derived from a discrete Gaussian kernel.
struct LinearKernel {
    /// Weight of the center tap.
    center_weight: f32,
    // Note that we only need to store one side since they are symmetrical.
    /// Merged weights for each tap pair. Only the first `n_taps` entries are valid.
    weights: [f32; MAX_TAPS_PER_SIDE],
    /// The fractional offsets for each tap pair for linear sampling. Only the first `n_taps` entries are valid.
    offsets: [f32; MAX_TAPS_PER_SIDE],
    /// The actual number of taps per side.
    n_taps: u8,
}

impl LinearKernel {
    fn new(kernel: &[f32; MAX_KERNEL_SIZE], kernel_size: u8) -> Self {
        let kernel_size = kernel_size as usize;
        let radius = kernel_size / 2;
        let center_weight = kernel[radius];

        let mut weights = [0.0_f32; MAX_TAPS_PER_SIDE];
        let mut offsets = [0.0_f32; MAX_TAPS_PER_SIDE];
        let mut n_taps = 0_u8;

        // The kernel is symmetric, so we can only process the positive side.
        let positive_side = &kernel[radius + 1..kernel_size];
        let (pairs, remainder) = positive_side.as_chunks::<2>();

        // Merge each consecutive pair into a single bilinear tap. See the
        // formulas on the website linked above.
        for (k, &[w1, w2]) in pairs.iter().enumerate() {
            let merged_weight = w1 + w2;
            let offset1 = (2 * k + 1) as f32;
            let merged_offset = if merged_weight > 0.0 {
                (w1 * offset1 + w2 * (offset1 + 1.0)) / merged_weight
            } else {
                offset1
            };
            weights[n_taps as usize] = merged_weight;
            offsets[n_taps as usize] = merged_offset;
            n_taps += 1;
        }

        // If there is a leftover tap, we sample with no fractional offset so that just
        // that single pixel is sampled fully.
        if let [leftover] = remainder {
            weights[n_taps as usize] = *leftover;
            offsets[n_taps as usize] = radius as f32;
            n_taps += 1;
        }

        Self {
            center_weight,
            weights,
            offsets,
            n_taps,
        }
    }
}

// Currently, we assume that each filter struct has the same size so we can cast them into
// the type-erased type and assume uniform offsets. It might be worth exploring variable offsets
// (as is done for encoded paints) in the future, but it doesn't seem to be worth it for filters
// specifically since it's uncommon to have more than a few dozen filters in a single scene.

#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, Zeroable, Pod)]
pub(crate) struct GpuOffset {
    pub header: u32,
    pub dx: f32,
    pub dy: f32,
    pub _padding: [u32; 13],
}

impl From<&Offset> for GpuOffset {
    fn from(offset: &Offset) -> Self {
        Self {
            header: pack_header(filter_type::OFFSET),
            dx: offset.dx,
            dy: offset.dy,
            _padding: [0; 13],
        }
    }
}

#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, Zeroable, Pod)]
pub(crate) struct GpuFlood {
    pub header: u32,
    pub color: u32,
    pub _padding: [u32; 14],
}

impl From<&Flood> for GpuFlood {
    fn from(flood: &Flood) -> Self {
        Self {
            header: pack_header(filter_type::FLOOD),
            color: flood.color.premultiply().to_rgba8().to_u32(),
            _padding: [0; 14],
        }
    }
}

#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, Zeroable, Pod)]
pub(crate) struct GpuGaussianBlur {
    pub header: u32,
    pub center_weight_x: f32,
    pub linear_weights_x: [f32; MAX_TAPS_PER_SIDE],
    pub linear_offsets_x: [f32; MAX_TAPS_PER_SIDE],
    pub center_weight_y: f32,
    pub linear_weights_y: [f32; MAX_TAPS_PER_SIDE],
    pub linear_offsets_y: [f32; MAX_TAPS_PER_SIDE],
    pub _padding: [u32; 1],
}

impl From<&GaussianBlur> for GpuGaussianBlur {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "n_decimations fits in 4 bits"
    )]
    fn from(blur: &GaussianBlur) -> Self {
        let lk_x = LinearKernel::new(&blur.kernel_x, blur.kernel_size_x);
        let lk_y = LinearKernel::new(&blur.kernel_y, blur.kernel_size_y);

        Self {
            header: pack_header_with_gaussian_params(
                filter_type::GAUSSIAN_BLUR,
                edge_mode_to_gpu(blur.edge_mode),
                // Note that this could be exceeded in theory, but it would have to be a huge
                // standard deviation! If it turns out to be a problem we can reserve additional
                // bits for it in the future.
                blur.n_decimations_x as u32,
                lk_x.n_taps as u32,
                blur.n_decimations_y as u32,
                lk_y.n_taps as u32,
            ),
            center_weight_x: lk_x.center_weight,
            linear_weights_x: lk_x.weights,
            linear_offsets_x: lk_x.offsets,
            center_weight_y: lk_y.center_weight,
            linear_weights_y: lk_y.weights,
            linear_offsets_y: lk_y.offsets,
            _padding: [0; 1],
        }
    }
}

#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, Zeroable, Pod)]
pub(crate) struct GpuDropShadow {
    pub header: u32,
    pub center_weight: f32,
    pub linear_weights: [f32; MAX_TAPS_PER_SIDE],
    pub linear_offsets: [f32; MAX_TAPS_PER_SIDE],
    pub dx: f32,
    pub dy: f32,
    pub color: u32,
    pub _padding: [u32; 5],
}

impl From<&DropShadow> for GpuDropShadow {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "n_decimations fits in 4 bits"
    )]
    fn from(shadow: &DropShadow) -> Self {
        let lk = LinearKernel::new(&shadow.kernel, shadow.kernel_size);
        let composite_original = if shadow.composite_original {
            COMPOSITE_ORIGINAL_MASK
        } else {
            0
        };

        Self {
            // The shadow's blur is uniform, so both axes carry the same parameters.
            header: pack_header_with_gaussian_params(
                filter_type::DROP_SHADOW,
                edge_mode_to_gpu(shadow.edge_mode),
                shadow.n_decimations as u32,
                lk.n_taps as u32,
                shadow.n_decimations as u32,
                lk.n_taps as u32,
            ) | composite_original,
            center_weight: lk.center_weight,
            linear_weights: lk.weights,
            linear_offsets: lk.offsets,
            dx: shadow.dx,
            dy: shadow.dy,
            color: shadow.color.premultiply().to_rgba8().to_u32(),
            _padding: [0; 5],
        }
    }
}

/// PATCH(diaryx): a 4x5 color matrix as five columns, the factors of R, G, B and A and then the
/// offsets, each giving the R, G, B and A outputs. Stored in the two records after a filter's own.
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, Zeroable, Pod)]
pub(crate) struct GpuColorMatrix {
    pub columns: [[f32; 4]; 5],
    pub _padding: [u32; 12],
}

impl GpuColorMatrix {
    /// From a row-major 4x5 matrix, as `feColorMatrix` gives one.
    fn new(matrix: &[f32; 20]) -> Self {
        Self {
            columns: core::array::from_fn(|column| {
                core::array::from_fn(|row| matrix[row * 5 + column])
            }),
            _padding: [0; 12],
        }
    }

    fn records(self) -> [GpuFilterData; 2] {
        bytemuck::cast(self)
    }
}

/// PATCH(diaryx): glass a backdrop is seen through: one or more panes, rounded rectangles
/// whose rim bends what is under them toward their middle, as a convex bevel refracts, and
/// catches a light.
///
/// Lengths are in the units of the layer it is pushed with
/// ([`Scene::push_layer_with_backdrop`](crate::Scene::push_layer_with_backdrop)), whose
/// transform scales them.
#[derive(Debug, Clone, PartialEq)]
pub struct Lens {
    /// The panes: at least one, and no more than [`Lens::MAX_PANES`] are drawn.
    pub panes: Vec<Pane>,
    /// How far in from the edge the bevel runs. Past it the glass is flat and bends nothing.
    pub bezel: f32,
    /// How far the backdrop is displaced at the very edge, where the bevel is steepest.
    pub refraction: f32,
    /// How bright the light on the rim is, from 0 (none) to 1.
    pub highlight: f32,
    /// How far red and blue part from green, as a share of the displacement: 0 for none.
    pub dispersion: f32,
    /// How far outside the glass its outermost pixels see: they hold a line of what the glass
    /// is about to cover. 0 for none.
    pub rim: f32,
    /// How far into the glass the color round it spreads, and how far out that is taken from.
    /// 0 for none.
    pub bleed: f32,
    /// How dark the hairline at the very edge is, from 0 (none) to 1: what tells clear glass
    /// from a page as pale as its light. The light then runs just inside it.
    pub shade: f32,
    /// The panes joined into one body. Without it there is one pane, the layer's clip is
    /// its outline, and the lens only bends what the clip shows.
    pub meld: Option<Meld>,
    /// What the glass is made of, in place of all the above but `panes`, whose tints it does not
    /// draw, and `meld`'s `smooth`. Such a lens draws the glass, its outline and its shadow
    /// itself, as one that melds does.
    pub material: Option<Material>,
}

/// PATCH(diaryx): a material of glass, every number its pass draws with, resolved for the size
/// of the glass by whoever asks for it (blitz-paint's `glass_material.rs`, from iOS 26's as
/// UiUi records it). Lengths are in the units of the layer, as [`Lens`]'s are. In texels:
///
/// ```text
/// 0  bend inward: amount, depth       bend outward: amount, depth
/// 1  frost: darkens  lightens  covers      what shows of the outward bend
/// 2  blur: deviation  in the middle  near the edge  how far in the middle is
/// 3  the face, a 3x4 matrix, in three rows
/// 6  most luminance   one CSS pixel   the hairline's bias   the cosine of its spread
/// 7  bleed: reach  opacity  by luminance(0|1)      the grey under a clear backdrop
/// 8  the bleed's face, in three rows
/// 11 ring: width  blur  offset down  opacity
/// 12 how far the ring keeps inside    shadow: opacity  radius  offset down
/// 13 light: opacity   the cosines of its spread and its glow's       ovalization
/// 14 aberration: amount  cosine and sine of its way     how far in it runs
/// 15 shadow inside: radius  offset down  opacity    the hairline's width
/// 16 the hairline's amount      frosted(0|1)      the bleed's blur
/// 17 (the panes, and how near they join: the lens's own)
/// ```
///
/// Where it is frosted the backdrop filter before it is that frost, a blur, and the pass reads
/// the backdrop as it was besides.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Material(pub [f32; Self::LEN]);

impl Material {
    /// How many numbers a material is.
    pub const LEN: usize = 72;

    /// Which of them are lengths.
    const LENGTHS: [usize; 18] = [
        0, 1, 2, 3, 8, 11, 25, 28, 44, 45, 46, 50, 51, 56, 59, 60, 61, 66,
    ];

    fn scaled(mut self, scale: f32) -> Self {
        for at in Self::LENGTHS {
            self.0[at] *= scale;
        }
        self
    }
}

/// PATCH(diaryx): one pane of a [`Lens`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pane {
    /// The pane.
    pub rect: vello_common::kurbo::Rect,
    /// The radius of its corners.
    pub radius: f32,
    /// The pane's own color over what shows through it, premultiplied. Drawn by a lens
    /// that melds, where one pane's tint runs into the next's as their shapes do.
    pub tint: [f32; 4],
}

/// PATCH(diaryx): what makes one body of a [`Lens`]'s panes.
///
/// The body is the panes' union, smoothed: where two come within `smooth` of each other a
/// neck grows between them, as between two drops, and the bevel and its light run round the
/// whole. The lens then draws the body itself rather than leaving its outline to the layer's
/// clip, which need only contain it: the backdrop outside the body is left as it was, but
/// for the shadow the body casts.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Meld {
    /// How near two panes join.
    pub smooth: f32,
    /// Where the body's shadow falls from it.
    pub shadow_offset: (f32, f32),
    /// How far the shadow fades out.
    pub shadow_blur: f32,
    /// The shadow's color, premultiplied; transparent for none.
    pub shadow: [f32; 4],
}

impl Lens {
    /// How many panes one lens draws.
    pub const MAX_PANES: usize = 16;

    /// How far outside its panes the lens reads the backdrop, in whole pixels.
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a reach in pixels, saturated"
    )]
    pub(crate) fn reach(&self) -> u16 {
        if let Some(Material(m)) = &self.material {
            // What the bleed and the last of the edge are taken from, no further than is worth
            // reading: past it they read the edge of what was.
            return m[2].max(m[28] + m[66]).clamp(0.0, 64.0 * m[25]).ceil() as u16;
        }
        self.rim.max(self.bleed).max(0.0).ceil() as u16
    }

    /// How far outside its panes a material reads the backdrop as it was before it was blurred, in
    /// whole pixels: as far as its edge bends outward and parts colors, and the taps there spread
    /// (`glass_blurred` in filter.wesl takes them up to 1.8 times a blur of 6 CSS pixels away).
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a reach in pixels, saturated"
    )]
    pub(crate) fn sharp_reach(&self) -> u16 {
        self.material.as_ref().map_or(0, |Material(m)| {
            (m[2].abs() + m[56].abs() + 11.0 * m[25]).ceil() as u16 + 1
        })
    }

    /// The lens as it lies in the scene, under `transform`.
    pub(crate) fn transformed(&self, transform: &vello_common::kurbo::Affine) -> Self {
        #[expect(clippy::cast_possible_truncation, reason = "a scale factor")]
        let scale = transform.determinant().abs().sqrt() as f32;
        let offset = |(x, y): (f32, f32)| {
            let moved = *transform * vello_common::kurbo::Point::new(f64::from(x), f64::from(y))
                - *transform * vello_common::kurbo::Point::ORIGIN;
            #[expect(clippy::cast_possible_truncation, reason = "an offset in pixels")]
            (moved.x as f32, moved.y as f32)
        };
        Self {
            panes: self
                .panes
                .iter()
                .map(|pane| Pane {
                    rect: transform.transform_rect_bbox(pane.rect),
                    radius: pane.radius * scale,
                    tint: pane.tint,
                })
                .collect(),
            bezel: self.bezel * scale,
            refraction: self.refraction * scale,
            highlight: self.highlight,
            dispersion: self.dispersion,
            rim: self.rim * scale,
            bleed: self.bleed * scale,
            shade: self.shade,
            meld: self.meld.map(|meld| Meld {
                smooth: meld.smooth * scale,
                shadow_offset: offset(meld.shadow_offset),
                shadow_blur: meld.shadow_blur * scale,
                ..meld
            }),
            material: self.material.map(|material| material.scaled(scale)),
        }
    }
}

/// PATCH(diaryx): a [`Lens`] as the filter pass reads it, in the records after a filter's own
/// and its color matrix, its panes relative to the filtered region's origin. In texels of
/// four floats:
///
/// ```text
/// 0  bezel       refraction  highlight  dispersion
/// 1  smooth      panes       shadow dx  shadow dy
/// 2  rim         bleed       shade
/// 3  shadow color
/// 4  shadow blur melds(0|1)
/// 8  the first pane: x0 y0 x1 y1
/// 9  its radius
/// 10 its tint
/// 11 the second pane, and so on
/// ```
///
/// A lens with a [`Material`] is that table and then its panes, each a rectangle and a radius.
///
/// Keep in sync with `apply_lens` and `apply_glass` in `filter.wesl`!
#[derive(Debug, Clone)]
pub(crate) struct GpuLens {
    records: Vec<GpuFilterData>,
    is_material: bool,
}

impl GpuLens {
    /// The texel, counted from the lens's first, of its first pane.
    const PANES_TEXEL: usize = 8;

    /// `lens`, in scene coordinates, for a filtered region whose origin is at `origin` there.
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        reason = "scene coordinates and a count of panes fit"
    )]
    pub(crate) fn new(lens: &Lens, origin: (u16, u16)) -> Self {
        let (ox, oy) = (f64::from(origin.0), f64::from(origin.1));
        let panes = &lens.panes[..lens.panes.len().min(Lens::MAX_PANES)];
        let meld = lens.meld.unwrap_or(Meld {
            smooth: 0.0,
            shadow_offset: (0.0, 0.0),
            shadow_blur: 0.0,
            shadow: [0.0; 4],
        });
        let rect = |pane: &Pane| {
            [
                (pane.rect.x0 - ox) as f32,
                (pane.rect.y0 - oy) as f32,
                (pane.rect.x1 - ox) as f32,
                (pane.rect.y1 - oy) as f32,
            ]
        };
        if let Some(Material(values)) = &lens.material {
            let mut texels: Vec<[f32; 4]> = values.as_chunks::<4>().0.to_vec();
            if let Some(body) = texels.last_mut() {
                *body = [panes.len() as f32, meld.smooth, 0.0, 0.0];
            }
            for pane in panes {
                texels.push(rect(pane));
                texels.push([pane.radius, 0.0, 0.0, 0.0]);
            }
            return Self {
                records: Self::records(texels),
                is_material: true,
            };
        }
        let melds = if lens.meld.is_some() { 1.0 } else { 0.0 };
        let mut texels: Vec<[f32; 4]> = alloc::vec![
            [lens.bezel, lens.refraction, lens.highlight, lens.dispersion],
            [
                meld.smooth,
                panes.len() as f32,
                meld.shadow_offset.0,
                meld.shadow_offset.1,
            ],
            [lens.rim, lens.bleed, lens.shade, 0.0],
            meld.shadow,
            [meld.shadow_blur, melds, 0.0, 0.0],
        ];
        texels.resize(Self::PANES_TEXEL, [0.0; 4]);
        for pane in panes {
            texels.push(rect(pane));
            texels.push([pane.radius, 0.0, 0.0, 0.0]);
            texels.push(pane.tint);
        }
        Self {
            records: Self::records(texels),
            is_material: false,
        }
    }

    /// `texels` in whole records.
    fn records(mut texels: Vec<[f32; 4]>) -> Vec<GpuFilterData> {
        let per_record = FILTER_SIZE_BYTES / BYTES_PER_TEXEL;
        texels.resize(texels.len().next_multiple_of(per_record), [0.0; 4]);
        texels
            .chunks_exact(per_record)
            .map(|record| {
                let record: [[f32; 4]; FILTER_SIZE_BYTES / BYTES_PER_TEXEL] =
                    record.try_into().unwrap();
                bytemuck::cast(record)
            })
            .collect()
    }
}

/// PATCH(diaryx): the matrix that applies `first`, then `second`, both row-major 4x5. The
/// clamp between them that `feColorMatrix` would apply is skipped.
fn compose_color_matrices(first: &[f32; 20], second: &[f32; 20]) -> [f32; 20] {
    core::array::from_fn(|index| {
        let (row, column) = (index / 5, index % 5);
        let mut value: f32 = (0..4)
            .map(|k| second[row * 5 + k] * first[k * 5 + column])
            .sum();
        if column == 4 {
            value += second[row * 5 + 4];
        }
        value
    })
}

#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, Zeroable, Pod)]
pub(crate) struct GpuFilterData {
    data: [u32; FILTER_SIZE_U32],
}

impl GpuFilterData {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "filter size is a small constant"
    )]
    pub(crate) const SIZE_TEXELS: u32 = size_of::<Self>().div_ceil(BYTES_PER_TEXEL) as u32;

    pub(crate) fn filter_type(&self) -> u32 {
        self.data[0] & 0x1F
    }

    /// Returns the number of decimation levels along the x-axis encoded in the header.
    pub(crate) fn n_decimations_x(&self) -> usize {
        ((self.data[0] >> 7) & 0xF) as usize
    }

    /// Returns the number of decimation levels along the y-axis encoded in the header.
    pub(crate) fn n_decimations_y(&self) -> usize {
        ((self.data[0] >> 14) & 0xF) as usize
    }

    /// Whether the x-axis kernel has taps besides its center, i.e. blurs at all.
    fn blurs_x(&self) -> bool {
        (self.data[0] >> 11) & 0x3 != 0
    }

    /// Whether the y-axis kernel has taps besides its center, i.e. blurs at all.
    fn blurs_y(&self) -> bool {
        (self.data[0] >> 18) & 0x3 != 0
    }

    pub(crate) fn composite_original(&self) -> bool {
        self.data[0] & COMPOSITE_ORIGINAL_MASK != 0
    }

    /// PATCH(diaryx): whether a color matrix follows the filter's own record.
    pub(crate) fn has_color_matrix(&self) -> bool {
        self.data[0] & HAS_COLOR_MATRIX_MASK != 0
    }

    /// PATCH(diaryx): whether a lens follows the filter's own record and its color matrix.
    pub(crate) fn has_lens(&self) -> bool {
        self.data[0] & HAS_LENS_MASK != 0
    }

    /// PATCH(diaryx): whether that lens is a material of glass.
    pub(crate) fn has_glass(&self) -> bool {
        self.data[0] & HAS_GLASS_MASK != 0
    }

    pub(crate) fn needs_copy_pass(&self) -> bool {
        // For drop shadows, we need to retain the original rendered layer because in the end
        // we need to composite it _on top_ of the actual shadow.
        (self.filter_type() == filter_type::DROP_SHADOW && self.composite_original())
            // PATCH(diaryx): frosted glass shows the backdrop as it was, too.
            || (self.has_glass() && self.filter_type() == filter_type::GAUSSIAN_BLUR)
    }
}

trait CastToFilterData: Pod {}

impl CastToFilterData for GpuOffset {}
impl CastToFilterData for GpuFlood {}
impl CastToFilterData for GpuGaussianBlur {}
impl CastToFilterData for GpuDropShadow {}

impl<T: CastToFilterData> From<T> for GpuFilterData {
    fn from(filter: T) -> Self {
        bytemuck::cast(filter)
    }
}

impl From<&PreparedFilter> for GpuFilterData {
    fn from(filter: &PreparedFilter) -> Self {
        match filter {
            PreparedFilter::Offset(f) => GpuOffset::from(f).into(),
            PreparedFilter::Flood(f) => GpuFlood::from(f).into(),
            PreparedFilter::GaussianBlur(f) => GpuGaussianBlur::from(f).into(),
            PreparedFilter::DropShadow(f) => GpuDropShadow::from(f).into(),
        }
    }
}

/// Per-instance data for one filter pass.
#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
pub(crate) struct FilterInstanceData {
    /// Origin of the current ping-pong source region, packed as `u16x2`.
    pub source_origin: u32,
    /// Size of the source region, packed as `u16x2`.
    pub source_size: u32,
    /// Origin of the opposite ping-pong destination region, packed as `u16x2`.
    pub dest_origin: u32,
    /// Size of the destination region, packed as `u16x2`.
    pub dest_size: u32,
    /// Dimensions of the destination texture page, packed as `u16x2`.
    pub dest_texture_size: u32,
    /// Texel offset into `filter_data` where this filter's data is stored.
    pub filter_data_offset: u32,
    /// Origin of the original region, packed as `u16x2`.
    pub original_origin: u32,
    /// Size of the original region, packed as `u16x2`.
    pub original_size: u32,
    /// The filter pass that should be executed.
    pub filter_pass_kind: u32,
}

/// Context used for keeping track of state necessary for filter rendering.
#[derive(Debug, Default)]
pub(crate) struct FilterContext {
    /// The encoded data for each filter used in the current scene that will be uploaded to the
    /// filter data texture.
    filters: Vec<GpuFilterData>,
}

/// Offset and encoded parameters for one filter recorded in [`FilterContext`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct PreparedGpuFilter {
    /// Texel offset of the parameter block in the filter data texture.
    pub(crate) data_offset: u32,
    /// Encoded filter parameters.
    pub(crate) data: GpuFilterData,
}

/// The concrete filter-execution plan for a batch of scheduled filters, split into two phases:
///
/// First an optional copy step which moves the original layer contents into the scratch texture.
/// Then, the actual sequence of filter passes.
#[derive(Debug, Default)]
pub(crate) struct FilterPassPlan {
    /// Copies preserving original layer contents in the shared scratch texture.
    copy_pass: Vec<GpuCopyInstance>,
    /// Filter instances grouped by their index in each filter's pass sequence.
    steps: RetainVec<Vec<FilterInstanceData>>,
}

impl FilterPassPlan {
    pub(crate) fn init(
        &mut self,
        filters: impl IntoIterator<Item = FilterOp>,
        texture_size: SizeU16,
    ) {
        self.clear();

        for filter in filters {
            let mut builder = FilterPassBuilder::new(filter, texture_size, self);
            if filter.gpu_filter.needs_copy_pass() {
                builder.push_copy_to_scratch_pass();
            }

            match filter.gpu_filter.filter_type() {
                filter_type::OFFSET => {
                    builder.emit(pass_kind::OFFSET);
                }
                filter_type::FLOOD => {
                    builder.emit(pass_kind::FLOOD);
                }
                // PATCH(diaryx): the glass, next, reads the frost as small as it is blurred.
                filter_type::GAUSSIAN_BLUR if filter.gpu_filter.has_glass() => {
                    builder.emit_frost_sequence(&filter.gpu_filter);
                }
                filter_type::GAUSSIAN_BLUR => {
                    builder.emit_blur_sequence(&filter.gpu_filter);
                }
                // PATCH(diaryx): only the color matrix, below.
                filter_type::COLOR_MATRIX => {}
                filter_type::DROP_SHADOW => {
                    builder.emit(pass_kind::OFFSET);
                    builder.emit_blur_sequence(&filter.gpu_filter);
                    if filter.gpu_filter.composite_original() {
                        builder.emit(pass_kind::COMPOSITE_DROP_SHADOW);
                    } else {
                        builder.emit(pass_kind::COLORIZE);
                    }
                }
                _ => unreachable!("unsupported filter type was encoded"),
            }

            // PATCH(diaryx): the lens bends what the filter's own passes made, and the color
            // matrix then tints the glass, its light with it.
            if filter.gpu_filter.has_lens() {
                builder.emit(if filter.gpu_filter.has_glass() {
                    pass_kind::GLASS
                } else {
                    pass_kind::LENS
                });
            }
            if filter.gpu_filter.has_color_matrix() {
                builder.emit(pass_kind::COLOR_MATRIX);
            }

            builder.ensure_result_in_original();
        }
    }

    pub(crate) fn steps(&self) -> impl Iterator<Item = &[FilterInstanceData]> {
        self.steps.as_slice().iter().map(Vec::as_slice)
    }

    pub(crate) fn copy_pass(&self) -> Option<&[GpuCopyInstance]> {
        (!self.copy_pass.is_empty()).then_some(&self.copy_pass)
    }

    fn clear(&mut self) {
        self.steps.clear();
        self.copy_pass.clear();
    }

    fn step_mut(&mut self, step: usize) -> &mut Vec<FilterInstanceData> {
        if self.steps.len() <= step {
            self.steps.resize_with(step + 1, Vec::new);
        }

        &mut self.steps[step]
    }
}

/// Expands one scheduled filter into entries in a shared [`FilterPassPlan`].
#[derive(Debug)]
struct FilterPassBuilder<'a> {
    /// Scheduled filter and its original/temporary texture regions.
    op: FilterOp,
    /// Full dimensions of the intermediate texture pages.
    texture_size: SizeU16,
    /// The filter pass plan we are writing into.
    passes: &'a mut FilterPassPlan,
    /// Tracks dimensions through blur downscaling and upscaling.
    sizer: DecimationSizer,
    /// Whether the next pass reads from the original region; it writes to the other region.
    current_is_original: bool,
    /// Index of the next pass in this filter's sequence.
    step: usize,
}

impl<'a> FilterPassBuilder<'a> {
    fn new(op: FilterOp, texture_size: SizeU16, passes: &'a mut FilterPassPlan) -> Self {
        let sizer = DecimationSizer::new(
            op.textures.original.rect.width(),
            op.textures.original.rect.height(),
        );

        Self {
            op,
            texture_size,
            passes,
            sizer,
            current_is_original: true,
            step: 0,
        }
    }

    /// Compute and update source and destination sizes based on the pass kind.
    fn apply_pass_dimensions(&mut self, kind: u32) -> (SizeU16, SizeU16) {
        let (sw, sh) = self.sizer.current();
        let (dw, dh) = match kind {
            pass_kind::DOWNSCALE => self.sizer.downscale_axes(DecimationAxes::Both),
            pass_kind::QUARTER => {
                self.sizer.downscale_axes(DecimationAxes::Both);
                self.sizer.downscale_axes(DecimationAxes::Both)
            }
            pass_kind::DOWNSCALE_X => self.sizer.downscale_axes(DecimationAxes::X),
            pass_kind::DOWNSCALE_Y => self.sizer.downscale_axes(DecimationAxes::Y),
            pass_kind::UPSCALE => self.sizer.upscale_axes(DecimationAxes::Both),
            pass_kind::UPSCALE_X => self.sizer.upscale_axes(DecimationAxes::X),
            pass_kind::UPSCALE_Y => self.sizer.upscale_axes(DecimationAxes::Y),
            _ => (sw, sh),
        };
        (SizeU16::from_wh(sw, sh), SizeU16::from_wh(dw, dh))
    }

    /// Emit one pass, reading from the current region and writing to the other texture parity.
    fn emit(&mut self, kind: u32) {
        let (source_size, dest_size) = self.apply_pass_dimensions(kind);
        let original = self.op.textures.original;
        let temporary = self.op.textures.temporary;
        let (source_rect, dest_rect) = if self.current_is_original {
            (original.rect, temporary.rect)
        } else {
            (temporary.rect, original.rect)
        };
        let dest_texture_size = self.texture_size;
        let rect_origin = |rect: RectU16| pack_u16_pair(rect.x0, rect.y0);
        let size = |size: SizeU16| pack_u16_pair(size.width(), size.height());

        // PATCH(diaryx): glass is drawn where it is seen, from its near corner to its far one: these
        // two in place of the sizes, which are the source's (`vs_main` in filter.wesl).
        let (dest_size, near) = match self.op.seen {
            Some(seen) if kind == pass_kind::GLASS => (
                SizeU16::from_wh(seen.rect.x1, seen.rect.y1),
                pack_u16_pair(seen.rect.x0, seen.rect.y0),
            ),
            _ if kind == pass_kind::GLASS => (dest_size, 0),
            _ => (
                dest_size,
                pack_u16_pair(original.rect.width(), original.rect.height()),
            ),
        };

        self.passes.step_mut(self.step).push(FilterInstanceData {
            source_origin: rect_origin(source_rect),
            source_size: size(source_size),
            dest_origin: rect_origin(dest_rect),
            dest_size: size(dest_size),
            dest_texture_size: size(dest_texture_size),
            filter_data_offset: self.op.filter_data_offset,
            original_origin: rect_origin(original.rect),
            original_size: near,
            filter_pass_kind: kind,
        });

        self.step += 1;
        self.current_is_original = !self.current_is_original;
    }

    /// Apply the passes of a blur: the per-axis decimation levels, one convolution per
    /// axis that blurs, and the matching upscales.
    fn emit_blur_sequence(&mut self, filter: &GpuFilterData) {
        // TODO: From my experiments, it would very much be worth it to add a
        // UPSCALE_4x and DOWNSCALE_4x pass, since unlike the CPU we can use bilinear
        // filtering for sampling and therefore don't need as many samples, and can reduce
        // the number of render passes for large standard deviations. However, this unfortunately
        // causes higher pixel differences for some tests compared to vello_cpu, since edge
        // pixels will inevitably exhibit different behavior. Therefore, for now we stick to
        // this more straight-forward approach.

        let levels = decimation_levels(filter.n_decimations_x(), filter.n_decimations_y());
        for axes in levels.clone() {
            self.emit(match axes {
                DecimationAxes::Both => pass_kind::DOWNSCALE,
                DecimationAxes::X => pass_kind::DOWNSCALE_X,
                DecimationAxes::Y => pass_kind::DOWNSCALE_Y,
            });
        }

        if filter.blurs_x() {
            self.emit(pass_kind::BLUR_H);
        }
        if filter.blurs_y() {
            self.emit(pass_kind::BLUR_V);
        }
        // Even out the pass count here, at the coarsest level, rather than copying the
        // full-size result back to the original region at the end.
        if filter.blurs_x() != filter.blurs_y() {
            self.emit(pass_kind::COPY);
        }

        for axes in levels.rev() {
            self.emit(match axes {
                DecimationAxes::Both => pass_kind::UPSCALE,
                DecimationAxes::X => pass_kind::UPSCALE_X,
                DecimationAxes::Y => pass_kind::UPSCALE_Y,
            });
        }
    }

    /// PATCH(diaryx): the passes of a blur that glass is then seen through: no upscales, as the
    /// glass's pass samples the coarsest level itself (`glass_frost` in filter.wesl), and two
    /// levels of the decimation in a pass where it can.
    fn emit_frost_sequence(&mut self, filter: &GpuFilterData) {
        let (n_x, n_y) = (filter.n_decimations_x(), filter.n_decimations_y());
        let levels = decimation_levels(n_x, n_y);
        let both = n_x.min(n_y);
        let blurs = usize::from(filter.blurs_x()) + usize::from(filter.blurs_y());
        let after = 1 + usize::from(filter.has_color_matrix());

        let mut quarters = both / 2;
        let passes = |quarters: usize| levels.len() - quarters + blurs + after;
        // An odd number would end in the temporary region, and a full-size copy back.
        if quarters > 0 && !passes(quarters).is_multiple_of(2) {
            quarters -= 1;
        }

        // The quarterings first: what comes after them is a sixteenth as much.
        for _ in 0..quarters {
            self.emit(pass_kind::QUARTER);
        }
        for _ in 0..both - 2 * quarters {
            self.emit(pass_kind::DOWNSCALE);
        }
        for axes in levels.clone().skip(both) {
            self.emit(match axes {
                DecimationAxes::Both => pass_kind::DOWNSCALE,
                DecimationAxes::X => pass_kind::DOWNSCALE_X,
                DecimationAxes::Y => pass_kind::DOWNSCALE_Y,
            });
        }
        if filter.blurs_x() {
            self.emit(pass_kind::BLUR_H);
        }
        if filter.blurs_y() {
            self.emit(pass_kind::BLUR_V);
        }

        // The glass is as large as the region again.
        for axes in levels.rev() {
            self.sizer.upscale_axes(axes);
        }
    }

    fn ensure_result_in_original(&mut self) {
        if !self.current_is_original {
            self.emit(pass_kind::COPY);
        }
    }

    fn push_copy_to_scratch_pass(&mut self) {
        let region = self.op.textures.original.rect;
        // PATCH(diaryx): of glass, no more than it reads.
        let rect = self.op.seen.map_or(region, |Seen { rect, reach }| {
            RectU16::new(
                region.x0 + rect.x0.saturating_sub(reach),
                region.y0 + rect.y0.saturating_sub(reach),
                (region.x0 + rect.x1).saturating_add(reach).min(region.x1),
                (region.y0 + rect.y1).saturating_add(reach).min(region.y1),
            )
        });
        let dest_texture_size = self.texture_size;
        let copy_instance = GpuCopyInstance {
            dest_texture_origin: pack_u16_pair(rect.x0, rect.y0),
            source_texture_origin: pack_u16_pair(rect.x0, rect.y0),
            copy_rect_size: pack_u16_pair(rect.width(), rect.height()),
            dest_texture_size: pack_u16_pair(dest_texture_size.width(), dest_texture_size.height()),
        };

        self.passes.copy_pass.push(copy_instance);
    }
}

impl FilterContext {
    pub(crate) fn clear(&mut self) {
        self.filters.clear();
    }

    /// PATCH(diaryx): a filter is one primitive `vello_gpu` draws (an offset, a flood, a blur or a
    /// drop shadow), then any color matrices, folded into one and applied last. Either part may
    /// be missing. A primitive of any other kind, or a second one of those, is skipped.
    pub(crate) fn push(&mut self, filter_data: &FilterData) -> PreparedGpuFilter {
        self.push_with_lens(Some(filter_data), None)
    }

    /// PATCH(diaryx): [`push`](Self::push), then a lens the result is seen through. With no
    /// filter, the lens alone.
    pub(crate) fn push_with_lens(
        &mut self,
        filter_data: Option<&FilterData>,
        lens: Option<GpuLens>,
    ) -> PreparedGpuFilter {
        let data_offset = self.total_texels();

        let mut lead = None;
        let mut matrix: Option<[f32; 20]> = None;
        let primitives = filter_data
            .map(|data| data.filter.graph.primitives.as_slice())
            .unwrap_or_default();
        for primitive in primitives {
            match primitive {
                FilterPrimitive::ColorMatrix { matrix: next } => {
                    matrix = Some(match &matrix {
                        Some(first) => compose_color_matrices(first, next),
                        None => *next,
                    });
                }
                FilterPrimitive::Offset { .. }
                | FilterPrimitive::Flood { .. }
                | FilterPrimitive::GaussianBlur { .. }
                | FilterPrimitive::DropShadow { .. }
                | FilterPrimitive::DropShadowOnly { .. }
                    if lead.is_none() && matrix.is_none() =>
                {
                    lead = Some(primitive.clone());
                }
                _ => {}
            }
        }

        let mut data = match (lead, filter_data) {
            (Some(lead), Some(filter_data)) => GpuFilterData::from(&PreparedFilter::new(
                &Filter::from_primitive(lead),
                &filter_data.transform,
            )),
            _ => {
                let mut data = GpuFilterData::zeroed();
                data.data[0] = pack_header(filter_type::COLOR_MATRIX);
                data
            }
        };
        if matrix.is_some() {
            data.data[0] |= HAS_COLOR_MATRIX_MASK;
        }
        if let Some(lens) = &lens {
            data.data[0] |= HAS_LENS_MASK;
            if lens.is_material {
                data.data[0] |= HAS_GLASS_MASK;
            }
        }
        self.filters.push(data);
        if let Some(matrix) = matrix {
            self.filters.extend(GpuColorMatrix::new(&matrix).records());
        }
        if let Some(lens) = lens {
            self.filters.extend(lens.records);
        }

        PreparedGpuFilter { data_offset, data }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.filters.is_empty()
    }

    #[expect(
        clippy::cast_possible_truncation,
        reason = "filter count won't exceed u32"
    )]
    pub(crate) fn total_texels(&self) -> u32 {
        self.filters.len() as u32 * GpuFilterData::SIZE_TEXELS
    }

    pub(crate) fn as_bytes(&self) -> &[u8] {
        bytemuck::cast_slice(&self.filters)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedule::round::FilterTextureRegions;
    use crate::target::{LayerTextureId, TextureParity, TextureRegion};
    use vello_common::color::AlphaColor;
    use vello_common::filter::gaussian_blur::{compute_gaussian_kernel, plan_decimated_blur};

    fn region(parity: TextureParity) -> TextureRegion {
        TextureRegion {
            target: LayerTextureId::new(parity, 0),
            rect: RectU16::new(0, 0, 32, 24),
        }
    }

    fn filter_op(gpu_filter: GpuFilterData, filter_data_offset: u32) -> FilterOp {
        FilterOp {
            textures: FilterTextureRegions::new(
                region(TextureParity::Odd),
                region(TextureParity::Even),
            ),
            filter_data_offset,
            gpu_filter,
            seen: None,
        }
    }

    fn gpu_offset() -> GpuFilterData {
        GpuOffset::from(&Offset::new(1.0, 2.0)).into()
    }

    fn gpu_flood() -> GpuFilterData {
        GpuFlood::from(&Flood::new(AlphaColor::new([0.2, 0.4, 0.6, 0.8]))).into()
    }

    fn gpu_blur(std_deviation: f32) -> GpuFilterData {
        gpu_anisotropic_blur(std_deviation, std_deviation)
    }

    fn gpu_anisotropic_blur(std_deviation_x: f32, std_deviation_y: f32) -> GpuFilterData {
        GpuGaussianBlur::from(&GaussianBlur::new(
            std_deviation_x,
            std_deviation_y,
            EdgeMode::None,
        ))
        .into()
    }

    fn gpu_shadow() -> GpuFilterData {
        GpuDropShadow::from(&DropShadow::new(
            3.0,
            -4.0,
            8.0,
            EdgeMode::None,
            AlphaColor::new([0.0, 0.0, 0.0, 1.0]),
        ))
        .into()
    }

    fn step_layout(plan: &FilterPassPlan) -> Vec<Vec<(u32, u32)>> {
        plan.steps()
            .map(|step| {
                step.iter()
                    .map(|instance| (instance.filter_data_offset, instance.filter_pass_kind))
                    .collect()
            })
            .collect()
    }

    #[test]
    fn pass_batching() {
        let mut plan = FilterPassPlan::default();
        plan.init(
            [
                filter_op(gpu_offset(), 0),
                filter_op(gpu_blur(8.0), 1),
                filter_op(gpu_shadow(), 2),
            ],
            SizeU16::new(64),
        );

        assert_eq!(
            step_layout(&plan),
            alloc::vec![
                alloc::vec![
                    (0, pass_kind::OFFSET),
                    (1, pass_kind::DOWNSCALE),
                    (2, pass_kind::OFFSET),
                ],
                alloc::vec![
                    (0, pass_kind::COPY),
                    (1, pass_kind::DOWNSCALE),
                    (2, pass_kind::DOWNSCALE),
                ],
                alloc::vec![(1, pass_kind::BLUR_H), (2, pass_kind::DOWNSCALE)],
                alloc::vec![(1, pass_kind::BLUR_V), (2, pass_kind::BLUR_H)],
                alloc::vec![(1, pass_kind::UPSCALE), (2, pass_kind::BLUR_V)],
                alloc::vec![(1, pass_kind::UPSCALE), (2, pass_kind::UPSCALE)],
                alloc::vec![(2, pass_kind::UPSCALE)],
                alloc::vec![(2, pass_kind::COMPOSITE_DROP_SHADOW)],
            ]
        );
    }

    /// An x-only blur decimates and convolves x alone; the odd pass count ends in the
    /// temporary region, so a copy brings the result back.
    #[test]
    fn single_axis_blur_passes() {
        let mut plan = FilterPassPlan::default();
        plan.init(
            [filter_op(gpu_anisotropic_blur(8.0, 0.0), 0)],
            SizeU16::new(64),
        );

        assert_eq!(
            step_layout(&plan),
            [
                alloc::vec![(0, pass_kind::DOWNSCALE_X)],
                alloc::vec![(0, pass_kind::DOWNSCALE_X)],
                alloc::vec![(0, pass_kind::BLUR_H)],
                alloc::vec![(0, pass_kind::COPY)],
                alloc::vec![(0, pass_kind::UPSCALE_X)],
                alloc::vec![(0, pass_kind::UPSCALE_X)],
            ]
        );
    }

    /// Mixed deviations share the finest levels and then decimate the larger axis alone.
    #[test]
    fn mixed_axis_blur_passes() {
        let mut plan = FilterPassPlan::default();
        plan.init(
            [filter_op(gpu_anisotropic_blur(3.0, 8.0), 0)],
            SizeU16::new(64),
        );

        assert_eq!(
            step_layout(&plan),
            [
                alloc::vec![(0, pass_kind::DOWNSCALE)],
                alloc::vec![(0, pass_kind::DOWNSCALE_Y)],
                alloc::vec![(0, pass_kind::BLUR_H)],
                alloc::vec![(0, pass_kind::BLUR_V)],
                alloc::vec![(0, pass_kind::UPSCALE_Y)],
                alloc::vec![(0, pass_kind::UPSCALE)],
            ]
        );
    }

    #[test]
    fn plan_reinit() {
        let mut plan = FilterPassPlan::default();
        plan.init(
            [filter_op(gpu_shadow(), 0), filter_op(gpu_blur(8.0), 1)],
            SizeU16::new(64),
        );
        assert!(plan.copy_pass().is_some());
        assert!(plan.steps().count() > 2);

        plan.init([filter_op(gpu_offset(), 0)], SizeU16::new(64));

        assert!(plan.copy_pass().is_none());
        assert_eq!(
            step_layout(&plan),
            [
                alloc::vec![(0, pass_kind::OFFSET)],
                alloc::vec![(0, pass_kind::COPY)],
            ]
        );
    }

    #[test]
    fn single_pass_filters_finish_in_original() {
        let mut plan = FilterPassPlan::default();
        plan.init(
            [filter_op(gpu_offset(), 0), filter_op(gpu_flood(), 1)],
            SizeU16::new(64),
        );

        assert!(plan.copy_pass().is_none());
        assert_eq!(
            step_layout(&plan),
            [
                alloc::vec![(0, pass_kind::OFFSET), (1, pass_kind::FLOOD)],
                alloc::vec![(0, pass_kind::COPY), (1, pass_kind::COPY)],
            ]
        );
    }

    #[test]
    fn test_offset_conversion() {
        let offset = Offset::new(10.5, -20.3);
        let gpu_offset = GpuOffset::from(&offset);

        assert_eq!(gpu_offset.header & 0x1F, filter_type::OFFSET);
        assert_eq!(gpu_offset.dx, 10.5);
        assert_eq!(gpu_offset.dy, -20.3);
    }

    fn check_round_trip<T>(gpu: T, expected_type: u32)
    where
        T: Into<GpuFilterData> + Copy + PartialEq + core::fmt::Debug + Pod,
    {
        let erased: GpuFilterData = gpu.into();
        assert_eq!(erased.filter_type(), expected_type);
        assert_eq!(bytemuck::cast::<_, T>(erased), gpu);
    }

    #[test]
    fn test_offset_round_trip() {
        check_round_trip(GpuOffset::from(&Offset::new(1.0, 2.0)), filter_type::OFFSET);
    }

    #[test]
    fn test_flood_round_trip() {
        check_round_trip(
            GpuFlood::from(&Flood::new(AlphaColor::new([0.2, 0.4, 0.6, 0.8]))),
            filter_type::FLOOD,
        );
    }

    #[test]
    fn test_gaussian_blur_round_trip() {
        check_round_trip(
            GpuGaussianBlur::from(&GaussianBlur::new(2.0, 2.0, EdgeMode::None)),
            filter_type::GAUSSIAN_BLUR,
        );
    }

    #[test]
    fn test_drop_shadow_round_trip() {
        check_round_trip(
            GpuDropShadow::from(&DropShadow::new(
                3.0,
                -4.0,
                1.5,
                EdgeMode::Duplicate,
                AlphaColor::new([0.0, 0.0, 0.0, 1.0]),
            )),
            filter_type::DROP_SHADOW,
        );
    }

    fn check_linear_kernel(kernel: &[f32; MAX_KERNEL_SIZE], size: u8, expected_taps: u8) {
        let lk = LinearKernel::new(kernel, size);
        assert_eq!(lk.n_taps, expected_taps);

        let sum = lk.center_weight + 2.0 * lk.weights.iter().take(lk.n_taps as usize).sum::<f32>();
        assert!(
            (sum - 1.0).abs() < 1e-5,
            "weights must sum to 1.0, got {sum}"
        );
    }

    #[test]
    fn linear_kernel_size_1() {
        let (_n_dec, kernel, size) = plan_decimated_blur(0.0);
        assert_eq!(size, 1);
        check_linear_kernel(&kernel, size, 0);
    }

    #[test]
    fn linear_kernel_size_3() {
        let (kernel, size) = compute_gaussian_kernel(0.1);
        assert_eq!(size, 3);
        check_linear_kernel(&kernel, size, 1);
    }

    #[test]
    fn linear_kernel_size_7() {
        let (kernel, size) = compute_gaussian_kernel(1.0);
        assert_eq!(size, 7);
        check_linear_kernel(&kernel, size, 2);
    }

    #[test]
    fn linear_kernel_size_13() {
        let (kernel, size) = compute_gaussian_kernel(2.0);
        assert_eq!(size, 13);
        check_linear_kernel(&kernel, size, 3);
    }

    // PATCH(diaryx): color matrices.

    const IDENTITY: [f32; 20] = [
        1.0, 0.0, 0.0, 0.0, 0.0, //
        0.0, 1.0, 0.0, 0.0, 0.0, //
        0.0, 0.0, 1.0, 0.0, 0.0, //
        0.0, 0.0, 0.0, 1.0, 0.0,
    ];

    /// Alpha scaled by 18 and lowered by 7: the threshold that makes blurred shapes goo.
    const GOO: [f32; 20] = [
        1.0, 0.0, 0.0, 0.0, 0.0, //
        0.0, 1.0, 0.0, 0.0, 0.0, //
        0.0, 0.0, 1.0, 0.0, 0.0, //
        0.0, 0.0, 0.0, 18.0, -7.0,
    ];

    fn filter_data(primitives: impl IntoIterator<Item = FilterPrimitive>) -> FilterData {
        let mut graph = vello_common::filter_effects::FilterGraph::new();
        let mut output = None;
        for primitive in primitives {
            output = Some(graph.add(primitive, None));
        }
        graph.set_output(output.unwrap());
        let filter = Filter {
            graph: alloc::sync::Arc::new(graph),
        };
        FilterData::new(filter, vello_common::kurbo::Affine::IDENTITY)
    }

    fn blur_primitive() -> FilterPrimitive {
        FilterPrimitive::GaussianBlur {
            std_deviation_x: 8.0,
            std_deviation_y: 8.0,
            edge_mode: EdgeMode::None,
        }
    }

    #[test]
    fn composing_with_the_identity_changes_nothing() {
        assert_eq!(compose_color_matrices(&IDENTITY, &GOO), GOO);
        assert_eq!(compose_color_matrices(&GOO, &IDENTITY), GOO);
    }

    #[test]
    fn composing_applies_the_first_matrix_first() {
        // Alpha doubled, then raised by 0.25: 2a + 0.25, not 2(a + 0.25).
        let mut double = IDENTITY;
        double[18] = 2.0;
        let mut raise = IDENTITY;
        raise[19] = 0.25;
        let composed = compose_color_matrices(&double, &raise);
        assert_eq!((composed[18], composed[19]), (2.0, 0.25));
    }

    #[test]
    fn a_color_matrix_is_stored_as_columns_after_the_filter() {
        let mut context = FilterContext::default();
        let prepared = context.push(&filter_data([
            blur_primitive(),
            FilterPrimitive::ColorMatrix { matrix: GOO },
        ]));

        assert_eq!(prepared.data.filter_type(), filter_type::GAUSSIAN_BLUR);
        assert!(prepared.data.has_color_matrix());
        // The blur's own record, then the matrix's two.
        assert_eq!(context.filters.len(), 3);
        let columns: [[f32; 4]; 5] =
            bytemuck::cast_slice::<GpuFilterData, [f32; 4]>(&context.filters[1..])[..5]
                .try_into()
                .unwrap();
        assert_eq!(columns[3], [0.0, 0.0, 0.0, 18.0]);
        assert_eq!(columns[4], [0.0, 0.0, 0.0, -7.0]);
        assert_eq!(context.total_texels(), 3 * GpuFilterData::SIZE_TEXELS);
    }

    #[test]
    fn a_color_matrix_alone_has_no_filter_of_its_own() {
        let mut context = FilterContext::default();
        let prepared = context.push(&filter_data([FilterPrimitive::ColorMatrix { matrix: GOO }]));

        assert_eq!(prepared.data.filter_type(), filter_type::COLOR_MATRIX);
        assert!(prepared.data.has_color_matrix());

        let mut plan = FilterPassPlan::default();
        plan.init([filter_op(prepared.data, 0)], SizeU16::new(64));
        assert_eq!(
            step_layout(&plan),
            alloc::vec![
                alloc::vec![(0, pass_kind::COLOR_MATRIX)],
                alloc::vec![(0, pass_kind::COPY)],
            ]
        );
    }

    #[test]
    fn a_color_matrix_runs_after_the_blur() {
        let mut context = FilterContext::default();
        let prepared = context.push(&filter_data([
            blur_primitive(),
            FilterPrimitive::ColorMatrix { matrix: GOO },
        ]));

        let mut plan = FilterPassPlan::default();
        plan.init([filter_op(prepared.data, 0)], SizeU16::new(64));
        let kinds: Vec<u32> = step_layout(&plan)
            .into_iter()
            .map(|step| step[0].1)
            .collect();
        let matrix_at = kinds
            .iter()
            .position(|&kind| kind == pass_kind::COLOR_MATRIX);
        let last_blur_pass = kinds
            .iter()
            .rposition(|&kind| {
                matches!(
                    kind,
                    pass_kind::BLUR_H
                        | pass_kind::BLUR_V
                        | pass_kind::UPSCALE
                        | pass_kind::UPSCALE_X
                        | pass_kind::UPSCALE_Y
                )
            });
        assert!(matrix_at > last_blur_pass, "{kinds:?}");
    }

    fn lens() -> Lens {
        Lens {
            panes: alloc::vec![Pane {
                rect: vello_common::kurbo::Rect::new(10.0, 20.0, 110.0, 60.0),
                radius: 20.0,
                tint: [0.0; 4],
            }],
            bezel: 12.0,
            refraction: 16.0,
            highlight: 0.5,
            dispersion: 0.1,
            rim: 6.5,
            bleed: 4.0,
            shade: 0.3,
            meld: None,
            material: None,
        }
    }

    fn texels(records: &[GpuFilterData]) -> &[[f32; 4]] {
        bytemuck::cast_slice(records)
    }

    #[test]
    fn a_lens_is_stored_after_the_matrix_relative_to_the_region_it_filters() {
        let mut context = FilterContext::default();
        let prepared = context.push_with_lens(
            Some(&filter_data([
                blur_primitive(),
                FilterPrimitive::ColorMatrix { matrix: GOO },
            ])),
            Some(GpuLens::new(&lens(), (4, 8))),
        );

        assert!(prepared.data.has_lens() && prepared.data.has_color_matrix());
        // The blur's own record, the matrix's two, then the lens's: its header's two and one
        // of its pane.
        assert_eq!(context.filters.len(), 6);
        let stored = texels(&context.filters[3..]);
        assert_eq!(stored[0], [12.0, 16.0, 0.5, 0.1]);
        assert_eq!(stored[2], [6.5, 4.0, 0.3, 0.0]);
        // One pane, and no meld.
        assert_eq!((stored[1][1], stored[4][1]), (1.0, 0.0));
        assert_eq!(stored[8], [6.0, 12.0, 106.0, 52.0]);
        assert_eq!(stored[9][0], 20.0);
    }

    #[test]
    fn a_melding_lens_stores_every_pane_and_what_joins_them() {
        let mut lens = lens();
        lens.panes.extend([
            Pane {
                rect: vello_common::kurbo::Rect::new(120.0, 20.0, 160.0, 60.0),
                radius: 20.0,
                tint: [0.0; 4],
            },
            Pane {
                rect: vello_common::kurbo::Rect::new(170.0, 20.0, 210.0, 60.0),
                radius: 8.0,
                tint: [0.4; 4],
            },
        ]);
        lens.meld = Some(Meld {
            smooth: 9.0,
            shadow_offset: (0.0, 6.0),
            shadow_blur: 18.0,
            shadow: [0.0, 0.0, 0.0, 0.2],
        });
        let stored = GpuLens::new(&lens, (0, 0)).records;
        // The header's two records, and three of panes: three panes of three texels each.
        assert_eq!(stored.len(), 5);
        let stored = texels(&stored);
        assert_eq!(stored[1], [9.0, 3.0, 0.0, 6.0]);
        assert_eq!((stored[4][0], stored[4][1]), (18.0, 1.0));
        assert_eq!(stored[14], [170.0, 20.0, 210.0, 60.0]);
        assert_eq!(stored[15][0], 8.0);
        assert_eq!(stored[16], [0.4; 4]);
    }

    #[test]
    fn a_lens_draws_no_more_panes_than_it_has_room_for() {
        let mut lens = lens();
        lens.panes = alloc::vec![lens.panes[0]; Lens::MAX_PANES + 5];
        let stored = GpuLens::new(&lens, (0, 0)).records;
        assert_eq!(texels(&stored)[1][1], Lens::MAX_PANES as f32);
        assert_eq!(stored.len(), 2 + Lens::MAX_PANES * 3 / 4);
    }

    #[test]
    fn a_lens_bends_what_the_blur_made_and_the_matrix_tints_it() {
        let mut context = FilterContext::default();
        let prepared = context.push_with_lens(
            Some(&filter_data([
                blur_primitive(),
                FilterPrimitive::ColorMatrix { matrix: GOO },
            ])),
            Some(GpuLens::new(&lens(), (0, 0))),
        );

        let mut plan = FilterPassPlan::default();
        plan.init([filter_op(prepared.data, 0)], SizeU16::new(64));
        let kinds: Vec<u32> = step_layout(&plan)
            .into_iter()
            .map(|step| step[0].1)
            .collect();
        let at = |kind: u32| kinds.iter().rposition(|&k| k == kind);
        assert!(at(pass_kind::BLUR_V) < at(pass_kind::LENS), "{kinds:?}");
        assert!(at(pass_kind::LENS) < at(pass_kind::COLOR_MATRIX), "{kinds:?}");
    }

    /// A material's numbers come first, then how many panes there are, then the panes, two
    /// texels each.
    #[test]
    fn a_material_is_stored_whole_with_its_panes_after_it() {
        let mut lens = lens();
        let mut values = [0.0; 72];
        values[0] = 7.0;
        values[67] = 9.0;
        lens.material = Some(Material(values));
        let stored = GpuLens::new(&lens, (4, 8));
        assert!(stored.is_material);
        let stored = texels(&stored.records);
        assert_eq!((stored[0][0], stored[16][3]), (7.0, 9.0));
        assert_eq!(stored[17][0], 1.0);
        assert_eq!(stored[18], [6.0, 12.0, 106.0, 52.0]);
        assert_eq!(stored[19][0], 20.0);
    }

    /// The glass is drawn after its frost.
    #[test]
    fn a_material_is_drawn_over_the_blur_it_frosts_with() {
        let mut lens = lens();
        lens.material = Some(Material([0.0; 72]));
        let mut context = FilterContext::default();
        let prepared = context.push_with_lens(
            Some(&filter_data([blur_primitive()])),
            Some(GpuLens::new(&lens, (0, 0))),
        );
        let mut plan = FilterPassPlan::default();
        plan.init([filter_op(prepared.data, 0)], SizeU16::new(64));
        let kinds: Vec<u32> = step_layout(&plan)
            .into_iter()
            .map(|step| step[0].1)
            .collect();
        let at = |kind: u32| kinds.iter().rposition(|&k| k == kind);
        assert!(at(pass_kind::BLUR_V).is_some(), "{kinds:?}");
        assert!(at(pass_kind::BLUR_V) < at(pass_kind::GLASS), "{kinds:?}");
        assert_eq!(at(pass_kind::LENS), None, "{kinds:?}");
    }

    /// The glass samples the frost at the size it was blurred at: nothing is scaled back up, and
    /// nothing copied back at the end.
    #[test]
    fn frost_is_not_scaled_back_up_for_glass() {
        let mut lens = lens();
        lens.material = Some(Material([0.0; 72]));
        for std_deviation in [1.0, 3.0, 6.0, 12.0, 25.0, 50.0, 79.0, 150.0] {
            let blur = FilterPrimitive::GaussianBlur {
                std_deviation_x: std_deviation,
                std_deviation_y: std_deviation,
                edge_mode: EdgeMode::None,
            };
            let mut context = FilterContext::default();
            let prepared = context.push_with_lens(
                Some(&filter_data([blur])),
                Some(GpuLens::new(&lens, (0, 0))),
            );
            let mut plan = FilterPassPlan::default();
            plan.init([filter_op(prepared.data, 0)], SizeU16::new(64));
            let steps: Vec<FilterInstanceData> = plan.steps().map(|step| step[0]).collect();
            let kinds: Vec<u32> = steps.iter().map(|step| step.filter_pass_kind).collect();

            assert!(!kinds.contains(&pass_kind::UPSCALE), "{kinds:?}");
            let levels: usize = kinds
                .iter()
                .map(|&kind| match kind {
                    pass_kind::DOWNSCALE => 1,
                    pass_kind::QUARTER => 2,
                    _ => 0,
                })
                .sum();
            assert_eq!(levels, prepared.data.n_decimations_x(), "{kinds:?}");
            // It ends where it began, by a copy only where there is no quartering to split.
            assert!(kinds.len().is_multiple_of(2), "{kinds:?}");
            assert!(
                kinds.last() == Some(&pass_kind::GLASS) || levels < 2,
                "{kinds:?}"
            );
            let glass = steps
                .iter()
                .find(|step| step.filter_pass_kind == pass_kind::GLASS)
                .unwrap();
            // Without a part that is seen, all of it, from its near corner.
            assert_eq!(glass.dest_size, glass.source_size);
            assert_eq!(glass.original_size, 0);
        }
    }

    #[test]
    fn a_lens_alone_needs_no_filter() {
        let mut context = FilterContext::default();
        let prepared = context.push_with_lens(None, Some(GpuLens::new(&lens(), (0, 0))));

        assert!(prepared.data.has_lens() && !prepared.data.has_color_matrix());
        assert_eq!(context.filters.len(), 4);
        let mut plan = FilterPassPlan::default();
        plan.init([filter_op(prepared.data, 0)], SizeU16::new(64));
        assert_eq!(
            step_layout(&plan),
            alloc::vec![
                alloc::vec![(0, pass_kind::LENS)],
                alloc::vec![(0, pass_kind::COPY)],
            ]
        );
    }

    #[test]
    fn a_lens_is_scaled_with_its_layer() {
        let mut lens = lens();
        lens.meld = Some(Meld {
            smooth: 9.0,
            shadow_offset: (1.0, 6.0),
            shadow_blur: 18.0,
            shadow: [0.0, 0.0, 0.0, 0.2],
        });
        let scaled = lens.transformed(
            &(vello_common::kurbo::Affine::translate((5.0, 5.0))
                * vello_common::kurbo::Affine::scale(2.0)),
        );
        assert_eq!(
            scaled.panes[0].rect,
            vello_common::kurbo::Rect::new(25.0, 45.0, 225.0, 125.0)
        );
        assert_eq!(
            (scaled.panes[0].radius, scaled.bezel, scaled.refraction),
            (40.0, 24.0, 32.0)
        );
        assert_eq!((scaled.highlight, scaled.dispersion), (0.5, 0.1));
        assert_eq!((scaled.rim, scaled.bleed, scaled.shade), (13.0, 8.0, 0.3));
        // It reads as far out as the further of the two.
        assert_eq!((lens.reach(), scaled.reach()), (7, 13));
        // A shadow's offset is scaled and not moved.
        let meld = scaled.meld.unwrap();
        assert_eq!((meld.smooth, meld.shadow_blur), (18.0, 36.0));
        assert_eq!(meld.shadow_offset, (2.0, 12.0));
    }
}
