//! Optional native window that presents the off-screen frames. Creating or dropping it never touches
//! the browser session; it only uploads the latest BGRA frame into a texture and draws it.

mod overlay;

use ghostpane_core::AgentMarks;
use ghostpane_engine::browser::PaintFrame;
use std::sync::Arc;
use std::time::Instant;
use winit::window::Window;

const SHADER: &str = r#"
struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) i: u32) -> VsOut {
    var corners = array<vec2<f32>, 4>(
        vec2<f32>(-1.0, 1.0), vec2<f32>(1.0, 1.0), vec2<f32>(-1.0, -1.0), vec2<f32>(1.0, -1.0)
    );
    let p = corners[i];
    var out: VsOut;
    out.pos = vec4<f32>(p, 0.0, 1.0);
    out.uv = vec2<f32>((p.x + 1.0) * 0.5, (1.0 - p.y) * 0.5);
    return out;
}

@group(0) @binding(0) var page: texture_2d<f32>;
@group(0) @binding(1) var samp: sampler;

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    return textureSample(page, samp, in.uv);
}
"#;

/// GPU objects that outlive individual windows.
pub struct Gpu {
    instance: wgpu::Instance,
    device: wgpu::Device,
    queue: wgpu::Queue,
    layout: wgpu::BindGroupLayout,
    pipeline: Option<(wgpu::TextureFormat, wgpu::RenderPipeline)>,
    sampler: wgpu::Sampler,
}

impl Default for Gpu {
    fn default() -> Self {
        Self::new()
    }
}

impl Gpu {
    pub fn new() -> Self {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::PRIMARY,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            ..Default::default()
        }))
        .expect("no GPU adapter");
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("ghostpane view"),
            ..Default::default()
        }))
        .expect("cannot create GPU device");
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("page texture"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        multisampled: false,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        Self {
            instance,
            device,
            queue,
            layout,
            pipeline: None,
            sampler,
        }
    }

    fn pipeline(&mut self, format: wgpu::TextureFormat) -> &wgpu::RenderPipeline {
        if self.pipeline.as_ref().is_none_or(|(f, _)| *f != format) {
            let module = self
                .device
                .create_shader_module(wgpu::ShaderModuleDescriptor {
                    label: Some("page"),
                    source: wgpu::ShaderSource::Wgsl(SHADER.into()),
                });
            let layout = self
                .device
                .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("page"),
                    bind_group_layouts: &[Some(&self.layout)],
                    immediate_size: 0,
                });
            let pipeline = self
                .device
                .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: Some("page"),
                    layout: Some(&layout),
                    vertex: wgpu::VertexState {
                        module: &module,
                        entry_point: Some("vs_main"),
                        buffers: &[],
                        compilation_options: Default::default(),
                    },
                    fragment: Some(wgpu::FragmentState {
                        module: &module,
                        entry_point: Some("fs_main"),
                        targets: &[Some(wgpu::ColorTargetState {
                            format,
                            blend: None,
                            write_mask: wgpu::ColorWrites::ALL,
                        })],
                        compilation_options: Default::default(),
                    }),
                    primitive: wgpu::PrimitiveState {
                        topology: wgpu::PrimitiveTopology::TriangleStrip,
                        ..Default::default()
                    },
                    depth_stencil: None,
                    multisample: wgpu::MultisampleState::default(),
                    multiview_mask: None,
                    cache: None,
                });
            self.pipeline = Some((format, pipeline));
        }
        &self.pipeline.as_ref().unwrap().1
    }
}

struct PageTexture {
    texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
}

pub struct View {
    pub window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    page: Option<PageTexture>,
    uploaded_seq: u64,
    egui: egui::Context,
    egui_renderer: egui_wgpu::Renderer,
}

impl View {
    pub fn new(gpu: &Gpu, window: Arc<Window>) -> Self {
        let surface = gpu
            .instance
            .create_surface(window.clone())
            .expect("cannot create surface");
        let size = window.inner_size();
        // The page buffer is already sRGB-encoded BGRA: present it as Bgra8Unorm without conversion.
        let config = surface_config(size.width.max(1), size.height.max(1));
        surface.configure(&gpu.device, &config);
        let egui_renderer = egui_wgpu::Renderer::new(&gpu.device, config.format, Default::default());
        Self {
            window,
            surface,
            config,
            page: None,
            uploaded_seq: 0,
            egui: egui::Context::default(),
            egui_renderer,
        }
    }

    pub fn resize(&mut self, gpu: &Gpu, width: u32, height: u32) {
        if width > 0 && height > 0 {
            self.config.width = width;
            self.config.height = height;
            self.surface.configure(&gpu.device, &self.config);
        }
    }

