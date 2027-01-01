//! Pictures shown straight from the graphics card, without coming back to the memory of the computer.
//!
//! The render engine ([`crate::gpu`]) and the window each have a wgpu device and a queue of their own:
//! the interface never waits behind the frames that are being computed. But Direct3D 12 has one device
//! per card in a program, whatever the number of times it is asked for: what one of them made, the other
//! can read. A frame ready for the screen stays in a buffer of the card ([`OnCard`]), the window sees the
//! same memory as a buffer of its own, and a small pass puts it in a texture of the interface
//! ([`Window::show`]).
//!
//! What makes it safe:
//! - only buffers go from one to the other: at the end of each submission, Direct3D 12 considers them in
//!   no particular state, so neither device has to know what the other did;
//! - the engine waits for the end of its computations before handing a picture over;
//! - the window keeps the picture until its own pass is over ([`wgpu::Queue::on_submitted_work_done`]):
//!   only then is its memory used for another frame.
//!
//! Where that cannot be (another graphics API, a window on another card, no more room on the card, or an
//! error), the picture is read back, and sent to the window as any texture.
//! `RUSTYVEG_DIRECT=0` forces that.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use eframe::egui::{self, TextureHandle, TextureId};
use eframe::egui_wgpu::RenderState;
use eframe::wgpu;

use crate::gpu::{At, Gpu, Picture, block_on};

/// The pixels of a picture in the memory of the computer: image and, in HDR, its signal.
pub type Pixels = (Arc<egui::ColorImage>, Option<Arc<egui::ColorImage>>);

/// A picture left on the card, ready for the screen.
pub struct OnCard {
    gpu: Arc<Gpu>,
    window: Arc<Window>,
    size: [u32; 2],
    image: wgpu::Buffer,
    /// In HDR, its signal (luminances on the PQ scale).
    signal: Option<wgpu::Buffer>,
    /// The same, once read back.
    pixels: OnceLock<Option<Pixels>>,
}

impl OnCard {
    /// `image`, `signal`: made by the `display` pass of `gpu`, over by now.
    pub fn new(gpu: Arc<Gpu>, window: Arc<Window>, size: [u32; 2], image: wgpu::Buffer, signal: Option<wgpu::Buffer>) -> OnCard {
        let card = OnCard { gpu, window, size, image, signal, pixels: OnceLock::new() };
        card.gpu.count_on_card(card.bytes() as i64);
        card
    }

    fn bytes(&self) -> u64 {
        self.image.size() + self.signal.as_ref().map_or(0, wgpu::Buffer::size)
    }

    /// Its pixels, if they have been read back.
    pub fn here(&self) -> Option<&Pixels> {
        self.pixels.get()?.as_ref()
    }

    /// Its pixels, read back the first time they are asked for: that waits for the card.
    pub fn pixels(&self) -> Option<&Pixels> {
        let read = |buf: &wgpu::Buffer| Some(Arc::new(image_of(self.size, &self.gpu.fetch(buf).ok()?)));
        self.pixels.get_or_init(|| Some((read(&self.image)?, match &self.signal { Some(s) => Some(read(s)?), None => None }))).as_ref()
    }

    /// The card no longer answers: what was not read back is gone.
    pub fn is_lost(&self) -> bool {
        self.here().is_none() && self.gpu.failure().is_some()
    }
}

impl Drop for OnCard {
    fn drop(&mut self) {
        self.gpu.count_on_card(-(self.bytes() as i64));
        self.gpu.give([self.image.clone()].into_iter().chain(self.signal.take()));
    }
}

/// An image of `size` from its bytes R, G, B, 255.
pub fn image_of(size: [u32; 2], data: &[u8]) -> egui::ColorImage {
    let size = size.map(|v| v as usize);
    egui::ColorImage::from_rgba_premultiplied(size, &data[..size[0] * size[1] * 4])
}

/// A texture of the interface filled on the card.
pub struct Canvas {
    window: Arc<Window>,
    texture: wgpu::Texture,
    id: TextureId,
}

impl Drop for Canvas {
    fn drop(&mut self) {
        // What is being drawn may still show it: let go a little later.
        self.window.gone.lock().expect("textures").push((Instant::now(), self.id));
    }
}

