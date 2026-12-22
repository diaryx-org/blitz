//! Abstraction over windowing / operating system ("shell") functionality

use cursor_icon::CursorIcon;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

/// Type representing an error performing a clipboard operation
// TODO: fill out with meaningful errors
pub struct ClipboardError;

/// Abstraction over windowing / operating system ("shell") functionality that allows a Blitz document
/// to access that functionality without depending on a specific shell environment.
pub trait ShellProvider: Send + Sync + 'static {
    fn request_redraw(&self) {}

    // PATCH(diaryx): `requestAnimationFrame`, for a page moved from Rust.
    /// Call `callback` once, as the next frame begins: before the document is
    /// polled, resolved and painted for it, so what the callback changes is in
    /// that frame. It asks for the frame too. A window that is not seen draws
    /// none, and the callback waits until it is seen again.
    ///
    /// False where the shell has no frames to tell of, and the callback is
    /// dropped. [`next_frame`] is this as a future.
    fn request_frame(&self, callback: FrameCallback) -> bool {
        let _ = callback;
        false
    }
    fn set_cursor(&self, icon: Option<CursorIcon>) {
        let _ = icon;
    }
    fn set_window_title(&self, title: String) {
        let _ = title;
    }
    fn set_ime_enabled(&self, is_enabled: bool) {
        let _ = is_enabled;
    }
    fn set_ime_cursor_area(&self, x: f32, y: f32, width: f32, height: f32) {
        let _ = x;
        let _ = y;
        let _ = width;
        let _ = height;
    }
    /// Request clipboard text, delivered asynchronously to the document as a `UiEvent`.
    /// The text is applied to whichever text input is focused when it arrives.
    fn request_clipboard_text(&self) -> Result<(), ClipboardError> {
        Err(ClipboardError)
    }
    fn set_clipboard_text(&self, text: String) -> Result<(), ClipboardError> {
        let _ = text;
        Err(ClipboardError)
    }
    fn open_file_dialog(
        &self,
        multiple: bool,
        filter: Option<FileDialogFilter>,
    ) -> Vec<std::path::PathBuf> {
        let _ = multiple;
        let _ = filter;
        vec![]
    }

    // PATCH(diaryx): a picker that answers later.
    /// Show the system's file picker for the file input `target`, and
    /// answer later with [`UiEvent::FilesChosen`](crate::events::UiEvent::FilesChosen)
    /// for `target`, through the document's `handle_ui_event`: a picker never
    /// holds up the window while it is open. False where the shell has no
    /// picker to show, and the document then asks [`Self::open_file_dialog`],
    /// which answers at once.
    fn pick_files(&self, target: crate::NodeId, request: crate::files::FileRequest) -> bool {
        let _ = (target, request);
        false
    }

    // Window chrome controls, for documents that draw their own titlebar
    // (e.g. a frameless window with an HTML titlebar).
    fn request_window_close(&self) {}
    fn set_window_minimized(&self, minimized: bool) {
        let _ = minimized;
    }
    fn set_window_maximized(&self, maximized: bool) {
        let _ = maximized;
    }
    fn is_window_maximized(&self) -> bool {
        false
    }
    fn set_window_decorations(&self, decorations: bool) {
        let _ = decorations;
    }
    /// Begin an interactive user-driven move of the window (call from a
    /// mousedown handler on a drag region)
    fn drag_window(&self) {}

    /// Open developer tools inspecting the document with the given id
    fn open_devtools(&self, doc_id: usize) {
        let _ = doc_id;
    }
}

pub struct DummyShellProvider;
impl ShellProvider for DummyShellProvider {}

/// What [`ShellProvider::request_frame`] calls as a frame begins.
pub type FrameCallback = Box<dyn FnOnce() + Send>;

/// The callbacks waiting for a window's next frame: a shell's side of
/// [`ShellProvider::request_frame`].
#[derive(Default)]
pub struct FrameCallbacks(Mutex<Vec<FrameCallback>>);

