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
    #[error("rectangle count {0} exceeds the instance buffer capacity")]
    RectCount(usize),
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

#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct RectInstance {
    pos: [f32; 2],
    size: [f32; 2],
    opacity: f32,
    snow_heights: [f32; 2],
    snow_x: f32,
}

impl RectInstance {
    pub fn outline(pos: [f32; 2], size: [f32; 2], opacity: f32) -> Self {
        Self {
            pos,
            size,
            opacity,
            snow_heights: [0.0; 2],
            snow_x: -1.0,
        }
    }
}

pub fn snow_strip(
    rects: &mut Vec<RectInstance>,
    origin: [f32; 2],
    width: f32,
    column_width: f32,
    heights: &[f32],
) {
    if heights.is_empty() {
        return;
    }
    let height_at = |boundary: usize, x: f32| {
        if x <= 0.0 || x >= width {
            return 0.0;
        }
        let sum: f32 = [
            1.0, 2.0, 4.0, 7.0, 10.0, 12.0, 12.0, 10.0, 7.0, 4.0, 2.0, 1.0,
        ]
        .into_iter()
        .enumerate()
        .map(|(tap, weight)| {
            let index = (boundary + tap).saturating_sub(6).min(heights.len() - 1);
            heights[index] * weight
        })
        .sum();
        let taper_width = (width * 0.22).min(36.0);
        let edge = (x.min(width - x) / taper_width).min(1.0);
        sum / 72.0 * edge * edge * (3.0 - 2.0 * edge)
    };

    let mut left = 0.0;
    let mut left_height = 0.0_f32;
    for column in 0..heights.len() {
        let right = ((column + 1) as f32 * column_width).min(width);
        let right_height = height_at(column + 1, right);
        if right > left && left_height.max(right_height) > 0.0 {
            rects.push(RectInstance {
                pos: [origin[0] + left, origin[1]],
                size: [right - left, 0.0],
                opacity: 1.0,
                snow_heights: [left_height, right_height],
                snow_x: left,
            });
        }
        left = right;
        left_height = right_height;
    }
}

pub struct Frame<'a> {
    pub flakes: &'a [FlakeInstance],
    pub rects: &'a [RectInstance],
}

pub struct FlakeRenderer {
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    pipeline: wgpu::RenderPipeline,
    instances: wgpu::Buffer,
    rect_pipeline: wgpu::RenderPipeline,
    rect_instances: Option<wgpu::Buffer>,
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

        let post_multiplied = alpha_mode == CompositeAlphaMode::PostMultiplied;
        let create_pipeline =
            |label, vertex, fragment, stride, attributes: &[wgpu::VertexAttribute]| {
                self.device
                    .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                        label: Some(label),
                        layout: Some(&layout),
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
                                    // All geometry is white, so only its alpha needs compositing.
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
        let flake_attributes =
            wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32, 2 => Float32, 3 => Float32];
        let rect_attributes = wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x2, 2 => Float32, 3 => Float32x2, 4 => Float32];
        let pipeline = create_pipeline(
            "snowflakes",
            "vertex",
            "fragment",
            size_of::<FlakeInstance>() as u64,
            &flake_attributes,
        );
        let rect_pipeline = create_pipeline(
            "window edges and snow piles",
            "rect_vertex",
            "rect_fragment",
            size_of::<RectInstance>() as u64,
            &rect_attributes,
        );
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
            rect_pipeline,
            rect_instances: None,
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

        let Frame { flakes, rects } = scene();
        let instance_bytes = bytemuck::cast_slice(flakes);
        if instance_bytes.len() as u64 > target.instances.size() {
            return Err(Error::FlakeCount(flakes.len()));
        }
        if !instance_bytes.is_empty() {
            self.queue
                .write_buffer(&target.instances, 0, instance_bytes);
        }
        let rect_bytes = bytemuck::cast_slice(rects);
        if !rect_bytes.is_empty() {
            let size = rect_bytes.len() as u64;
            let limit = self.device.limits().max_buffer_size;
            if size > limit {
                return Err(Error::RectCount(rects.len()));
            }
            if target
                .rect_instances
                .as_ref()
                .is_none_or(|buffer| buffer.size() < size)
            {
                target.rect_instances = Some(self.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("rectangle instances"),
                    size: size.next_power_of_two().min(limit),
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }));
            }
            self.queue
                .write_buffer(target.rect_instances.as_ref().unwrap(), 0, rect_bytes);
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
            if !rects.is_empty() {
                pass.set_pipeline(&target.rect_pipeline);
                pass.set_vertex_buffer(0, target.rect_instances.as_ref().unwrap().slice(..));
                pass.draw(0..4, 0..rects.len() as u32);
            }
        }
        self.queue.submit([encoder.finish()]);
        before_present();
        self.queue.present(frame);
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snow_strip_has_continuous_tapered_ends() {
        let mut rects = Vec::new();
        let mut heights = [10.0; 50];
        heights[25] = 30.0;
        snow_strip(&mut rects, [25.0, 50.0], 100.0, 2.0, &heights);

        assert_eq!(rects.first().unwrap().snow_heights[0], 0.0);
        assert_eq!(rects.last().unwrap().snow_heights[1], 0.0);
        assert!(rects[0].snow_heights[1] < rects[15].snow_heights[1]);
        assert!(rects[25].snow_heights[0] < heights[25]);
        for pair in rects.windows(2) {
            assert_eq!(pair[0].snow_heights[1], pair[1].snow_heights[0]);
        }
    }
}
