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

/// PATCH(diaryx): the glass a backdrop filter asks to be seen through.
///
/// anyrender has no effect for glass, and its filter types are published, so a backdrop
/// filter carries glass as a step that cannot be mistaken for itself: a convolution of no
/// columns and no rows, whose values are (blitz-paint's `Glass::effect` writes them)
///
/// ```text
/// refraction bezel highlight dispersion rim bleed shade
/// melds(0|1) smooth  shadow(dx dy blur  r g b a)
/// then for each pane: x0 y0 x1 y1 radius  tint(r g b a)
/// ```
///
/// in the coordinates of the layer, colors premultiplied. One of no columns and a row is a
/// material of glass (`vello_gpu::Material`): its numbers, how near its panes join, then each
/// pane as above. `convert_filter` skips the step, as
/// it skips any convolution.
pub(crate) fn backdrop_lens(backdrop_filter: &Filter) -> Option<vello_gpu::Lens> {
    const HEADER: usize = 16;
    const PANE: usize = 9;
    let (values, is_material) = backdrop_filter
        .nodes()
        .iter()
        .find_map(|node| match &node.effect {
            FilterEffect::ConvolveMatrix(kernel) if kernel.columns == 0 && kernel.rows <= 1 => {
                Some((&kernel.values, kernel.rows == 1))
            }
            _ => None,
        })?;
    let header = if is_material {
        vello_gpu::Material::LEN + 1
    } else {
        HEADER
    };
    if values.len() < header + PANE {
        return None;
    }
    let panes = values[header..]
        .chunks_exact(PANE)
        .map(|pane| vello_gpu::Pane {
            rect: kurbo::Rect::new(
                pane[0].into(),
                pane[1].into(),
                pane[2].into(),
                pane[3].into(),
            ),
            radius: pane[4],
            tint: [pane[5], pane[6], pane[7], pane[8]],
        })
        .collect();
    if is_material {
        let (material, rest) = values.split_first_chunk()?;
        return Some(vello_gpu::Lens {
            panes,
            refraction: 0.0,
            bezel: 0.0,
            highlight: 0.0,
            dispersion: 0.0,
            rim: 0.0,
            bleed: 0.0,
            shade: 0.0,
            meld: Some(vello_gpu::Meld {
                smooth: rest[0],
                shadow_offset: (0.0, 0.0),
                shadow_blur: 0.0,
                shadow: [0.0; 4],
            }),
            material: Some(vello_gpu::Material(*material)),
        });
    }
    Some(vello_gpu::Lens {
        panes,
        refraction: values[0],
        bezel: values[1],
        highlight: values[2],
        dispersion: values[3],
        rim: values[4],
        bleed: values[5],
        shade: values[6],
        meld: (values[7] != 0.0).then(|| vello_gpu::Meld {
            smooth: values[8],
            shadow_offset: (values[9], values[10]),
            shadow_blur: values[11],
            shadow: [values[12], values[13], values[14], values[15]],
        }),
        material: None,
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
