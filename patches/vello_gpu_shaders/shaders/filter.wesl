// Copyright 2026 the Vello Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

import package::filters::blur::{
    BLUR_HORIZONTAL,
    BLUR_VERTICAL,
    gaussian_blur,
    get_center_weight_x,
    get_center_weight_y,
    get_linear_offsets_x,
    get_linear_offsets_y,
    get_linear_weights_x,
    get_linear_weights_y,
    get_n_linear_taps_x,
    get_n_linear_taps_y
};
import package::filters::drop_shadow::{
    colorize_drop_shadow,
    composite_drop_shadow,
    get_drop_shadow_offset
};
import package::filters::scale::{downscale, upscale};
import package::helpers::geometry::{pixel_to_ndc, quad_corner};
import package::helpers::texture::flat_index_to_texture_coord;
import package::helpers::util::unpack_u16_pair;

// The texture that holds the encoded parameters for all filter effects used in the scene.
@group(0) @binding(0)
var filter_data: texture_2d<u32>;
// The texture page containing the current ping-pong source for this filter pass.
@group(1) @binding(0)
var source_texture: texture_2d<f32>;
// A bilinear sampler.
@group(1) @binding(1)
var linear_sampler: sampler;
// Texture containing preserved original, unfiltered layer content for filters
// that need it. Otherwise, this is potentially just a dummy texture.
@group(2) @binding(0)
var original_texture: texture_2d<f32>;

// Keep these variables and layouts in sync with the ones in `filter.rs`!

const FILTER_SIZE_BYTES: u32 = 64;
const FILTER_SIZE_U32: u32 = FILTER_SIZE_BYTES / 4;
const TEXELS_PER_FILTER: u32 = FILTER_SIZE_U32 / 4u;

const FILTER_TYPE_OFFSET: u32 = 0u;
const FILTER_TYPE_FLOOD: u32 = 1u;
const FILTER_TYPE_GAUSSIAN_BLUR: u32 = 2u;
const FILTER_TYPE_DROP_SHADOW: u32 = 3u;

const PASS_COPY: u32 = 0u;
const PASS_FLOOD: u32 = 1u;
const PASS_OFFSET: u32 = 2u;
const PASS_DOWNSCALE: u32 = 3u;
const PASS_BLUR_H: u32 = 4u;
const PASS_BLUR_V: u32 = 5u;
const PASS_UPSCALE: u32 = 6u;
const PASS_COMPOSITE_DROP_SHADOW: u32 = 7u;
const PASS_COLORIZE: u32 = 8u;
const PASS_DOWNSCALE_X: u32 = 9u;
const PASS_DOWNSCALE_Y: u32 = 10u;
const PASS_UPSCALE_X: u32 = 11u;
const PASS_UPSCALE_Y: u32 = 12u;
// PATCH(diaryx): a 4x5 color matrix, after any other passes of the filter.
const PASS_COLOR_MATRIX: u32 = 13u;

// PATCH(diaryx): the texel after a filter's own record where its color matrix begins, as five
// columns: the factors of R, G, B and A, then the offsets. Keep in sync with
// `COLOR_MATRIX_TEXEL` in vello_gpu/src/filter.rs.
const COLOR_MATRIX_TEXEL: u32 = 4u;

/// PATCH(diaryx): apply a filter's color matrix to a premultiplied pixel, as `feColorMatrix`
/// does: to the unpremultiplied color, clamped to [0, 1].
fn apply_color_matrix(texel_offset: u32, color: vec4<f32>) -> vec4<f32> {
    let rgb = select(vec3<f32>(0.0), color.rgb / color.a, color.a > 0.0);
    var out = bitcast<vec4<f32>>(load_filter_texel(texel_offset, COLOR_MATRIX_TEXEL + 4u));
    out += bitcast<vec4<f32>>(load_filter_texel(texel_offset, COLOR_MATRIX_TEXEL)) * rgb.r;
    out += bitcast<vec4<f32>>(load_filter_texel(texel_offset, COLOR_MATRIX_TEXEL + 1u)) * rgb.g;
    out += bitcast<vec4<f32>>(load_filter_texel(texel_offset, COLOR_MATRIX_TEXEL + 2u)) * rgb.b;
    out += bitcast<vec4<f32>>(load_filter_texel(texel_offset, COLOR_MATRIX_TEXEL + 3u)) * color.a;
    out = clamp(out, vec4<f32>(0.0), vec4<f32>(1.0));
    return vec4<f32>(out.rgb * out.a, out.a);
}