impl FrameCallbacks {
    pub fn push(&self, callback: FrameCallback) {
        self.0.lock().unwrap().push(callback);
    }

    pub fn is_empty(&self) -> bool {
        self.0.lock().unwrap().is_empty()
    }

    /// Call those waiting now, and say whether there were any. One asked for
    /// meanwhile, by a callback itself, waits for the frame after.
    pub fn run(&self) -> bool {
        let waiting = std::mem::take(&mut *self.0.lock().unwrap());
        let any = !waiting.is_empty();
        for callback in waiting {
            callback();
        }
        any
    }
}

/// Wait for `shell`'s next frame ([`ShellProvider::request_frame`]). A task
/// woken by it is polled before that frame is resolved, so its changes are
/// drawn in it. False, at once, where the shell has no frames to tell of.
pub fn next_frame(shell: &dyn ShellProvider) -> NextFrame {
    let state = Arc::new(Mutex::new(FrameState::default()));
    let begun = Arc::clone(&state);
    let coming = shell.request_frame(Box::new(move || {
        let waker = {
            let mut state = begun.lock().unwrap();
            state.begun = true;
            state.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }));
    NextFrame { state, coming }
}

#[derive(Default)]
struct FrameState {
    begun: bool,
    waker: Option<Waker>,
}

/// The future [`next_frame`] gives.
pub struct NextFrame {
    state: Arc<Mutex<FrameState>>,
    coming: bool,
}

impl Future for NextFrame {
    type Output = bool;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<bool> {
        if !self.coming {
            return Poll::Ready(false);
        }
        let mut state = self.state.lock().unwrap();
        if state.begun {
            return Poll::Ready(true);
        }
        state.waker = Some(cx.waker().clone());
        Poll::Pending
    }
}

/// The system color scheme (light and dark mode)
#[derive(Default, Debug, Clone, Copy, PartialEq)]
pub enum ColorScheme {
    #[default]
    Light,
    Dark,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Viewport {
    pub color_scheme: ColorScheme,
    pub window_size: (u32, u32),
    pub hidpi_scale: f32,
    pub zoom: f32,
}

impl Default for Viewport {
    fn default() -> Self {
        Self {
            window_size: (0, 0),
            hidpi_scale: 1.0,
            zoom: 1.0,
            color_scheme: ColorScheme::Light,
        }
    }
}

impl Viewport {
    pub fn new(
        physical_width: u32,
        physical_height: u32,
        scale_factor: f32,
        color_scheme: ColorScheme,
    ) -> Self {
        Self {
            window_size: (physical_width, physical_height),
            hidpi_scale: scale_factor,
            zoom: 1.0,
            color_scheme,
        }
    }

    /// Total scaling, computed as `hidpi_scale_factor * zoom`
    pub fn scale(&self) -> f32 {
        self.hidpi_scale * self.zoom
    }
    /// Same as [`scale`](Self::scale) but `f64` instead of `f32`
    pub fn scale_f64(&self) -> f64 {
        self.scale() as f64
    }

    /// The viewport size in CSS pixels (physical window size divided by the
    /// total scale factor)
    pub fn logical_size(&self) -> (f32, f32) {
        let scale = self.scale();
        (
            self.window_size.0 as f32 / scale,
            self.window_size.1 as f32 / scale,
        )
    }

    /// Set hidpi scale factor
    pub fn set_hidpi_scale(&mut self, scale: f32) {
        self.hidpi_scale = scale;
    }

    /// Get document zoom level
    pub fn zoom(&self) -> f32 {
        self.zoom
    }

    /// Set document zoom level (`1.0` is unzoomed)
    pub fn set_zoom(&mut self, zoom: f32) {
        self.zoom = zoom;
    }

    pub fn zoom_by(&mut self, zoom: f32) {
        self.zoom += zoom;
    }

    pub fn zoom_mut(&mut self) -> &mut f32 {
        &mut self.zoom
    }
}

/// Filter provided by the dom for an file picker
pub struct FileDialogFilter {
    pub name: String,
    pub extensions: Vec<String>,
}
