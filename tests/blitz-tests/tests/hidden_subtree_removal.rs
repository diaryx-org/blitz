//! A box nested in a removed subtree can have a layout parent outside it: an
//! inline-block inside a `<span>` is a layout child of the inline root the
//! span is in. Under `display: none` nothing rebuilds that root's layout
//! children, so the removal itself has to take the box out of them, or the
//! list names a node that has left the slab ("layout child … is not in the
//! slab", and a panic for whatever lays it out when the root is shown).

use blitz_dom::{DocumentConfig, qual_name};
use blitz_html::{HtmlDocument, HtmlProvider};
use blitz_traits::shell::{ColorScheme, Viewport};
use std::sync::Arc;

#[test]
fn removed_subtree_leaves_a_hidden_inline_root_no_dead_layout_child() {
    let mut doc = HtmlDocument::from_html(
        r#"<!doctype html><div id="panel">
            <div id="root">text <span id="span"><b style="display: inline-block; width: 5px; height: 5px"></b></span></div>
        </div>"#,
        DocumentConfig {
            viewport: Some(Viewport::new(800, 600, 1.0, ColorScheme::Light)),
            html_parser_provider: Some(Arc::new(HtmlProvider) as _),
            ..Default::default()
        },
    );
    doc.resolve(0.0);
    let id = |doc: &HtmlDocument, selector: &str| doc.query_selector(selector).unwrap().unwrap();
    let (panel, root, span) = (id(&doc, "#panel"), id(&doc, "#root"), id(&doc, "#span"));

    doc.mutate()
        .set_attribute(panel, qual_name!("style"), "display: none");
    doc.resolve(0.0);
    doc.mutate().remove_and_drop_node(span);
    doc.resolve(0.0);

    let layout_children = doc.get_node(root).unwrap().layout_children.borrow().clone();
    for child in layout_children.unwrap_or_default() {
        assert!(
            doc.get_node(child).is_some(),
            "{child:?} is not in the slab"
        );
    }

    doc.mutate().set_attribute(panel, qual_name!("style"), "");
    doc.resolve(0.0);
}