// PATCH(diaryx): the source seen through the filter's lens, after any other passes of the
// filter and before its color matrix.
const PASS_LENS: u32 = 14u;

// PATCH(diaryx): the header's bits for what follows a filter's own record. Keep in sync with
// `HAS_COLOR_MATRIX_MASK` and `HAS_LENS_MASK` in vello_gpu/src/filter.rs.
const HAS_COLOR_MATRIX_BIT: u32 = 1u << 20u;

// The index of refraction of the lens's glass.
const LENS_IOR: f32 = 1.5;
// The tangent of the most a ray is bent, where the bevel stands upright: it meets the glass at
// a right angle to the normal and leaves at the critical angle.
const LENS_MAX_BEND: f32 = 1.118034;

/// PATCH(diaryx): the source at `coord`, a point in pixels from the source's origin, between
/// pixels where it falls there. Points beyond the source read its edge.
fn sample_source_linear(
    source_origin: vec2<u32>,
    source_size: vec2<u32>,
    coord: vec2<f32>,
) -> vec4<f32> {
    let inside = clamp(coord, vec2<f32>(0.5), vec2<f32>(source_size) - vec2<f32>(0.5));
    let uv = (vec2<f32>(source_origin) + inside) / vec2<f32>(textureDimensions(source_texture));
    return textureSampleLevel(source_texture, linear_sampler, uv, 0.0);
}

// The texel, counted from a lens's first, of its first pane. Keep in sync with
// `GpuLens::PANES_TEXEL` in vello_gpu/src/filter.rs.
const LENS_PANES_TEXEL: u32 = 8u;

// How many texels a pane takes: its rectangle, its radius, its tint.
const LENS_PANE_TEXELS: u32 = 3u;

/// PATCH(diaryx): where `pos` is in the lens's glass: how far outside it (negative inside),
/// and which way is out, as `(distance, out.x, out.y)`; and through `tint_there`, the glass's
/// color there. (Not a struct: the crate's lints keep them out of fragment shaders, where
/// some drivers halve their precision.)
///
/// The glass is the union of the lens's panes, each a rounded rectangle. With `smooth` the
/// union is a smooth one: where two panes come within that distance a neck joins them, and
/// the way out and the tint turn evenly from one's to the other's across it. A lone pane that
/// does not meld has corners no tighter than its bevel, so that the bevel turns a square
/// corner evenly.
fn lens_field(
    texel_offset: u32,
    at: u32,
    pos: vec2<f32>,
    count: u32,
    smooth_by: f32,
    bezel: f32,
    melds: bool,
    tint_there: ptr<function, vec4<f32>>,
) -> vec3<f32> {
    var distance = 1.0e9;
    var outward = vec2<f32>(0.0, 1.0);
    var tint = vec4<f32>(0.0);
    for (var i = 0u; i < count; i++) {
        let pane = at + LENS_PANES_TEXEL + LENS_PANE_TEXELS * i;
        let rect = bitcast<vec4<f32>>(load_filter_texel(texel_offset, pane));
        let corner = bitcast<f32>(load_filter_texel(texel_offset, pane + 1u).x);
        let pane_tint = bitcast<vec4<f32>>(load_filter_texel(texel_offset, pane + 2u));
        let half_size = (rect.zw - rect.xy) * 0.5;
        let short_half = min(half_size.x, half_size.y);
        let radius = min(select(max(corner, bezel), corner, melds), short_half);
        let p = pos - (rect.xy + half_size);
        let q = abs(p) - half_size + vec2<f32>(radius);
        let pane_distance = length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - radius;
        var pane_outward = vec2<f32>(0.0, 1.0);
        if q.x > 0.0 && q.y > 0.0 {
            pane_outward = normalize(q);
        } else if q.x > q.y {
            pane_outward = vec2<f32>(1.0, 0.0);
        }
        pane_outward *= select(vec2<f32>(-1.0), vec2<f32>(1.0), p >= vec2<f32>(0.0));

        if i == 0u {
            distance = pane_distance;
            outward = pane_outward;
            tint = pane_tint;
        } else if smooth_by > 0.001 {
            // The polynomial smooth minimum: `h` is 1 where only the body so far counts.
            let h = clamp(0.5 + 0.5 * (pane_distance - distance) / smooth_by, 0.0, 1.0);
            distance = mix(pane_distance, distance, h) - smooth_by * h * (1.0 - h);
            outward = mix(pane_outward, outward, h);
            tint = mix(pane_tint, tint, h);
        } else if pane_distance < distance {
            distance = pane_distance;
            outward = pane_outward;
            tint = pane_tint;
        }
    }
    let size = length(outward);
    *tint_there = tint;
    return vec3<f32>(distance, select(vec2<f32>(0.0, 1.0), outward / size, size > 0.0001));
}

