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
    #[error("flake count {0} exceeds the instance buffer capacity")]
    FlakeCount(usize),
    #[error("could not acquire an overlay frame: {0:?}")]
    Frame(CurrentSurfaceTexture),
}

pub struct Gpu {
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
    shader: wgpu::ShaderModule,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct FlakeInstance {
    pub pos: [f32; 2],
    pub size: f32,
    pub opacity: f32,
    pub depth: f32,
}

pub struct FlakeRenderer {
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    pipeline: wgpu::RenderPipeline,
    instances: wgpu::Buffer,
    viewport: wgpu::Buffer,
    viewport_bind_group: wgpu::BindGroup,
    logical_size: (u32, u32),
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
        let shader = device.create_shader_module(wgpu::include_wgsl!("flakes.wgsl"));
        Ok(Self {
            adapter,
            device,
            queue,
            shader,
        })
    }

    pub fn attach(
        &self,
        surface: wgpu::Surface<'static>,
        flake_count: u32,
    ) -> Result<FlakeRenderer, Error> {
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
                label: Some("snowflakes"),
                layout: None,
                vertex: wgpu::VertexState {
                    module: &self.shader,
                    entry_point: Some("vertex"),
                    compilation_options: Default::default(),
                    buffers: &[Some(wgpu::VertexBufferLayout {
                        array_stride: size_of::<FlakeInstance>() as u64,
                        step_mode: wgpu::VertexStepMode::Instance,
                        attributes: &wgpu::vertex_attr_array![
                            0 => Float32x2, 1 => Float32, 2 => Float32, 3 => Float32
                        ],
                    })],
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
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
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(if post_multiplied {
                            // Every flake is white, so only its alpha needs compositing.
                            wgpu::BlendState {
                                color: wgpu::BlendComponent::REPLACE,
                                alpha: wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING.alpha,
                            }
                        } else {
                            wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING
                        }),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            });
        tracing::debug!(?alpha_mode, ?format, "configured overlay color");
        let instance_bytes = u64::from(flake_count.max(1)) * size_of::<FlakeInstance>() as u64;
        if instance_bytes > self.device.limits().max_buffer_size {
            return Err(Error::FlakeCount(flake_count as usize));
        }
        let instances = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("flake instances"),
            size: instance_bytes,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let viewport = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("logical viewport"),
            size: size_of::<[f32; 2]>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let viewport_bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: viewport.as_entire_binding(),
            }],
        });
        Ok(FlakeRenderer {
            surface,
            config,
            pipeline,
            instances,
            viewport,
            viewport_bind_group,
            logical_size: (0, 0),
        })
    }

    /// Returns false if the compositor is temporarily unable to accept a frame.
    pub fn draw<'a>(
        &self,
        target: &mut FlakeRenderer,
        (width, height): (u32, u32),
        logical_size: (u32, u32),
        flakes: impl FnOnce() -> &'a [FlakeInstance],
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

        let flakes = flakes();
        let instance_bytes = bytemuck::cast_slice(flakes);
        if instance_bytes.len() as u64 > target.instances.size() {
            return Err(Error::FlakeCount(flakes.len()));
        }
        if !instance_bytes.is_empty() {
            self.queue
                .write_buffer(&target.instances, 0, instance_bytes);
        }
        if logical_size != target.logical_size {
            let (width, height) = logical_size;
            let pixels_to_clip = [2.0 / width as f32, -2.0 / height as f32];
            self.queue
                .write_buffer(&target.viewport, 0, bytemuck::bytes_of(&pixels_to_clip));
            target.logical_size = logical_size;
        }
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
            pass.set_pipeline(&target.pipeline);
            pass.set_bind_group(0, &target.viewport_bind_group, &[]);
            pass.set_vertex_buffer(0, target.instances.slice(..));
            pass.draw(0..4, 0..flakes.len() as u32);
        }
        self.queue.submit([encoder.finish()]);
        before_present();
        self.queue.present(frame);
        Ok(true)
    }
}
