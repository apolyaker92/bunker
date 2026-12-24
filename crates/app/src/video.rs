//! Moving video in the interface. Whoever has a picture puts it in the `Feed`; the newest one is
//! copied into a GPU texture and drawn to fit.

use iced::futures::{Stream, stream};
use iced::wgpu;
use iced::widget::shader::{self, Pipeline, Primitive, Viewport};
use iced::{Rectangle, mouse};
use livekit::webrtc::video_frame::{VideoBuffer, VideoFormatType};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

pub struct Picture {
    pub id: u64,
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
}

impl std::fmt::Debug for Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Picture {} ({} x {})", self.id, self.w, self.h)
    }
}

#[derive(Debug, Default)]
pub struct Feed {
    picture: Mutex<Option<Arc<Picture>>>,
    pub arrived: AtomicU64,
    spare: Mutex<Vec<u8>>,
    news: Notify,
    watched: AtomicBool,
    /// Someone looks again.
    pub back: Notify,
}

/// The widest or highest picture that is shown as it is.
const MOST: u32 = 4096;

impl Feed {
    pub fn put(&self, b: &dyn VideoBuffer) {
        let (w, h) = (b.width(), b.height());
        if w == 0 || h == 0 {
            return;
        }
        // Someone's app may send any size, and graphics cards take no more than theirs
        if w.max(h) > MOST {
            let k = MOST as f32 / w.max(h) as f32;
            let fit = |n: u32| ((n as f32 * k) as i32).clamp(2, MOST as i32);
            return self.put(&b.to_i420().scale(fit(w), fit(h)));
        }
        let mut px = std::mem::take(&mut *self.spare.lock().unwrap());
        px.resize((w * h * 4) as usize, 0);
        // "ABGR" is named from the high byte down: in memory it is red, green, blue, alpha
        b.to_argb(VideoFormatType::ABGR, &mut px, w * 4, w as i32, h as i32);
        let id = self.arrived.fetch_add(1, Relaxed) + 1;
        let old = self.picture.lock().unwrap().replace(Arc::new(Picture { id, w, h, px }));
        if let Some(old) = old.and_then(Arc::into_inner) {
            *self.spare.lock().unwrap() = old.px;
        }
        self.news.notify_one();
    }
    /// Pictures are only worth unpacking while someone looks.
    pub fn watch(&self, on: bool) {
        if !self.watched.swap(on, Relaxed) && on {
            self.back.notify_one();
        }
    }
    pub fn watched(&self) -> bool {
        self.watched.load(Relaxed)
    }
    pub fn clear(&self) {
        *self.picture.lock().unwrap() = None;
        *self.spare.lock().unwrap() = vec![];
        self.news.notify_one();
    }
    pub fn latest(&self) -> Option<Arc<Picture>> {
        self.picture.lock().unwrap().clone()
    }
}

pub struct Watched(pub Arc<Feed>);

impl Hash for Watched {
    fn hash<H: Hasher>(&self, h: &mut H) {
        Arc::as_ptr(&self.0).hash(h);
    }
}
struct Looking(Arc<Feed>);
impl Drop for Looking {
    fn drop(&mut self) {
        self.0.watch(false);
    }
}

impl Watched {
    pub fn news(&self) -> impl Stream<Item = ()> + use<> {
        self.0.watch(true);
        stream::unfold(Looking(self.0.clone()), |feed| async {
            feed.0.news.notified().await;
            Some(((), feed))
        })
    }
}

pub struct Screen(pub Arc<Feed>);

impl<M> shader::Program<M> for Screen {
    type State = ();
    type Primitive = Shot;
    fn draw(&self, _: &(), _: mouse::Cursor, _: Rectangle) -> Shot {
        Shot(self.0.clone())
    }
}

#[derive(Debug)]
pub struct Shot(Arc<Feed>);

pub struct Gpu {
    pipeline: wgpu::RenderPipeline,
    format: wgpu::TextureFormat,
    sampler: wgpu::Sampler,
    picture: Option<(wgpu::Texture, wgpu::BindGroup)>,
    fit: wgpu::Buffer,
    last: u64,
}

