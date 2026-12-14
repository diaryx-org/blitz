//! PATCH(diaryx): the Mac's pickers, for a file input and for an app's Open
//! and Save (`choose_paths`, `choose_save_path`): AppKit's open and save
//! panels (`NSOpenPanel`, `NSSavePanel`), as a sheet on the window that
//! asked, as Safari's is.
//!
//! - **Types**: `accept` as UTTypes (`uttypes.rs`), so the panel offers
//!   only what the input takes; none when any file will do.
//! - **Folder**: the last one a file was chosen from; for `webkitdirectory`,
//!   folders alone may be chosen.
//! - The panel runs on the main thread, where AppKit wants it; its
//!   completion hands the paths to a thread of their own, where a folder's
//!   files are listed, and the answer goes back as every picker's does.

use std::cell::Cell;
use std::path::PathBuf;
use std::sync::Arc;

use blitz_traits::files::{FileRequest, SaveRequest};
use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{
    NSModalResponse, NSModalResponseOK, NSOpenPanel, NSSavePanel, NSView, NSWindow,
};
use objc2_foundation::{NSArray, NSString, NSURL};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::Window;

/// The AppKit window `window` is drawn in.
fn ns_window(window: &dyn Window) -> Option<Retained<NSWindow>> {
    let handle = window.window_handle().ok()?;
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return None;
    };
    // SAFETY: winit's AppKit window gives its own content view here, alive
    // as long as the window is.
    let view: &NSView = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
    view.window()
}

pub(super) fn open(
    window: &Arc<dyn Window>,
    request: FileRequest,
    answer: super::PathsAnswer<Vec<PathBuf>>,
) -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let panel = NSOpenPanel::openPanel(mtm);
    panel.setCanChooseFiles(!request.directory);
    panel.setCanChooseDirectories(request.directory);
    panel.setAllowsMultipleSelection(request.multiple && !request.directory);
    panel.setCanCreateDirectories(false);
    panel.setResolvesAliases(true);
    if let Some(title) = &request.title {
        panel.setMessage(Some(&NSString::from_str(title)));
    }
    if let Some(types) = super::uttypes::of(&request).filter(|_| !request.directory) {
        panel.setAllowedContentTypes(&NSArray::from_retained_slice(&types));
    }
    if let Some(folder) = request.folder.clone().or_else(super::last_folder) {
        panel.setDirectoryURL(Some(&url_of(&folder)));
    }

    let chosen = panel.clone();
    present(window, &panel, answer, move |ok| {
        ok.then(|| {
            chosen
                .URLs()
                .iter()
                .filter_map(|u| u.path().map(|p| PathBuf::from(p.to_string())))
                .collect()
        })
    });
    true
}

pub(super) fn save(
    window: &Arc<dyn Window>,
    request: SaveRequest,
    answer: super::PathsAnswer<PathBuf>,
) -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let panel = NSSavePanel::savePanel(mtm);
    panel.setCanCreateDirectories(true);
    panel.setNameFieldStringValue(&NSString::from_str(&request.name));
    if let Some(title) = &request.title {
        panel.setMessage(Some(&NSString::from_str(title)));
    }
    if let Some(types) = super::uttypes::of(&request.types()) {
        panel.setAllowedContentTypes(&NSArray::from_retained_slice(&types));
    }
    if let Some(folder) = request.folder.clone().or_else(super::last_folder) {
        panel.setDirectoryURL(Some(&url_of(&folder)));
    }

    let chosen = panel.clone();
    present(window, &panel, answer, move |ok| {
        ok.then(|| chosen.URL())
            .flatten()
            .and_then(|u| u.path().map(|p| PathBuf::from(p.to_string())))
    });
    true
}

fn url_of(folder: &std::path::Path) -> Retained<NSURL> {
    NSURL::fileURLWithPath(&NSString::from_str(&folder.to_string_lossy()))
}

/// Begin `panel`: a sheet on the window that asked, as a browser's is, else
/// a panel of its own. Its completion reads what was chosen with `read`
/// (given whether it was), and the answer goes to a thread of its own, as
/// every picker's does.
fn present<T: Send + 'static>(
    window: &Arc<dyn Window>,
    panel: &NSSavePanel,
    answer: super::PathsAnswer<T>,
    read: impl Fn(bool) -> Option<T> + 'static,
) {
    let parent = ns_window(&**window);
    // Answered once: the handler is called once, and a second call (which
    // AppKit does not make) finds the answer taken.
    let answer = Cell::new(Some(answer));
    let done = RcBlock::new(move |response: NSModalResponse| {
        let Some(answer) = answer.take() else {
            return;
        };
        let chosen = read(response == NSModalResponseOK);
        super::on_thread(move || Ok(chosen), answer);
    });
    match parent {
        Some(parent) => panel.beginSheetModalForWindow_completionHandler(&parent, &done),
        None => panel.beginWithCompletionHandler(&done),
    }
}
