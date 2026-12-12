//! An SVG `<img>` drawn from kept pixels (`blitz-paint`'s `svg-raster-cache`) looks as it
//! does drawn from its paths: on its first paint, on later ones, at a size a little off the
//! one its pixels were made at (drawn stretched, then made again), and at another size
//! altogether.

use anyrender::render_to_buffer;
use anyrender_vello_cpu::VelloCpuImageRenderer;
use blitz_dom::DocumentConfig;
use blitz_dom::node::{ImageData, SpecialElementData, SvgImageData};
use blitz_html::{HtmlDocument, HtmlProvider};
use blitz_paint::paint_scene;
use blitz_traits::shell::{ColorScheme, Viewport};
use std::sync::Arc;

const SIZE: usize = 240;

// The left half red, the right half white at half opacity.
const SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="50" preserveAspectRatio="none"><rect width="50" height="50" fill="red"/><rect x="50" width="50" height="50" fill="white" fill-opacity="0.5"/></svg>"#;

/// The page, blue, with the picture at (10, 20) in a box of `width` by `height`.
fn paint(svg: &SvgImageData, width: u32, height: u32) -> Vec<u8> {
    let html = format!(
        r#"<html><body style="margin:0; background:#0000ff;">
            <img id="pic" style="position:absolute; left:10px; top:20px; width:{width}px; height:{height}px;">
        </body></html>"#
    );
    let mut doc = HtmlDocument::from_html(
        &html,
        DocumentConfig {
            viewport: Some(Viewport::new(
                SIZE as u32,
                SIZE as u32,
                1.0,
                ColorScheme::Light,
            )),
            html_parser_provider: Some(Arc::new(HtmlProvider) as _),
            ..Default::default()
        },
    );
    doc.resolve(0.0);
    let id = doc.query_selector("#pic").unwrap().expect("#pic");
    doc.get_node_mut(id)
        .unwrap()
        .element_data_mut()
        .unwrap()
        .special_data = SpecialElementData::Image(Box::new(ImageData::Svg(svg.clone())));
    doc.resolve(0.0);
    render_to_buffer::<VelloCpuImageRenderer, _>(
        |scene| paint_scene(scene, doc.as_mut(), 1.0, SIZE as u32, SIZE as u32, 0, 0),
        SIZE as u32,
        SIZE as u32,
    )
}

fn pixel(buffer: &[u8], x: usize, y: usize) -> [u8; 3] {
    let at = (y * SIZE + x) * 4;
    [buffer[at], buffer[at + 1], buffer[at + 2]]
}

/// The picture fills a box of `width` by `height` at (10, 20), and nothing else.
fn assert_picture(buffer: &[u8], width: usize, height: usize, when: &str) {
    const RED: [u8; 3] = [255, 0, 0];
    const BLUE: [u8; 3] = [0, 0, 255];
    let (right, bottom) = (10 + width, 20 + height);
    let middle = 20 + height / 2;
    assert_eq!(pixel(buffer, 12, 22), RED, "{when}: top left");
    assert_eq!(pixel(buffer, 12, bottom - 2), RED, "{when}: bottom left");
    assert_eq!(
        pixel(buffer, 10 + width / 2 - 2, middle),
        RED,
        "{when}: left of the middle"
    );
    // Half white over the page's blue.
    let shade = pixel(buffer, right - 2, middle);
    assert!(
        (126..=129).contains(&shade[0]) && shade[0] == shade[1] && shade[2] == 255,
        "{when}: the right half is the page seen through half white, got {shade:?}"
    );
    assert_eq!(pixel(buffer, 12, bottom + 2), BLUE, "{when}: below");
    assert_eq!(
        pixel(buffer, right + 2, middle),
        BLUE,
        "{when}: to the right"
    );
    assert_eq!(pixel(buffer, 8, middle), BLUE, "{when}: to the left");
    assert_eq!(pixel(buffer, 12, 18), BLUE, "{when}: above");
}

#[test]
fn kept_pixels_look_as_the_paths_do() {
    let svg = SvgImageData::from_data(SVG.as_bytes(), &usvg::Options::default()).unwrap();

    let first = paint(&svg, 100, 50);
    assert_picture(&first, 100, 50, "first paint");
    assert_eq!(paint(&svg, 100, 50), first, "a second paint is the first");

    // Two pixels taller: within what is drawn stretched, and made again on the next paint.
    assert_picture(&paint(&svg, 100, 52), 100, 52, "a little taller");
    assert_picture(&paint(&svg, 100, 52), 100, 52, "a little taller, again");

    // Twice the size: from its paths, then from new pixels.
    assert_picture(&paint(&svg, 200, 100), 200, 100, "twice the size");
    assert_picture(&paint(&svg, 200, 100), 200, 100, "twice the size, again");
}