impl Primitive for Shot {
    type Pipeline = Gpu;

    fn prepare(&self, gpu: &mut Gpu, device: &wgpu::Device, queue: &wgpu::Queue, room: &Rectangle, _: &Viewport) {
        let most = device.limits().max_texture_dimension_2d;
        let Some(p) = self.0.latest().filter(|p| p.w.max(p.h) <= most) else {
            gpu.picture = None;
            return;
        };
        // Keep the picture's shape: black bars fill what is left
        let k = (room.width / room.height) / (p.w as f32 / p.h as f32);
        let fit = [k.max(1.), (1. / k).max(1.), 0., 0.].map(f32::to_ne_bytes).concat();
        queue.write_buffer(&gpu.fit, 0, &fit);
        let size = wgpu::Extent3d {
            width: p.w,
            height: p.h,
            depth_or_array_layers: 1,
        };
        if gpu.picture.as_ref().is_none_or(|(t, _)| t.size() != size) {
            gpu.resize(device, size);
        } else if p.id == gpu.last {
            return;
        }
        gpu.last = p.id;
        let texture = &gpu.picture.as_ref().expect("made above").0;
        let layout = wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(p.w * 4),
            rows_per_image: None,
        };
        queue.write_texture(texture.as_image_copy(), &p.px, layout, size);
    }

    fn draw(&self, gpu: &Gpu, pass: &mut wgpu::RenderPass<'_>) -> bool {
        if let Some((_, bind)) = &gpu.picture {
            pass.set_pipeline(&gpu.pipeline);
            pass.set_bind_group(0, bind, &[]);
            pass.draw(0..3, 0..1);
        }
        true
    }
}

const WGSL: &str = "
struct V { @builtin(position) at: vec4f, @location(0) uv: vec2f }
@vertex fn vs(@builtin(vertex_index) i: u32) -> V {
  let p = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
  return V(vec4f(p.x * 2.0 - 1.0, 1.0 - p.y * 2.0, 0.0, 1.0), p);
}
@group(0) @binding(0) var t: texture_2d<f32>;
@group(0) @binding(1) var s: sampler;
@group(0) @binding(2) var<uniform> fit: vec4f;
@fragment fn fs(v: V) -> @location(0) vec4f {
  let p = (v.uv - 0.5) * fit.xy + 0.5;
  let c = textureSample(t, s, p);
  if (any(p < vec2f(0.0)) || any(p > vec2f(1.0))) { return vec4f(0.0, 0.0, 0.0, 1.0); }
  return c;
}
";

impl Pipeline for Gpu {
    fn new(device: &wgpu::Device, _: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: None,
            source: wgpu::ShaderSource::Wgsl(WGSL.into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("video"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                targets: &[Some(format.into())],
                compilation_options: Default::default(),
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let fit = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            pipeline,
            format,
            sampler,
            picture: None,
            fit,
            last: 0,
        }
    }
}

impl Gpu {
    fn resize(&mut self, device: &wgpu::Device, size: wgpu::Extent3d) {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("video"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            // Match how the window's surface treats colour, so frames are not brightened twice
            format: if self.format.is_srgb() {
                wgpu::TextureFormat::Rgba8UnormSrgb
            } else {
                wgpu::TextureFormat::Rgba8Unorm
            },
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&texture.create_view(&Default::default())),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: self.fit.as_entire_binding(),
                },
            ],
        });
        self.picture = Some((texture, bind));
    }
}

#[test]
fn a_picture_of_any_size_can_be_shown() {
    use livekit::webrtc::video_frame::I420Buffer;
    let feed = Feed::default();
    for (w, h) in [(640, 360), (16_000, 16), (16, 9_000)] {
        feed.put(&I420Buffer::new(w, h));
        let p = feed.latest().unwrap();
        assert!(p.w.max(p.h) <= MOST && p.px.len() == (p.w * p.h * 4) as usize, "{p:?}");
    }
}