#[cfg(test)]
impl Window {
    /// As if the card had refused something.
    pub fn refuse(&self) {
        self.failed.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
impl Canvas {
    pub fn texture(&self) -> &wgpu::Texture {
        &self.texture
    }
}

/// A picture that the interface can draw: a texture filled on the card, or sent from the memory.
#[derive(Clone)]
pub enum Shown {
    Direct(Arc<Canvas>),
    Sent(TextureHandle),
}

impl Shown {
    pub fn id(&self) -> TextureId {
        match self {
            Shown::Direct(c) => c.id,
            Shown::Sent(t) => t.id(),
        }
    }

    #[cfg(test)]
    pub fn resolution(&self) -> [usize; 2] {
        match self {
            Shown::Direct(c) => [c.texture.width() as usize, c.texture.height() as usize],
            Shown::Sent(t) => t.resolution(),
        }
    }
}

/// Where pictures are shown one after the other: the texture filled on the card, and the one sent from
/// the memory.
#[derive(Default)]
pub struct Screen {
    canvas: Option<Arc<Canvas>>,
    sent: Option<TextureHandle>,
    shown: Option<Shown>,
}

impl Screen {
    /// Shows `picture`. If its pixels are nowhere any more, what was shown stays.
    pub fn show(&mut self, ctx: &egui::Context, picture: &Picture) {
        if let At::OnCard(card) = &picture.at
            && card.window.show(card, &mut self.canvas, None)
        {
            self.shown = self.canvas.clone().map(Shown::Direct);
        } else if let Some((image, _)) = picture.pixels() {
            self.send(ctx, image.clone());
        }
    }

    /// Shows the hatching over the highlights of `picture` from `threshold` (8 bits; of its signal in
    /// HDR); `hatch` makes it of pixels in the memory.
    pub fn zebra(&mut self, ctx: &egui::Context, picture: &Picture, threshold: u8, hatch: impl FnOnce(&egui::ColorImage, u8) -> egui::ColorImage) {
        if let At::OnCard(card) = &picture.at
            && card.window.show(card, &mut self.canvas, Some(threshold))
        {
            self.shown = self.canvas.clone().map(Shown::Direct);
        } else if let Some((image, signal)) = picture.pixels() {
            self.send(ctx, hatch(signal.as_ref().unwrap_or(image), threshold).into());
        }
    }

    fn send(&mut self, ctx: &egui::Context, image: Arc<egui::ColorImage>) {
        match &mut self.sent {
            Some(t) => t.set(image, egui::TextureOptions::LINEAR),
            None => self.sent = Some(ctx.load_texture("preview", image, egui::TextureOptions::LINEAR)),
        }
        self.shown = self.sent.clone().map(Shown::Sent);
    }

    pub fn shown(&self) -> Option<&Shown> {
        self.shown.as_ref()
    }
}

/// The window's side of the card.
pub struct Window {
    render: RenderState,
    layout: wgpu::BindGroupLayout,
    show: wgpu::ComputePipeline,
    zebra: wgpu::ComputePipeline,
    /// Textures no longer used, and since when.
    gone: Mutex<Vec<(Instant, TextureId)>>,
    /// The card refused something once: the pictures are sent, from then on.
    failed: AtomicBool,
}

impl Window {
    /// The window of `render`, if it can show what `gpu` leaves on the card.
    pub fn open(render: &RenderState, gpu: &Gpu) -> Result<Arc<Window>, String> {
        if std::env::var("RUSTYVEG_DIRECT").is_ok_and(|v| v == "0") {
            return Err("turned off by RUSTYVEG_DIRECT".into());
        }
        let device = &render.device;
        if !same_card(device, gpu.device()) {
            return Err("the window and the render engine do not share a Direct3D 12 device".into());
        }
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry { binding, visibility: wgpu::ShaderStages::COMPUTE, ty, count: None };
        let buffer = |ty| wgpu::BindingType::Buffer { ty, has_dynamic_offset: false, min_binding_size: None };
        let texture = wgpu::BindingType::StorageTexture { access: wgpu::StorageTextureAccess::WriteOnly, format: wgpu::TextureFormat::Rgba8Unorm, view_dimension: wgpu::TextureViewDimension::D2 };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("picture on the card"),
            entries: &[entry(0, buffer(wgpu::BufferBindingType::Storage { read_only: true })), entry(1, buffer(wgpu::BufferBindingType::Uniform)), entry(2, texture)],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("screen"), source: wgpu::ShaderSource::Wgsl(rveg_video::gpu::SCREEN.into()) });
        let pipeline = |name: &str| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(name),
                layout: Some(&pipeline_layout),
                module: &module,
                entry_point: Some(name),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        let (show, zebra) = (pipeline("show"), pipeline("zebra"));
        match block_on(scope.pop()) {
            Some(e) => Err(e.to_string()),
            None => Ok(Arc::new(Window { render: render.clone(), layout, show, zebra, gone: Mutex::default(), failed: AtomicBool::new(false) })),
        }
    }

    /// Can it show a picture of `size` without its pixels being sent?
    pub fn takes(&self, size: [u32; 2]) -> bool {
        let limits = self.render.device.limits();
        let bytes = size[0] as u64 * size[1] as u64 * 4;
        !self.failed.load(Ordering::Relaxed) && size.iter().all(|v| *v <= limits.max_texture_dimension_2d) && bytes <= limits.max_storage_buffer_binding_size.min(limits.max_buffer_size)
    }

