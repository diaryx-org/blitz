//! PATCH(diaryx): vello_gpu drawing into an image, with no window.
//!
//! What a window would show, read back as RGBA: `backdrop-filter`, glass and whatever else
//! only this renderer draws, for a screenshot or a test of the look.

use anyrender::{ImageRenderer, RenderContext};
use vello_gpu::{
    RenderOptions, RenderSize, RenderTarget, RenderTargetConfig, Renderer as VelloGpuRenderer,
    Resources, Scene as VelloGpuScene,
};
use wgpu::{CommandEncoderDescriptor, Features, TextureFormat, TextureUsages, TextureView};
use wgpu_context::{BufferRenderer, BufferRendererConfig, WGPUContext};

use super::scene::{ExternalTextures, ImageManager, VelloGpuScenePainter};
use crate::common::{ImageCache, VelloGpuRendererOptions};

/// Draws scenes with vello_gpu into a buffer, on whichever GPU wgpu finds.
pub struct VelloGpuImageRenderer {
    buffer: BufferRenderer,
    renderer: VelloGpuRenderer,
    resources: Resources,
    depth_texture_view: TextureView,
    texture_bindings: ExternalTextures,
    scene: VelloGpuScene,
    config: VelloGpuRendererOptions,
    cached_images: ImageCache,
}

impl VelloGpuImageRenderer {
    /// A renderer of `width` by `height` images. Panics where there is no GPU.
    pub fn with_options(width: u32, height: u32, config: VelloGpuRendererOptions) -> Self {
        let features = config.features.unwrap_or_default() | Features::CLEAR_TEXTURE;
        let mut context =
            WGPUContext::with_features_and_limits(Some(features), config.limits.clone());
        let buffer = pollster::block_on(context.create_buffer_renderer(BufferRendererConfig {
            width,
            height,
            usage: TextureUsages::RENDER_ATTACHMENT,
        }))
        .expect("no GPU to draw with");
        let size = RenderSize {
            width: width as u16,
            height: height as u16,
        };
        let (renderer, resources) = VelloGpuRenderer::new_with(
            buffer.device(),
            buffer.queue(),
            &RenderTargetConfig {
                // What `BufferRenderer` makes its texture in.
                format: TextureFormat::Rgba8Unorm,
                width: size.width,
                height: size.height,
            },
            config.render_settings.clone(),
        );
        let depth_texture_view = renderer.create_depth_texture_view(&size);
        let mut cached_images = ImageCache::default();
        let max = buffer
            .device()
            .limits()
            .max_texture_dimension_2d
            .min(u16::MAX as u32) as u16;
        cached_images.set_max_image_size((max, max));
        Self {
            scene: VelloGpuScene::new_with(size.width, size.height, config.render_settings.level()),
            buffer,
            renderer,
            resources,
            depth_texture_view,
            texture_bindings: ExternalTextures::default(),
            config,
            cached_images,
        }
    }

    fn draw<F: FnOnce(&mut VelloGpuScenePainter<'_>)>(&mut self, draw_fn: F) {
        let mut encoder = self
            .buffer
            .device()
            .create_command_encoder(&CommandEncoderDescriptor {
                label: Some("Render scene"),
            });
        let mut painter = VelloGpuScenePainter::new(
            &mut self.scene,
            ImageManager::new(
                &mut self.resources,
                self.buffer.device(),
                self.buffer.queue(),
                &mut self.cached_images,
                &mut self.texture_bindings,
            ),
            &self.buffer.device_handle,
        )
        .with_glyph_caching(self.config.glyph_caching);
        draw_fn(&mut painter);

        let view = self.buffer.target_texture_view();
        self.renderer
            .render(
                &self.scene,
                &mut self.resources,
                &mut encoder,
                RenderTarget {
                    view: &view,
                    depth_view: Some(&self.depth_texture_view),
                },
                self.texture_bindings.bindings(),
                RenderOptions::default(),
            )
            .expect("failed to render to texture");
        ImageManager::new(
            &mut self.resources,
            self.buffer.device(),
            self.buffer.queue(),
            &mut self.cached_images,
            &mut self.texture_bindings,
        )
        .finish_frame();
        self.buffer.queue().submit([encoder.finish()]);
        self.scene.reset();
    }
}

impl RenderContext for VelloGpuImageRenderer {
    fn renderer_specific_context(&self) -> Option<Box<dyn std::any::Any>> {
        Some(Box::new(self.buffer.device_handle.clone()) as _)
    }
}

impl ImageRenderer for VelloGpuImageRenderer {
    type ScenePainter<'a>
        = VelloGpuScenePainter<'a>
    where
        Self: 'a;

    fn new(width: u32, height: u32) -> Self {
        Self::with_options(width, height, VelloGpuRendererOptions::default())
    }

    fn resize(&mut self, width: u32, height: u32) {
        let size = RenderSize {
            width: width as u16,
            height: height as u16,
        };
        self.buffer.resize(width, height);
        self.scene =
            VelloGpuScene::new_with(size.width, size.height, self.config.render_settings.level());
        self.depth_texture_view = self.renderer.create_depth_texture_view(&size);
    }

    fn reset(&mut self) {
        self.scene.reset();
    }

    fn render_to_vec<F: FnOnce(&mut Self::ScenePainter<'_>)>(
        &mut self,
        draw_fn: F,
        vec: &mut Vec<u8>,
    ) {
        self.draw(draw_fn);
        let size = self.buffer.size();
        vec.clear();
        vec.resize((size.width * size.height * 4) as usize, 0);
        self.buffer.copy_texture_to_buffer(vec);
    }

    fn render<F: FnOnce(&mut Self::ScenePainter<'_>)>(&mut self, draw_fn: F, buffer: &mut [u8]) {
        self.draw(draw_fn);
        self.buffer.copy_texture_to_buffer(buffer);
    }
}
