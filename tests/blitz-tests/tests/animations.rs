use blitz_dom::DocumentConfig;
use blitz_html::{HtmlDocument, HtmlProvider};

/// Regression test for https://github.com/DioxusLabs/blitz/issues/407
///
/// `resolve_stylist` used to panic with "invalid key" when a CSS-animated node
/// was removed between two `resolve` calls. Verify the second resolve is safe.
#[test]
fn resolve_does_not_panic_after_removing_animated_node() {
    let html = r#"
        <style>
          @keyframes pulse { 0% { opacity: 1; } 100% { opacity: 0.5; } }
          .pulse { animation: pulse 2s infinite; }
        </style>
        <div id="pulse-node" class="pulse">animated</div>
    "#;

    let mut doc = HtmlDocument::from_html(html, DocumentConfig::default());
    doc.resolve(0.0);

    let pulse_id = doc.get_element_by_id("pulse-node");
    if let Some(id) = pulse_id {
        doc.mutate().remove_and_drop_node(id);
    }

    // Must not panic: stale animation entry should be skipped safely.
    doc.resolve(0.1);
}

/// An animation runs from its first keyframe to its end, and the style it
/// leaves is the element's own: for an element in a slot of the node storage
/// that another animated element was dropped from, too.
#[test]
fn an_animation_ends_in_a_reused_slot_too() {
    let html = r#"
        <style>
          @keyframes rise { from { opacity: 0; } to { opacity: 1; } }
          .rise { animation: rise 1s linear; }
        </style>
        <div id="place"></div>
    "#;
    let config = DocumentConfig {
        html_parser_provider: Some(std::sync::Arc::new(HtmlProvider)),
        ..Default::default()
    };
    let mut doc = HtmlDocument::from_html(html, config);
    doc.resolve(0.0);
    let place = doc.get_element_by_id("place").unwrap();

    for start in [1.0, 1.5] {
        doc.mutate()
            .set_inner_html(place, r#"<p id="risen" class="rise">up</p>"#);
        let risen = doc.get_element_by_id("risen").unwrap();
        for (after, opacity) in [(0.0, 0.0), (0.25, 0.25)] {
            doc.resolve(start + after);
            let styles = doc.get_node(risen).unwrap().primary_styles().unwrap();
            assert_eq!(
                styles.get_effects().opacity,
                opacity,
                "{after}s after {start}s"
            );
            assert!(doc.is_animating());
        }
        if start == 1.5 {
            doc.resolve(start + 2.0);
            let styles = doc.get_node(risen).unwrap().primary_styles().unwrap();
            assert_eq!(styles.get_effects().opacity, 1.0);
            assert!(!doc.is_animating());
        }
    }
}
