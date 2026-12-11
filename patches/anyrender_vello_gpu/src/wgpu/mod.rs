// PATCH(diaryx): into an image, with no window. A browser has no blocking wait for a device.
#[cfg(not(target_arch = "wasm32"))]
mod image_renderer;
mod scene;
mod window_renderer;

#[cfg(not(target_arch = "wasm32"))]
pub use image_renderer::VelloGpuImageRenderer;
pub use scene::{ExternalTextures, ImageManager, VelloGpuScenePainter};
pub use window_renderer::*;
