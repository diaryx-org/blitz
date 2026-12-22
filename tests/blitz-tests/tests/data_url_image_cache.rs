//! An `<img>` given one `data:` URL after another, as an editor that draws a paragraph as a
//! picture gives it at each keystroke: the images it no longer shows are not kept for ever.

use blitz_dom::DocumentConfig;
use blitz_dom::node::{ImageData, SpecialElementData};
use blitz_html::HtmlDocument;
use blitz_traits::net::{Bytes, NetHandler, NetProvider, Request};
use std::sync::Arc;

/// Answers every request at once with a picture as wide as the URL's last number.
struct Pictures;

impl NetProvider for Pictures {
    fn fetch(&self, _doc_id: usize, request: Request, handler: Box<dyn NetHandler>) {
        let url = request.url.to_string();
        let width = url.rsplit('w').next().unwrap();
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="10"><rect width="5" height="5"/></svg>"#
        );
        handler.bytes(url, Bytes::from(svg));
    }
}

fn shown_width(doc: &HtmlDocument, id: &str) -> f32 {
    let node = doc.get_node(doc.get_element_by_id(id).unwrap()).unwrap();
    match &node.element_data().unwrap().special_data {
        SpecialElementData::Image(image) => match &**image {
            ImageData::Svg(svg) => svg.tree.size().width(),
            _ => panic!("not an SVG"),
        },
        _ => panic!("no image"),
    }
}

#[test]
fn images_of_data_urls_no_longer_shown_are_let_go() {
    let mut doc = HtmlDocument::from_html(
        r#"<img id="still" src="data:image/svg+xml,w7"><img id="typed" src="http://a.test/w8">"#,
        DocumentConfig {
            base_url: Some("http://a.test/".to_string()),
            net_provider: Some(Arc::new(Pictures)),
            ..Default::default()
        },
    );
    doc.resolve(0.0);
    let typed = doc.get_element_by_id("typed").unwrap();
    for width in 100..600 {
        doc.mutate().set_attribute(
            typed,
            blitz_dom::qual_name!("src"),
            &format!("data:image/svg+xml,w{width}"),
        );
        doc.resolve(0.0);
        assert_eq!(shown_width(&doc, "typed"), width as f32);
    }
    let kept = doc.cached_image_count();
    assert!(kept <= 40, "{kept} images kept for the two shown");

    // One still shown is kept, and so is one that came from the network.
    assert_eq!(shown_width(&doc, "still"), 7.0);
    doc.mutate()
        .set_attribute(typed, blitz_dom::qual_name!("src"), "http://a.test/w8");
    doc.resolve(0.0);
    assert_eq!(shown_width(&doc, "typed"), 8.0);
}
