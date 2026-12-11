//! Code shared by the wgpu and WebGL backends.

mod filters;
mod image_cache;
mod options;
mod scene;

pub(crate) use filters::{backdrop_lens, convert_filter};
pub use image_cache::ImageCache;
pub use options::VelloGpuRendererOptions;
pub(crate) use scene::{DEFAULT_TOLERANCE, LayerKind, has_bitmap_glyphs, supports_glyph_caching};
