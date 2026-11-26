//! GPU rendering for yuki overlays.

use wgpu::{CompositeAlphaMode, CurrentSurfaceTexture};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("no GPU adapter can present to the overlay")]
    Adapter(#[from] wgpu::RequestAdapterError),
    #[error("could not open the GPU device")]
    Device(#[from] wgpu::RequestDeviceError),
    #[error("the GPU cannot present a transparent overlay")]
    Transparency,
    #[error("overlay buffer size {0}×{1} exceeds GPU limit {2}")]
    BufferSize(u32, u32, u32),
    #[error("could not acquire an overlay frame: {0:?}")]
    Frame(CurrentSurfaceTexture),
}

pub struct Gpu {
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
    shader: wgpu::ShaderModule,
}

pub struct DotSurface {
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    pipeline: wgpu::RenderPipeline,
}

impl Gpu {
    pub async fn new(
        instance: &wgpu::Instance,
        surface: &wgpu::Surface<'_>,
    ) -> Result<Self, Error> {
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::LowPower,
                compatible_surface: Some(surface),
                ..Default::default()
            })
            .await?;
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                required_limits: wgpu::Limits::default().using_resolution(adapter.limits()),
                ..Default::default()
            })
            .await?;
        let shader = device.create_shader_module(wgpu::include_wgsl!("dot.wgsl"));
        Ok(Self {
            adapter,
            device,
            queue,
            shader,
        })
    }

    pub fn attach(&self, surface: wgpu::Surface<'static>) -> Result<DotSurface, Error> {
        let caps = surface.get_capabilities(&self.adapter);
        // Wayland's native convention for Inherit is premultiplied alpha.
        let alpha_mode = [
            CompositeAlphaMode::PreMultiplied,
            CompositeAlphaMode::Inherit,
            CompositeAlphaMode::PostMultiplied,
        ]
        .into_iter()
        .find(|mode| caps.alpha_modes.contains(mode))
        .ok_or(Error::Transparency)?;
        // Prefer a linear view so stored RGB stays premultiplied in compositor space.
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|format| !format.is_srgb())
            .or_else(|| caps.formats.first().copied())
            .ok_or(Error::Transparency)?;
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            width: 0,
            height: 0,
            present_mode: wgpu::PresentMode::Fifo,
            desired_maximum_frame_latency: 2,
            alpha_mode,
            view_formats: vec![],
        };

        let post_multiplied = alpha_mode == CompositeAlphaMode::PostMultiplied;
        let pipeline = self
            .device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("dot"),
                layout: None,
                vertex: wgpu::VertexState {
                    module: &self.shader,
                    entry_point: Some("vertex"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &self.shader,
                    entry_point: Some("fragment"),
                    compilation_options: wgpu::PipelineCompilationOptions {
                        constants: &[
                            ("post_multiplied", u8::from(post_multiplied).into()),
                            ("srgb", u8::from(format.is_srgb()).into()),
                        ],
                        ..Default::default()
                    },
                    targets: &[Some(format.into())],
                }),
                multiview_mask: None,
                cache: None,
            });
        tracing::debug!(?alpha_mode, ?format, "configured overlay color");
        Ok(DotSurface {
            surface,
            config,
            pipeline,
        })
    }

    /// Returns false if the compositor is temporarily unable to accept a frame.
    pub fn draw(
        &self,
        target: &mut DotSurface,
        (width, height): (u32, u32),
        scale: f32,
        before_present: impl FnOnce(),
    ) -> Result<bool, Error> {
        let limit = self.device.limits().max_texture_dimension_2d;
        if width > limit || height > limit {
            return Err(Error::BufferSize(width, height, limit));
        }
        if (width, height) != (target.config.width, target.config.height) {
            target.config.width = width;
            target.config.height = height;
            target.surface.configure(&self.device, &target.config);
        }

        let mut frame = target.surface.get_current_texture();
        if matches!(frame, CurrentSurfaceTexture::Outdated) {
            target.surface.configure(&self.device, &target.config);
            frame = target.surface.get_current_texture();
        }
        let frame = match frame {
            CurrentSurfaceTexture::Success(frame) | CurrentSurfaceTexture::Suboptimal(frame) => {
                frame
            }
            CurrentSurfaceTexture::Timeout | CurrentSurfaceTexture::Occluded => return Ok(false),
            other => return Err(Error::Frame(other)),
        };

        let view = frame.texture.create_view(&Default::default());
        let mut encoder = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            let (width, height) = (width as f32, height as f32);
            let diameter = (16.0 * scale).min(width).min(height);
            pass.set_viewport(
                (width - diameter) / 2.0,
                (height - diameter) / 2.0,
                diameter,
                diameter,
                0.0,
                1.0,
            );
            pass.set_pipeline(&target.pipeline);
            pass.draw(0..3, 0..1);
        }
        self.queue.submit([encoder.finish()]);
        before_present();
        self.queue.present(frame);
        Ok(true)
    }
}
