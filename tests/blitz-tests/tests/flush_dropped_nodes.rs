//! A mutator defers some work on inserted nodes to when it is flushed: resetting a form
//! control's form owner, processing a `<style>` element's sheet, and reading the `<title>`.
//! A node inserted and then dropped before the flush, in one batch of mutations as Dioxus
//! sends them, is gone by then; the flush skips it instead of indexing the slab with its id
//! ("invalid SlotMap key used").

use blitz_dom::{DocumentConfig, QualName, qual_name};
use blitz_html::{HtmlDocument, HtmlProvider};
use blitz_traits::shell::{ColorScheme, Viewport};
use std::sync::Arc;

fn doc() -> HtmlDocument {
    HtmlDocument::from_html(
        r#"<!doctype html><html><head></head><body><form id="form"></form></body></html>"#,
        DocumentConfig {
            viewport: Some(Viewport::new(800, 600, 1.0, ColorScheme::Light)),
            html_parser_provider: Some(Arc::new(HtmlProvider) as _),
            ..Default::default()
        },
    )
}

fn insert_and_drop_in_one_batch(name: QualName, parent_selector: &str) {
    let mut doc = doc();
    doc.resolve(0.0);
    let parent = doc.query_selector(parent_selector).unwrap().unwrap();
    {
        let mut mutr = doc.mutate();
        let node = mutr.create_element(name, vec![]);
        mutr.append_children(parent, &[node]);
        mutr.remove_and_drop_node(node);
    } // The flush runs here.
    doc.resolve(0.0);
}

#[test]
fn form_control_dropped_before_flush() {
    insert_and_drop_in_one_batch(qual_name!("input", html), "#form");
}

#[test]
fn style_element_dropped_before_flush() {
    insert_and_drop_in_one_batch(qual_name!("style", html), "head");
}

#[test]
fn title_element_dropped_before_flush() {
    insert_and_drop_in_one_batch(qual_name!("title", html), "head");
}
