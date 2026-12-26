//! A scroller pulled past an end by a hand stretches, less the further it is pulled, and
//! springs back once it is let go. A mouse wheel and a script stop at the end.

use blitz_dom::ScrollBehavior;
use blitz_test_harness::Harness;
use blitz_traits::events::BlitzWheelPhase::{Ended, Moved, Started};
use blitz_traits::events::BlitzWheelSource::{Finger, Momentum, Wheel};
use std::time::Duration;

/// A 200px scroller over 1000px of content, in a page that does not scroll.
fn page(style: &str) -> Harness {
    Harness::from_html(&format!(
        r#"<html><body style="margin:0">
            <div id="list" style="width:200px; height:200px; overflow:auto; {style}">
                <div id="rows" style="height:1000px"></div>
            </div>
        </body></html>"#
    ))
}

fn offset(harness: &Harness, selector: &str) -> f64 {
    let node = harness.node(selector);
    harness.base().get_node(node).unwrap().scroll_offset().y
}

/// Run frames until the scroller has been still for a while, returning the least and greatest
/// offsets seen.
fn settle(harness: &mut Harness, selector: &str) -> (f64, f64) {
    let mut seen = (f64::MAX, f64::MIN);
    let (mut last, mut still) = (f64::NAN, 0);
    for _ in 0..400 {
        std::thread::sleep(Duration::from_millis(8));
        harness.tick(0.008);
        let at = offset(harness, selector);
        seen = (seen.0.min(at), seen.1.max(at));
        still = if at == last { still + 1 } else { 0 };
        last = at;
        if still == 10 {
            return seen;
        }
    }
    panic!("still moving at {last}");
}

/// A finger put down and moved slowly, by `steps` of `dy`, and held.
fn pull(harness: &mut Harness, dy: f32, steps: u32) {
    harness.touch_down(0, 100.0, 100.0);
    for i in 1..=steps {
        harness.touch_move(0, 100.0, 100.0 + dy * i as f32);
    }
}

/// Lift the finger once it has rested, so that it throws nothing.
fn rest_and_lift(harness: &mut Harness, y: f32) {
    std::thread::sleep(Duration::from_millis(120));
    harness.touch_up(0, 100.0, y);
}

#[test]
fn a_finger_stretches_a_scroller_past_its_start_and_it_springs_back() {
    let mut harness = page("");
    pull(&mut harness, 10.0, 5);
    let near = offset(&harness, "#list");
    assert!(near < -10.0 && near > -50.0, "stretched to {near}");
    // Held there, whatever frames go by and however the page is laid out.
    std::thread::sleep(Duration::from_millis(30));
    harness.tick(0.03);
    let rows = harness.node("#rows");
    harness
        .base_mut()
        .mutate()
        .set_style_property(rows, "height", "900px");
    harness.pump();
    assert_eq!(offset(&harness, "#list"), near);
    // The finger has pulled 40px past its slop; 50 more gives less for each.
    for i in 6..=10 {
        harness.touch_move(0, 100.0, 100.0 + 10.0 * i as f32);
    }
    let far = offset(&harness, "#list");
    assert!(far < near && far > near * 90.0 / 40.0, "{near} then {far}");

    rest_and_lift(&mut harness, 200.0);
    settle(&mut harness, "#list");
    assert_eq!(offset(&harness, "#list"), 0.0);
}

#[test]
fn a_pull_let_back_in_scrolls_from_the_end() {
    let mut harness = page("");
    pull(&mut harness, 10.0, 5);
    // 40px back up lets in most of the 40 or 50px pulled; 60 more scrolls.
    harness.touch_move(0, 100.0, 50.0);
    let at = offset(&harness, "#list");
    assert!((40.0..=60.0).contains(&at), "scrolled to {at}");
}

#[test]
fn a_tap_that_wobbles_at_the_end_of_a_list_is_still_a_tap() {
    let mut harness = page("");
    harness.touch_down(0, 100.0, 100.0);
    harness.touch_move(0, 100.0, 106.0);
    assert_eq!(offset(&harness, "#list"), 0.0);
}

