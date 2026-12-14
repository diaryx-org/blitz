//! PATCH(diaryx): the system's file picker, for `<input type=file>`.
//!
//! [`pick`] shows it for a file input and returns at once; the picker's
//! answer reaches the window as [`BlitzShellEvent::FilesChosen`], which the
//! application hands to the document. The window keeps drawing while the
//! picker is open, as a browser's does.
//!
//! Each platform's picker is written here, against the system's own API,
//! with the same defaults: filtered by the input's `accept` (any file only
//! when `accept` allows any), opening in the folder the last file was chosen
//! from, attached to the window that asked.
//!
//! - **macOS** (`macos.rs`): AppKit's open panel, a sheet on the window.
//! - **Windows** (`windows.rs`): the Common Item Dialog, the window's
//!   child, through COM interfaces declared by hand.
//! - **Linux and the BSDs** (`linux.rs`): the desktop's own picker, through
//!   the XDG desktop portal over D-Bus (`dbus.rs`, a client of our own), or
//!   zenity or kdialog where there is no portal.
//! - **iOS** (`ios.rs`): UIKit's document picker over the window.
//! - **The web** (`web.rs`), Blitz drawing into a canvas: the browser's own,
//!   through a hidden `<input type=file>` of the page's, its files read whole.
//!
//! Elsewhere there is no picker, and the document falls back to
//! `ShellProvider::open_file_dialog`.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use blitz_traits::files::{ChosenFile, FileRequest, SaveRequest};
use blitz_traits::node_id::NodeId;
use winit::window::Window;

use crate::{BlitzShellEvent, BlitzShellProxy};

/// Where a picker's answer goes, once: the files chosen, or `None` for a
/// cancel (or a picker that failed). To a file input ([`pick`]), or to code
/// waiting for it ([`choose_files`]).
pub(crate) type Answer = Box<dyn FnOnce(Option<Vec<ChosenFile>>) + Send>;

/// What a picker of paths answered (the desktop's: Linux's, the Mac's,
/// Windows'): what was chosen, `None` for a cancel, or why there was no
/// picker to ask.
#[allow(dead_code)]
pub(crate) type Picked<T> = Result<Option<T>, String>;

/// Where a picker of paths' answer goes, once.
#[allow(dead_code)]
pub(crate) type PathsAnswer<T> = Box<dyn FnOnce(Picked<T>) + Send>;

/// The folder the last file was chosen from, which the next picker opens
/// in, as a browser's does.
static LAST_FOLDER: Mutex<Option<PathBuf>> = Mutex::new(None);

#[allow(dead_code)]
fn last_folder() -> Option<PathBuf> {
    LAST_FOLDER.lock().ok().and_then(|f| f.clone())
}

/// Remember the folder `paths` came from (or are, for a folder chosen) for
/// the next picker.
fn remember(paths: &[PathBuf], directory: bool) {
    let folder = if directory {
        paths.first().cloned()
    } else {
        paths.first().and_then(|p| p.parent().map(PathBuf::from))
    };
    if let (Some(folder), Ok(mut last)) = (folder, LAST_FOLDER.lock()) {
        *last = Some(folder);
    }
}

/// The files a picker's paths are, its folder remembered for the next: a
/// folder chosen for an input that chooses one (`webkitdirectory`) is its
/// files, every one under it.
#[allow(dead_code)]
fn chosen(paths: Vec<PathBuf>, directory: bool) -> Vec<ChosenFile> {
    remember(&paths, directory);
    paths
        .into_iter()
        .flat_map(|p| {
            if directory {
                ChosenFile::from_folder(&p)
            } else {
                ChosenFile::from_path(p).into_iter().collect()
            }
        })
        .collect()
}

/// A file input's answer, from a picker of paths: the files they are, or
/// `None` for a cancel or no picker (which a page hears as a cancel, as a
/// browser's does). Called on the picker's own thread, where listing a
/// folder's files may take its time.
#[allow(dead_code)]
fn as_files(directory: bool, answer: Answer) -> PathsAnswer<Vec<PathBuf>> {
    Box::new(move |picked| {
        let files = picked
            .ok()
            .flatten()
            .map(|paths| chosen(paths, directory))
            .filter(|f| !f.is_empty());
        answer(files);
    })
}

/// Run `pick` on a thread of its own, where it may wait on the system for
/// as long as the person takes, and `answer` with what it gives.
#[allow(dead_code)]
fn on_thread<T: Send + 'static>(
    pick: impl FnOnce() -> Picked<T> + Send + 'static,
    answer: PathsAnswer<T>,
) -> bool {
    std::thread::Builder::new()
        .name("blitz-file-picker".into())
        .spawn(move || answer(pick()))
        .is_ok()
}

#[cfg(all(feature = "file-dialog", target_os = "windows"))]
mod windows;

