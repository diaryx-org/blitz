use anyrender::filters::{EdgeMode, Filter, FilterEffect};
use vello_common::filter_effects::FilterPrimitive;

pub(crate) fn convert_filter(filter: &Filter) -> Option<vello_common::filter_effects::Filter> {
    let nodes = filter.nodes();
    if nodes.is_empty() {
        return None;
    }

    // Vello GPU only supports single-node filters at the moment
    // PATCH(diaryx): every step of the filter, in order, not the first alone; vello_gpu draws a
    // first step and the color matrices after it. A step it cannot draw is skipped.
    let mut graph = vello_common::filter_effects::FilterGraph::new();
    let mut output = None;
    for node in nodes {
        if let Some(primitive) = convert_filter_effect(&node.effect) {
            output = Some(graph.add(primitive, None));
        }
    }
    graph.set_output(output?);
    Some(vello_common::filter_effects::Filter {
        graph: std::sync::Arc::new(graph),
    })
}

pub(crate) fn convert_filter_effect(effect: &FilterEffect) -> Option<FilterPrimitive> {
    Some(match effect {
        FilterEffect::Flood(color) => FilterPrimitive::Flood { color: *color },
        FilterEffect::GaussianBlur(blur) => FilterPrimitive::GaussianBlur {
            std_deviation_x: blur.std_deviation_x,
            std_deviation_y: blur.std_deviation_y,
            edge_mode: convert_edge_mode(blur.edge_mode),
        },
        // Vello has one standard deviation for both axes.
        FilterEffect::DropShadow(shadow) if shadow.std_deviation_x != shadow.std_deviation_y => {
            return None;
        }
        FilterEffect::DropShadow(shadow) => FilterPrimitive::DropShadow {
            dx: shadow.dx,
            dy: shadow.dy,
            std_deviation: shadow.std_deviation_x,
            color: shadow.color,
            edge_mode: convert_edge_mode(shadow.edge_mode),
        },
        FilterEffect::Offset(offset) => FilterPrimitive::Offset {
            dx: offset.x as f32,
            dy: offset.y as f32,
        },
        // PATCH(diaryx): vello_gpu draws a color matrix.
        FilterEffect::ColorMatrix(matrix) => FilterPrimitive::ColorMatrix { matrix: matrix.0 },
        FilterEffect::Blend(_mode) => return None, //FilterPrimitive::Blend { mode: *mode },
        FilterEffect::ComponentTransfer(_component_transfer_filter) => return None,
        FilterEffect::Composite(_composite_operator) => return None,
        FilterEffect::Morphology(_morphology_filter) => return None,
        FilterEffect::ConvolveMatrix(_convolution_kernel) => return None,
        FilterEffect::Turbulence(_turbulence_filter) => return None,
        FilterEffect::DisplacementMap(_displacement_map_filter) => return None,
        FilterEffect::Image(_external_image_source) => return None,
        FilterEffect::Tile => return None,
        FilterEffect::DiffuseLighting(_diffuse_lighting_filter) => return None,
        FilterEffect::SpecularLighting(_specular_lighting_filter) => return None,
    })
}

/// PATCH(diaryx): the pane of glass a backdrop filter asks to be seen through, for a layer
/// clipped to `clip`.
///
/// anyrender has no effect for glass, so a backdrop filter asks for one with the two SVG
/// primitives a page would build it from, neither of which is drawn as itself: a
/// `DisplacementMap`, whose `scale` is how far the rim displaces what is under it, and a
/// `SpecularLighting` after it, whose `surface_scale` is the width of the rim's bevel, whose
/// `specular_constant` is the brightness of the light on it, and whose `kernel_unit_length` is
/// how far the colors part there. The map and the lit surface are the pane's own bevel, which
/// vello_gpu works out from its shape: `clip` as a rounded rectangle, its bounding box if it
/// is not one. Its corners are taken as circles, of the smallest of their radii.
pub(crate) fn backdrop_lens(
    backdrop_filter: &Filter,
    clip: &impl kurbo::Shape,
) -> Option<vello_gpu::Lens> {
    let mut refraction = None;
    let (mut bezel, mut highlight, mut dispersion) = (0.0, 0.0, 0.0);
    for node in backdrop_filter.nodes() {
        match &node.effect {
            FilterEffect::DisplacementMap(map) => refraction = Some(map.scale),
            FilterEffect::SpecularLighting(light) => {
                bezel = light.surface_scale;
                highlight = light.specular_constant;
                dispersion = light.kernel_unit_length;
            }
            _ => {}
        }
    }
    let refraction = refraction?;

    let (rect, radius) = match clip.as_rounded_rect() {
        Some(round) => {
            let radii = round.radii();
            let radius = radii
                .top_left
                .min(radii.top_right)
                .min(radii.bottom_right)
                .min(radii.bottom_left);
            (round.rect(), radius)
        }
        None => (clip.bounding_box(), 0.0),
    };
    Some(vello_gpu::Lens {
        rect,
        radius: radius as f32,
        bezel,
        refraction,
        highlight,
        dispersion,
    })
}

fn convert_edge_mode(edge_mode: EdgeMode) -> vello_common::filter_effects::EdgeMode {
    match edge_mode {
        EdgeMode::Duplicate => vello_common::filter_effects::EdgeMode::Duplicate,
        EdgeMode::Wrap => vello_common::filter_effects::EdgeMode::Wrap,
        EdgeMode::Mirror => vello_common::filter_effects::EdgeMode::Mirror,
        EdgeMode::None => vello_common::filter_effects::EdgeMode::None,
    }
}