#[test]
fn a_throw_carries_past_the_end_and_comes_back() {
    let mut harness = page("");
    let list = harness.node("#list");
    harness
        .base_mut()
        .scroll_to(list, 0.0, 700.0, ScrollBehavior::Instant);
    harness.touch_down(0, 100.0, 180.0);
    harness.touch_move(0, 100.0, 170.0);
    std::thread::sleep(Duration::from_millis(20));
    harness.touch_move(0, 100.0, 120.0);
    harness.touch_up(0, 100.0, 120.0);
    assert!(offset(&harness, "#list") < 800.0);
    let (_, furthest) = settle(&mut harness, "#list");
    assert!(
        furthest > 805.0 && furthest <= 900.0,
        "went as far as {furthest}"
    );
    assert_eq!(offset(&harness, "#list"), 800.0);
}

#[test]
fn a_trackpad_holds_its_stretch_until_the_fingers_lift() {
    let mut harness = page("");
    harness.wheel_gesture_at(50.0, 50.0, 0.0, 20.0, Started, Finger);
    harness.wheel_gesture_at(50.0, 50.0, 0.0, 20.0, Moved, Finger);
    let held = offset(&harness, "#list");
    assert!(held < -10.0, "stretched to {held}");
    std::thread::sleep(Duration::from_millis(30));
    harness.tick(0.03);
    assert_eq!(offset(&harness, "#list"), held);
    harness.wheel_gesture_at(50.0, 50.0, 0.0, 0.0, Ended, Finger);
    // The system's momentum goes on after the lift, and pulls it no further.
    harness.wheel_gesture_at(50.0, 50.0, 0.0, 30.0, Started, Momentum);
    let (furthest, _) = settle(&mut harness, "#list");
    assert!(furthest >= held, "{held} then {furthest}");
    harness.wheel_gesture_at(50.0, 50.0, 0.0, 30.0, Moved, Momentum);
    std::thread::sleep(Duration::from_millis(30));
    harness.tick(0.03);
    assert_eq!(offset(&harness, "#list"), 0.0);
}

#[test]
fn a_mouse_wheel_and_a_script_stop_at_the_end() {
    let mut harness = page("");
    harness.wheel_gesture_at(50.0, 50.0, 0.0, 60.0, Moved, Wheel);
    assert_eq!(offset(&harness, "#list"), 0.0);
    let list = harness.node("#list");
    harness
        .base_mut()
        .scroll_to(list, 0.0, 9000.0, ScrollBehavior::Instant);
    assert_eq!(offset(&harness, "#list"), 800.0);
}

#[test]
fn what_does_not_scroll_or_will_not_stretch_stays_still() {
    let mut harness = page("overscroll-behavior: none");
    pull(&mut harness, 10.0, 5);
    assert_eq!(offset(&harness, "#list"), 0.0);

    let mut harness = page("height: 1000px");
    pull(&mut harness, 10.0, 5);
    assert_eq!(offset(&harness, "#list"), 0.0);
}

#[test]
fn the_page_stretches_once_the_list_in_it_is_at_its_end() {
    let tall = |style: &str| {
        let mut harness = page(style);
        let list = harness.node("#list");
        harness
            .base_mut()
            .mutate()
            .set_style_property(list, "margin-bottom", "3000px");
        harness.pump();
        pull(&mut harness, 10.0, 5);
        let page = harness.base().viewport_scroll().y;
        (offset(&harness, "#list"), page)
    };
    let (list, page) = tall("");
    assert!(list == 0.0 && page < -10.0, "list {list}, page {page}");
    let (list, page) = tall("overscroll-behavior: contain");
    assert!(list < -10.0 && page == 0.0, "list {list}, page {page}");
}

#[test]
fn a_text_area_stretches_and_springs_back() {
    let lines = "line\n".repeat(60);
    let mut harness = Harness::from_html(&format!(
        r#"<html><body style="margin:0">
            <textarea id="text" style="width:200px; height:200px">{lines}</textarea>
        </body></html>"#
    ));
    let at = |harness: &Harness| {
        let base = harness.base();
        let node = base.get_node(harness.node("#text")).unwrap();
        let input = node.element_data().unwrap().text_input_data().unwrap();
        input.scroll_offset
    };
    pull(&mut harness, 10.0, 5);
    assert!(at(&harness) < -10.0, "stretched to {}", at(&harness));
    rest_and_lift(&mut harness, 150.0);
    for _ in 0..100 {
        std::thread::sleep(Duration::from_millis(8));
        harness.tick(0.008);
    }
    assert_eq!(at(&harness), 0.0);
}