/// PATCH(diaryx): the source seen through the filter's lens (`GpuLens` in
/// vello_gpu/src/filter.rs): panes of glass, flat in the middle, their rim a convex bevel
/// `bezel` wide.
///
/// The bevel's height across its width is a squircle's, `(1 - (1 - t)^4)^(1/4)`, upright at the
/// edge and level where it meets the flat. A ray straight down through it is bent toward the
/// normal by Snell's law, so each pixel of the bevel shows the source from further in, by up to
/// `refraction` at the edge: the rim holds a squeezed picture of what is under the glass, and
/// nothing from outside it is read. Red and blue are bent a little more and less than green.
/// The rim's outermost pixels catch a light from the top left, and its reflection opposite.
///
/// What is round the glass shows in it twice, where it is asked to. The outermost pixels hold a
/// line of what lies `rim` outside, as light entering the glass from the side does; and within
/// `bleed` of the edge the color from as far outside it spreads in, fading. `shade` darkens a
/// hairline at the very edge, most where it faces up or down, and the light runs inside it.
///
/// A lens that melds draws its glass as one body (`lens_field`), each pane's part tinted as
/// that pane is, and outside the body
/// only the shadow it casts, over nothing: the pass's result is drawn over the backdrop it was
/// read from. One that does not leaves its one pane's outline to the layer's clip.
fn apply_lens(
    texel_offset: u32,
    source_origin: vec2<u32>,
    source_size: vec2<u32>,
    rel_coord: vec2<f32>,
) -> vec4<f32> {
    let header = load_filter_texel(texel_offset, 0u).x;
    let at = COLOR_MATRIX_TEXEL + select(0u, 8u, (header & HAS_COLOR_MATRIX_BIT) != 0u);
    // The bezel, the refraction, the highlight and the dispersion.
    let shape = bitcast<vec4<f32>>(load_filter_texel(texel_offset, at));
    // The smoothing, the number of panes and the shadow's offset.
    let body = bitcast<vec4<f32>>(load_filter_texel(texel_offset, at + 1u));
    let more = bitcast<vec4<f32>>(load_filter_texel(texel_offset, at + 4u));
    let count = u32(body.y);
    let melds = more.y > 0.5;

    let pos = rel_coord + vec2<f32>(0.5);
    var bezel = shape.x;
    if !melds {
        let rect = bitcast<vec4<f32>>(load_filter_texel(texel_offset, at + LENS_PANES_TEXEL));
        bezel = min(bezel, min(rect.z - rect.x, rect.w - rect.y) * 0.5);
    }
    var tint = vec4<f32>(0.0);
    let field = lens_field(texel_offset, at, pos, count, body.x, bezel, melds, &tint);
    let depth = -field.x;
    let outward = field.yz;

    // The rim, the bleed and the shade.
    let around = bitcast<vec4<f32>>(load_filter_texel(texel_offset, at + 2u));

    var color = sample_source_linear(source_origin, source_size, pos);
    var light = 0.0;
    if bezel > 0.0 && depth > 0.0 && depth < bezel {
        let u = 1.0 - depth / bezel;
        let u3 = u * u * u;
        let slope = u3 / pow(max(1.0 - u3 * u, 0.0001), 0.75);
        let incidence = atan(slope);
        let bend = tan(incidence - asin(sin(incidence) / LENS_IOR)) / LENS_MAX_BEND;
        let shift = -outward * shape.y * bend;

        color = sample_source_linear(source_origin, source_size, pos + shift);
        let dispersion = shape.w;
        if dispersion > 0.0 {
            // Seven steps from red to blue, each color's share falling away from its own end,
            // so that an edge under the bevel parts into a spectrum and not three copies.
            var parted = vec3<f32>(0.0);
            for (var i = -3; i <= 3; i++) {
                let s = f32(i) / 3.0;
                let there = sample_source_linear(source_origin, source_size, pos + shift * (1.0 + dispersion * s)).rgb;
                parted += there * vec3<f32>(max(s, 0.0) * 0.5, (1.0 - abs(s)) / 3.0, max(-s, 0.0) * 0.5);
            }
            color = vec4<f32>(parted, color.a);
        }

        // The light: a line on the rim's outermost pixels, brightest where the rim faces the
        // light or faces away from it, and a faint sheen across the rest of the bevel.
        let facing = abs(dot(outward, vec2<f32>(-0.70710678, -0.70710678)));
        let width = max(1.5, bezel * 0.08);
        let inset = select(0.0, width, around.z > 0.0);
        let line = smoothstep(0.0, max(inset, 0.0001), depth)
            * (1.0 - smoothstep(inset, inset + width, depth));
        light = clamp(shape.z * (line * (0.2 + 0.8 * facing * facing) + 0.12 * u3 * facing), 0.0, 1.0);
    }
    if depth > 0.0 && depth < around.y {
        // The color round the glass, from six points about half as far outside the edge as it
        // spreads in: a blur wide enough that only the color is seen.
        let across = vec2<f32>(-outward.y, outward.x) * around.y * 0.35;
        var spread = vec4<f32>(0.0);
        for (var i = 0; i < 6; i++) {
            let out = outward * (depth + around.y * (0.25 + 0.25 * f32(i % 3)));
            let side = across * (f32(i / 3) * 2.0 - 1.0 + 0.5 * f32(i % 3) - 0.5);
            spread += sample_source_linear(source_origin, source_size, pos + out + side) / 6.0;
        }
        let near = 1.0 - depth / around.y;
        color = mix(color, spread, 0.5 * near * near);
    }

    // The line at the edge: what is outside, and the shade over it.
    var shade = 0.0;
    if depth > -1.0 && (around.x > 0.0 || around.z > 0.0) {
        let line = 1.0 - smoothstep(0.0, max(1.5, bezel * 0.08), depth);
        if around.x > 0.0 {
            let outside = sample_source_linear(source_origin, source_size, pos + outward * (around.x + depth));
            color = mix(color, outside, 0.6 * line);
        }
        shade = clamp(around.z * line * (0.4 + 0.6 * abs(outward.y)), 0.0, 1.0);
    }
    if !melds {
        color = vec4<f32>(color.rgb * (1.0 - shade), color.a);
        return color + (vec4<f32>(1.0) - color) * light;
    }

    // The glass's own color over what shows through it, then the light on its rim.
    color = tint + color * (1.0 - tint.a);
    color = vec4<f32>(color.rgb * (1.0 - shade), color.a);
    color += (vec4<f32>(1.0) - color) * light;
    // The body's edge, and past it the shadow it casts.
    let coverage = clamp(depth + 0.5, 0.0, 1.0);
    var shadow = bitcast<vec4<f32>>(load_filter_texel(texel_offset, at + 3u));
    if shadow.a > 0.0 && coverage < 1.0 {
        var unused = vec4<f32>(0.0);
        let from_shadow = lens_field(texel_offset, at, pos - body.zw, count, body.x, bezel, melds, &unused).x;
        let fade = clamp(0.5 - from_shadow / max(more.x, 0.001), 0.0, 1.0);
        shadow *= fade * fade * (3.0 - 2.0 * fade);
    } else {
        shadow = vec4<f32>(0.0);
    }
    return color * coverage + shadow * (1.0 - coverage);
}