    /// Lets go of the textures that nothing shows any more.
    fn tidy(&self) {
        let mut gone = self.gone.lock().expect("textures");
        let old = gone.iter().take_while(|(since, _)| since.elapsed() > Duration::from_secs(1)).count();
        if old > 0 {
            let mut renderer = self.render.renderer.write();
            gone.drain(..old).for_each(|(_, id)| renderer.free_texture(&id));
        }
    }

    fn show(self: &Arc<Self>, picture: &Arc<OnCard>, canvas: &mut Option<Arc<Canvas>>, zebra: Option<u8>) -> bool {
        if self.failed.load(Ordering::Relaxed) {
            return false;
        }
        self.tidy();
        let (device, queue) = (&self.render.device, &self.render.queue);
        let scopes = [wgpu::ErrorFilter::OutOfMemory, wgpu::ErrorFilter::Validation].map(|f| device.push_error_scope(f));
        let [w, h] = picture.size;
        let source = zebra.and(picture.signal.as_ref()).unwrap_or(&picture.image);
        let done = seen_by(device, source).map(|picture_buf| {
            let size = wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 };
            let canvas = match canvas.take() {
                Some(c) if c.texture.size() == size => canvas.insert(c),
                _ => canvas.insert(Arc::new(self.canvas(size))),
            };
            let mut params = [0u8; 16];
            for (at, v) in params.chunks_exact_mut(4).zip([w, h, zebra.unwrap_or(0) as u32, 0]) {
                at.copy_from_slice(&v.to_le_bytes());
            }
            let params = wgpu::util::DeviceExt::create_buffer_init(device, &wgpu::util::BufferInitDescriptor { label: None, contents: &params, usage: wgpu::BufferUsages::UNIFORM });
            let view = canvas.texture.create_view(&Default::default());
            let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: picture_buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: params.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&view) },
                ],
            });
            let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("picture on the card") });
            {
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_pipeline(if zebra.is_some() { &self.zebra } else { &self.show });
                pass.set_bind_group(0, &bg, &[]);
                pass.dispatch_workgroups(w.div_ceil(16), h.div_ceil(16), 1);
            }
            // Before the interface is drawn: on the same queue, in order.
            queue.submit([enc.finish()]);
            // Its memory is not used for another frame before that is over.
            let kept = picture.clone();
            queue.on_submitted_work_done(move || drop(kept));
        });
        let mut ok = done.is_some();
        for scope in scopes.into_iter().rev() {
            if let Some(e) = block_on(scope.pop()) {
                eprintln!("The pictures go through the memory of the computer: {e}");
                ok = false;
            }
        }
        self.failed.fetch_or(!ok, Ordering::Relaxed);
        ok
    }

    fn canvas(self: &Arc<Self>, size: wgpu::Extent3d) -> Canvas {
        let texture = self.render.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("preview"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let id = self.render.renderer.write().register_native_texture(&self.render.device, &texture.create_view(&Default::default()), wgpu::FilterMode::Linear);
        Canvas { window: self.clone(), texture, id }
    }
}

/// Are these two devices of wgpu the same one for Direct3D 12?
fn same_card(a: &wgpu::Device, b: &wgpu::Device) -> bool {
    #[cfg(windows)]
    {
        use wgpu::hal::api::Dx12;
        // SAFETY: both are only compared, and let go of here.
        let (a, b) = unsafe { (a.as_hal::<Dx12>(), b.as_hal::<Dx12>()) };
        matches!((a, b), (Some(a), Some(b)) if a.raw_device() == b.raw_device())
    }
    #[cfg(not(windows))]
    {
        let _ = (a, b);
        false
    }
}

/// The memory of `buffer`, a buffer of another device of wgpu on the same card ([`same_card`]), as a
/// buffer that the passes of `device` can read.
fn seen_by(device: &wgpu::Device, buffer: &wgpu::Buffer) -> Option<wgpu::Buffer> {
    #[cfg(windows)]
    {
        use wgpu::hal::{api::Dx12, dx12};
        // SAFETY: the resource is counted by COM, so it outlives the two buffers; both devices are the
        // same one for Direct3D 12. It was filled by a submission that is over, hence initialized and in
        // the common state, and the picture that holds it is kept until the one that reads it is over.
        unsafe {
            let resource = buffer.as_hal::<Dx12>()?.raw_resource().clone();
            let raw = dx12::Device::buffer_from_raw(resource, buffer.size());
            Some(device.create_buffer_from_hal::<Dx12>(raw, &wgpu::BufferDescriptor { label: Some("picture on the card"), size: buffer.size(), usage: wgpu::BufferUsages::STORAGE, mapped_at_creation: false }))
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (device, buffer);
        None
    }
}
