//! A container lays a child out again when the size it gives the child
//! changes, without the child carrying any damage of its own. The child's
//! scrollable overflow still has to be resolved again: painting culls a box
//! by it, so with the overflow of the old layout a box out of view took the
//! content hanging out of it into view along.

use anyrender::render_to_buffer;
use anyrender_vello_cpu::VelloCpuImageRenderer;
use blitz_dom::{DocumentConfig, qual_name};
use blitz_html::{HtmlDocument, HtmlProvider};
use blitz_paint::paint_scene;
use blitz_traits::shell::{ColorScheme, Viewport};
use std::sync::Arc;

fn doc(html: &str) -> HtmlDocument {
    let mut doc = HtmlDocument::from_html(
        html,
        DocumentConfig {
            viewport: Some(Viewport::new(100, 100, 1.0, ColorScheme::Light)),
            html_parser_provider: Some(Arc::new(HtmlProvider) as _),
            ..Default::default()
        },
    );
    doc.resolve(0.0);
    doc
}

fn set_style(doc: &mut HtmlDocument, selector: &str, style: &str) {
    let node_id = doc.query_selector(selector).unwrap().unwrap();
    doc.mutate()
        .set_attribute(node_id, qual_name!("style"), style);
    doc.resolve(0.0);
}

/// `#box` flexes to the height `#top` leaves it and is otherwise untouched.
/// Its child hangs a fixed distance below its bottom edge.
const HTML: &str = r#"<html><body style="margin: 0">
    <div style="display: flex; flex-direction: column; height: 100px; margin-top: -110px">
        <div id="top" style="flex: none; height: 90px"></div>
        <div id="box" style="flex: 1; min-height: 0; position: relative; width: 50px">
            <div style="position: absolute; top: calc(100% + 30px); width: 50px; height: 50px; background: #00f"></div>
        </div>
    </div>
</body></html>"#;

#[test]
fn overflow_follows_a_box_its_container_resized() {
    let mut doc = doc(HTML);
    let node_id = doc.query_selector("#box").unwrap().unwrap();
    let overflow = |doc: &HtmlDocument| doc.get_node(node_id).unwrap().scrollable_overflow().y1;
    assert_eq!(overflow(&doc), 90.0);

    set_style(&mut doc, "#top", "flex: none; height: 0");
    assert_eq!(
        doc.get_node(node_id).unwrap().final_layout().size.height,
        100.0
    );
    assert_eq!(overflow(&doc), 180.0);
}

#[test]
fn content_hanging_out_of_a_resized_box_out_of_view_is_painted() {
    let mut doc = doc(HTML);
    set_style(&mut doc, "#top", "flex: none; height: 0");

    // The flex column is above the viewport, and the child 20px into it.
    let buffer = render_to_buffer::<VelloCpuImageRenderer, _>(
        |scene| paint_scene(scene, &mut doc, 1.0, 100, 100, 0, 0),
        100,
        100,
    );
    let idx = (40 * 100 + 25) * 4;
    assert_eq!(buffer[idx..idx + 3], [0, 0, 255]);
}