// Keep in sync with FILTER_ATLAS_PADDING in vello_gpu/src/filter.rs.
const FILTER_ATLAS_PADDING: u32 = 6u;

// The layout of the header:
//   bits [0:4]   = filter_type   (5 bits)
//   bits [5:6]   = edge_mode     (2 bits, only for blur filters), currently ignored.
//   bits [7:10]  = n_decimations_x (4 bits, only for blur filters), only read on the CPU side.
//   bits [11:12] = n_linear_taps_x (2 bits, only for blur filters)
//   bit  [13]    = composite_original (only for drop shadows), only read on the CPU side.
//   bits [14:17] = n_decimations_y (4 bits, only for blur filters), only read on the CPU side.
//   bits [18:19] = n_linear_taps_y (2 bits, only for blur filters)
//   bit  [20]    = has_color_matrix (PATCH(diaryx): a color matrix follows the filter's own
//                  record), only read on the CPU side.
//   bit  [21]    = has_lens (PATCH(diaryx): a lens follows the filter's own record and its
//                  color matrix), only read on the CPU side.
//   bits [22:32] = reserved for future use

fn load_filter_texel(texel_offset: u32, texel_index: u32) -> vec4<u32> {
    let w = textureDimensions(filter_data).x;
    let flat_index = texel_offset + texel_index;
    return textureLoad(filter_data, flat_index_to_texture_coord(flat_index, w), 0);
}

