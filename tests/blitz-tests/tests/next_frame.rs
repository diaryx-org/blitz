//! `next_frame` moves a page once a frame: a task waiting for one runs when the
//! shell begins it, before the page is resolved for it, and no sooner.

use std::sync::Arc;

use blitz_test_harness::{Harness, HarnessOptions};
use blitz_traits::shell::{
    DummyShellProvider, FrameCallback, FrameCallbacks, ShellProvider, next_frame,
};
use dioxus_core::prelude::*;
use dioxus_native_dom::DioxusDocument;
use dioxus_vdom::VirtualDom;

#[derive(Default)]
struct Window(FrameCallbacks);
impl ShellProvider for Window {
    fn request_frame(&self, callback: FrameCallback) -> bool {
        self.0.push(callback);
        true
    }
}

fn app() -> Element {
    let mut step = use_signal(|| 0);
    use_hook(move || {
        let shell = consume_context::<Arc<dyn ShellProvider>>();
        spawn(async move {
            while step() < 2 {
                if !next_frame(&*shell).await {
                    step.set(100);
                }
                step += 1;
            }
        })
    });
    rsx! { div { id: "step", "{step}" } }
}

fn page(shell: Arc<dyn ShellProvider>) -> Harness<DioxusDocument> {
    Harness::from_vdom(
        VirtualDom::new(app).with_root_context(shell),
        HarnessOptions::default(),
    )
}

#[test]
fn a_task_steps_once_in_each_frame() {
    let window = Arc::new(Window::default());
    let mut harness = page(window.clone());
    harness.pump();
    assert_eq!(harness.text_content("#step"), "0");

    // One it asks for from its step is the next frame's, not this one's.
    for frame in ["1", "2"] {
        assert!(window.0.run());
        harness.pump();
        assert_eq!(harness.text_content("#step"), frame);
    }
    assert!(
        window.0.is_empty(),
        "the task asked for a frame it had no use for"
    );
    assert!(!window.0.run());
}

#[test]
fn a_shell_with_no_frames_says_so_at_once() {
    let mut harness = page(Arc::new(DummyShellProvider));
    harness.pump();
    assert_eq!(harness.text_content("#step"), "101");
}
