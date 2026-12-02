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
    #[error("snow piles exceed the GPU buffer capacity")]
    PileCapacity,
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
    pub aspect: f32,
    pub style: u32,
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct PileInstance {
    pub origin: [f32; 2],
    pub size: [f32; 2],
    pub column_width: f32,
    /// Offset and length of this pile's profile in Frame::pile_heights.
    pub samples: [u32; 2],
    pub seed: u32,
    pub sparkle_time: f32,
    pub clip_x: [f32; 2],
}

pub struct Frame<'a> {
    pub flakes: &'a [FlakeInstance],
    pub piles: &'a [PileInstance],
    pub pile_heights: &'a [f32],
}

pub struct FlakeRenderer {
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    pipeline: wgpu::RenderPipeline,
    instances: wgpu::Buffer,
    pile_pipeline: wgpu::RenderPipeline,
    pile_instances: Option<wgpu::Buffer>,
    profile_layout: wgpu::BindGroupLayout,
    profile: Option<(wgpu::Buffer, wgpu::BindGroup)>,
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
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("overlay"),
            source: wgpu::ShaderSource::Wgsl(
                concat!(include_str!("flakes.wgsl"), "\n", include_str!("pile.wgsl")).into(),
            ),
        });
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
        prefer_mailbox: bool,
    ) -> Result<FlakeRenderer, Error> {
        let preferred = if prefer_mailbox {
            wgpu::PresentMode::Mailbox
        } else {
            wgpu::PresentMode::Fifo
        };
        self.attach_surface(surface, flake_count, preferred, false)
    }

    pub fn attach_x11(
        &self,
        surface: wgpu::Surface<'static>,
        flake_count: u32,
    ) -> Result<FlakeRenderer, Error> {
        self.attach_surface(surface, flake_count, wgpu::PresentMode::Fifo, true)
    }

    fn attach_surface(
        &self,
        surface: wgpu::Surface<'static>,
        flake_count: u32,
        preferred: wgpu::PresentMode,
        x11_argb: bool,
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
        // EGL advertises Opaque even when the X11 ARGB visual carries alpha.
        .or_else(|| {
            (x11_argb && caps.alpha_modes.contains(&CompositeAlphaMode::Opaque))
                .then_some(CompositeAlphaMode::Opaque)
        })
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
            present_mode: if caps.present_modes.contains(&preferred) {
                preferred
            } else {
                wgpu::PresentMode::Fifo
            },
            desired_maximum_frame_latency: 2,
            alpha_mode,
            view_formats: vec![],
        };

        let viewport_layout =
            self.device
                .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: None,
                    entries: &[wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::VERTEX,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Uniform,
                            has_dynamic_offset: false,
                            min_binding_size: None,
                        },
                        count: None,
                    }],
                });
        let layout = self
            .device
            .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: None,
                bind_group_layouts: &[Some(&viewport_layout)],
                immediate_size: 0,
            });
        let profile_layout =
            self.device
                .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: Some("pile profiles"),
                    entries: &[wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Storage { read_only: true },
                            has_dynamic_offset: false,
                            min_binding_size: None,
                        },
                        count: None,
                    }],
                });
        let pile_layout = self
            .device
            .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: None,
                bind_group_layouts: &[Some(&viewport_layout), Some(&profile_layout)],
                immediate_size: 0,
            });

        let post_multiplied = alpha_mode == CompositeAlphaMode::PostMultiplied;
        let create_pipeline = |layout: &wgpu::PipelineLayout,
                               label,
                               vertex,
                               fragment,
                               stride,
                               attributes: &[wgpu::VertexAttribute]| {
            self.device
                .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: Some(label),
                    layout: Some(layout),
                    vertex: wgpu::VertexState {
                        module: &self.shader,
                        entry_point: Some(vertex),
                        compilation_options: Default::default(),
                        buffers: &[Some(wgpu::VertexBufferLayout {
                            array_stride: stride,
                            step_mode: wgpu::VertexStepMode::Instance,
                            attributes,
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
                        entry_point: Some(fragment),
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
                                // Straight-alpha surface fallback keeps the foreground RGB.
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
                })
        };
        let flake_attributes = wgpu::vertex_attr_array![
            0 => Float32x2, 1 => Float32, 2 => Float32, 3 => Float32, 4 => Float32, 5 => Uint32
        ];
        let pile_attributes = wgpu::vertex_attr_array![
            0 => Float32x2, 1 => Float32x2, 2 => Float32, 3 => Uint32x2, 4 => Uint32, 5 => Float32, 6 => Float32x2
        ];
        let pipeline = create_pipeline(
            &layout,
            "snowflakes",
            "vertex",
            "fragment",
            size_of::<FlakeInstance>() as u64,
            &flake_attributes,
        );
        let pile_pipeline = create_pipeline(
            &pile_layout,
            "snow piles",
            "pile_vertex",
            "pile_fragment",
            size_of::<PileInstance>() as u64,
            &pile_attributes,
        );
        tracing::debug!(?alpha_mode, ?format, "configured overlay color");
        let instance_bytes = u64::from(flake_count.max(1)) * size_of::<FlakeInstance>() as u64;
        if instance_bytes > self.device.limits().max_buffer_size {
            return Err(Error::FlakeCount(flake_count as usize));
        }
        let instances = self.instance_buffer("flake instances", instance_bytes);
        let viewport = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("logical viewport"),
            size: size_of::<[f32; 2]>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let viewport_bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &viewport_layout,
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
            pile_pipeline,
            pile_instances: None,
            profile_layout,
            profile: None,
            viewport,
            viewport_bind_group,
            logical_size: (0, 0),
        })
    }

    fn instance_buffer(&self, label: &str, size: u64) -> wgpu::Buffer {
        self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    /// Returns false if the compositor is temporarily unable to accept a frame.
    pub fn draw<'a>(
        &self,
        target: &mut FlakeRenderer,
        (width, height): (u32, u32),
        logical_size: (u32, u32),
        scene: impl FnOnce() -> Frame<'a>,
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

        let Frame {
            flakes,
            piles,
            pile_heights,
        } = scene();
        let instance_bytes = bytemuck::cast_slice(flakes);
        let size = instance_bytes.len() as u64;
        if size > target.instances.size() {
            let limit = self.device.limits().max_buffer_size;
            if size > limit {
                return Err(Error::FlakeCount(flakes.len()));
            }
            target.instances =
                self.instance_buffer("flake instances", size.next_power_of_two().min(limit));
        }
        if !instance_bytes.is_empty() {
            self.queue
                .write_buffer(&target.instances, 0, instance_bytes);
        }
        if !piles.is_empty() {
            self.upload_piles(target, piles, pile_heights)?;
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
            if !piles.is_empty() {
                pass.set_pipeline(&target.pile_pipeline);
                pass.set_bind_group(1, &target.profile.as_ref().unwrap().1, &[]);
                pass.set_vertex_buffer(0, target.pile_instances.as_ref().unwrap().slice(..));
                pass.draw(0..4, 0..piles.len() as u32);
            }
        }
        self.queue.submit([encoder.finish()]);
        before_present();
        self.queue.present(frame);
        Ok(true)
    }

    fn upload_piles(
        &self,
        target: &mut FlakeRenderer,
        piles: &[PileInstance],
        heights: &[f32],
    ) -> Result<(), Error> {
        let instance_bytes = bytemuck::cast_slice(piles);
        let profile_bytes = bytemuck::cast_slice(heights);
        let instance_size = instance_bytes.len() as u64;
        let profile_size = profile_bytes.len() as u64;
        let limits = self.device.limits();
        let profile_limit = limits
            .max_buffer_size
            .min(limits.max_storage_buffer_binding_size);
        if profile_size > profile_limit || instance_size > limits.max_buffer_size {
            return Err(Error::PileCapacity);
        }
        if target
            .pile_instances
            .as_ref()
            .is_none_or(|buffer| buffer.size() < instance_size)
        {
            target.pile_instances = Some(
                self.instance_buffer(
                    "pile instances",
                    instance_size
                        .next_power_of_two()
                        .min(limits.max_buffer_size),
                ),
            );
        }
        self.queue
            .write_buffer(target.pile_instances.as_ref().unwrap(), 0, instance_bytes);
        if target
            .profile
            .as_ref()
            .is_none_or(|(buffer, _)| buffer.size() < profile_size)
        {
            let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("pile heights"),
                size: profile_size.next_power_of_two().clamp(4, profile_limit),
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let binding = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &target.profile_layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: buffer.as_entire_binding(),
                }],
            });
            target.profile = Some((buffer, binding));
        }
        self.queue
            .write_buffer(&target.profile.as_ref().unwrap().0, 0, profile_bytes);
        Ok(())
    }
}