/// Filter type stored in the packed header.
fn get_filter_type(texel0: vec4<u32>) -> u32 {
    return texel0.x & 0x1Fu;
}

/// Horizontal offset for an offset filter.
fn get_offset_dx(texel0: vec4<u32>) -> f32 {
    return bitcast<f32>(texel0.y);
}

/// Vertical offset for an offset filter.
fn get_offset_dy(texel0: vec4<u32>) -> f32 {
    return bitcast<f32>(texel0.z);
}

/// Flood color packed as RGBA8.
fn get_flood_color(texel0: vec4<u32>) -> u32 {
    return texel0.y;
}

struct FilterInstanceData {
    @location(0) source_origin: u32,
    @location(1) source_size: u32,
    @location(2) dest_origin: u32,
    @location(3) dest_size: u32,
    @location(4) dest_texture_size: u32,
    @location(5) filter_data_offset: u32,
    @location(6) original_origin: u32,
    @location(7) original_size: u32,
    @location(8) filter_pass_kind: u32,
}

struct FilterVertexOutput {
    @builtin(position) position: vec4<f32>,
    @interpolate(flat)
    @location(0) filter_data_offset: u32,
    @interpolate(flat)
    @location(1) source_origin: vec2<u32>,
    @interpolate(flat)
    @location(2) source_size: vec2<u32>,
    @interpolate(flat)
    @location(3) dest_origin: vec2<u32>,
    @interpolate(flat)
    @location(4) dest_size: vec2<u32>,
    @interpolate(flat)
    @location(5) original_origin: vec2<u32>,
    @interpolate(flat)
    @location(6) filter_pass_kind: u32,
}

