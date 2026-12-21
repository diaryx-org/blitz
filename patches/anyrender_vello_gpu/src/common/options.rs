use peniko::Color;
use vello_gpu::{MemorySettings, RenderSettings};
use wgpu::{Features, Limits};

#[derive(Clone)]
#[non_exhaustive]
pub struct VelloGpuRendererOptions {
    pub features: Option<Features>,
    pub limits: Option<Limits>,
    pub render_settings: RenderSettings,
    pub base_color: Color,
    /// Alpha mode used when compositing the window surface.
    pub composite_alpha_mode: anyrender::CompositeAlphaMode,
    /// Maximum number of frames the presentation engine may queue ahead of the
    /// display. Each queued frame requires a window-sized swapchain surface, so
    /// lower values reduce memory usage and input latency at the cost of less
    /// buffering to absorb slow frames.
    pub desired_maximum_frame_latency: u32,
    /// Whether to cache rasterized glyphs in Vello's glyph atlas.
    ///
    /// PATCH(diaryx): defaults to `true`, where upstream's is `false`: without it every glyph
    /// in view is rasterized on the CPU again each frame (PATCH.md).
    ///
    /// Note: Vello considers atlas-backed glyph caching experimental.
    pub glyph_caching: bool,
}

/// PATCH(diaryx): Vello's settings, with glyph atlas pages of 1024 x 1024 (4 MB) rather than
/// 4096 x 4096: a page is allocated whole for the first glyph drawn, so a window with one word
/// in it held 64 MB. As many pages as make up the same capacity (PATCH.md).
fn render_settings() -> RenderSettings {
    let mut memory = MemorySettings::default();
    memory.glyph_atlas_config.atlas_size = (1024, 1024);
    memory.glyph_atlas_config.max_atlases = 128;
    RenderSettings::default().with_memory_settings(memory)
}

impl Default for VelloGpuRendererOptions {
    fn default() -> Self {
        Self {
            features: None,
            limits: None,
            render_settings: render_settings(),
            base_color: Color::WHITE,
            composite_alpha_mode: anyrender::CompositeAlphaMode::Auto,
            // PATCH(diaryx): 2 and not 1, as anyrender_vello's here: a frame is drawn while
            // the one before waits to be shown (PATCH.md).
            desired_maximum_frame_latency: 2,
            // PATCH(diaryx): on (PATCH.md).
            glyph_caching: true,
        }
    }
}

impl VelloGpuRendererOptions {
    pub fn new() -> Self {
        // Within default of RenderSettings there are calls to non const methods so no const for new
        Self::default()
    }

    pub fn features(self, features: Features) -> Self {
        Self {
            features: Some(features),
            ..self
        }
    }

    pub fn limits(self, limits: Limits) -> Self {
        Self {
            limits: Some(limits),
            ..self
        }
    }

    pub fn render_settings(self, render_settings: RenderSettings) -> Self {
        Self {
            render_settings,
            ..self
        }
    }

    pub fn base_color(self, base_color: Color) -> Self {
        Self { base_color, ..self }
    }

    pub fn composite_alpha_mode(self, composite_alpha_mode: anyrender::CompositeAlphaMode) -> Self {
        Self {
            composite_alpha_mode,
            ..self
        }
    }

    pub fn desired_maximum_frame_latency(self, desired_maximum_frame_latency: u32) -> Self {
        Self {
            desired_maximum_frame_latency,
            ..self
        }
    }

    /// Enable or disable caching of rasterized glyphs in Vello's glyph atlas.
    ///
    /// Defaults to `true` (PATCH(diaryx)).
    ///
    /// Note: Vello considers atlas-backed glyph caching experimental.
    pub fn glyph_caching(self, glyph_caching: bool) -> Self {
        Self {
            glyph_caching,
            ..self
        }
    }
}

impl From<anyrender::RendererConfig> for VelloGpuRendererOptions {
    fn from(config: anyrender::RendererConfig) -> Self {
        Self {
            base_color: config.base_color.unwrap_or(Color::WHITE),
            composite_alpha_mode: config.composite_alpha_mode.unwrap_or_default(),
            ..Default::default()
        }
    }
}