    /// Forgets the uploaded frame, e.g. when the view switches to another tab.
    pub fn invalidate(&mut self) {
        self.uploaded_seq = u64::MAX;
    }

    pub fn needs_upload(&self, frame: &PaintFrame) -> bool {
        frame.seq != self.uploaded_seq
    }

    /// Draws the page and, over it, the agent's marks. Returns true while the marks animate, so the
    /// caller keeps redrawing.
    pub fn render(&mut self, gpu: &mut Gpu, frame: &PaintFrame, marks: Option<&AgentMarks>) -> bool {
        if frame.width == 0 || frame.height == 0 {
            return false;
        }
        if self.needs_upload(frame) {
            self.upload(gpu, frame);
        }
        let surface_texture = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t) => t,
            wgpu::CurrentSurfaceTexture::Suboptimal(t) => {
                self.surface.configure(&gpu.device, &self.config);
                t
            }
            _ => {
                self.surface.configure(&gpu.device, &self.config);
                return false;
            }
        };
        let target = surface_texture
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let format = self.config.format;
        let pipeline = gpu.pipeline(format).clone();
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("page"),
            });

        let (shapes, animating) = marks.map_or_else(Default::default, |m| overlay::shapes(m, Instant::now()));
        let (prims, mut textures, screen) = self.run_egui(shapes);
        for (id, deltas) in &textures.set {
            for delta in deltas {
                self.egui_renderer.update_texture(&gpu.device, &gpu.queue, *id, delta);
            }
        }
        let extra = self
            .egui_renderer
            .update_buffers(&gpu.device, &gpu.queue, &mut encoder, &prims, &screen);
        {
            let mut pass = encoder
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("page"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &target,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::WHITE),
                            store: wgpu::StoreOp::Store,
                        },
                        depth_slice: None,
                    })],
                    ..Default::default()
                })
                .forget_lifetime();
            if let Some(page) = &self.page {
                pass.set_pipeline(&pipeline);
                pass.set_bind_group(0, &page.bind_group, &[]);
                pass.draw(0..4, 0..1);
            }
            self.egui_renderer.render(&mut pass, &prims, &screen);
        }
        gpu.queue.submit(extra.into_iter().chain(std::iter::once(encoder.finish())));
        for id in &textures.free {
            self.egui_renderer.free_texture(id);
        }
        // Applied above; egui asserts that no delta is dropped unhandled.
        textures.clear();
        self.window.pre_present_notify();
        gpu.queue.present(surface_texture);
        animating
    }

    /// Runs one egui pass that paints `shapes` over the whole window (points = CSS pixels).
    fn run_egui(
        &mut self,
        shapes: Vec<egui::Shape>,
    ) -> (Vec<egui::ClippedPrimitive>, egui::TexturesDelta, egui_wgpu::ScreenDescriptor) {
        let ppp = self.window.scale_factor() as f32;
        let size = egui::vec2(self.config.width as f32 / ppp, self.config.height as f32 / ppp);
        let mut input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
            ..Default::default()
        };
        input.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(ppp);
        let output = self.egui.run_pass(input, |ctx| {
            ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("agent marks")))
                .extend(shapes.clone());
        });
        let prims = self.egui.tessellate(output.shapes, output.pixels_per_point);
        let screen = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [self.config.width, self.config.height],
            pixels_per_point: output.pixels_per_point,
        };
        (prims, output.textures_delta, screen)
    }

    fn upload(&mut self, gpu: &Gpu, frame: &PaintFrame) {
        let size = wgpu::Extent3d {
            width: frame.width,
            height: frame.height,
            depth_or_array_layers: 1,
        };
        let same_size = self.page.as_ref().is_some_and(|p| p.texture.size() == size);
        if !same_size {
            let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("page"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Bgra8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let bind_group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("page"),
                layout: &gpu.layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&gpu.sampler),
                    },
                ],
            });
            self.page = Some(PageTexture {
                texture,
                bind_group,
            });
        }
        let page = self.page.as_ref().unwrap();
        gpu.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &page.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &frame.bgra,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4 * frame.width),
                rows_per_image: Some(frame.height),
            },
            size,
        );
        self.uploaded_seq = frame.seq;
    }
}

fn surface_config(width: u32, height: u32) -> wgpu::SurfaceConfiguration {
    wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format: wgpu::TextureFormat::Bgra8Unorm,
        width,
        height,
        present_mode: wgpu::PresentMode::AutoVsync,
        desired_maximum_frame_latency: 2,
        alpha_mode: wgpu::CompositeAlphaMode::Auto,
        view_formats: vec![],
        color_space: wgpu::SurfaceColorSpace::Auto,
    }
}