@vertex
fn vs_main(
    @builtin(vertex_index) vertex_index: u32,
    instance: FilterInstanceData,
) -> FilterVertexOutput {
    let corner = quad_corner(vertex_index);
    let source_origin = unpack_u16_pair(instance.source_origin);
    let source_size = unpack_u16_pair(instance.source_size);
    let dest_origin = unpack_u16_pair(instance.dest_origin);
    let dest_size = unpack_u16_pair(instance.dest_size);
    let dest_texture_size = vec2<f32>(unpack_u16_pair(instance.dest_texture_size));
    let original_origin = unpack_u16_pair(instance.original_origin);
    let original_size = unpack_u16_pair(instance.original_size);

    // Decimated passes only write `dest_size`, but must also clear the bottom/right border
    // of stale pixels to transparent so our bilinear taps don't accidentally sample stale pixels.
    let render_size = min(original_size, dest_size + vec2(FILTER_ATLAS_PADDING));
    let pixel = vec2<f32>(dest_origin) + corner * vec2<f32>(render_size);
    let ndc = pixel_to_ndc(pixel, dest_texture_size);

    var out: FilterVertexOutput;
    out.position = vec4<f32>(ndc, 0.0, 1.0);
    out.filter_data_offset = instance.filter_data_offset;
    out.source_origin = source_origin;
    out.source_size = source_size;
    out.dest_origin = dest_origin;
    out.dest_size = dest_size;
    out.original_origin = original_origin;
    out.filter_pass_kind = instance.filter_pass_kind;
    return out;
}

// Sample a pixel from the source texture.
// Note: `rel_cord` needs to be positive and must not exceed the width/height of the image
// that is to be sampled.
fn sample_source(source_origin: vec2<u32>, rel_coord: vec2<f32>) -> vec4<f32> {
    let source_coord = vec2<u32>(vec2<i32>(source_origin) + vec2<i32>(rel_coord));
    return textureLoad(source_texture, source_coord, 0);
}

// Same as `sample_source`, but with bounds checking.
fn sample_source_checked(
    source_origin: vec2<u32>,
    source_size: vec2<u32>,
    rel_coord: vec2<f32>,
) -> vec4<f32> {
    if rel_coord.x < 0.0 || rel_coord.x >= f32(source_size.x) || rel_coord.y < 0.0
        || rel_coord.y >= f32(source_size.y) {
        return vec4<f32>(0.0);
    }

    return sample_source(source_origin, rel_coord);
}

