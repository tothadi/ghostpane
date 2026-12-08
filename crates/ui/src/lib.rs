//! Optional native window that presents the off-screen frames. Creating or dropping it never touches
//! the browser session; it only uploads the latest BGRA frame into a texture and draws it.

mod overlay;
mod panel;

pub use egui::Pos2;
pub use panel::{Chrome, UiAction};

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
            label: Some("GhostPane view"),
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

/// What the window shows: the tab's latest frame, the agent's marks on it, and the chrome around it.
pub struct Model<'a> {
    pub frame: Option<&'a PaintFrame>,
    pub marks: Option<&'a AgentMarks>,
    pub chrome: Chrome<'a>,
}

/// The result of a redraw.
pub struct Rendered {
    /// Something still moves (marks, hover effects): redraw again soon.
    pub animating: bool,
    /// What the user asked for in the chrome.
    pub actions: Vec<UiAction>,
}

pub struct View {
    pub window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    page: Option<PageTexture>,
    uploaded_seq: u64,
    /// The window is hidden behind others or minimized: nothing is drawn (see `render`).
    occluded: bool,
    egui: egui::Context,
    egui_input: egui_winit::State,
    egui_renderer: egui_wgpu::Renderer,
    timeline_open: bool,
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
        let egui = egui::Context::default();
        panel::style(&egui);
        let egui_input = egui_winit::State::new(
            egui.clone(),
            egui::ViewportId::ROOT,
            &*window,
            Some(window.scale_factor() as f32),
            None,
            Some(gpu.device.limits().max_texture_dimension_2d as usize),
        );
        let egui_renderer = egui_wgpu::Renderer::new(&gpu.device, config.format, Default::default());
        Self {
            window,
            surface,
            config,
            page: None,
            uploaded_seq: 0,
            occluded: false,
            egui,
            egui_input,
            egui_renderer,
            timeline_open: true,
        }
    }

    /// The window's size (logical) for a page of `page` CSS pixels with the chrome around it.
    pub fn window_size_for(page: (u32, u32), timeline_open: bool) -> (f64, f64) {
        let side = if timeline_open { panel::TIMELINE_WIDTH } else { 0.0 };
        (page.0 as f64 + side as f64, page.1 as f64 + panel::TOP_BAR as f64)
    }

    /// Where the page sits in the window, in points (= CSS pixels).
    pub fn page_rect(&self) -> egui::Rect {
        let scale = self.window.scale_factor() as f32;
        let w = self.config.width as f32 / scale;
        let h = self.config.height as f32 / scale;
        let side = if self.timeline_open { panel::TIMELINE_WIDTH } else { 0.0 };
        egui::Rect::from_min_max(
            egui::pos2(0.0, panel::TOP_BAR),
            egui::pos2((w - side).max(1.0), h.max(panel::TOP_BAR + 1.0)),
        )
    }

    /// Lets the chrome see a window event first. Returns true when it was meant for the chrome.
    pub fn on_event(&mut self, event: &winit::event::WindowEvent) -> bool {
        // egui-winit answers a redraw with "repaint", which would request the next redraw forever.
        if matches!(event, winit::event::WindowEvent::RedrawRequested) {
            return false;
        }
        let response = self.egui_input.on_window_event(&self.window, event);
        if response.repaint {
            self.window.request_redraw();
        }
        response.consumed
    }

    pub fn resize(&mut self, gpu: &Gpu, width: u32, height: u32) {
        if width > 0 && height > 0 {
            self.config.width = width;
            self.config.height = height;
            self.surface.configure(&gpu.device, &self.config);
        }
    }

    /// The window was covered or uncovered (`WindowEvent::Occluded`). While it is covered, the caller doesn't ask for
    /// redraws; uncovered, it is drawn again with the latest frame.
    pub fn set_occluded(&mut self, occluded: bool) {
        self.occluded = occluded;
        if !occluded {
            self.window.request_redraw();
        }
    }

    pub fn occluded(&self) -> bool {
        self.occluded
    }

    /// Forgets the uploaded frame, e.g. when the view switches to another tab.
    pub fn invalidate(&mut self) {
        self.uploaded_seq = u64::MAX;
    }

    pub fn needs_upload(&self, frame: &PaintFrame) -> bool {
        frame.seq != self.uploaded_seq
    }

    /// Draws the chrome, the page in its rectangle and the agent's marks over it.
    ///
    /// The surface texture comes first, the page upload after it: `write_texture` stages the frame until the next
    /// `queue.submit`, so an upload for a frame that is then skipped stays in memory. A window behind others gets no
    /// surface texture (Occluded or Timeout) for as long as it stays there, and a page that animates paints 60 frames a
    /// second, 16 MB each on a Retina display: the staged uploads grew to 42 GB in twelve minutes and hung the Mac.
    pub fn render(&mut self, gpu: &mut Gpu, model: &Model) -> Rendered {
        let mut rendered = Rendered { animating: false, actions: Vec::new() };
        let surface_texture = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t) => t,
            wgpu::CurrentSurfaceTexture::Suboptimal(t) => {
                self.surface.configure(&gpu.device, &self.config);
                t
            }
            // Not visible now: skip the frame, nothing uploaded; the next one after the window shows again draws.
            wgpu::CurrentSurfaceTexture::Occluded | wgpu::CurrentSurfaceTexture::Timeout => return rendered,
            _ => {
                self.surface.configure(&gpu.device, &self.config);
                return rendered;
            }
        };
        let frame = model.frame.filter(|f| f.width > 0 && f.height > 0);
        if let Some(frame) = frame
            && self.needs_upload(frame)
        {
            self.upload(gpu, frame);
        }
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

        let page_rect = self.page_rect();
        let (prims, mut textures, screen) = self.run_egui(model, page_rect, &mut rendered);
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
            if let (Some(page), Some(_)) = (&self.page, frame) {
                let ppp = screen.pixels_per_point;
                let (w, h) = (self.config.width as f32, self.config.height as f32);
                let x = (page_rect.min.x * ppp).min(w - 1.0);
                let y = (page_rect.min.y * ppp).min(h - 1.0);
                let pw = (page_rect.width() * ppp).min(w - x).max(1.0);
                let ph = (page_rect.height() * ppp).min(h - y).max(1.0);
                pass.set_viewport(x, y, pw, ph, 0.0, 1.0);
                pass.set_pipeline(&pipeline);
                pass.set_bind_group(0, &page.bind_group, &[]);
                pass.draw(0..4, 0..1);
                pass.set_viewport(0.0, 0.0, w, h, 0.0, 1.0);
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
        rendered
    }

    /// Runs one egui pass: the chrome, and the agent's marks over the page (points = CSS pixels).
    fn run_egui(
        &mut self,
        model: &Model,
        page_rect: egui::Rect,
        rendered: &mut Rendered,
    ) -> (Vec<egui::ClippedPrimitive>, egui::TexturesDelta, egui_wgpu::ScreenDescriptor) {
        let input = self.egui_input.take_egui_input(&self.window);
        let mut timeline_open = self.timeline_open;
        let mut actions = Vec::new();
        let mut marks_animating = false;
        let output = self.egui.run_ui(input, |ui| {
            panel::top_bar(ui, &model.chrome, &mut timeline_open, &mut actions);
            if self.timeline_open {
                panel::timeline(ui, &model.chrome);
            }
            if let Some(marks) = model.marks {
                let (shapes, animating) = overlay::shapes(marks, Instant::now());
                marks_animating = animating;
                let offset = page_rect.min.to_vec2();
                ui.ctx()
                    .layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("agent marks")))
                    .with_clip_rect(page_rect)
                    .extend(shapes.into_iter().map(|mut s| {
                        s.translate(offset);
                        s
                    }));
            }
        });
        self.timeline_open = timeline_open;
        self.egui_input.handle_platform_output(&self.window, output.platform_output);
        let repaint_now = output
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .is_some_and(|v| v.repaint_delay.is_zero());
        rendered.animating = marks_animating || repaint_now;

        rendered.actions = actions;
        let prims = self.egui.tessellate(output.shapes, output.pixels_per_point);
        let screen = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [self.config.width, self.config.height],
            pixels_per_point: output.pixels_per_point,
        };
        (prims, output.textures_delta, screen)
    }

    pub fn timeline_open(&self) -> bool {
        self.timeline_open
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
