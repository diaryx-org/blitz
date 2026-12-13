//! A mounted element's handle, kept past its document (here in a thread-local, as an app might
//! keep one shared between windows), does not keep the document alive: the document, and the
//! window it holds through its shell provider, go when the document is dropped. The kept handle
//! then finds nothing, and the element methods fail as for a node that does not exist.

use super::component;
use dioxus::prelude::*;
use dioxus_native_dom::NodeHandle;
use std::cell::RefCell;

thread_local! {
    static KEPT: RefCell<Option<NodeHandle>> = const { RefCell::new(None) };
}

fn app() -> Element {
    rsx! {
        div {
            id: "kept",
            style: "width: 10px; height: 10px",
            onmounted: move |e| {
                let handle = e.data().downcast::<NodeHandle>().cloned();
                KEPT.with(|k| *k.borrow_mut() = handle);
            },
        }
    }
}

#[test]
fn a_kept_handle_does_not_keep_its_document() {
    let doc = component(app);
    let handle = KEPT.with(|k| k.borrow().clone()).expect("mounted");
    assert!(handle.is_connected());
    assert!(handle.try_doc().is_some());
    assert_eq!(&*handle.node().element_data().unwrap().name.local, "div");

    drop(doc);

    assert!(!handle.is_connected());
    assert!(handle.try_doc().is_none());
    assert!(handle.try_doc_mut().is_none());
    let rect = futures_executor_block_on(dioxus_html::RenderedElementBacking::get_client_rect(
        &handle,
    ));
    assert!(rect.is_err());
    KEPT.with(|k| k.borrow_mut().take());
}

/// The element methods return futures that are ready at once.
fn futures_executor_block_on<T>(fut: impl std::future::Future<Output = T>) -> T {
    let waker = std::task::Waker::noop();
    let mut cx = std::task::Context::from_waker(waker);
    let mut fut = std::pin::pin!(fut);
    match fut.as_mut().poll(&mut cx) {
        std::task::Poll::Ready(value) => value,
        std::task::Poll::Pending => panic!("the element method's future was not ready"),
    }
}