@fragment
fn fs_main(
    @interpolate(flat)
    @location(0) filter_data_offset: u32,
    @interpolate(flat)
    @location(1) source_origin: vec2<u32>,
    @interpolate(flat)
    @location(2) source_size: vec2<u32>,
    @interpolate(flat)
    @location(3) dest_origin: vec2<u32>,
    @interpolate(flat)
    @location(4) dest_size: vec2<u32>,
    @interpolate(flat)
    @location(5) original_origin: vec2<u32>,
    @interpolate(flat)
    @location(6) filter_pass_kind: u32,
    @builtin(position) position: vec4<f32>,
) -> @location(0) vec4<f32> {
    let frag_coord = vec2<u32>(position.xy);
    let rel_coord = vec2<f32>(frag_coord - dest_origin);
    // See the comment in `vs_main`.
    if rel_coord.x >= f32(dest_size.x) || rel_coord.y >= f32(dest_size.y) {
        return vec4<f32>(0.0);
    }

    switch filter_pass_kind {
        case PASS_COPY { return sample_source(source_origin, rel_coord); }
        case PASS_FLOOD {
            let filter_texel0 = load_filter_texel(filter_data_offset, 0u);
            return unpack4x8unorm(get_flood_color(filter_texel0));
        }
        case PASS_OFFSET {
            let filter_texel0 = load_filter_texel(filter_data_offset, 0u);
            var dxdy: vec2<f32>;

            if get_filter_type(filter_texel0) == FILTER_TYPE_DROP_SHADOW {
                let filter_texel2 = load_filter_texel(filter_data_offset, 2u);
                dxdy = get_drop_shadow_offset(filter_texel2);
            } else {
                dxdy = vec2<f32>(get_offset_dx(filter_texel0), get_offset_dy(filter_texel0));
            }

            // CPU version uses normal round but WGSL round with ties even, so we use floor + 0.5 instead.
            return sample_source_checked(source_origin, source_size, rel_coord - floor(dxdy + 0.5));
        }
        case PASS_DOWNSCALE {
            return downscale(
                    source_texture,
                    linear_sampler,
                    position,
                    source_origin,
                    dest_origin,
                    vec2<bool>(true, true),
                );
        }
        case PASS_BLUR_H {
            let filter_texel0 = load_filter_texel(filter_data_offset, 0u);
            let filter_texel1 = load_filter_texel(filter_data_offset, 1u);
            return gaussian_blur(
                    source_texture,
                    linear_sampler,
                    source_origin,
                    rel_coord,
                    BLUR_HORIZONTAL,
                    get_center_weight_x(filter_texel0),
                    get_linear_weights_x(filter_texel0, filter_texel1),
                    get_linear_offsets_x(filter_texel1),
                    get_n_linear_taps_x(filter_texel0),
                );
        }
        case PASS_BLUR_V {
            let filter_texel0 = load_filter_texel(filter_data_offset, 0u);
            let filter_texel1 = load_filter_texel(filter_data_offset, 1u);
            let filter_texel2 = load_filter_texel(filter_data_offset, 2u);
            let filter_texel3 = load_filter_texel(filter_data_offset, 3u);
            let use_y_kernel = get_filter_type(filter_texel0) == FILTER_TYPE_GAUSSIAN_BLUR;
            let center_weight = select(
                    get_center_weight_x(filter_texel0),
                    get_center_weight_y(filter_texel2),
                    use_y_kernel,
                );
            let linear_weights = select(
                    get_linear_weights_x(filter_texel0, filter_texel1),
                    get_linear_weights_y(filter_texel2),
                    use_y_kernel,
                );
            let linear_offsets = select(
                    get_linear_offsets_x(filter_texel1),
                    get_linear_offsets_y(filter_texel3),
                    use_y_kernel,
                );
            let n_linear_taps = select(
                    get_n_linear_taps_x(filter_texel0),
                    get_n_linear_taps_y(filter_texel0),
                    use_y_kernel,
                );
            return gaussian_blur(
                    source_texture,
                    linear_sampler,
                    source_origin,
                    rel_coord,
                    BLUR_VERTICAL,
                    center_weight,
                    linear_weights,
                    linear_offsets,
                    n_linear_taps,
                );
        }
        case PASS_UPSCALE {
            return upscale(
                    source_texture,
                    linear_sampler,
                    position,
                    source_origin,
                    dest_origin,
                    vec2<bool>(true, true),
                );
        }
        case PASS_COMPOSITE_DROP_SHADOW {
            let filter_texel2 = load_filter_texel(filter_data_offset, 2u);
            return composite_drop_shadow(
                    source_texture,
                    original_texture,
                    source_origin,
                    original_origin,
                    rel_coord,
                    filter_texel2,
                );
        }
        case PASS_COLORIZE {
            let filter_texel2 = load_filter_texel(filter_data_offset, 2u);
            return colorize_drop_shadow(source_texture, source_origin, rel_coord, filter_texel2);
        }
        case PASS_DOWNSCALE_X {
            return downscale(
                    source_texture,
                    linear_sampler,
                    position,
                    source_origin,
                    dest_origin,
                    vec2<bool>(true, false),
                );
        }
        case PASS_DOWNSCALE_Y {
            return downscale(
                    source_texture,
                    linear_sampler,
                    position,
                    source_origin,
                    dest_origin,
                    vec2<bool>(false, true),
                );
        }
        case PASS_UPSCALE_X {
            return upscale(
                    source_texture,
                    linear_sampler,
                    position,
                    source_origin,
                    dest_origin,
                    vec2<bool>(true, false),
                );
        }
        case PASS_UPSCALE_Y {
            return upscale(
                    source_texture,
                    linear_sampler,
                    position,
                    source_origin,
                    dest_origin,
                    vec2<bool>(false, true),
                );
        }
        case PASS_COLOR_MATRIX {
            return apply_color_matrix(filter_data_offset, sample_source(source_origin, rel_coord));
        }
        case PASS_LENS {
            return apply_lens(filter_data_offset, source_origin, source_size, rel_coord);
        }
        // Shouldn't be reached.
        default { return vec4<f32>(0.0); }
    }
}
