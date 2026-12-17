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

/// One page in the window: a tab's latest frame and the agent's marks on it.
pub struct PageView<'a> {
    pub frame: Option<&'a PaintFrame>,
    pub marks: Option<&'a AgentMarks>,
    /// The page's size in CSS pixels (its viewport).
    pub size: (u32, u32),
    /// Shown above the page in compare mode, e.g. "A · http://localhost:3000/orders", or a fixed size ("390×844").
    pub label: Option<String>,
}

/// What the window shows: one page, or a pair's two pages side by side, and the chrome around them.
pub struct Model<'a> {
    pub pages: Vec<PageView<'a>>,
    /// The pages keep their own size, scaled down to fit (a pair, or a tab whose size the agent chose); otherwise
    /// the one page fills the page area.
    pub fixed: bool,
    /// A pair's last step: whether the pages differed and the regions of differing pixels (CSS pixels).
    pub differences: Option<(bool, &'a [[u32; 4]])>,
    pub chrome: Chrome<'a>,
}

/// Where a page is drawn in the window, in points, and how its CSS pixels scale to them.
#[derive(Clone, Copy, Debug)]
pub struct Slot {
    pub rect: egui::Rect,
    pub scale: f32,
}

/// Between a pair's pages, and above each for its label (points).
const PAIR_GAP: f32 = 8.0;
pub const PAIR_LABEL: f32 = 24.0;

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
    /// One texture per page slot (two for a pair) and the frame each holds.
    pages: [Option<PageTexture>; 2],
    uploaded_seq: [u64; 2],
    /// The window is hidden behind others or minimized: nothing is drawn (see `render`).
    occluded: bool,
    egui: egui::Context,
    egui_input: egui_winit::State,
    egui_renderer: egui_wgpu::Renderer,
    timeline_open: bool,
    /// Compare mode: frame the regions where a pair's pages differed.
    differences_open: bool,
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
            pages: [None, None],
            uploaded_seq: [0, 0],
            occluded: false,
            egui,
            egui_input,
            egui_renderer,
            timeline_open: true,
            differences_open: true,
        }
    }

    /// The window's size (logical) for a page of `page` CSS pixels with the chrome around it.
    pub fn window_size_for(page: (u32, u32), timeline_open: bool) -> (f64, f64) {
        let side = if timeline_open { panel::TIMELINE_WIDTH } else { 0.0 };
        (page.0 as f64 + side as f64, page.1 as f64 + panel::TOP_BAR as f64)
    }

    /// The window's size (logical) for a page of `page` CSS pixels shown at its own size under its label.
    pub fn window_size_for_fixed(page: (u32, u32), timeline_open: bool) -> (f64, f64) {
        let (w, h) = Self::window_size_for(page, timeline_open);
        (w, h + PAIR_LABEL as f64)
    }

    /// The window's size (logical) for a pair of pages of `page` CSS pixels each, shown at half their size.
    pub fn window_size_for_pair(page: (u32, u32), timeline_open: bool) -> (f64, f64) {
        let side = if timeline_open { panel::TIMELINE_WIDTH } else { 0.0 };
        (page.0 as f64 + PAIR_GAP as f64 + side as f64, page.1 as f64 / 2.0 + (panel::TOP_BAR + PAIR_LABEL) as f64)
    }

    /// Where each page goes: one page fills the page area (its viewport follows it). With `fixed` (a pair, or a tab
    /// whose size the agent chose) the pages share it side by side under their labels, each scaled down to fit (their
    /// viewports stay as they are); a single one is centred.
    pub fn slots(&self, sizes: &[(u32, u32)], fixed: bool) -> Vec<Slot> {
        let area = self.page_rect();
        if sizes.len() < 2 && !fixed {
            return vec![Slot { rect: area, scale: 1.0 }];
        }
        let n = sizes.len().max(1) as f32;
        let width = ((area.width() - PAIR_GAP * (n - 1.0)) / n).max(1.0);
        let height = (area.height() - PAIR_LABEL).max(1.0);
        sizes
            .iter()
            .enumerate()
            .map(|(i, &(w, h))| {
                let scale = (width / w.max(1) as f32).min(height / h.max(1) as f32).min(1.0);
                let centre = if sizes.len() == 1 { (width - w as f32 * scale) / 2.0 } else { 0.0 };
                let min = egui::pos2(area.min.x + i as f32 * (width + PAIR_GAP) + centre, area.min.y + PAIR_LABEL);
                Slot { rect: egui::Rect::from_min_size(min, egui::vec2(w as f32 * scale, h as f32 * scale)), scale }
            })
            .collect()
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

    /// Forgets the uploaded frames, e.g. when the view switches to another tab.
    pub fn invalidate(&mut self) {
        self.uploaded_seq = [u64::MAX; 2];
    }

    /// Does slot `i` (0, or 1 for a pair's page B) need this frame uploaded?
    pub fn needs_upload(&self, i: usize, frame: &PaintFrame) -> bool {
        frame.seq != self.uploaded_seq[i.min(1)]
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
        let sizes: Vec<(u32, u32)> = model.pages.iter().map(|p| p.size).collect();
        let slots = self.slots(&sizes, model.fixed);
        let frames: Vec<Option<&PaintFrame>> =
            model.pages.iter().take(2).map(|p| p.frame.filter(|f| f.width > 0 && f.height > 0)).collect();
        for (i, frame) in frames.iter().enumerate() {
            if let Some(frame) = frame
                && self.needs_upload(i, frame)
            {
                self.upload(gpu, i, frame);
            }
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

        let (prims, mut textures, screen) = self.run_egui(model, &slots, &mut rendered);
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
            for (i, slot) in slots.iter().enumerate().take(2) {
                let (Some(page), Some(Some(_))) = (&self.pages[i], frames.get(i)) else { continue };
                let ppp = screen.pixels_per_point;
                let (w, h) = (self.config.width as f32, self.config.height as f32);
                let r = slot.rect;
                let x = (r.min.x * ppp).min(w - 1.0);
                let y = (r.min.y * ppp).min(h - 1.0);
                let pw = (r.width() * ppp).min(w - x).max(1.0);
                let ph = (r.height() * ppp).min(h - y).max(1.0);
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

    /// Runs one egui pass: the chrome, and over each page the agent's marks (CSS pixels, scaled to the page's slot),
    /// and for a pair the pages' labels and the regions where they differed.
    fn run_egui(
        &mut self,
        model: &Model,
        slots: &[Slot],
        rendered: &mut Rendered,
    ) -> (Vec<egui::ClippedPrimitive>, egui::TexturesDelta, egui_wgpu::ScreenDescriptor) {
        let input = self.egui_input.take_egui_input(&self.window);
        let mut timeline_open = self.timeline_open;
        let mut differences_open = self.differences_open;
        let mut actions = Vec::new();
        let mut marks_animating = false;
        let output = self.egui.run_ui(input, |ui| {
            let compare = model.differences.map(|(differs, _)| (differs, &mut differences_open));
            panel::top_bar(ui, &model.chrome, &mut timeline_open, compare, &mut actions);
            if self.timeline_open {
                panel::timeline(ui, &model.chrome);
            }
            let painter =
                ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("agent marks")));
            for (page, slot) in model.pages.iter().zip(slots) {
                let to_slot = egui::emath::TSTransform::new(slot.rect.min.to_vec2(), slot.scale);
                if let Some(label) = &page.label {
                    let at = egui::pos2(slot.rect.min.x + 6.0, slot.rect.min.y - PAIR_LABEL / 2.0);
                    painter.text(at, egui::Align2::LEFT_CENTER, label, egui::FontId::proportional(12.0), panel::label_color());
                }
                if let Some(marks) = page.marks {
                    let (shapes, animating) = overlay::shapes(marks, Instant::now());
                    marks_animating |= animating;
                    painter.with_clip_rect(slot.rect).extend(shapes.into_iter().map(|mut s| {
                        s.transform(to_slot);
                        s
                    }));
                }
                if let Some((true, regions)) = model.differences
                    && self.differences_open
                {
                    painter.with_clip_rect(slot.rect).extend(overlay::regions(regions).into_iter().map(|mut s| {
                        s.transform(to_slot);
                        s
                    }));
                }
            }
        });
        self.timeline_open = timeline_open;
        self.differences_open = differences_open;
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

    fn upload(&mut self, gpu: &Gpu, i: usize, frame: &PaintFrame) {
        let i = i.min(1);
        let size = wgpu::Extent3d {
            width: frame.width,
            height: frame.height,
            depth_or_array_layers: 1,
        };
        let same_size = self.pages[i].as_ref().is_some_and(|p| p.texture.size() == size);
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
            self.pages[i] = Some(PageTexture {
                texture,
                bind_group,
            });
        }
        let page = self.pages[i].as_ref().unwrap();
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
        self.uploaded_seq[i] = frame.seq;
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
