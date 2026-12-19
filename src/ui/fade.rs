use blit::{Content, LogicalRect, Paint, PhysicalRect, Ui};
use blit_wgpu::{Capture, PrepareContext, Render, RenderContext, Renderer, SnapshotSlot};

/// snapshot slot retained for the list fade; slots are global to the
/// renderer and this app is the only capture user
fn slot() -> SnapshotSlot {
    SnapshotSlot::new(0).expect("slot 0 is below MAX_SNAPSHOTS")
}

/// the fade's two recorded halves share one renderer: the marker only
/// declares the capture, the quad samples it and draws
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum FadeInput {
    /// copy the framebuffer strip into the snapshot slot (draws nothing)
    Capture,
    /// blend the captured strip over `fade_top..content_bottom`
    Draw { content_bottom: u32, fade_top: u32 },
}

/// invisible paint placed after the backdrop and before the song
/// list: captures the framebuffer strip the fade will composite
/// over (`Render::capture`, retained per-slot snapshot)
pub struct BackdropCapture;

impl<C> Content<C> for BackdropCapture
where
    C: Paint<BackdropCapture, Scalar = f32>,
{
    fn insert(self, ui: &mut Ui<'_, C>) {
        ui.paint(move |cx, area| cx.context_mut().paint(area, &self));
    }
}

impl Paint<BackdropCapture> for Renderer {
    fn paint(&mut self, bounds: LogicalRect, _: &BackdropCapture) {
        self.record(bounds).push(FadeInput::Capture, |input, cx| {
            cx.render::<FadeRenderer>(input)
        });
    }
}

/// fades previously painted content (the song list) into the
/// backdrop over a strip: samples the retained backdrop snapshot
/// (see `BackdropCapture`) and blends it over the strip with alpha
/// ramping 0 at `fade_top` to 1 at `content_bottom`, so rows
/// dissolve into whatever is actually behind them
pub struct ListFade {
    pub content_bottom: f32,
    pub fade_top: f32,
}

impl<C> Content<C> for ListFade
where
    C: Paint<ListFade, Scalar = f32>,
{
    fn insert(self, ui: &mut Ui<'_, C>) {
        ui.paint(move |cx, area| cx.context_mut().paint(area, &self));
    }
}

impl Paint<ListFade> for Renderer {
    fn paint(&mut self, bounds: LogicalRect, fade: &ListFade) {
        let input = FadeInput::Draw {
            content_bottom: fade.content_bottom.to_bits(),
            fade_top: fade.fade_top.to_bits(),
        };
        self.record(bounds)
            .push(input, |input, cx| cx.render::<FadeRenderer>(input));
    }
}

const FADE_WGSL: &str = r#"
struct FadeParams {
    // fade strip in framebuffer pixels
    bounds: vec4<f32>,
    // ramp start (top) and end (bottom, opaque) y
    ramp: vec2<f32>,
    clip: u32,
    pad: u32,
    // framebuffer coordinate of the captured snapshot area's top-left
    capture_origin: vec2<i32>,
    // texel coordinate in the snapshot view for the area's top-left
    texel_origin: vec2<i32>,
}

@group(1) @binding(0) var<uniform> fade: FadeParams;
@group(2) @binding(0) var capture_tex: texture_2d<f32>;

@vertex
fn fade_quad(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let corner = vec2(f32(index & 1u), f32(index >> 1u));
    let pixel = fade.bounds.xy + corner * fade.bounds.zw;
    return vec4(pixel * frame.transform.xy + frame.transform.zw, 0.0, 1.0);
}

@fragment
fn fade_fragment(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pos = position.xy;
    // retained backdrop texels are premultiplied linear output in an
    // area-sized snapshot texture: sample framebuffer pos via the
    // snapshot area origin and texel origin; blend over current content
    // with alpha ramping in over the fade strip
    let sample = vec2<i32>(pos) - fade.capture_origin + fade.texel_origin;
    let texel = textureLoad(capture_tex, sample, 0);
    let a = clamp((pos.y - fade.ramp.x) / max(fade.ramp.y - fade.ramp.x, 1.0), 0.0, 1.0);
    let coverage = clip_coverage(pos, fade.clip);
    let alpha = a * coverage;
    return vec4(texel.rgb * alpha, alpha);
}
"#;