#[cfg(all(
    feature = "file-dialog",
    any(
        target_os = "linux",
        target_os = "dragonfly",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd"
    )
))]
mod dbus;
#[cfg(all(
    feature = "file-dialog",
    any(
        target_os = "linux",
        target_os = "dragonfly",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd"
    )
))]
mod linux;

#[cfg(target_os = "ios")]
mod ios;
#[cfg(all(feature = "file-dialog", target_os = "macos"))]
mod macos;
#[cfg(any(target_os = "ios", all(feature = "file-dialog", target_os = "macos")))]
mod uttypes;
#[cfg(all(feature = "file-dialog", target_arch = "wasm32"))]
mod web;

/// Show the system's picker for the file input `target` in `window`, and
/// answer it through `proxy` ([`BlitzShellEvent::FilesChosen`]). False
/// where there is none.
pub(crate) fn pick(
    window: &Arc<dyn Window>,
    proxy: &BlitzShellProxy,
    target: NodeId,
    request: FileRequest,
) -> bool {
    let proxy = proxy.clone();
    let window_id = window.id();
    show(
        window,
        request,
        Box::new(move |files| {
            proxy.send_event(BlitzShellEvent::FilesChosen {
                window_id,
                target,
                files,
            })
        }),
    )
}

/// Show the system's picker over `window` for `request`, and wait for the
/// files chosen: `None` for a cancel, or where there is no picker. For a
/// picker a page's own code opens (a menu's Open…, a shortcut), where there
/// is no file input to press; it opens as a file input's would, with the
/// same defaults.
///
/// On the web, a browser opens a picker only during a press: call this from
/// a press's handler there.
pub fn choose_files(window: &Arc<dyn Window>, request: FileRequest) -> ChooseFiles {
    let slot: Slot = Arc::new(Mutex::new((None, None)));
    let answer: Answer = {
        let slot = slot.clone();
        Box::new(move |files| ChooseFiles::fill(&slot, files))
    };
    if !show(window, request, answer) {
        ChooseFiles::fill(&slot, None);
    }
    ChooseFiles(slot)
}

type Slot = Arc<Mutex<(Option<Option<Vec<ChosenFile>>>, Option<std::task::Waker>)>>;

/// The files [`choose_files`] waits for.
pub struct ChooseFiles(Slot);

impl ChooseFiles {
    fn fill(slot: &Slot, files: Option<Vec<ChosenFile>>) {
        let Ok(mut s) = slot.lock() else { return };
        s.0 = Some(files);
        if let Some(w) = s.1.take() {
            w.wake();
        }
    }
}

impl std::future::Future for ChooseFiles {
    type Output = Option<Vec<ChosenFile>>;
    fn poll(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        let Ok(mut s) = self.0.lock() else {
            return std::task::Poll::Ready(None);
        };
        match s.0.take() {
            Some(files) => std::task::Poll::Ready(files),
            None => {
                s.1 = Some(cx.waker().clone());
                std::task::Poll::Pending
            }
        }
    }
}

/// Why there was no picker to ask: none on this platform, or the system's
/// could not be reached (on Linux, no desktop portal, and neither zenity nor
/// kdialog installed). A cancel is not one: it is `Ok(None)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoPicker(pub String);

impl std::fmt::Display for NoPicker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NoPicker {}

/// Show the system's open picker over `window` for `request`, and wait for
/// the paths chosen: for a menu's Open…, Insert ▸ Image… and the like, where
/// an app wants the files where they are, not their contents. A folder
/// picker (`request.directory`) answers with the folder itself.
///
/// `Ok(None)` for a cancel; [`NoPicker`], saying why, where there was no
/// picker to ask. The desktop's pickers only (Linux and the BSDs, macOS,
/// Windows): elsewhere, a picker hands over contents rather than paths
/// ([`choose_files`]), and this is [`NoPicker`]. On macOS, call it from the
/// main thread.
pub fn choose_paths(window: &Arc<dyn Window>, request: FileRequest) -> Choosing<Vec<PathBuf>> {
    let directory = request.directory;
    Choosing::start(|answer| {
        open(
            window,
            request,
            Box::new(move |picked: Picked<Vec<PathBuf>>| {
                let picked = picked.map(|p| p.filter(|p| !p.is_empty()));
                if let Ok(Some(paths)) = &picked {
                    remember(paths, directory);
                }
                answer(picked)
            }),
        )
    })
}

