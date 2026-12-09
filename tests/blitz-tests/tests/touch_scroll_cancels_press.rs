//! A finger whose press becomes a scroll is the document's, not the page's: once
//! the page moves under it, or when it lands on a fling to stop it, the page gets
//! a `pointercancel`, then none of its pointer events until it lifts, and no
//! click. A page timing a long press would otherwise fire it mid-scroll.

use blitz_test_harness::{Harness, HarnessOptions, pointer_event};
use blitz_traits::events::{
    BlitzPointerEvent, BlitzPointerId, MouseEventButton, MouseEventButtons, UiEvent,
};
use keyboard_types::Modifiers;
use std::time::Duration;

fn finger(x: f32, y: f32) -> BlitzPointerEvent {
    pointer_event(
        BlitzPointerId::finger(0),
        x,
        y,
        MouseEventButton::Main,
        MouseEventButtons::from(MouseEventButton::Main),
        Modifiers::default(),
    )
}

fn harness(content_height: u32) -> Harness {
    Harness::from_html_with(
        &format!(
            r#"<html><body style="margin:0">
            <div id="scroller" style="overflow:scroll; width:200px; height:200px;">
                <div id="item" style="height:{content_height}px;"></div>
            </div>
        </body></html>"#
        ),
        HarnessOptions {
            width: 200,
            height: 200,
            ..Default::default()
        },
    )
}

fn after<'a>(names: &'a [String], name: &str) -> &'a [String] {
    let at = names
        .iter()
        .position(|n| n == name)
        .unwrap_or_else(|| panic!("expected a {name}, got {names:?}"));
    &names[at + 1..]
}

#[test]
fn a_pan_that_scrolls_cancels_the_press() {
    let mut harness = harness(1000);
    let names = harness.dispatch_recorded([
        UiEvent::PointerDown(finger(100.0, 150.0)),
        UiEvent::PointerMove(finger(100.0, 140.0)),
        UiEvent::PointerMove(finger(100.0, 120.0)),
        UiEvent::PointerMove(finger(100.0, 100.0)),
        UiEvent::PointerUp(finger(100.0, 100.0)),
    ]);

    let rest = after(&names, "pointercancel");
    assert!(
        !rest
            .iter()
            .any(|n| n == "pointermove" || n == "pointerup" || n == "click"),
        "no pointer events nor a click after the pointercancel, got {names:?}"
    );
    assert!(
        rest.iter().any(|n| n == "touchmove") && rest.iter().any(|n| n == "touchend"),
        "touch events carry on, got {names:?}"
    );
}

#[test]
fn a_drag_that_scrolls_nothing_stays_a_press() {
    let mut harness = harness(100);
    let names = harness.dispatch_recorded([
        UiEvent::PointerDown(finger(50.0, 50.0)),
        UiEvent::PointerMove(finger(50.0, 40.0)),
        UiEvent::PointerUp(finger(50.0, 40.0)),
    ]);

    assert!(
        !names.iter().any(|n| n == "pointercancel"),
        "nothing scrolled, so nothing to cancel, got {names:?}"
    );
    assert!(names.iter().any(|n| n == "pointerup"));
}

#[test]
fn a_finger_that_stops_a_fling_is_no_press() {
    let mut harness = harness(4000);
    // A flick, quick enough to leave a fling behind it.
    harness.dispatch_recorded([
        UiEvent::PointerDown(finger(100.0, 190.0)),
        UiEvent::PointerMove(finger(100.0, 180.0)),
    ]);
    std::thread::sleep(Duration::from_millis(20));
    harness.dispatch_recorded([
        UiEvent::PointerMove(finger(100.0, 60.0)),
        UiEvent::PointerUp(finger(100.0, 60.0)),
    ]);

    // A tap that catches it.
    let names = harness.dispatch_recorded([
        UiEvent::PointerDown(finger(100.0, 100.0)),
        UiEvent::PointerUp(finger(100.0, 100.0)),
    ]);
    let rest = after(&names, "pointerdown");
    assert_eq!(
        rest.first().map(String::as_str),
        Some("touchstart"),
        "{names:?}"
    );
    assert!(
        rest.iter().any(|n| n == "pointercancel"),
        "the press that stops a fling is cancelled, got {names:?}"
    );
    assert!(
        !rest.iter().any(|n| n == "pointerup" || n == "click"),
        "no pointerup nor click for it, got {names:?}"
    );

    // The next tap, on a page at rest, is a press again.
    let names = harness.dispatch_recorded([
        UiEvent::PointerDown(finger(100.0, 100.0)),
        UiEvent::PointerUp(finger(100.0, 100.0)),
    ]);
    assert!(names.iter().any(|n| n == "click"), "got {names:?}");
}