struct FadeRenderer {
    pipeline: wgpu::RenderPipeline,
    /// fade parameters (bounds, ramp, clip)
    params: wgpu::BindGroup,
    buffer: wgpu::Buffer,
    /// backdrop sampling bind group, reused while the snapshot
    /// slot's texture generation is unchanged
    backdrop: Option<(u64, wgpu::BindGroup)>,
    /// last frame that prepared a draw, for idle cache pruning
    last_used: u64,
}

impl Render for FadeRenderer {
    type Input = FadeInput;
    type Prepared = wgpu::BindGroup;

    fn new(cx: &PrepareContext<'_>) -> Self {
        let device = cx.device();
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("list fade parameters"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("list fade"),
            source: wgpu::ShaderSource::Wgsl([blit_wgpu::SHADER, FADE_WGSL].concat().into()),
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("list fade pipeline"),
            bind_group_layouts: &[Some(cx.layout()), Some(&layout), Some(cx.texture_layout())],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("list fade pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("fade_quad"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fade_fragment"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: cx.format(),
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("list fade parameters"),
            size: 48,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let params = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("list fade parameters"),
            layout: &layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: buffer.as_entire_binding(),
            }],
        });
        Self {
            pipeline,
            params,
            buffer,
            backdrop: None,
            last_used: cx.frame(),
        }
    }

    fn capture(&self, input: &FadeInput, bounds: PhysicalRect) -> Option<Capture> {
        matches!(input, FadeInput::Capture).then(|| Capture::new(bounds, slot()))
    }

    fn prepare(
        &mut self,
        input: &FadeInput,
        cx: &mut PrepareContext<'_>,
    ) -> Option<wgpu::BindGroup> {
        let FadeInput::Draw {
            content_bottom,
            fade_top,
        } = *input
        else {
            // capture-only: the copy is recorded without a draw
            return None;
        };
        let snapshot = cx.recorded_snapshot(slot())?;
        self.last_used = cx.frame();
        let scale = cx.scale;
        let mut bytes = [0u8; 48];
        let floats = [
            cx.bounds.x as f32,
            cx.bounds.y as f32,
            cx.bounds.width as f32,
            cx.bounds.height as f32,
            f32::from_bits(fade_top) * scale,
            f32::from_bits(content_bottom) * scale,
        ];
        for (chunk, value) in bytes[..24].as_chunks_mut::<4>().0.iter_mut().zip(floats) {
            *chunk = value.to_ne_bytes();
        }
        bytes[24..28].copy_from_slice(&cx.clip.to_ne_bytes());
        bytes[32..36].copy_from_slice(&snapshot.area.x.to_ne_bytes());
        bytes[36..40].copy_from_slice(&snapshot.area.y.to_ne_bytes());
        bytes[40..44].copy_from_slice(&(snapshot.texel_origin[0] as i32).to_ne_bytes());
        bytes[44..48].copy_from_slice(&(snapshot.texel_origin[1] as i32).to_ne_bytes());
        cx.queue().write_buffer(&self.buffer, 0, &bytes);

        let backdrop = match &self.backdrop {
            Some((generation, group)) if *generation == snapshot.generation => group.clone(),
            _ => {
                let group = cx.texture_bind_group(snapshot.view);
                self.backdrop = Some((snapshot.generation, group.clone()));
                group
            }
        };
        Some(backdrop)
    }

    fn render(&mut self, prepared: &[wgpu::BindGroup], cx: &mut RenderContext<'_>) {
        let pass = cx.pass();
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(1, &self.params, &[]);
        for backdrop in prepared {
            pass.set_bind_group(2, backdrop, &[]);
            pass.draw(0..4, 0..1);
        }
    }

    fn prune(&mut self, frame: u64, idle_frames: u32) {
        if frame.saturating_sub(self.last_used) > u64::from(idle_frames) {
            self.backdrop = None;
        }
    }

    fn release(&mut self) {
        self.backdrop = None;
    }
}