/// Show the system's save dialog over `window` for `request`, and wait for
/// where the file is to go: Save As…, Export…. The dialog asks before a
/// file already there is replaced; writing it is the app's.
///
/// As [`choose_paths`]: `Ok(None)` for a cancel, [`NoPicker`] where there
/// was no dialog to ask; the desktop's only, from the main thread on macOS.
pub fn choose_save_path(window: &Arc<dyn Window>, request: SaveRequest) -> Choosing<PathBuf> {
    Choosing::start(|answer| {
        save(
            window,
            request,
            Box::new(move |picked: Picked<PathBuf>| {
                if let Ok(Some(path)) = &picked {
                    remember(std::slice::from_ref(path), false);
                }
                answer(picked)
            }),
        )
    })
}

type ChoosingSlot<T> = Arc<
    Mutex<(
        Option<Result<Option<T>, NoPicker>>,
        Option<std::task::Waker>,
    )>,
>;

/// What [`choose_paths`] and [`choose_save_path`] wait for.
pub struct Choosing<T>(ChoosingSlot<T>);

impl<T: Send + 'static> Choosing<T> {
    /// Hand `show` the answer to give; where it shows no picker (false),
    /// the answer is that there was none.
    fn start(show: impl FnOnce(PathsAnswer<T>) -> bool) -> Self {
        let slot: ChoosingSlot<T> = Arc::new(Mutex::new((None, None)));
        let answer: PathsAnswer<T> = {
            let slot = slot.clone();
            Box::new(move |picked| Self::fill(&slot, picked.map_err(NoPicker)))
        };
        if !show(answer) {
            Self::fill(
                &slot,
                Err(NoPicker("there is no file picker to show here".into())),
            );
        }
        Choosing(slot)
    }

    fn fill(slot: &ChoosingSlot<T>, picked: Result<Option<T>, NoPicker>) {
        let Ok(mut s) = slot.lock() else { return };
        s.0 = Some(picked);
        if let Some(w) = s.1.take() {
            w.wake();
        }
    }
}

impl<T> std::future::Future for Choosing<T> {
    type Output = Result<Option<T>, NoPicker>;
    fn poll(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        let Ok(mut s) = self.0.lock() else {
            return std::task::Poll::Ready(Err(NoPicker("the picker's answer was lost".into())));
        };
        match s.0.take() {
            Some(picked) => std::task::Poll::Ready(picked),
            None => {
                s.1 = Some(cx.waker().clone());
                std::task::Poll::Pending
            }
        }
    }
}

/// Show the system's picker for a file input over `window`, giving its
/// answer to `answer`. False where there is none (and `answer` is dropped,
/// uncalled).
#[allow(unused_variables)]
fn show(window: &Arc<dyn Window>, request: FileRequest, answer: Answer) -> bool {
    #[cfg(all(
        feature = "file-dialog",
        any(
            target_os = "windows",
            target_os = "macos",
            target_os = "linux",
            target_os = "dragonfly",
            target_os = "freebsd",
            target_os = "netbsd",
            target_os = "openbsd"
        )
    ))]
    {
        let directory = request.directory;
        return open(window, request, as_files(directory, answer));
    }
    #[cfg(target_os = "ios")]
    return ios::pick(window, request, answer);
    #[cfg(all(feature = "file-dialog", target_arch = "wasm32"))]
    return web::pick(window, request, answer);
    #[allow(unreachable_code)]
    false
}

/// Show the desktop's open picker over `window`, giving the paths chosen to
/// `answer`. False where there is none (and `answer` is dropped, uncalled).
#[allow(unused_variables)]
fn open(window: &Arc<dyn Window>, request: FileRequest, answer: PathsAnswer<Vec<PathBuf>>) -> bool {
    #[cfg(all(feature = "file-dialog", target_os = "windows"))]
    return windows::open(window, request, answer);
    #[cfg(all(feature = "file-dialog", target_os = "macos"))]
    return macos::open(window, request, answer);
    #[cfg(all(
        feature = "file-dialog",
        any(
            target_os = "linux",
            target_os = "dragonfly",
            target_os = "freebsd",
            target_os = "netbsd",
            target_os = "openbsd"
        )
    ))]
    return linux::open(window, request, answer);
    #[allow(unreachable_code)]
    false
}

/// Show the desktop's save dialog over `window`, giving the path chosen to
/// `answer`. False where there is none (and `answer` is dropped, uncalled).
#[allow(unused_variables)]
fn save(window: &Arc<dyn Window>, request: SaveRequest, answer: PathsAnswer<PathBuf>) -> bool {
    #[cfg(all(feature = "file-dialog", target_os = "windows"))]
    return windows::save(window, request, answer);
    #[cfg(all(feature = "file-dialog", target_os = "macos"))]
    return macos::save(window, request, answer);
    #[cfg(all(
        feature = "file-dialog",
        any(
            target_os = "linux",
            target_os = "dragonfly",
            target_os = "freebsd",
            target_os = "netbsd",
            target_os = "openbsd"
        )
    ))]
    return linux::save(window, request, answer);
    #[allow(unreachable_code)]
    false
}
