//! A node whose `display` changes so that it has no box of its own any more
//! (`display: contents`, or an inline box in an inline formatting context)
//! hands its children to an ancestor's layout. It must not keep the layout
//! children it was last constructed with: nothing rebuilds that list, which
//! names boxes that now have another layout parent (a debug assertion in
//! `resolve`), and nodes that are gone once one of them is removed.

use blitz_dom::{DocumentConfig, qual_name};
use blitz_html::{HtmlDocument, HtmlProvider};
use blitz_traits::shell::{ColorScheme, Viewport};
use std::sync::Arc;

/// Resolve `html`, give `#target` the `display`, then remove `#child`.
fn change_display_then_remove_child(html: &str, display: &str) {
    let mut doc = HtmlDocument::from_html(
        html,
        DocumentConfig {
            viewport: Some(Viewport::new(800, 600, 1.0, ColorScheme::Light)),
            html_parser_provider: Some(Arc::new(HtmlProvider) as _),
            ..Default::default()
        },
    );
    doc.resolve(0.0);
    let target = doc.query_selector("#target").unwrap().unwrap();
    let child = doc.query_selector("#child").unwrap().unwrap();
    assert!(
        doc.get_node(target)
            .unwrap()
            .layout_children
            .borrow()
            .is_some()
    );

    doc.mutate()
        .set_attribute(target, qual_name!("style"), &format!("display: {display}"));
    doc.resolve(0.0);
    assert!(
        doc.get_node(target)
            .unwrap()
            .layout_children
            .borrow()
            .is_none()
    );

    doc.mutate().remove_and_drop_node(child);
    doc.resolve(0.0);
}

#[test]
fn block_to_contents() {
    change_display_then_remove_child(
        r#"<!doctype html><div><div id="target"><p id="child"></p></div></div>"#,
        "contents",
    );
}

#[test]
fn block_to_inline() {
    change_display_then_remove_child(
        r#"<!doctype html><div>text <span id="target" style="display: block">
            x <b id="child" style="display: inline-block; width: 5px; height: 5px"></b>
        </span></div>"#,
        "inline",
    );
}
