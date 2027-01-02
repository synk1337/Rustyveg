//! GPU render engine: runs the engine's render graph ([`Node`]) on the GPU (wgpu), with the WGSL
//! shaders of `rveg_video::gpu`.
//!
//! It renders the same frame as the CPU engine (the GPU = CPU tests below): each pass is a
//! port of a CPU function. What is not ported yet (timecode, plug-ins with
//! no GPU equivalent) is computed on the CPU in the middle of the graph: the
//! frame is read back, processed, then uploaded again. Without a usable GPU, or after a GPU
//! error, the editor falls back to the CPU.
//!
//! Several render threads share the GPU: each reads its sources (decoding) and prepares them
//! in parallel, then frames are computed on the GPU as long as their video memory fits in
//! [`BUDGET`] (many small frames at once, a single very large one).

use std::collections::VecDeque;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::task::{Context, Poll, Wake};
use std::time::{Duration, Instant};

use eframe::egui;
use eframe::egui_wgpu::RenderState;
use eframe::wgpu;
use eframe::wgpu::util::DeviceExt;
use rveg_core::Params;
use rveg_core::i18n::tr;
use rveg_core::tr;
use rveg_engine::{BlendMode, FlowKey, Node, Project, Quality, Runtime, plan_frame};
use rveg_video::color::{GradeOp, Hdr};
use rveg_video::exposure::Seen;
use rveg_video::flow::Flow;
use rveg_video::scope::{Measure, Plan};
use rveg_video::secondary::MaskView;
use rveg_video::gpu::{self as wg, FxKernel, K, PARAMS};
use rveg_video::transition::Side;
use rveg_video::yuv::{Coding, Planes};
use rveg_video::{Bars, CropRect, Fit, Frame, Placing, Rgba, Transition};

use crate::direct::{self, OnCard, Pixels};

/// A frame as the editor shows it (see [`crate::preview`]).
#[derive(Clone)]
pub struct Picture {
    pub at: At,
    /// What the scopes read on it, if they are open.
    pub measure: Option<Arc<Measure>>,
}

/// Where the pixels of a picture are.
#[derive(Clone)]
pub enum At {
    Here(Pixels),
    /// Left on the graphics card, where the window takes them ([`crate::direct`]).
    OnCard(Arc<OnCard>),
}

impl Picture {
    /// From the processor; `wanted`: the scopes to measure ([`rveg_video::scope`]).
    fn of(frame: &Frame, hdr: Option<&Hdr>, wanted: u8) -> Picture {
        let plan = Plan::new(frame.width(), frame.height(), hdr, wanted);
        let px = frame.pixels();
        Picture {
            at: At::Here((crate::preview::display_image(frame, hdr).into(), hdr.map(|h| crate::preview::signal_image(frame, h).into()))),
            measure: (!plan.is_empty()).then(|| plan.measure(&plan.count(|i| plan.levels([px[i].r, px[i].g, px[i].b]))).into()),
        }
    }

    /// Its pixels, if they are in the memory of the computer.
    pub fn here(&self) -> Option<&Pixels> {
        match &self.at {
            At::Here(pixels) => Some(pixels),
            At::OnCard(card) => card.here(),
        }
    }

    /// Its pixels, read back from the card if they are there: that waits for it. `None`: it no longer
    /// answers.
    pub fn pixels(&self) -> Option<&Pixels> {
        match &self.at {
            At::Here(pixels) => Some(pixels),
            At::OnCard(card) => card.pixels(),
        }
    }

    /// Was it left on a card that no longer answers?
    pub fn is_lost(&self) -> bool {
        matches!(&self.at, At::OnCard(card) if card.is_lost())
    }
}

/// Size of an upload buffer (bytes): the sources of a frame follow one another in it, and what does
/// not fit goes on in another.
const STAGING: u64 = 16 << 20;
/// Upload buffers kept for the following frames.
const STAGING_KEPT: usize = 16;

/// Memory of the frames computed at the same time, with their uploads (bytes).
const BUDGET: u64 = 1 << 30;
/// Memory kept in reserve for the following frames (bytes).
const POOL_BYTES: u64 = 512 << 20;
/// Memory of the pictures left on the card for the window, at most (bytes).
const MOST_ON_CARD: u64 = 1536 << 20;

/// Passes of the main module (prelude + `kernels.wgsl`).
const KERNELS: [&str; 121] = [
    "fx_open_flare", "fx_flare_cells", "fx_flare_one", "fx_flare_peaks", "fx_flare_several", "fx_flare_bins",
    "fx_particles",
    "fx_light_leak",
    "fx_gradient_map",
    "fx_keep_color",
    "fx_change_color",
    "fx_levels", "fx_copy", "fx_oil", "fx_watercolor", "fx_halftone", "fx_retro_screen", "fx_pixel_art", "fx_threshold", "fx_solarize",
    "fx_homography", "fx_wall", "fx_tile", "fx_little_planet", "fx_magnifier", "fx_flip",
    "fx_gradient", "fx_fractal_noise", "fx_turbulent", "fx_grid", "fx_cells", "fx_sunburst", "fx_fill",
    "fx_animate",
    "deflicker_gains", "deflicker_apply", "dust", "tnr_acc", "tnr_end", "fx_patch",
    "fx_title",
    "fx_guided_plane",
    "guided_sq",
    "guided_a",
    "guided_b",
    "guided_mul",
    "guided_add",
    "fx_denoise_join",
    "fx_skin_join",
    "fx_clarity_join",
    "fx_dehaze_join",
    "fx_below",
    "fx_glass",
    "echo_acc",
    "echo_end",
    "fx_flash",
    "blend_layer",
    "opaque",
    "matte",
    "fx_wrap_plane",
    "fx_wrap",
    "fx_mask_mix",
    "cut_start",
    "cut_inside",
    "cut_line",
    "cut_side",
    "cut_show",
    "stabilize",
    "downscale",
    "place",
    "place_trail",
    "lay",
    "film_stack",
    "film_start",
    "film_side",
    "film_spread",
    "film_matte",
    "film_dress",
    "gain",
    "add_light",
    "fill",
    "split",
    "composite",
    "transition",
    "between",
    "motion_trail",
    "smear",
    "fx_affine",
    "fx_color_corrector",
    "fx_key_matte",
    "fx_key_apply",
    "fx_spread",
    "fx_alpha_at",
    "fx_under",
    "fx_luma_key",
    "fx_crop",
    "fx_vignette",
    "fx_blur",
    "fx_sharpen",
    "fx_glow_bright",
    "fx_glow_add",
    "fx_pixelate_blocks",
    "fx_pixelate_fill",
    "fx_shake",
    "fx_mix",
    "fx_linear",
    "fx_highlights",
    "fx_bokeh",
    "fx_tilt",
    "fx_bright",
    "fx_accumulate",
    "fx_chromatic",
    "fx_flare",
    "fx_warp",
    "fx_grain",
    "fx_damage",
    "fx_vhs",
    "fx_glitch",
    "fx_posterize",
    "fx_cartoon",
    "fx_edges",
];

/// What nearly every picture goes through: the card works as soon as these passes are compiled.
const FIRST: [&str; 12] = ["gain", "fill", "downscale", "place", "composite", "opaque", "blend_layer", "grade", "display", "measure", "yuv_in", "yuv_out"];
/// Then this one, for the crossfades. Its compilation is the longest, like that of the last ones.
const NEXT: &str = "transition";
const LAST: [&str; 3] = ["fx_patch", "fx_flare_bins", "fx_open_flare"];

/// Passes of the color module (prelude, masks, `grade.wgsl` and `layers.wgsl`).
const GRADES: [&str; 6] = ["grade", "layer_key", "layer_soft", "layer", "layer_view", "layer_end"];

/// Graphics APIs to try in turn, for the window (`window`: OpenGL too, as a last resort) and
/// for rendering. `WGPU_BACKEND=dx12, vulkan, gl…` chooses one (troubleshooting).
///
/// On Windows, DirectX 12 alone first: on some PCs, Vulkan froze Rustyveg before its first
/// frame (the graphics driver, or a program that hooks into Vulkan: game overlays, screen
/// recorders…). DirectX 12 is the API of Windows itself; the others only when it finds no
/// graphics card.
pub fn backends(window: bool) -> Vec<wgpu::Backends> {
    if let Some(chosen) = wgpu::Backends::from_env() {
        return vec![chosen];
    }
    let all = if window { wgpu::Backends::PRIMARY | wgpu::Backends::GL } else { wgpu::Backends::PRIMARY };
    if cfg!(windows) { vec![wgpu::Backends::DX12, all.difference(wgpu::Backends::DX12)] } else { vec![all] }
}

/// Waits for a future on the current thread (native wgpu resolves them without an event loop).
pub(crate) fn block_on<F: Future>(f: F) -> F::Output {
    struct Unpark(std::thread::Thread);
    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Arc::new(Unpark(std::thread::current())).into();
    let mut cx = Context::from_waker(&waker);
    let mut f = std::pin::pin!(f);
    loop {
        match f.as_mut().poll(&mut cx) {
            Poll::Ready(v) => return v,
            Poll::Pending => std::thread::park_timeout(Duration::from_millis(5)),
        }
    }
}

pub struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    /// Name of the GPU and of the graphics API ("NVIDIA GeForce … · Dx12").
    pub name: String,
    /// Software rendering (no real GPU): slower than the CPU engine.
    pub software: bool,
    layout: wgpu::BindGroupLayout,
    display_layout: wgpu::BindGroupLayout,
    samples_layout: wgpu::BindGroupLayout,
    passes: Arc<Passes>,
    dummy: wgpu::Buffer,
    pool: Mutex<Vec<wgpu::Buffer>>,
    staging: Mutex<Vec<wgpu::Buffer>>,
    /// Upload buffers ready to write (CPU-visible memory), reused: fresh memory for every
    /// upload is expensive (measured: 133 MB uploaded at 1.3 GB/s, versus 12 GB/s into memory that
    /// was already served).
    uploads: Arc<Mutex<Vec<wgpu::Buffer>>>,
    /// GPU error (driver, memory, device lost): it is no longer used.
    failed: Arc<Mutex<Option<String>>>,
    /// Video memory reserved by the frames in progress (bytes).
    slots: (Mutex<u64>, Condvar),
    /// Frames being rendered (on the GPU or being prepared).
    active: std::sync::atomic::AtomicUsize,
    /// Largest pixel array a pass can read (bytes).
    max_binding: u64,
    /// Memory taken by the pictures left on the card for the window (bytes).
    on_card: AtomicU64,
    /// What they may take, and when that was looked at.
    room: Mutex<Option<(Instant, u64)>>,
    adapter: wgpu::Adapter,
}

/// The passes, in the order they are compiled: on threads of their own, while the first frames are
/// computed. The compiler of DirectX 12 (FXC) takes up to several seconds over the largest.
struct Passes {
    list: Vec<(&'static str, OnceLock<wgpu::ComputePipeline>)>,
    /// How many are not compiled yet.
    left: (Mutex<usize>, Condvar),
    /// Those to compile (their places in `list`): the next one first.
    next: Mutex<VecDeque<usize>>,
    /// The card is closed: the others are not worth it.
    quit: AtomicBool,
    /// Those the frames have needed.
    #[cfg(test)]
    asked: Mutex<std::collections::BTreeSet<&'static str>>,
}

impl Passes {
    /// Compiles what is left, one pass after the other, on as many threads as the processor can spare.
    fn compile(self: &Arc<Self>, compile: impl Fn(&'static str) -> Result<wgpu::ComputePipeline, String> + Send + Sync + 'static, failed: &Arc<Mutex<Option<String>>>) {
        let compile = Arc::new(compile);
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).saturating_sub(1).clamp(2, 24);
        let work = |this: Arc<Passes>, failed: Arc<Mutex<Option<String>>>| {
            move || {
                let next = || this.next.lock().expect("passes").pop_front();
                while let Some((entry, pipe)) = next().map(|i| &this.list[i]) {
                    if !this.quit.load(Ordering::Relaxed) {
                        let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| compile(entry)));
                        match made.unwrap_or_else(|_| Err(tr("the graphics driver crashed while opening").into())) {
                            Ok(made) => drop(pipe.set(made)),
                            Err(e) => drop(failed.lock().expect("GPU state").get_or_insert(e)),
                        }
                    }
                    *this.left.0.lock().expect("passes") -= 1;
                    this.left.1.notify_all();
                }
            }
        };
        let started = (0..threads).filter(|_| std::thread::Builder::new().name("gpu-shaders".into()).stack_size(8 << 20).spawn(work.clone()(self.clone(), failed.clone())).is_ok()).count();
        if started == 0 {
            work(self.clone(), failed.clone())();
        }
    }

    /// Waits until the first `n` of them are compiled, or one is refused (`failed`).
    fn wait(&self, n: usize, failed: &Mutex<Option<String>>) {
        let (lock, cv) = &self.left;
        let waits = |left: &mut usize| *left > 0 && failed.lock().expect("GPU state").is_none() && self.list[..n].iter().any(|(_, p)| p.get().is_none());
        drop(cv.wait_while(lock.lock().expect("passes"), waits).expect("passes"));
    }

    /// The pass `entry`, if it is compiled; otherwise it comes before the others: a frame needs it.
    fn get(&self, entry: &str) -> Option<&wgpu::ComputePipeline> {
        let i = self.list.iter().position(|(e, _)| *e == entry).expect("known pass");
        let pipe = self.list[i].1.get();
        #[cfg(test)]
        self.asked.lock().expect("passes").insert(self.list[i].0);
        if pipe.is_none() {
            let mut next = self.next.lock().expect("passes");
            if let Some(k) = next.iter().position(|n| *n == i) {
                next.remove(k);
                next.push_front(i);
            }
        }
        pipe
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        self.passes.quit.store(true, Ordering::Relaxed);
    }
}

fn storage(binding: u32, read_only: bool) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only }, has_dynamic_offset: false, min_binding_size: None },
        count: None,
    }
}

fn uniform(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
        count: None,
    }
}

fn f32_bytes(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

/// Threads to convert a frame: several when the GPU has only one or two frames in progress
/// (frame by frame, scrubbing), a single one when many are already rendering in parallel (export).
fn threads_for(pixels: usize, active: usize) -> usize {
    if pixels < 1 << 16 || active > 2 { 1 } else { std::thread::available_parallelism().map_or(4, |n| n.get()).min(8) }
}

/// Writes `px` into `out` as the GPU reads them (4 little-endian floats per pixel), in
/// small chunks: without an intermediate copy of the whole frame.
fn write_pixels(mut out: wgpu::WriteOnly<'_, [u8]>, px: &[Rgba]) {
    const N: usize = 1024;
    let mut tmp = [0u8; N * 16];
    for (k, chunk) in px.chunks(N).enumerate() {
        for (b, p) in tmp.chunks_exact_mut(16).zip(chunk) {
            b[0..4].copy_from_slice(&p.r.to_le_bytes());
            b[4..8].copy_from_slice(&p.g.to_le_bytes());
            b[8..12].copy_from_slice(&p.b.to_le_bytes());
            b[12..16].copy_from_slice(&p.a.to_le_bytes());
        }
        let n = chunk.len() * 16;
        out.slice(k * N * 16..k * N * 16 + n).copy_from_slice(&tmp[..n]);
    }
}

/// Frame read back from the GPU (4 little-endian floats per pixel).
fn bytes_frame(w: u32, h: u32, bytes: &[u8], threads: usize) -> Frame {
    let mut frame = Frame::new(w, h);
    let f = |b: &[u8], i: usize| f32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    let px = frame.pixels_mut();
    let size = px.len().div_ceil(threads.max(1)).max(1);
    let convert = |k: usize, part: &mut [Rgba]| {
        for (i, p) in part.iter_mut().enumerate() {
            let b = &bytes[(k * size + i) * 16..];
            *p = Rgba { r: f(b, 0), g: f(b, 4), b: f(b, 8), a: f(b, 12) };
        }
    };
    if threads <= 1 {
        convert(0, px);
    } else {
        std::thread::scope(|s| {
            for (k, part) in px.chunks_mut(size).enumerate() {
                s.spawn(move || convert(k, part));
            }
        });
    }
    frame
}

impl Gpu {
    /// Opens the most powerful GPU. `software`: accept software rendering
    /// (WARP…) when there is no real GPU (tests).
    pub fn new(software: bool) -> Result<Gpu, String> {
        let options = |fallback| wgpu::RequestAdapterOptions { power_preference: wgpu::PowerPreference::HighPerformance, force_fallback_adapter: fallback, ..Default::default() };
        // Tests: RUSTYVEG_GPU_LOGICIEL=1 forces software rendering (that of the integration machines).
        let forced = software && std::env::var_os("RUSTYVEG_GPU_LOGICIEL").is_some();
        let (mut adapter, mut error) = (None, None);
        // The first graphics API with a graphics card (see `backends`).
        for apis in backends(false) {
            let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
            desc.backends = apis;
            let instance = wgpu::Instance::new(desc);
            let found = match block_on(instance.request_adapter(&options(forced))) {
                Err(_) if software => block_on(instance.request_adapter(&options(true))),
                found => found,
            };
            match found {
                Ok(a) if software || a.get_info().device_type != wgpu::DeviceType::Cpu => {
                    adapter = Some(a);
                    break;
                }
                Ok(a) => error = error.or_else(|| Some(tr!("{name}: software rendering, slower than the CPU", name = a.get_info().name))),
                Err(e) => error = error.or_else(|| Some(tr!("no graphics card ({error})", error = e))),
            }
        }
        let adapter = adapter.ok_or_else(|| error.unwrap_or_default())?;
        let info = adapter.get_info();
        let is_software = info.device_type == wgpu::DeviceType::Cpu;
        let limits = adapter.limits();
        let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor { label: Some("rustyveg"), required_limits: limits.clone(), ..Default::default() }))
            .map_err(|e| tr!("{name}: {error}", name = info.name, error = e))?;
        let failed: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let on_error = failed.clone();
        device.on_uncaptured_error(Arc::new(move |e: wgpu::Error| {
            on_error.lock().expect("GPU state").get_or_insert_with(|| e.to_string());
        }));
        let on_lost = failed.clone();
        device.set_device_lost_callback(move |_, msg| {
            on_lost.lock().expect("GPU state").get_or_insert_with(|| tr!("graphics card lost: {message}", message = msg));
        });
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pass"),
            entries: &[storage(0, true), storage(1, true), storage(2, false), uniform(3), storage(4, true)],
        });
        let display_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("display"),
            entries: &[storage(0, true), storage(2, false), uniform(3), storage(4, true)],
        });
        let samples_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("samples"),
            entries: &[storage(0, true), storage(2, false), uniform(3)],
        });
        let pipeline_layout = |l: &wgpu::BindGroupLayout| device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(l)], immediate_size: 0 });
        let module = |label: &str, src: String| device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some(label), source: wgpu::ShaderSource::Wgsl(src.into()) });
        let kernels = module("passes", [wg::PRELUDE, wg::MASK, wg::KERNELS, wg::FLARE].join("\n"));
        let grade = module("grade", [wg::PRELUDE, wg::MASK, wg::GRADE, wg::LAYERS].join("\n"));
        let display = module("display", wg::DISPLAY.to_owned());
        let (yuv_in, yuv_out) = (module("yuv_in", wg::YUV_IN.to_owned()), module("yuv_out", wg::YUV_OUT.to_owned()));
        let (main, disp, ends) = (pipeline_layout(&layout), pipeline_layout(&display_layout), pipeline_layout(&samples_layout));
        if let Some(e) = block_on(scope.pop()) {
            return Err(tr!("shaders rejected by {name}: {error}", name = info.name, error = e));
        }
        let first = || FIRST.into_iter().chain([NEXT]);
        let others = KERNELS.into_iter().chain(GRADES).filter(|e| !first().any(|f| f == *e) && !LAST.contains(e));
        let list: Vec<_> = first().chain(others).chain(LAST).map(|e| (e, OnceLock::new())).collect();
        let passes = Arc::new(Passes { left: (Mutex::new(list.len()), Condvar::new()), next: Mutex::new((0..list.len()).collect()), list, quit: Default::default(), #[cfg(test)] asked: Default::default() });
        // wgpu keeps the errors per thread: each pass has its scope.
        let compile = {
            let (device, name) = (device.clone(), info.name.clone());
            move |entry: &'static str| {
                let (m, l) = match entry {
                    "display" => (&display, &disp),
                    "measure" => (&display, &ends),
                    "yuv_in" => (&yuv_in, &ends),
                    "yuv_out" => (&yuv_out, &ends),
                    e if GRADES.contains(&e) => (&grade, &main),
                    _ => (&kernels, &main),
                };
                let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
                let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                    label: Some(entry),
                    layout: Some(l),
                    module: m,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    cache: None,
                });
                match block_on(scope.pop()) {
                    None => Ok(pipeline),
                    Some(e) => Err(tr!("shaders rejected by {name}: {error}", name = name, error = e)),
                }
            }
        };
        passes.compile(compile, &failed);
        passes.wait(FIRST.len(), &failed);
        if let Some(e) = failed.lock().expect("GPU state").take() {
            passes.quit.store(true, Ordering::Relaxed);
            return Err(e);
        }
        let dummy = device.create_buffer(&wgpu::BufferDescriptor { label: Some("empty"), size: 16, usage: wgpu::BufferUsages::STORAGE, mapped_at_creation: false });
        let name = format!("{} · {:?}", info.name, info.backend);
        let max_binding = limits.max_storage_buffer_binding_size.min(limits.max_buffer_size);
        Ok(Gpu {
            device,
            queue,
            name,
            software: is_software,
            layout,
            display_layout,
            passes,
            samples_layout,
            dummy,
            pool: Mutex::new(Vec::new()),
            staging: Mutex::new(Vec::new()),
            uploads: Default::default(),
            failed,
            slots: (Mutex::new(0), Condvar::new()),
            active: Default::default(),
            max_binding,
            on_card: Default::default(),
            room: Default::default(),
            adapter,
        })
    }

    /// GPU error since it was opened: the CPU must take over again.
    pub fn failure(&self) -> Option<String> {
        self.failed.lock().expect("GPU state").clone()
    }

    /// Renders a graph to a float frame.
    #[cfg(test)]
    pub fn render(&self, node: Node) -> Result<Frame, String> {
        let (w, h, data) = self.frame(node, |x, img| {
            let (w, h) = (img.w, img.h);
            let data = x.read(&img.buf, image_bytes(w, h))?;
            x.free(img);
            Ok((w, h, data))
        })?;
        // Conversion after freeing the room on the GPU.
        let threads = threads_for((w * h) as usize, self.active.load(Ordering::Relaxed));
        Ok(bytes_frame(w, h, &data, threads))
    }

    /// Renders a graph to pixels for the editor screen, and in HDR their signal; `wanted`: the scopes
    /// to measure on it ([`rveg_video::scope`]).
    pub fn render_display(&self, node: Node, hdr: Option<&Hdr>, wanted: u8) -> Result<Picture, String> {
        let ((size, shown, signal), measure) = self.displayed(node, hdr, wanted, |x, size, shown, signal| {
            let mut read = |buf: wgpu::Buffer| {
                let data = x.read(&buf, buf.size())?;
                x.gpu.give([buf]);
                Ok::<_, String>(data)
            };
            Ok((size, read(shown)?, signal.map(read).transpose()?))
        })?;
        let image = |data: Vec<u8>| Arc::new(direct::image_of(size, &data));
        Ok(Picture { at: At::Here((image(shown), signal.map(image))), measure })
    }

    /// The same, its pixels left on the card for `window` if it can show them from there and if there is
    /// room for them.
    pub fn render_for(self: &Arc<Self>, window: &Arc<direct::Window>, size: [u32; 2], node: Node, hdr: Option<&Hdr>, wanted: u8) -> Result<Picture, String> {
        if !window.takes(size) || self.is_crowded() {
            return self.render_display(node, hdr, wanted);
        }
        let (card, measure) = self.displayed(node, hdr, wanted, |x, size, shown, signal| {
            // Over before the window hears of it.
            let index = x.submit();
            x.gpu.wait(index)?;
            Ok(OnCard::new(self.clone(), window.clone(), size, shown, signal))
        })?;
        Ok(Picture { at: At::OnCard(Arc::new(card)), measure })
    }

    /// Renders a graph to its pixels for the screen and in HDR their signal, for `f` to take, and to what
    /// the scopes `wanted` read on it.
    fn displayed<T>(&self, node: Node, hdr: Option<&Hdr>, wanted: u8, f: impl FnOnce(&mut Exec, [u32; 2], wgpu::Buffer, Option<wgpu::Buffer>) -> Result<T, String>) -> Result<(T, Option<Arc<Measure>>), String> {
        let (taken, counted) = self.frame(node, |x, img| {
            let plan = Plan::new(img.w, img.h, hdr, wanted);
            let counts = (!plan.is_empty()).then(|| x.count(&img, &plan));
            let shown = x.display(&img, hdr.map_or(0, |_| 1), hdr);
            let signal = hdr.map(|h| x.display(&img, 2, Some(h)));
            let taken = f(x, [img.w, img.h], shown, signal)?;
            // Counted before the pixels were taken: ready.
            let counted = match counts {
                Some(buf) => {
                    let data = x.read(&buf, buf.size())?;
                    x.gpu.give([buf]);
                    Some((plan, data))
                }
                None => None,
            };
            x.free(img);
            Ok((taken, counted))
        })?;
        let measure = counted.map(|(plan, data)| {
            let counts: Vec<u32> = data.chunks_exact(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
            Arc::new(plan.measure(&counts))
        });
        Ok((taken, measure))
    }

    /// Renders a graph to the samples an encoder takes: converted here, a frame weighs a tenth of its
    /// floating-point pixels to read back.
    pub fn render_coded(&self, node: Node, coding: &Coding) -> Result<Vec<u8>, String> {
        self.frame(node, |x, img| {
            let bytes = coding.bytes(img.w, img.h);
            let words = (bytes as u64).next_multiple_of(4);
            let out = x.gpu.take(words.max(16));
            x.samples("yuv_out", &img.buf, &out, &coding.params(img.w, img.h), (1024, (words / 4).div_ceil(1024) as u32));
            let mut data = x.read(&out, words.max(16))?;
            x.gpu.give([out]);
            x.free(img);
            data.truncate(bytes);
            Ok(data)
        })
    }

    /// One frame: its sources prepared, then a slot on the GPU to compute `node` and
    /// read the result back with `f`; GPU errors are collected.
    fn frame<T>(&self, node: Node, f: impl FnOnce(&mut Exec, Img) -> Result<T, String>) -> Result<T, String> {
        if let Some(e) = self.failure() {
            return Err(e);
        }
        self.active.fetch_add(1, Ordering::Relaxed);
        let result = self.frame_inner(node, f);
        self.active.fetch_sub(1, Ordering::Relaxed);
        result
    }

    fn frame_inner<T>(&self, node: Node, f: impl FnOnce(&mut Exec, Img) -> Result<T, String>) -> Result<T, String> {
        // Identical sources (motion blur of a still image, same frame of the video)
        // are uploaded only once.
        let (sources, frames) = Sources::find(&node);
        let need = sources.peak + frames.iter().map(Source::bytes).sum::<u64>().next_multiple_of(STAGING);
        let (lock, cv) = &self.slots;
        {
            let mut used = lock.lock().expect("GPU memory slots");
            while *used > 0 && *used + need > BUDGET {
                used = cv.wait(used).expect("GPU memory slots");
            }
            *used += need;
        }
        let oom = self.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let validation = self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        let mut x = Exec { gpu: self, enc: self.encoder(), dead: Vec::new(), staged: Vec::new(), filled: 0, sources, below: Vec::new(), missing: false };
        let mut sent = Ok(());
        for (i, frame) in frames.into_iter().enumerate() {
            match x.send(frame) {
                Ok(buf) => x.sources.data[i].buf = Some(buf),
                Err(e) => {
                    sent = Err(e);
                    break;
                }
            }
        }
        let result = sent.and_then(|()| x.exec(node)).and_then(|img| f(&mut x, img));
        let shared: Vec<wgpu::Buffer> = x.sources.data.iter_mut().filter_map(|u| u.buf.take()).collect();
        x.dead.extend(shared);
        x.submit();
        let errors = [block_on(validation.pop()), block_on(oom.pop())];
        *lock.lock().expect("GPU memory slots") -= need;
        cv.notify_all();
        if let Some(e) = errors.into_iter().flatten().next() {
            let msg = e.to_string();
            self.failed.lock().expect("GPU state").get_or_insert_with(|| msg.clone());
            return Err(msg);
        }
        if x.missing {
            return Err("its shaders are still being compiled".into());
        }
        result
    }

    fn encoder(&self) -> wgpu::CommandEncoder {
        self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("image") })
    }

    /// An upload buffer of [`STAGING`] bytes, ready to write.
    fn upload_buffer(&self) -> wgpu::Buffer {
        // Take back the buffers the GPU has finished reading.
        let _ = self.device.poll(wgpu::PollType::Poll);
        if let Some(b) = self.uploads.lock().expect("upload buffers").pop() {
            return b;
        }
        self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("upload"),
            size: STAGING,
            usage: wgpu::BufferUsages::MAP_WRITE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: true,
        })
    }

    /// Frame buffer of at least `bytes` bytes (from the reserve, otherwise new).
    fn take(&self, bytes: u64) -> wgpu::Buffer {
        let mut pool = self.pool.lock().expect("image pool");
        if let Some(i) = pool.iter().position(|b| b.size() == bytes) {
            return pool.swap_remove(i);
        }
        drop(pool);
        self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("image"),
            size: bytes,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    /// Returns buffers to the reserve (only after submitting the commands that use them).
    pub(crate) fn give(&self, bufs: impl IntoIterator<Item = wgpu::Buffer>) {
        let mut pool = self.pool.lock().expect("image pool");
        for b in bufs {
            pool.push(b);
        }
        // The oldest go first if the reserve grows too large.
        let mut total: u64 = pool.iter().map(|b| b.size()).sum();
        while total > POOL_BYTES && !pool.is_empty() {
            total -= pool.remove(0).size();
        }
    }

    pub(crate) fn device(&self) -> &wgpu::Device {
        &self.device
    }

    /// Waits for the computations of a submission, and those before it.
    fn wait(&self, index: wgpu::SubmissionIndex) -> Result<(), String> {
        self.device.poll(wgpu::PollType::Wait { submission_index: Some(index), timeout: Some(Duration::from_secs(20)) }).map(drop).map_err(|e| e.to_string())
    }

    /// A buffer of `bytes` bytes that the processor can read (from the reserve, otherwise new).
    fn staging(&self, bytes: u64) -> wgpu::Buffer {
        let mut pool = self.staging.lock().expect("readback pool");
        match pool.iter().position(|b| b.size() == bytes) {
            Some(i) => pool.swap_remove(i),
            None => self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("readback"),
                size: bytes,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
        }
    }

    /// What the submission `index` copied into `staging` (waits for it).
    fn collect(&self, staging: wgpu::Buffer, index: wgpu::SubmissionIndex) -> Result<Vec<u8>, String> {
        let (tx, rx) = std::sync::mpsc::channel();
        staging.slice(..).map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        self.wait(index)?;
        let mut mapped = None;
        for _ in 0..2000 {
            match rx.try_recv() {
                Ok(r) => {
                    mapped = Some(r);
                    break;
                }
                Err(_) => {
                    let _ = self.device.poll(wgpu::PollType::Poll);
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        }
        match mapped {
            Some(Ok(())) => {}
            Some(Err(e)) => return Err(e.to_string()),
            None => return Err("the GPU no longer responds".into()),
        }
        let data = staging.get_mapped_range(..).map_err(|e| e.to_string())?.to_vec();
        staging.unmap();
        let mut pool = self.staging.lock().expect("readback pool");
        if pool.len() < 8 {
            pool.push(staging);
        }
        Ok(data)
    }

    /// Reads back a buffer that no frame in progress uses.
    pub(crate) fn fetch(&self, buf: &wgpu::Buffer) -> Result<Vec<u8>, String> {
        if let Some(e) = self.failure() {
            return Err(e);
        }
        let staging = self.staging(buf.size());
        let mut enc = self.encoder();
        enc.copy_buffer_to_buffer(buf, 0, &staging, 0, buf.size());
        let index = self.queue.submit([enc.finish()]);
        self.collect(staging, index)
    }

    /// `bytes` more (or less) are taken by the pictures left on the card.
    pub(crate) fn count_on_card(&self, bytes: i64) {
        self.on_card.fetch_add(bytes as u64, Ordering::Relaxed);
    }

    /// Do the pictures left on the card take all they may? Half of what Windows leaves the program on
    /// it: the other half is for the frames being rendered, and the other programs.
    pub fn is_crowded(&self) -> bool {
        let taken = self.on_card.load(Ordering::Relaxed);
        let mut room = self.room.lock().expect("room on the card");
        let most = match *room {
            Some((since, most)) if since.elapsed() < Duration::from_millis(250) => most,
            _ => {
                let most = free_on(&self.adapter).map_or(MOST_ON_CARD / 3, |free| ((free + taken) / 2).min(MOST_ON_CARD));
                room.insert((Instant::now(), most)).1
            }
        };
        taken >= most
    }
}

/// Memory of the card that the program may still take (bytes), as Windows sees it: it depends on what the
/// other programs use.
fn free_on(adapter: &wgpu::Adapter) -> Option<u64> {
    #[cfg(windows)]
    {
        // SAFETY: the adapter is only asked a question, and let go of here.
        let adapter = unsafe { adapter.as_hal::<wgpu::hal::api::Dx12>() }?;
        // The memory of the card itself: the first of the two kinds.
        let info = adapter.raw_adapter().query_video_memory_info(Default::default()).ok()?;
        Some(info.Budget.saturating_sub(info.CurrentUsage))
    }
    #[cfg(not(windows))]
    {
        let _ = adapter;
        None
    }
}

/// A source of a graph, as it goes to the graphics card.
#[derive(Clone, Copy)]
enum Source<'a> {
    Frame(&'a Frame),
    Planes(&'a Planes),
}

impl Source<'_> {
    fn size(&self) -> (u32, u32) {
        match self {
            Source::Frame(f) => f.size(),
            Source::Planes(p) => p.size(),
        }
    }

    /// What is sent to the graphics card.
    fn bytes(&self) -> u64 {
        match self {
            Source::Frame(f) => image_bytes(f.width(), f.height()),
            Source::Planes(p) => p.data().len() as u64,
        }
    }

    fn same(&self, other: &Source) -> bool {
        match (self, other) {
            (Source::Frame(a), Source::Frame(b)) => same(a, b),
            // A frame of a video read twice comes from the memory of its decoder.
            (Source::Planes(a), Source::Planes(b)) => a.size() == b.size() && a.layout() == b.layout() && Arc::ptr_eq(a.data(), b.data()),
            _ => false,
        }
    }
}

/// Two identical frames? About a hundred pixels spread out are compared first: two different
/// frames are discarded without comparing everything.
fn same(a: &Frame, b: &Frame) -> bool {
    if a.size() != b.size() {
        return false;
    }
    if a.shared().0 == b.shared().0 {
        return true;
    }
    let (pa, pb) = (a.pixels(), b.pixels());
    let step = (pa.len() / 97).max(1);
    (0..pa.len()).step_by(step).all(|i| pa[i] == pb[i]) && pa == pb
}

/// A frame on the GPU: `w × h` floating-point RGBA pixels.
struct Img {
    buf: wgpu::Buffer,
    w: u32,
    h: u32,
    /// Source uploaded once and read in several places: rendered at the end of the frame.
    shared: bool,
}

/// Sources of a graph, ready to upload: their bytes, without duplicates.
struct Sources {
    /// For each source, in the order [`Exec::exec`] meets them: its upload.
    order: Vec<usize>,
    next: usize,
    data: Vec<Upload>,
    /// Video memory estimated at the peak of the computation: the sources, and a few frames of the
    /// largest size in the graph for the intermediate steps.
    peak: u64,
}

struct Upload {
    w: u32,
    h: u32,
    uses: usize,
    /// The source on the GPU.
    buf: Option<wgpu::Buffer>,
}

impl Sources {
    /// The sources of `node`, and the frames to upload (one per distinct source).
    fn find(node: &Node) -> (Sources, Vec<Source<'_>>) {
        fn collect<'a>(node: &'a Node, out: &mut Vec<Source<'a>>, largest: &mut u64) {
            let mut collect = |n, out: &mut Vec<Source<'a>>| collect(n, out, largest);
            match node {
                Node::Image(f) => out.push(Source::Frame(f)),
                Node::Planes(p) => out.push(Source::Planes(p)),
                Node::Fill { width, height, .. } => *largest = (*largest).max(image_bytes(*width, *height)),
                Node::Downscale { input, width, height } | Node::Place { input, width, height, .. } | Node::Lay { input, width, height, film: None, .. } => {
                    collect(input, out);
                    *largest = (*largest).max(image_bytes(*width, *height));
                }
                Node::Stack { width, height, layers, .. } => {
                    layers.iter().for_each(|l| collect(&l.0, out));
                    *largest = (*largest).max(image_bytes(*width, *height));
                }
                Node::Grade { input, .. } | Node::Fx { input, .. } | Node::Gain { input, .. } | Node::Stabilize { input, .. } | Node::Blend { input, .. } => collect(input, out),
                Node::Matte { input, matte, .. } => {
                    collect(input, out);
                    collect(matte, out);
                }
                Node::Lay { input, film: Some((_, under)), width, height, .. } => {
                    collect(input, out);
                    collect(under, out);
                    // Both of them, one beneath the other.
                    *largest = (*largest).max(2 * image_bytes(*width, *height));
                }
                Node::Backdrop { width, height } => *largest = (*largest).max(image_bytes(*width, *height)),
                Node::Echo { layers, .. } => layers.iter().for_each(|l| collect(&l.0, out)),
                Node::Wall { layers, .. } => layers.iter().for_each(|l| collect(l, out)),
                Node::Repair { now, others, .. } => {
                    collect(now, out);
                    others.iter().for_each(|o| collect(o, out));
                }
                Node::Mixed { before, after, .. } => {
                    collect(before, out);
                    collect(after, out);
                }
                Node::Transition { a, b, .. } | Node::Between { a, b, .. } | Node::Expose { a, b, .. } => {
                    collect(a, out);
                    collect(b, out);
                }
                Node::Split { before, after, .. } => {
                    collect(before, out);
                    collect(after, out);
                }
                Node::Average(nodes) => nodes.iter().for_each(|n| collect(n, out)),
            }
        }
        let (mut frames, mut largest) = (Vec::new(), 0);
        collect(node, &mut frames, &mut largest);
        let mut unique: Vec<(Source, usize)> = Vec::new();
        let order = frames
            .into_iter()
            .map(|f| match unique.iter().position(|(u, _)| u.same(&f)) {
                Some(i) => {
                    unique[i].1 += 1;
                    i
                }
                None => {
                    unique.push((f, 1));
                    unique.len() - 1
                }
            })
            .collect();
        let data: Vec<Upload> = unique.iter().map(|(f, uses)| (f.size(), uses)).map(|((w, h), uses)| Upload { w, h, uses: *uses, buf: None }).collect();
        let sources: u64 = data.iter().map(|u| image_bytes(u.w, u.h)).sum();
        let largest = data.iter().map(|u| image_bytes(u.w, u.h)).fold(largest, u64::max);
        (Sources { order, next: 0, data, peak: sources + 5 * largest }, unique.into_iter().map(|(f, _)| f).collect())
    }

    /// The next source of the graph (its upload), in traversal order.
    fn next(&mut self) -> Option<usize> {
        let i = self.order.get(self.next).copied();
        self.next += 1;
        i
    }
}

fn image_bytes(w: u32, h: u32) -> u64 {
    (w as u64 * h as u64 * 16).max(16)
}

/// Execution of a graph: passes are recorded into `enc`, submitted at the end or when a
/// frame has to be read back.
struct Exec<'g> {
    gpu: &'g Gpu,
    enc: wgpu::CommandEncoder,
    /// Frames dead since the last submit: reusable by the passes of this submit
    /// (commands run in order), not for a pixel upload.
    dead: Vec<wgpu::Buffer>,
    /// Upload buffers used by the commands being recorded.
    staged: Vec<wgpu::Buffer>,
    /// Bytes used in the last of them.
    filled: u64,
    sources: Sources,
    /// The picture beneath the layer being computed, one per stack entered (blend modes, light
    /// wrap).
    below: Vec<Img>,
    /// A pass is not compiled yet: this frame is for the processor.
    missing: bool,
}

impl Exec<'_> {
    fn alloc(&mut self, w: u32, h: u32) -> Result<Img, String> {
        let bytes = image_bytes(w, h);
        if bytes > self.gpu.max_binding {
            return Err(format!("{w}×{h} image too large for the GPU"));
        }
        let buf = match self.dead.iter().position(|b| b.size() == bytes) {
            Some(i) => self.dead.swap_remove(i),
            None => self.gpu.take(bytes),
        };
        Ok(Img { buf, w, h, shared: false })
    }

    fn free(&mut self, img: Img) {
        if !img.shared {
            self.dead.push(img.buf);
        }
    }

    /// The picture beneath the layer being computed, if it is `w × h` (read only: never freed).
    fn below(&self, w: u32, h: u32) -> Option<Img> {
        self.below.last().filter(|b| (b.w, b.h) == (w, h)).map(|b| Img { buf: b.buf.clone(), w, h, shared: true })
    }

    /// Graph source, already uploaded (shared if it comes back several times).
    fn source(&mut self, frame: Source) -> Result<Img, String> {
        let Some(i) = self.sources.next() else { return self.upload(frame) };
        let u = &mut self.sources.data[i];
        let found = match &u.buf {
            Some(buf) if (u.w, u.h) == frame.size() && u.uses > 1 => Some(Img { buf: buf.clone(), w: u.w, h: u.h, shared: true }),
            Some(_) if (u.w, u.h) == frame.size() => u.buf.take().map(|buf| Img { buf, w: u.w, h: u.h, shared: false }),
            _ => None,
        };
        match found {
            Some(img) => Ok(img),
            None => self.upload(frame),
        }
    }

    fn upload(&mut self, frame: Source) -> Result<Img, String> {
        let (w, h) = frame.size();
        Ok(Img { buf: self.send(frame)?, w, h, shared: false })
    }

    /// Uploads a frame into a new buffer or one from the reserve: written into upload buffers,
    /// then copied by the GPU before the following passes. The samples of a decoded frame go up as
    /// they are, and the graphics card makes the pixels.
    fn send(&mut self, frame: Source) -> Result<wgpu::Buffer, String> {
        let (w, h) = frame.size();
        let bytes = image_bytes(w, h);
        if bytes > self.gpu.max_binding {
            return Err(format!("{w}×{h} image too large for the GPU"));
        }
        let buf = self.gpu.take(bytes);
        let frame = match frame {
            Source::Frame(f) => f,
            Source::Planes(p) => {
                let raw = self.gpu.take((p.data().len() as u64).next_multiple_of(4).max(16));
                let (data, mut done) = (p.data(), 0);
                while done < data.len() {
                    let (staging, at, len) = self.stage((data.len() - done) as u64);
                    // Copies go by 4 bytes: the last word may be only partly written.
                    let (part, n) = (&data[done..done + len as usize], len.next_multiple_of(4));
                    staging.get_mapped_range_mut(at..at + n).map_err(|e| e.to_string())?.slice(..part.len()).copy_from_slice(part);
                    self.enc.copy_buffer_to_buffer(&staging, at, &raw, done as u64, n);
                    done += part.len();
                }
                self.samples("yuv_in", &raw, &buf, &p.params(), (w, h));
                self.dead.push(raw);
                return Ok(buf);
            }
        };
        let (pixels, mut done) = (frame.pixels(), 0);
        while done < pixels.len() {
            let (staging, at, n) = self.stage((pixels.len() - done) as u64 * 16);
            let part = &pixels[done..done + n as usize / 16];
            write_pixels(staging.get_mapped_range_mut(at..at + n).map_err(|e| e.to_string())?.slice(..), part);
            self.enc.copy_buffer_to_buffer(&staging, at, &buf, done as u64 * 16, n);
            done += part.len();
        }
        Ok(buf)
    }

    /// Room in an upload buffer for the first of `left` bytes: where it is, and how many go there (a
    /// multiple of 16, or all of them).
    fn stage(&mut self, left: u64) -> (wgpu::Buffer, u64, u64) {
        if self.staged.is_empty() || STAGING - self.filled < left.min(1 << 20) {
            self.staged.push(self.gpu.upload_buffer());
            self.filled = 0;
        }
        let (at, n) = (self.filled, left.min(STAGING - self.filled));
        self.filled += n.next_multiple_of(16);
        (self.staged[self.staged.len() - 1].clone(), at, n)
    }

    /// Submits the recorded commands; dead frames go back to the reserve.
    fn submit(&mut self) -> wgpu::SubmissionIndex {
        let enc = std::mem::replace(&mut self.enc, self.gpu.encoder());
        self.staged.iter().for_each(wgpu::Buffer::unmap);
        let index = self.gpu.queue.submit([enc.finish()]);
        self.gpu.give(self.dead.drain(..));
        // Upload buffers return to the reserve once the GPU has read them.
        for staging in self.staged.drain(..) {
            let (pool, b) = (self.gpu.uploads.clone(), staging.clone());
            staging.map_async(wgpu::MapMode::Write, .., move |r| {
                let mut pool = pool.lock().expect("upload buffers");
                if r.is_ok() && pool.len() < STAGING_KEPT {
                    pool.push(b);
                }
            });
        }
        index
    }

    /// Reads back `bytes` bytes from a buffer (waits for the computations to finish).
    fn read(&mut self, buf: &wgpu::Buffer, bytes: u64) -> Result<Vec<u8>, String> {
        let staging = self.gpu.staging(bytes);
        self.enc.copy_buffer_to_buffer(buf, 0, &staging, 0, bytes);
        let index = self.submit();
        self.gpu.collect(staging, index)
    }

    fn download(&mut self, img: Img) -> Result<Frame, String> {
        let data = self.read(&img.buf, image_bytes(img.w, img.h))?;
        let frame = bytes_frame(img.w, img.h, &data, threads_for((img.w * img.h) as usize, 1));
        self.free(img);
        Ok(frame)
    }

    /// `img` reduced to `w × h` (area average, as `Frame::downscale`), read back.
    fn reduced(&mut self, img: &Img, w: u32, h: u32) -> Result<Frame, String> {
        let out = self.alloc(w, h)?;
        self.pass("downscale", &out, Some(img), None, &[], &[]);
        self.download(out)
    }

    /// A pass: `out` ← `entry`(`a`, `b`) with its settings (from `K`) and its tables.
    fn pass(&mut self, entry: &str, out: &Img, a: Option<&Img>, b: Option<&Img>, params: &[f32], tables: &[f32]) {
        let Some(pipe) = self.gpu.passes.get(entry) else {
            self.missing = true;
            return;
        };
        let mut block = [0f32; PARAMS];
        block[..6].copy_from_slice(&[
            out.w as f32,
            out.h as f32,
            a.map_or(0.0, |i| i.w as f32),
            a.map_or(0.0, |i| i.h as f32),
            b.map_or(0.0, |i| i.w as f32),
            b.map_or(0.0, |i| i.h as f32),
        ]);
        block[K..K + params.len()].copy_from_slice(params);
        let device = &self.gpu.device;
        let ubuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: None, contents: &f32_bytes(&block), usage: wgpu::BufferUsages::UNIFORM });
        let tbuf = (!tables.is_empty()).then(|| device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: None, contents: &f32_bytes(tables), usage: wgpu::BufferUsages::STORAGE }));
        let dummy = &self.gpu.dummy;
        let entries = [
            wgpu::BindGroupEntry { binding: 0, resource: a.map_or(dummy, |i| &i.buf).as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: b.map_or(dummy, |i| &i.buf).as_entire_binding() },
            wgpu::BindGroupEntry { binding: 2, resource: out.buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 3, resource: ubuf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 4, resource: tbuf.as_ref().unwrap_or(dummy).as_entire_binding() },
        ];
        let bg = device.create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout: &self.gpu.layout, entries: &entries });
        let mut cp = self.enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some(entry), timestamp_writes: None });
        cp.set_pipeline(pipe);
        cp.set_bind_group(0, &bg, &[]);
        cp.dispatch_workgroups(out.w.div_ceil(16), out.h.div_ceil(16), 1);
    }

    /// A pass between pixels and samples: `calls` across and down.
    fn samples(&mut self, entry: &str, from: &wgpu::Buffer, to: &wgpu::Buffer, params: &[f32], calls: (u32, u32)) {
        let mut block = [0f32; PARAMS];
        block[..params.len()].copy_from_slice(params);
        let device = &self.gpu.device;
        let ubuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: None, contents: &f32_bytes(&block), usage: wgpu::BufferUsages::UNIFORM });
        let entries = [
            wgpu::BindGroupEntry { binding: 0, resource: from.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 2, resource: to.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 3, resource: ubuf.as_entire_binding() },
        ];
        let bg = device.create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout: &self.gpu.samples_layout, entries: &entries });
        let mut cp = self.enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("samples"), timestamp_writes: None });
        cp.set_pipeline(self.gpu.passes.get(entry).expect("compiled first"));
        cp.set_bind_group(0, &bg, &[]);
        cp.dispatch_workgroups(calls.0.div_ceil(16), calls.1.div_ceil(16), 1);
    }

    /// `imgs` (all the same size) one above the other in a new frame; they are freed.
    fn stack(&mut self, imgs: Vec<Img>) -> Result<Img, String> {
        let (w, h) = (imgs[0].w, imgs[0].h);
        let out = self.alloc(w, h * imgs.len() as u32)?;
        let bytes = w as u64 * h as u64 * 16;
        for (k, img) in imgs.into_iter().enumerate() {
            self.enc.copy_buffer_to_buffer(&img.buf, 0, &out.buf, k as u64 * bytes, bytes);
            self.free(img);
        }
        Ok(out)
    }

    /// The picture `c` repaired with the frames `around` it (`repair::repair`); all are freed.
    fn repair(&mut self, c: Img, around: Vec<Img>, repair: rveg_video::repair::Repair) -> Result<Img, String> {
        use rveg_video::repair::{CELLS, Repair, gain_grid};
        let out = self.alloc(c.w, c.h)?;
        match repair {
            Repair::Deflicker { strength, regions } => {
                // Each frame measured on the grid of cells, now first, stacked.
                let mut cells = Vec::with_capacity(around.len() + 1);
                for img in std::iter::once(&c).chain(&around) {
                    let small = self.alloc(CELLS.0, CELLS.1)?;
                    self.pass("downscale", &small, Some(img), None, &[], &[]);
                    cells.push(small);
                }
                let n = cells.len() as f32;
                let stack = self.stack(cells)?;
                let (gw, gh) = gain_grid(regions);
                let gains = self.alloc(gw, gh)?;
                self.pass("deflicker_gains", &gains, Some(&stack), None, &[n, strength, if regions { 1.0 } else { 0.0 }], &[]);
                self.pass("deflicker_apply", &out, Some(&c), Some(&gains), &[], &[]);
                self.free(stack);
                self.free(gains);
                around.into_iter().for_each(|i| self.free(i));
            }
            Repair::Dust { threshold, pixels, show } => {
                // The frame before and the frame after; without them, now twice.
                let mut around = around.into_iter();
                let pair = match (around.next(), around.next()) {
                    (Some(b), Some(a)) => vec![b, a],
                    (b, _) => {
                        if let Some(b) = b {
                            self.free(b);
                        }
                        let (b, a) = (self.alloc(c.w, c.h)?, self.alloc(c.w, c.h)?);
                        self.pass("gain", &b, Some(&c), None, &[1.0], &[]);
                        self.pass("gain", &a, Some(&c), None, &[1.0], &[]);
                        vec![b, a]
                    }
                };
                around.for_each(|i| self.free(i));
                let pair = self.stack(pair)?;
                let flag = |b: bool| if b { 1.0 } else { 0.0 };
                self.pass("dust", &out, Some(&c), Some(&pair), &[threshold, flag(pixels), flag(show)], &[]);
                self.free(pair);
            }
            Repair::Denoise { sigma, follow } => {
                // The sums (twice the height: the weighted colors, then the weights), frame by
                // frame, each moved along its optical flow from now.
                let sums = self.alloc(c.w, c.h * 2)?;
                self.pass("fill", &sums, None, None, &[0.0; 4], &[]);
                let (fw, fh) = rveg_video::flow::flow_size(c.w, c.h);
                let small = if follow { Some(self.reduced(&c, fw, fh)?) } else { None };
                for img in around {
                    let table = match &small {
                        Some(s) => Flow::between(s, &self.reduced(&img, fw, fh)?).table(),
                        None => Vec::new(),
                    };
                    self.pass("tnr_acc", &sums, Some(&c), Some(&img), &[sigma, if follow { 1.0 } else { 0.0 }, fw as f32, fh as f32], &table);
                    self.free(img);
                }
                self.pass("tnr_end", &out, Some(&c), Some(&sums), &[], &[]);
                self.free(sums);
            }
        }
        self.free(c);
        Ok(out)
    }

    /// Single-input pass into a new frame of the same size; `a` is freed.
    fn map(&mut self, entry: &str, a: Img, params: &[f32], tables: &[f32]) -> Result<Img, String> {
        let out = self.alloc(a.w, a.h)?;
        self.pass(entry, &out, Some(&a), None, params, tables);
        self.free(a);
        Ok(out)
    }

    /// A color grade; `view`: the mask of a layer shown in place of the result.
    fn grade(&mut self, a: Img, op: &GradeOp, view: Option<MaskView>) -> Result<Img, String> {
        let g = op.gpu(a.h, view);
        if g.plain {
            return self.map("grade", a, &g.base.params, &g.base.tables);
        }
        let (w, h) = (a.w, a.h);
        let mut colors = self.alloc(w, h)?;
        self.pass("grade", &colors, Some(&a), None, &g.base.params, &g.base.tables);
        for group in &g.groups {
            // What the layers of the group add up, from the picture all of them read.
            let mut sum: Option<Img> = None;
            for l in group {
                if let Some((key, reach)) = &l.blurred {
                    let mut keyed = self.alloc(w, h)?;
                    self.pass("layer_key", &keyed, Some(&colors), Some(sum.as_ref().unwrap_or(&colors)), key, &[]);
                    sum.into_iter().for_each(|s| self.free(s));
                    for down in [0.0, 1.0].repeat(3) {
                        keyed = self.map("layer_soft", keyed, &[down, *reach as f32], &[])?;
                    }
                    sum = Some(keyed);
                }
                let next = self.alloc(w, h)?;
                self.pass("layer", &next, Some(&colors), Some(sum.as_ref().unwrap_or(&colors)), &l.layer.params, &l.layer.tables);
                sum.into_iter().for_each(|s| self.free(s));
                sum = Some(next);
            }
            if let Some(sum) = sum {
                self.free(std::mem::replace(&mut colors, sum));
            }
        }
        if let Some(matte) = g.view {
            colors = self.map("layer_view", colors, &[if matte { 1.0 } else { 0.0 }], &[])?;
        }
        let out = self.alloc(w, h)?;
        self.pass("layer_end", &out, Some(&a), Some(&colors), &[g.mix], &[]);
        self.free(colors);
        self.free(a);
        Ok(out)
    }

    fn exec(&mut self, node: Node) -> Result<Img, String> {
        if self.missing {
            return Err("its shaders are still being compiled".into());
        }
        match node {
            Node::Image(frame) => self.source(Source::Frame(&frame)),
            Node::Planes(planes) => self.source(Source::Planes(&planes)),
            Node::Fill { width, height, color } => {
                let out = self.alloc(width, height)?;
                self.pass("fill", &out, None, None, &[color.r, color.g, color.b, color.a], &[]);
                Ok(out)
            }
            Node::Downscale { input, width, height } => {
                let a = self.exec(*input)?;
                let out = self.alloc(width, height)?;
                self.pass("downscale", &out, Some(&a), None, &[], &[]);
                self.free(a);
                Ok(out)
            }
            Node::Grade { input, op, view } => {
                let a = self.exec(*input)?;
                self.grade(a, &op, view)
            }
            Node::Fx { input, fx, params, ctx, mix, mask } => {
                let p = Params::new(fx.info().params, &params);
                let a = self.exec(*input)?;
                let kernel = fx.kernel_in(&p, &ctx, a.w, a.h, mask.as_ref());
                let around = mask.as_ref().filter(|_| !fx.owns_mask());
                match kernel {
                    Some(k) if mix >= 1.0 && around.is_none() => self.fx(k, a),
                    // Mixed or masked: the picture received is kept, then blended with the result.
                    Some(k) => {
                        let before = self.alloc(a.w, a.h)?;
                        self.pass("gain", &before, Some(&a), None, &[1.0], &[]);
                        let after = self.fx(k, a)?;
                        let out = self.alloc(after.w, after.h)?;
                        match around {
                            Some(m) if (after.w, after.h) == (before.w, before.h) => self.pass("fx_mask_mix", &out, Some(&before), Some(&after), &[mix, m.len() as f32], &m.pack()),
                            _ => self.pass("fx_mix", &out, Some(&before), Some(&after), &[mix], &[]),
                        }
                        self.free(before);
                        self.free(after);
                        Ok(out)
                    }
                    // Not ported (the timecode): on the processor.
                    None => {
                        let below = match self.below(a.w, a.h).filter(|_| fx.backdrop()) {
                            Some(b) => Some(self.download(b)?),
                            None => None,
                        };
                        let mut frame = self.download(a)?;
                        rveg_video::fx::apply_masked_over(fx.as_ref(), &mut frame, below.as_ref(), &p, &ctx, mix, mask.as_ref());
                        self.upload(Source::Frame(&frame))
                    }
                }
            }
            Node::Stabilize { input, inverse } => {
                let a = self.exec(*input)?;
                let (sin, cos) = inverse.angle.to_radians().sin_cos();
                self.map("stabilize", a, &[inverse.scale * cos, inverse.scale * sin, inverse.x, inverse.y], &[])
            }
            Node::Lay { input, laid, film, width, height } => {
                let mut a = self.exec(*input)?;
                let along = laid.places.len() > 1;
                if along {
                    // The trail averages light.
                    a = self.map("fx_linear", a, &[0.0], &[])?;
                }
                let out = self.alloc(width, height)?;
                self.pass("lay", &out, Some(&a), None, &laid.params(), &laid.table());
                self.free(a);
                let out = if along { self.map("fx_linear", out, &[1.0], &[])? } else { out };
                let Some((film, under)) = film else { return Ok(out) };
                let under = self.exec(*under)?;
                if (under.w, under.h) != (width, height) {
                    self.free(under);
                    return Ok(out);
                }
                self.film(&film, out, under)
            }
            Node::Place { input, rect, trail, bars, fit, width, height } => {
                let a = self.exec(*input)?;
                let front = self.place(&a, &rect, trail, fit, width, height)?;
                let Some((bars, behind)) = bars else {
                    self.free(a);
                    return Ok(front);
                };
                // As `pancrop::over_bars`.
                let out = self.alloc(width, height)?;
                match bars {
                    Bars::Blur { blur, dim } => {
                        let (sigma, k) = Bars::blur_at(blur, height);
                        let mut back = self.place(&a, &behind, None, fit, (width / k).max(2), (height / k).max(2))?;
                        let sigma = sigma / k as f32;
                        if sigma > 0.15 {
                            let soft = self.blur(&back, sigma)?;
                            self.free(std::mem::replace(&mut back, soft));
                        }
                        if k > 1 {
                            let all = CropRect::full(back.w, back.h);
                            let large = self.place(&back, &all, None, Fit { stretch: true, ..Fit::KEEP }, width, height)?;
                            self.free(std::mem::replace(&mut back, large));
                        }
                        self.pass("gain", &out, Some(&back), None, &[1.0 - dim.clamp(0.0, 1.0)], &[]);
                        self.free(back);
                    }
                    Bars::Color([r, g, b]) => self.pass("fill", &out, None, None, &[r, g, b, 1.0], &[]),
                    Bars::Empty => self.pass("fill", &out, None, None, &[0.0; 4], &[]),
                }
                self.free(a);
                self.pass("composite", &out, Some(&front), None, &[1.0, BlendMode::SourceAlpha.gpu()], &[]);
                self.free(front);
                self.pass("opaque", &out, None, None, &[], &[]);
                Ok(out)
            }
            Node::Between { a, b, progress, key, ai } => {
                // The optical flow is estimated on the processor from both frames reduced here
                // (as `Frame::downscale` does), then the smooth cut's kernel moves them.
                let (ia, ib) = (self.exec(*a)?, self.exec(*b)?);
                if (ia.w, ia.h) != (ib.w, ib.h) {
                    self.free(ib);
                    return Ok(ia);
                }
                if ai {
                    let ways = rveg_engine::between::ways(key, progress, (ia.w, ia.h), |w, h| Ok::<_, String>([self.reduced(&ia, w, h)?, self.reduced(&ib, w, h)?]))?;
                    if let Some(ways) = ways {
                        let out = self.alloc(ia.w, ia.h)?;
                        self.pass("between", &out, Some(&ia), Some(&ib), &ways.params(), &ways.places);
                        self.free(ia);
                        self.free(ib);
                        return Ok(out);
                    }
                }
                let (fw, fh) = rveg_video::flow::flow_size(ia.w, ia.h);
                let flow = rveg_engine::cached_flow(key, || Ok::<_, String>(Flow::between(&self.reduced(&ia, fw, fh)?, &self.reduced(&ib, fw, fh)?)))?;
                let (params, table) = rveg_video::transition::interpolate_params(progress, &flow);
                let out = self.alloc(ia.w, ia.h)?;
                self.pass("transition", &out, Some(&ia), Some(&ib), &params, &table);
                self.free(ia);
                self.free(ib);
                Ok(out)
            }
            Node::Expose { a, b, exposure, key, grade } => {
                let (mut ia, mut ib) = (self.exec(*a)?, self.exec(*b)?);
                let (w, h) = (ia.w, ia.h);
                // As for `Between`; the graded pictures in linear light, then the average along the flow.
                let seen = if (ib.w, ib.h) == (w, h) {
                    let (fw, fh) = rveg_video::flow::flow_size(w, h);
                    let flow = match key {
                        Some(key) => rveg_engine::cached_flow(key, || Ok::<_, String>(Flow::between(&self.reduced(&ia, fw, fh)?, &self.reduced(&ib, fw, fh)?)))?,
                        None => {
                            let (a, b) = (self.reduced(&ia, fw, fh)?, self.reduced(&ib, fw, fh)?);
                            rveg_engine::cached_flow(FlowKey::seen(&a, &b, w, h), || Ok::<_, String>(Flow::between(&a, &b)))?
                        }
                    };
                    match exposure.seen(&flow, w, h) {
                        Seen::Trail(taps) => Some(exposure.params(taps, &flow)),
                        Seen::First => None,
                        Seen::Second => {
                            std::mem::swap(&mut ia, &mut ib);
                            None
                        }
                    }
                } else {
                    None
                };
                if let Some((op, view)) = &grade {
                    ia = self.grade(ia, op, *view)?;
                }
                let Some((params, table)) = seen else {
                    self.free(ib);
                    return Ok(ia);
                };
                if let Some((op, view)) = &grade {
                    ib = self.grade(ib, op, *view)?;
                }
                let (ia, ib) = (self.map("fx_linear", ia, &[0.0], &[])?, self.map("fx_linear", ib, &[0.0], &[])?);
                let out = self.alloc(w, h)?;
                self.pass("motion_trail", &out, Some(&ia), Some(&ib), &params, &table);
                self.free(ia);
                self.free(ib);
                Ok(out)
            }
            Node::Transition { a, b, fx, params: values, progress, ctx } => {
                let kind = match &fx {
                    None => Some(Transition::CrossFade),
                    Some(t) => t.builtin(&Params::new(t.info().params, &values), &ctx),
                };
                let (mut ia, mut ib) = (self.exec(*a)?, self.exec(*b)?);
                match kind {
                    Some(tr) => {
                        // Played backward: as `TransitionFx::apply` does on the processor.
                        let progress = if fx.as_ref().is_some_and(|t| t.reversed(&Params::new(t.info().params, &values))) {
                            std::mem::swap(&mut ia, &mut ib);
                            1.0 - progress
                        } else {
                            progress
                        };
                        // Blur dissolve: both images are blurred first (separate passes).
                        if let Some((sigma, _)) = tr.blur_stage(progress, ia.h).filter(|s| s.0 > 0.0) {
                            let (ba, bb) = (self.blur(&ia, sigma)?, self.blur(&ib, sigma)?);
                            self.free(std::mem::replace(&mut ia, ba));
                            self.free(std::mem::replace(&mut ib, bb));
                        }
                        // Then the motion blur, finer pass after pass (`Transition::smear`).
                        let ((w, h), passes) = tr.smear(progress, ia.w, ia.h);
                        let mut out = self.alloc(w, h)?;
                        let (params, table) = match tr.flow_grid(ia.w, ia.h) {
                            // Smooth cut: its optical flow is estimated on the processor, from
                            // both pictures reduced here (as `Frame::downscale` does).
                            Some((fw, fh)) => {
                                let flow = Flow::between(&self.reduced(&ia, fw, fh)?, &self.reduced(&ib, fw, fh)?);
                                tr.flow_params(progress, &flow)
                            }
                            None => tr.kernel_params(progress, ia.w, ia.h),
                        };
                        self.pass("transition", &out, Some(&ia), Some(&ib), &params, &table);
                        for s in passes {
                            let next = self.alloc(s.width, s.height)?;
                            let under = s.under.map(|side| if side == Side::A { &ia } else { &ib });
                            let (params, table) = s.kernel_params();
                            self.pass("smear", &next, Some(&out), under, &params, &table);
                            self.free(std::mem::replace(&mut out, next));
                        }
                        self.free(ia);
                        self.free(ib);
                        // What is laid over it (a lens flare).
                        match fx.and_then(|t| t.over(&Params::new(t.info().params, &values), &ctx, progress, out.w, out.h)) {
                            Some(over) => self.fx(over, out),
                            None => Ok(out),
                        }
                    }
                    None => {
                        let t = fx.expect("transition without a GPU equivalent");
                        let (fa, fb) = (self.download(ia)?, self.download(ib)?);
                        self.upload(Source::Frame(&t.apply(&fa, &fb, progress, &Params::new(t.info().params, &values), &ctx)))
                    }
                }
            }
            Node::Gain { input, gain } => {
                let a = self.exec(*input)?;
                self.map("gain", a, &[gain], &[])
            }
            Node::Blend { input, mode } => {
                let a = self.exec(*input)?;
                match self.below(a.w, a.h).filter(|_| mode != BlendMode::SourceAlpha) {
                    Some(b) => {
                        let out = self.alloc(a.w, a.h)?;
                        self.pass("blend_layer", &out, Some(&a), Some(&b), &[mode.gpu()], &[]);
                        self.free(a);
                        Ok(out)
                    }
                    None => Ok(a),
                }
            }
            Node::Backdrop { width, height } => {
                let out = self.alloc(width, height)?;
                match self.below(width, height) {
                    // A copy: the layer must not write into the picture it is laid over.
                    Some(b) => self.pass("gain", &out, Some(&b), None, &[1.0], &[]),
                    None => self.pass("fill", &out, None, None, &[0.0; 4], &[]),
                }
                Ok(out)
            }
            Node::Echo { layers, mode } => {
                let mut acc: Option<Img> = None;
                let mut total = 0.0;
                for (node, w) in layers {
                    let sub = self.exec(node)?;
                    acc = Some(match acc {
                        None if w == 1.0 => {
                            total = 1.0;
                            sub
                        }
                        None => {
                            total = w;
                            self.map("gain", sub, &[w], &[])?
                        }
                        Some(a) if (a.w, a.h) != (sub.w, sub.h) => {
                            self.free(sub);
                            a
                        }
                        Some(a) => {
                            total += w;
                            let out = self.alloc(a.w, a.h)?;
                            self.pass("echo_acc", &out, Some(&a), Some(&sub), &[w, mode.gpu()], &[]);
                            self.free(a);
                            self.free(sub);
                            out
                        }
                    });
                }
                match acc {
                    Some(a) => self.map("echo_end", a, &[total, mode.gpu()], &[]),
                    None => {
                        let out = self.alloc(2, 2)?;
                        self.pass("fill", &out, None, None, &[0.0; 4], &[]);
                        Ok(out)
                    }
                }
            }
            Node::Mixed { before, after, mix, mask } => {
                let before = self.exec(*before)?;
                let after = self.exec(*after)?;
                if (before.w, before.h) != (after.w, after.h) {
                    self.free(before);
                    return Ok(after);
                }
                let out = self.alloc(after.w, after.h)?;
                match &mask {
                    Some(m) => self.pass("fx_mask_mix", &out, Some(&before), Some(&after), &[mix, m.len() as f32], &m.pack()),
                    None => self.pass("fx_mix", &out, Some(&before), Some(&after), &[mix], &[]),
                }
                self.free(before);
                self.free(after);
                Ok(out)
            }
            Node::Matte { input, matte, luma, invert } => {
                let a = self.exec(*input)?;
                // The matte is a picture of its own, mixed with nothing beneath.
                let saved = std::mem::take(&mut self.below);
                let m = self.exec(*matte);
                self.below = saved;
                let m = m?;
                if (m.w, m.h) != (a.w, a.h) {
                    self.free(m);
                    return Ok(a);
                }
                let out = self.alloc(a.w, a.h)?;
                self.pass("matte", &out, Some(&a), Some(&m), &[if luma { 1.0 } else { 0.0 }, if invert { 1.0 } else { 0.0 }], &[]);
                self.free(a);
                self.free(m);
                Ok(out)
            }
            Node::Stack { width, height, layers, clear } => {
                // Over nothing, then over black (`run`).
                let out = self.alloc(width, height)?;
                self.pass("fill", &out, None, None, &[0.0; 4], &[]);
                for (node, opacity, mode) in layers {
                    self.below.push(Img { buf: out.buf.clone(), w: out.w, h: out.h, shared: true });
                    let layer = self.exec(node);
                    self.below.pop();
                    let layer = layer?;
                    self.pass("composite", &out, Some(&layer), None, &[opacity, mode.gpu()], &[]);
                    self.free(layer);
                }
                if !clear {
                    self.pass("opaque", &out, None, None, &[], &[]);
                }
                Ok(out)
            }
            Node::Repair { now, others, repair } => {
                let c = self.exec(*now)?;
                // The frames around the size of now (as on the CPU, the others are left out).
                let mut around = Vec::new();
                for o in others {
                    let img = self.exec(o)?;
                    if (img.w, img.h) == (c.w, c.h) {
                        around.push(img);
                    } else {
                        self.free(img);
                    }
                }
                self.repair(c, around, repair)
            }
            Node::Wall { layers, wall } => {
                // Screen by screen, each over the wall so far (`transform::Wall::paint`).
                let mut acc: Option<Img> = None;
                for (k, node) in layers.into_iter().enumerate() {
                    let sub = self.exec(node)?;
                    let sigma = wall.sigma(sub.w, sub.h);
                    let sub = if sigma >= rveg_video::transform::MIN_SIGMA {
                        let soft = self.blur(&sub, sigma)?;
                        self.free(sub);
                        soft
                    } else {
                        sub
                    };
                    let below = match acc.take() {
                        Some(a) if (a.w, a.h) == (sub.w, sub.h) => Some(a),
                        Some(a) => {
                            self.free(a);
                            None
                        }
                        None => None,
                    };
                    let out = self.alloc(sub.w, sub.h)?;
                    self.pass("fx_wall", &out, Some(&sub), below.as_ref(), &wall.params(sub.w, sub.h, Some(k), below.is_some()), &[]);
                    self.free(sub);
                    if let Some(b) = below {
                        self.free(b);
                    }
                    acc = Some(out);
                }
                match acc {
                    Some(a) => Ok(a),
                    None => {
                        let out = self.alloc(2, 2)?;
                        self.pass("fill", &out, None, None, &[0.0; 4], &[]);
                        Ok(out)
                    }
                }
            }
            Node::Split { before, after, x } => {
                let (a, b) = (self.exec(*before)?, self.exec(*after)?);
                let out = self.alloc(b.w, b.h)?;
                self.pass("split", &out, Some(&a), Some(&b), &[x as f32], &[]);
                self.free(a);
                self.free(b);
                Ok(out)
            }
            Node::Average(nodes) => {
                let n = nodes.len().max(1) as f32;
                let mut acc: Option<Img> = None;
                for node in nodes {
                    let sub = self.exec(node)?;
                    acc = Some(match acc {
                        None => self.map("fx_linear", sub, &[0.0], &[])?,
                        Some(a) => {
                            let out = self.alloc(a.w, a.h)?;
                            self.pass("add_light", &out, Some(&a), Some(&sub), &[], &[]);
                            self.free(a);
                            self.free(sub);
                            out
                        }
                    });
                }
                let acc = match acc {
                    Some(a) => a,
                    None => {
                        let out = self.alloc(2, 2)?;
                        self.pass("fill", &out, None, None, &[0.0; 4], &[]);
                        out
                    }
                };
                let mean = self.map("gain", acc, &[1.0 / n], &[])?;
                self.map("fx_linear", mean, &[1.0], &[])
            }
        }
    }

    /// `a` (kept) through the Pan/Crop frame `rect`, and its trail (`pancrop::render_trail`).
    fn place(&mut self, a: &Img, rect: &CropRect, trail: Option<(CropRect, u32)>, fit: Fit, width: u32, height: u32) -> Result<Img, String> {
        let out = self.alloc(width, height)?;
        let (w, h) = (width as f64, height as f64);
        let n = rveg_video::pancrop::samples(rect, fit, width, height, trail.is_some()) as f32;
        match trail {
            None => {
                let (sx, sy) = fit.scales(rect, w, h);
                let (sin, cos) = rect.rotation.to_radians().sin_cos();
                self.pass("place", &out, Some(a), None, &[sx as f32, sy as f32, sin as f32, cos as f32, rect.center_x as f32, rect.center_y as f32, n], &[]);
            }
            Some((to, count)) => {
                // The trail averages light.
                let light = self.alloc(a.w, a.h)?;
                self.pass("fx_linear", &light, Some(a), None, &[0.0], &[]);
                let at = |r: &CropRect| {
                    let p = Placing::new(r, fit, w, h);
                    [p.step.0 as f32, p.step.1 as f32, r.rotation.to_radians() as f32, p.center.0 as f32, p.center.1 as f32]
                };
                let mut params = [at(rect), at(&to)].concat();
                params.extend([n, count as f32]);
                self.pass("place_trail", &out, Some(&light), None, &params, &[]);
                self.free(light);
                return self.map("fx_linear", out, &[1.0], &[]);
            }
        }
        Ok(out)
    }

    /// Separable Gaussian blur of `a` (kept).
    fn blur(&mut self, a: &Img, sigma: f32) -> Result<Img, String> {
        let kernel = rveg_video::fx::gaussian_kernel(sigma);
        let radius = (kernel.len() / 2) as f32;
        let tmp = self.alloc(a.w, a.h)?;
        self.pass("fx_blur", &tmp, Some(a), None, &[0.0, radius], &kernel);
        let out = self.alloc(a.w, a.h)?;
        self.pass("fx_blur", &out, Some(&tmp), None, &[1.0, radius], &kernel);
        self.free(tmp);
        Ok(out)
    }

    fn fx(&mut self, k: FxKernel, a: Img) -> Result<Img, String> {
        match k {
            FxKernel::Identity => Ok(a),
            FxKernel::Affine { m, o } => {
                let p: Vec<f32> = m.iter().flatten().chain(&o).copied().collect();
                self.map("fx_affine", a, &p, &[])
            }
            FxKernel::ColorCorrector { saturation, inv_gamma, gain, offset, tint } => {
                self.map("fx_color_corrector", a, &[saturation, inv_gamma, gain, offset, tint[0], tint[1], tint[2]], &[])
            }
            FxKernel::Vignette { amount, radius, softness } => self.map("fx_vignette", a, &[amount, radius, softness], &[]),
            FxKernel::Blur { sigma } => {
                let out = self.blur(&a, sigma)?;
                self.free(a);
                Ok(out)
            }
            FxKernel::Sharpen { amount, sigma } => {
                let blurred = self.blur(&a, sigma)?;
                let out = self.alloc(a.w, a.h)?;
                self.pass("fx_sharpen", &out, Some(&a), Some(&blurred), &[amount], &[]);
                self.free(a);
                self.free(blurred);
                Ok(out)
            }
            FxKernel::Glow { threshold, intensity, sigma } => {
                let bright = self.alloc(a.w, a.h)?;
                self.pass("fx_glow_bright", &bright, Some(&a), None, &[threshold], &[]);
                let halo = if sigma > 0.15 {
                    let h = self.blur(&bright, sigma)?;
                    self.free(bright);
                    h
                } else {
                    bright
                };
                let out = self.alloc(a.w, a.h)?;
                self.pass("fx_glow_add", &out, Some(&a), Some(&halo), &[intensity], &[]);
                self.free(a);
                self.free(halo);
                Ok(out)
            }
            FxKernel::Pixelate { size } => {
                let blocks = self.alloc(a.w.div_ceil(size), a.h.div_ceil(size))?;
                self.pass("fx_pixelate_blocks", &blocks, Some(&a), None, &[size as f32], &[]);
                let out = self.alloc(a.w, a.h)?;
                self.pass("fx_pixelate_fill", &out, Some(&a), Some(&blocks), &[size as f32], &[]);
                self.free(a);
                self.free(blocks);
                Ok(out)
            }
            FxKernel::Shake { dx, dy, sin, cos } => self.map("fx_shake", a, &[dx, dy, sin, cos], &[]),
            FxKernel::Seq(kernels) => {
                let mut a = a;
                for k in kernels {
                    a = self.fx(k, a)?;
                }
                Ok(a)
            }
            FxKernel::Linear(to_linear) => self.map("fx_linear", a, &[if to_linear { 0.0 } else { 1.0 }], &[]),
            FxKernel::Smear(passes) => self.smear(a, &passes),
            FxKernel::Highlights { threshold, gain } => self.map("fx_highlights", a, &[threshold, gain], &[]),
            FxKernel::Bokeh { taps } => {
                let table: Vec<f32> = taps.iter().flatten().copied().collect();
                self.map("fx_bokeh", a, &[taps.len() as f32], &table)
            }
            FxKernel::TiltShift { sigmas, line } => {
                // Each blurred level laid over the previous ones where the blur reaches it.
                let mut below: Option<Img> = None;
                for (k, sigma) in sigmas.iter().enumerate() {
                    let level = self.blur(&a, *sigma)?;
                    let out = self.alloc(a.w, a.h)?;
                    let params: Vec<f32> = std::iter::once((k + 1) as f32).chain(line).collect();
                    self.pass("fx_tilt", &out, Some(below.as_ref().unwrap_or(&a)), Some(&level), &params, &[]);
                    self.free(level);
                    if let Some(b) = below.replace(out) {
                        self.free(b);
                    }
                }
                match below {
                    Some(out) => {
                        self.free(a);
                        Ok(out)
                    }
                    None => Ok(a),
                }
            }
            FxKernel::Bloom { threshold, knee, levels } => {
                let mut level = self.alloc(a.w, a.h)?;
                self.pass("fx_bright", &level, Some(&a), None, &[threshold, knee], &[]);
                let mut acc = a;
                for (sigma, weight) in levels {
                    let next = self.blur(&level, sigma)?;
                    self.free(std::mem::replace(&mut level, next));
                    let out = self.alloc(acc.w, acc.h)?;
                    self.pass("fx_accumulate", &out, Some(&acc), Some(&level), &weight, &[]);
                    self.free(std::mem::replace(&mut acc, out));
                }
                self.free(level);
                Ok(acc)
            }
            FxKernel::Rays { threshold, knee, passes, weight } => {
                let bright = self.alloc(a.w, a.h)?;
                self.pass("fx_bright", &bright, Some(&a), None, &[threshold, knee], &[]);
                let rays = self.smear(bright, &passes)?;
                let out = self.alloc(a.w, a.h)?;
                self.pass("fx_accumulate", &out, Some(&a), Some(&rays), &weight, &[]);
                self.free(a);
                self.free(rays);
                Ok(out)
            }
            FxKernel::Flare { x, y, hf, tint, ghosts } => {
                let table: Vec<f32> = ghosts.iter().flatten().copied().collect();
                self.map("fx_flare", a, &[x, y, hf, ghosts.len() as f32, tint[0], tint[1], tint[2]], &table)
            }
            FxKernel::OpenFlare { sense, bins, params, table } => {
                // What it reads in the picture: the light of the zone, or several and what they reach.
                let mut seen = None;
                if let Some(sense) = sense {
                    let cells = self.alloc(128, 64)?;
                    self.pass("fx_flare_cells", &cells, Some(&a), None, &sense, &[]);
                    let lights = match bins {
                        None => {
                            let light = self.alloc(3, 1)?;
                            self.pass("fx_flare_one", &light, Some(&cells), None, &sense, &[]);
                            light
                        }
                        Some((w, h)) => {
                            let peaks = self.alloc(128, 64)?;
                            self.pass("fx_flare_peaks", &peaks, Some(&cells), None, &sense, &[]);
                            let lights = self.alloc(3 * sense[10] as u32, 1)?;
                            self.pass("fx_flare_several", &lights, Some(&peaks), None, &sense, &[]);
                            self.free(peaks);
                            let bins = self.alloc(w, h)?;
                            self.pass("fx_flare_bins", &bins, Some(&lights), None, &params, &table);
                            self.free(lights);
                            bins
                        }
                    };
                    self.free(cells);
                    seen = Some(lights);
                }
                let out = self.alloc(a.w, a.h)?;
                self.pass("fx_open_flare", &out, Some(&a), seen.as_ref(), &params, &table);
                self.free(a);
                if let Some(seen) = seen {
                    self.free(seen);
                }
                Ok(out)
            }
            FxKernel::Chromatic(params) => self.map("fx_chromatic", a, &params, &[]),
            FxKernel::Map { entry, params, table } => self.map(entry, a, &params, &table),
            FxKernel::Backdrop { make, sigma, join } => {
                let Some(below) = self.below(a.w, a.h) else { return Ok(a) };
                let mut plane = self.alloc(a.w, a.h)?;
                self.pass(make.0, &plane, Some(&a), Some(&below), &make.1, &[]);
                if sigma > 0.15 {
                    let blurred = self.blur(&plane, sigma)?;
                    self.free(std::mem::replace(&mut plane, blurred));
                }
                let out = self.alloc(a.w, a.h)?;
                self.pass(join.0, &out, Some(&a), Some(&plane), &join.1, &[]);
                self.free(a);
                self.free(plane);
                Ok(out)
            }
            FxKernel::Layered { make, spread, sigma, join } => {
                let mut layer = self.alloc(a.w, a.h)?;
                self.pass(make.0, &layer, Some(&a), None, &make.1, &[]);
                if spread.abs() >= 1e-3 {
                    let grow = if spread > 0.0 { 1.0 } else { 0.0 };
                    for (dx, dy, half) in rveg_video::keying::spread_passes(spread) {
                        let next = self.alloc(a.w, a.h)?;
                        self.pass("fx_spread", &next, Some(&layer), None, &[dx as f32, dy as f32, half, grow], &[]);
                        self.free(std::mem::replace(&mut layer, next));
                    }
                }
                if sigma > 0.15 {
                    let blurred = self.blur(&layer, sigma)?;
                    self.free(std::mem::replace(&mut layer, blurred));
                }
                let out = self.alloc(a.w, a.h)?;
                self.pass(join.0, &out, Some(&a), Some(&layer), &join.1, &[]);
                self.free(a);
                self.free(layer);
                Ok(out)
            }
            FxKernel::Guided { make, sigma, eps, join } => {
                let plane = self.alloc(a.w, a.h)?;
                self.pass(make.0, &plane, Some(&a), None, &make.1, &[]);
                let smooth = self.guided(&plane, sigma, eps)?;
                self.free(plane);
                let out = self.alloc(a.w, a.h)?;
                self.pass(join.0, &out, Some(&a), Some(&smooth), &join.1, &[]);
                self.free(a);
                self.free(smooth);
                Ok(out)
            }
            FxKernel::Cut { windows, table, sigmas, outside, view } => {
                let (w, h) = (a.w, a.h);
                let mut state = self.alloc(w, h * 2)?;
                self.pass("cut_start", &state, Some(&a), None, &[windows as f32], &table);
                for sigma in sigmas {
                    let (lw, lh) = rveg_video::enhance::guided_size(w, h, sigma);
                    let ls = sigma * lw as f32 / w as f32;
                    let inside = self.alloc(w, h)?;
                    self.pass("cut_inside", &inside, Some(&state), None, &[], &[]);
                    let inside = self.small(inside, lw, lh)?;
                    let near = self.blur(&inside, ls)?;
                    self.free(inside);
                    let all = if (lw, lh) == (w, h) {
                        self.blur(&a, ls)?
                    } else {
                        let low = self.alloc(lw, lh)?;
                        self.pass("downscale", &low, Some(&a), None, &[], &[]);
                        let all = self.blur(&low, ls)?;
                        self.free(low);
                        all
                    };
                    let line = self.alloc(lw, lh * 2)?;
                    self.pass("cut_line", &line, Some(&near), Some(&all), &[rveg_video::cutout::CONTRAST, rveg_video::cutout::PRIOR], &[]);
                    self.free(near);
                    self.free(all);
                    let next = self.alloc(w, h * 2)?;
                    self.pass("cut_side", &next, Some(&state), Some(&line), &[], &[]);
                    self.free(line);
                    self.free(std::mem::replace(&mut state, next));
                }
                let out = self.alloc(w, h)?;
                self.pass("cut_show", &out, Some(&state), None, &[outside, if view { 1.0 } else { 0.0 }], &[]);
                self.free(state);
                self.free(a);
                Ok(out)
            }
        }
    }

    /// `laid`, a picture on a surface, as it is in the picture `under` that surface is in (`film::Film::apply`).
    fn film(&mut self, film: &rveg_video::film::Film, laid: Img, under: Img) -> Result<Img, String> {
        let (w, h) = (under.w, under.h);
        let under = if film.is_cut() {
            let (params, table) = film.start();
            let start = self.alloc(w, h)?;
            self.pass("film_start", &start, Some(&under), None, &params, &table);
            let sigma = film.sigma();
            let (lw, lh) = rveg_video::enhance::guided_size(w, h, sigma);
            let ls = sigma * lw as f32 / w as f32;
            let mut sides = Vec::new();
            for sign in [1.0, -1.0] {
                let side = self.alloc(w, h)?;
                self.pass("film_side", &side, Some(&start), None, &film.side(sign), &[]);
                let low = self.small(side, lw, lh)?;
                sides.push(self.blur(&low, ls)?);
                self.free(low);
            }
            let both = self.alloc(lw, lh * 2)?;
            self.pass("film_stack", &both, Some(&sides[0]), Some(&sides[1]), &[], &[]);
            sides.into_iter().for_each(|s| self.free(s));
            let spread = self.alloc(w, h)?;
            self.pass("film_spread", &spread, Some(&start), Some(&both), &film.side(1.0), &[]);
            let low = self.small(spread, lw, lh)?;
            let spread = self.blur(&low, ls)?;
            self.free(low);
            let all = self.alloc(lw, lh * 3)?;
            self.pass("film_stack", &all, Some(&both), Some(&spread), &[], &[]);
            self.free(both);
            self.free(spread);
            let matte = self.alloc(w, h)?;
            self.pass("film_matte", &matte, Some(&start), Some(&all), &film.matte(), &[]);
            self.free(start);
            self.free(all);
            let stacked = self.alloc(w, h * 2)?;
            self.pass("film_stack", &stacked, Some(&under), Some(&matte), &[], &[]);
            self.free(under);
            self.free(matte);
            stacked
        } else {
            under
        };
        let out = self.alloc(w, h)?;
        self.pass("film_dress", &out, Some(&laid), Some(&under), &film.dress(), film.table());
        self.free(laid);
        self.free(under);
        Ok(out)
    }

    /// `a` reduced to `w` × `h` (itself if it is that size).
    fn small(&mut self, a: Img, w: u32, h: u32) -> Result<Img, String> {
        if (a.w, a.h) == (w, h) {
            return Ok(a);
        }
        let low = self.alloc(w, h)?;
        self.pass("downscale", &low, Some(&a), None, &[], &[]);
        self.free(a);
        Ok(low)
    }

    /// The guided filter of a plane, each channel guiding itself (`enhance::guided`).
    fn guided(&mut self, p: &Img, sigma: f32, eps: [f32; 3]) -> Result<Img, String> {
        let (lw, lh) = rveg_video::enhance::guided_size(p.w, p.h, sigma);
        let low = if (lw, lh) == (p.w, p.h) {
            None
        } else {
            let low = self.alloc(lw, lh)?;
            self.pass("downscale", &low, Some(p), None, &[], &[]);
            Some(low)
        };
        let src = low.as_ref().unwrap_or(p);
        let (w, h) = (lw, lh);
        let sigma = sigma * lw as f32 / p.w as f32;
        let m = self.blur(src, sigma)?;
        let sq = self.alloc(w, h)?;
        self.pass("guided_sq", &sq, Some(src), None, &[], &[]);
        let m2 = self.blur(&sq, sigma)?;
        self.free(sq);
        let ka = self.alloc(w, h)?;
        self.pass("guided_a", &ka, Some(&m), Some(&m2), &eps, &[]);
        self.free(m2);
        let kb = self.alloc(w, h)?;
        self.pass("guided_b", &kb, Some(&m), Some(&ka), &[], &[]);
        self.free(m);
        let ba = self.blur(&ka, sigma)?;
        self.free(ka);
        let bb = self.blur(&kb, sigma)?;
        self.free(kb);
        if let Some(low) = low {
            self.free(low);
        }
        let t = self.alloc(p.w, p.h)?;
        self.pass("guided_mul", &t, Some(&ba), Some(p), &[], &[]);
        self.free(ba);
        let q = self.alloc(p.w, p.h)?;
        self.pass("guided_add", &q, Some(&t), Some(&bb), &[], &[]);
        self.free(t);
        self.free(bb);
        Ok(q)
    }

    /// The passes of a blur along a path (`transition::SmearPass`), one after the other; `a` is
    /// freed.
    fn smear(&mut self, a: Img, passes: &[rveg_video::transition::SmearPass]) -> Result<Img, String> {
        let mut cur = a;
        for s in passes {
            let next = self.alloc(s.width, s.height)?;
            let (params, table) = s.kernel_params();
            self.pass("smear", &next, Some(&cur), None, &params, &table);
            self.free(std::mem::replace(&mut cur, next));
        }
        Ok(cur)
    }

    /// The pixels of `img` counted for the scopes of `plan`.
    fn count(&mut self, img: &Img, plan: &Plan) -> wgpu::Buffer {
        let counts = self.gpu.take((plan.len() as u64 * 4).next_multiple_of(16));
        self.enc.clear_buffer(&counts, 0, None);
        self.samples("measure", &img.buf, &counts, &plan.params(), (img.w, img.h));
        counts
    }

    /// 8-bit pixels (RGBA) for the screen: `mode` 0 SDR, 1 HDR preview, 2 HDR signal.
    fn display(&mut self, img: &Img, mode: u32, hdr: Option<&Hdr>) -> wgpu::Buffer {
        let (w, h) = (img.w, img.h);
        let bytes = (w as u64 * h as u64 * 4).max(16);
        let out = self.gpu.take(bytes);
        let mut block = [0f32; PARAMS];
        let (span, top) = hdr.map_or((1.0, 1.0), |h| (h.preview_span(), h.peak_value()));
        block[..5].copy_from_slice(&[w as f32, h as f32, mode as f32, span, top]);
        let tables: Vec<f32> = match (mode, hdr) {
            (2, Some(_)) => {
                const N: usize = 2048;
                (0..N).map(|i| ((Hdr::pq_signal(Hdr::nits(i as f32 / (N - 1) as f32 * top)) * 255.0 + 0.5) as u8) as f32).collect()
            }
            _ => vec![0.0; 4],
        };
        let device = &self.gpu.device;
        let ubuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: None, contents: &f32_bytes(&block), usage: wgpu::BufferUsages::UNIFORM });
        let tbuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: None, contents: &f32_bytes(&tables), usage: wgpu::BufferUsages::STORAGE });
        let entries = [
            wgpu::BindGroupEntry { binding: 0, resource: img.buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 2, resource: out.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 3, resource: ubuf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 4, resource: tbuf.as_entire_binding() },
        ];
        let bg = device.create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout: &self.gpu.display_layout, entries: &entries });
        {
            let mut cp = self.enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("display"), timestamp_writes: None });
            cp.set_pipeline(self.gpu.passes.get("display").expect("compiled first"));
            cp.set_bind_group(0, &bg, &[]);
            cp.dispatch_workgroups(w.div_ceil(16), h.div_ceil(16), 1);
        }
        out
    }
}

/// GPU shared by the editor, opened in the background at startup.
#[derive(Clone, Default)]
pub struct Shared {
    state: Arc<Mutex<State>>,
    /// Chosen engine: GPU (if it is ready) or CPU.
    pub enabled: Arc<AtomicBool>,
    /// The window, if it can show what is left on the card.
    window: Arc<OnceLock<Arc<direct::Window>>>,
}

#[derive(Default)]
enum State {
    #[default]
    Opening,
    Ready(Arc<Gpu>),
    Unavailable(String),
}

impl Shared {
    /// Opens the GPU on a separate thread (shader compilation takes a while), then what shows its
    /// pictures straight in the window drawn by `render`; `enabled`: chosen engine. `RUSTYVEG_GPU=0`
    /// or `1` forces the CPU or the GPU.
    pub fn open(ctx: &egui::Context, render: Option<RenderState>, enabled: bool) -> Shared {
        let shared = Shared::default();
        let enabled = match std::env::var("RUSTYVEG_GPU").as_deref() {
            Ok("0") => false,
            Ok("1") => true,
            _ => enabled,
        };
        shared.enabled.store(enabled, Ordering::Relaxed);
        let (state, window, ctx) = (shared.state.clone(), shared.window.clone(), ctx.clone());
        let _ = std::thread::Builder::new().name("gpu-open".into()).spawn(move || {
            let opened = std::panic::catch_unwind(|| Gpu::new(false)).unwrap_or_else(|_| Err(tr("the graphics driver crashed while opening").into()));
            *state.lock().expect("GPU state") = match opened {
                Ok(g) => {
                    eprintln!("Rendering on the GPU: {}", g.name);
                    match render.ok_or_else(|| "no window".to_owned()).and_then(|r| direct::Window::open(&r, &g)) {
                        Ok(w) => {
                            let _ = window.set(w);
                            crate::crash::note("Pictures", "straight from the card");
                        }
                        Err(e) => {
                            eprintln!("Its pictures go through the memory of the computer: {e}");
                            crate::crash::note("Pictures", format!("through the memory: {e}"));
                        }
                    }
                    crate::crash::step("GPU opened");
                    crate::crash::note("Rendering", g.name.clone());
                    State::Ready(Arc::new(g))
                }
                Err(e) => {
                    eprintln!("GPU unavailable, rendering on the CPU: {e}");
                    crate::crash::step("GPU unavailable");
                    crate::crash::note("Rendering", format!("CPU (GPU unavailable: {e})"));
                    State::Unavailable(e)
                }
            };
            ctx.request_repaint();
        });
        shared
    }

    /// The GPU, if it is ready, chosen and error-free.
    pub fn get(&self) -> Option<Arc<Gpu>> {
        if !self.enabled.load(Ordering::Relaxed) {
            return None;
        }
        match &*self.state.lock().expect("GPU state") {
            State::Ready(g) if g.failure().is_none() => Some(g.clone()),
            _ => None,
        }
    }

    /// The graph made by `plan`, as an encoder takes it: on the GPU if possible, otherwise on the CPU.
    pub fn render_coded(&self, plan: &dyn Fn() -> Node, coding: &Coding) -> Vec<u8> {
        if let Some(g) = self.get()
            && let Ok(data) = g.render_coded(plan(), coding)
        {
            return data;
        }
        rveg_engine::export::render_coded(plan, coding)
    }

    /// The graph made by `plan`, for the screen.
    pub fn picture(&self, plan: &dyn Fn() -> Node, hdr: Option<&Hdr>) -> egui::ColorImage {
        if let Some(g) = self.get()
            && let Ok(picture) = g.render_display(plan(), hdr, 0)
        {
            return match picture.at {
                At::Here((image, _)) => Arc::unwrap_or_clone(image),
                At::OnCard(_) => unreachable!("rendered to the memory"),
            };
        }
        crate::preview::display_image(&rveg_engine::run(plan()), hdr)
    }

    /// Frame `index` ready for the editor screen (see [`crate::preview`]), with the scopes `wanted`.
    /// `kept`: it will stay in the memory of the computer, hence not on the card.
    pub fn render_display(&self, project: &Project, rt: &Runtime, index: i64, q: Quality, wanted: u8, kept: bool) -> (Picture, bool) {
        let hdr = project.settings.hdr.as_ref();
        if let Some(g) = self.get() {
            let node = plan_frame(project, rt, index, q);
            let picture = match self.window.get().filter(|_| !kept) {
                Some(window) => g.render_for(window, rveg_engine::output_size(&project.settings, q).into(), node, hdr, wanted),
                None => g.render_display(node, hdr, wanted),
            };
            if let Ok(picture) = picture {
                return (picture, true);
            }
        }
        let frame = rveg_engine::render_frame(project, rt, index, q);
        (Picture::of(&frame, hdr, wanted), false)
    }

    /// Is the GPU, if chosen, still opening?
    pub fn opening(&self) -> bool {
        self.enabled.load(Ordering::Relaxed) && matches!(*self.state.lock().expect("GPU state"), State::Opening)
    }

    /// For the status bar: (ready to use, description).
    pub fn status(&self) -> (bool, String) {
        match &*self.state.lock().expect("GPU state") {
            State::Opening => (false, tr("Opening the GPU…").into()),
            State::Unavailable(e) => (false, tr!("GPU unavailable: {error}", error = e)),
            State::Ready(g) => match g.failure() {
                Some(e) => (false, tr!("GPU error, rendering on the CPU: {error}", error = e)),
                None if g.software => (true, tr!("{name} (software rendering)", name = g.name)),
                None => (true, g.name.clone()),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_core::params::values;
    use rveg_core::{Curve, Envelope, FrameRate, ParamValue, PluginRef, Time};
    use rveg_core::path::READY_SHAPES;
    use rveg_core::plane::Warp;
    use rveg_core::outline::{Outline, SIDE};
    use rveg_core::window::{Join, Motion, Object, Window, WindowKind, WindowShape};
    use rveg_video::stabilize::{Stabilize, StabilizeMode};
    use rveg_engine::cutout::{Cutout, Shown};
    use rveg_engine::model::*;
    use rveg_engine::{plan_at, run};
    use rveg_video::PanCrop;
    use rveg_video::color::{ColorSpace, Grade, Wheel};
    use rveg_video::CropRect;

    /// One GPU test at a time: several software renderers (WARP) opened together in the same
    /// program crashed on the GitHub integration machines (access violation).
    static SEUL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// The GPU of a test and its turn: the GPU is closed before handing control back.
    struct Essai {
        gpu: Arc<Gpu>,
        _tour: std::sync::MutexGuard<'static, ()>,
    }

    impl Drop for Essai {
        fn drop(&mut self) {
            // The passes that were not worth waiting for: none is being compiled when the next card opens.
            self.gpu.passes.quit.store(true, Ordering::Relaxed);
            let (lock, cv) = &self.gpu.passes.left;
            drop(cv.wait_while(lock.lock().unwrap_or_else(|e| e.into_inner()), |left| *left > 0));
        }
    }

    impl std::ops::Deref for Essai {
        type Target = Gpu;
        fn deref(&self) -> &Gpu {
            &self.gpu
        }
    }

    /// The machine's GPU. Software rendering (WARP) only with RUSTYVEG_GPU_LOGICIEL=1;
    /// the test then fails if it cannot open it, so that CI does not skip it silently.
    fn gpu() -> Option<Essai> {
        // Every pass: no frame of a test is left to the processor.
        opened(true)
    }

    /// The same, as soon as its first passes are compiled: for plain pictures (and much sooner on a small
    /// machine).
    fn plain_gpu() -> Option<Essai> {
        opened(false)
    }

    fn opened(every_pass: bool) -> Option<Essai> {
        let tour = SEUL.lock().unwrap_or_else(|e| e.into_inner());
        let software = std::env::var_os("RUSTYVEG_GPU_LOGICIEL").is_some();
        match Gpu::new(software) {
            Ok(gpu) => {
                gpu.passes.wait(if every_pass { gpu.passes.list.len() } else { FIRST.len() }, &gpu.failed);
                if let Some(e) = gpu.failure() {
                    panic!("a shader does not pass: {e}");
                }
                eprintln!("testing on {}", gpu.name);
                Some(Essai { gpu: Arc::new(gpu), _tour: tour })
            }
            Err(e) if software => panic!("RUSTYVEG_GPU_LOGICIEL=1, but software rendering does not open: {e}"),
            // Skipped only without a graphics card: a card that rejects the shaders (or fails to
            // open) is a failure, not a reason to skip.
            Err(e) if e.starts_with("no graphics card") || e.contains("software rendering") => {
                eprintln!("no graphics card, test skipped: {e}");
                None
            }
            Err(e) => panic!("a graphics card is there, but Rustyveg does not start on it: {e}"),
        }
    }

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    /// Mean and maximum difference between two frames.
    fn diff(a: &Frame, b: &Frame) -> (f32, f32) {
        assert_eq!(a.size(), b.size());
        let mut sum = 0.0f32;
        let mut max = 0.0f32;
        for (p, q) in a.pixels().iter().zip(b.pixels()) {
            for d in [p.r - q.r, p.g - q.g, p.b - q.b, p.a - q.a] {
                sum += d.abs();
                max = max.max(d.abs());
            }
        }
        (sum / (a.pixels().len() * 4) as f32, max)
    }

    fn project(w: u32, h: u32) -> Project {
        Project::new(ProjectSettings { width: w, height: h, frame_rate: FrameRate::FPS_30, sample_rate: 48_000, channels: 2, motion_blur: None, hdr: None })
    }

    fn photo(p: &mut Project) -> Id {
        p.add_media("photo", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.landscape", Default::default()), width: 192, height: 108 })
    }

    fn clock(p: &mut Project) -> Id {
        p.add_media("clock", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.clock", Default::default()), width: 160, height: 90 })
    }

    /// The same instant rendered by both engines.
    fn compare(g: &Gpu, p: &Project, t: Time, q: Quality, tol: (f32, f32), what: &str) {
        let rt = Runtime::for_project(p);
        let cpu = run(plan_at(p, &rt, t, q));
        let gpu = g.render(plan_at(p, &rt, t, q)).unwrap_or_else(|e| panic!("{what}: {e}"));
        let (mean, max) = diff(&cpu, &gpu);
        assert!(mean <= tol.0 && max <= tol.1, "{what}: mean difference {mean}, maximum {max}");
    }

    const TIGHT: (f32, f32) = (2e-5, 2e-3);

    /// The two ends of the engine: the samples of a decoded frame to pixels in every layout, a
    /// rendered frame to the samples of an encoder, in SDR and in HDR, odd sizes included.
    #[test]
    fn samples_match_the_cpu_both_ways() {
        use rveg_video::color::HdrTransfer;
        use rveg_video::yuv::{Colors, Layout, Matrix};
        let Some(g) = gpu() else { return };
        // Samples without any order: every weight and every edge counts.
        let mut seed = 7u32;
        let mut noise = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed >> 16
        };
        for (across, down, bits, matrix, full) in [(2, 2, 8, Matrix::Bt709, false), (2, 2, 8, Matrix::Bt601, true), (2, 1, 10, Matrix::Bt709, false), (1, 1, 8, Matrix::Bt709, false), (2, 2, 10, Matrix::Bt2020, false), (1, 1, 12, Matrix::Bt709, true)] {
            for (w, h) in [(64, 36), (51, 33)] {
                let layout = Layout { across, down, bits, matrix, full };
                let count = layout.bytes(w, h) / if bits > 8 { 2 } else { 1 };
                let data = (0..count).flat_map(|_| { let v = (noise() % (1 << bits)) as u16; if bits > 8 { v.to_le_bytes().to_vec() } else { vec![v as u8] } }).collect();
                let planes = Planes::new(w, h, layout, Arc::new(data));
                let (mean, max) = diff(&planes.to_frame(), &g.render(Node::Planes(planes.clone())).unwrap());
                assert!(mean < 2e-6 && max < 2e-5, "{layout:?} at {w}×{h}: mean difference {mean}, maximum {max}");
            }
        }
        // A picture with highlights for the HDR outputs, colored edges everywhere.
        let codings = [
            Coding { deep: false, tall: false, hdr: None, colors: Colors::Halved },
            Coding { deep: true, tall: false, hdr: None, colors: Colors::Halved },
            Coding { deep: true, tall: true, hdr: None, colors: Colors::Halved },
            Coding { deep: true, tall: false, hdr: Some(Hdr::default()), colors: Colors::Halved },
            Coding { deep: true, tall: true, hdr: Some(Hdr { transfer: HdrTransfer::Hlg, peak: 1000.0 }), colors: Colors::Halved },
            Coding { deep: false, tall: false, hdr: None, colors: Colors::Whole },
            Coding::CLEAR,
            Coding { deep: true, tall: true, hdr: Some(Hdr::default()), colors: Colors::Clear },
        ];
        for coding in codings {
            for (w, h) in [(96, 54), (51, 33), (2, 2)] {
                let top = if coding.hdr.is_some() { 2.0 } else { 1.2 };
                let px: Vec<Rgba> = (0..w * h).map(|_| [(); 3].map(|_| noise() as f32 / 65535.0 * top - 0.1)).map(|c| Rgba { a: ((c[0] + c[1]) * 0.7).clamp(0.0, 1.0), ..Rgba::rgb(c[0], c[1], c[2]) }).collect();
                let frame = Frame::from_pixels(w, h, px);
                let (cpu, gpu) = (coding.code(&frame), g.render_coded(Node::Image(frame), &coding).unwrap());
                assert_eq!(cpu.len(), gpu.len());
                // On a scale of 1024 at most for what has 16 bits: neither counts as finely as that.
                let step = if coding.deep || coding.colors != Colors::Halved { 2 } else { 1 };
                let codes = |b: &[u8]| -> Vec<i32> { b.chunks_exact(step).map(|b| if step == 2 { i32::from(u16::from_le_bytes([b[0], b[1]]) >> 6) } else { i32::from(b[0]) }).collect() };
                let off: Vec<i32> = codes(&cpu).iter().zip(codes(&gpu)).map(|(a, b)| (a - b).abs()).collect();
                let (most, count) = (off.iter().max().unwrap(), off.iter().filter(|d| **d > 0).count());
                assert!(*most <= 1 && count * 100 <= off.len().max(100), "{coding:?} at {w}×{h}: {count} samples of {} differ, by {most} at most", off.len());
            }
        }
    }

    #[test]
    fn the_smooth_cut_matches_the_cpu_on_a_jump_cut() {
        let Some(g) = gpu() else { return };
        // A jump cut: the same picture, framed a little further right and lower after the cut;
        // frames larger than the flow grid, so that the GPU reduces them first. A vignette after
        // the cut darkens its corners: something no motion explains, which dissolves faster.
        let mut p = project(480, 270);
        let ph = photo(&mut p);
        let ids: Vec<Id> = (0..3).map(|_| p.new_id()).collect();
        let mut v1 = VideoTrack::new(ids[0], "V1");
        let framed = |x: f64, y: f64| PanCrop::new(Envelope::constant(CropRect::fill(192, 108, 16.0 / 9.0).zoom(1.25).centered_at(x, y)));
        v1.add(VideoEvent::new(ids[1], ph, Time::ZERO, s(2.0)).with_pan_crop(framed(90.0, 52.0)));
        let vignette = PluginRef::new("rveg.vignette", values([("amount", 0.9.into()), ("radius", 0.45.into()), ("softness", 0.3.into())]));
        let mut cut = VideoEvent::new(ids[2], ph, s(1.0), s(2.0)).with_pan_crop(framed(97.0, 56.0)).with_fx(vignette);
        cut.transition = Some(PluginRef::new("rveg.smooth_cut", values([])));
        v1.add(cut);
        p.video_tracks.push(v1);
        for t in [1.2, 1.5, 1.8] {
            compare(&g, &p, s(t), Quality::FULL, TIGHT, &format!("smooth cut at {t} s"));
        }
        compare(&g, &p, s(1.5), Quality::preview(0.5), TIGHT, "smooth cut at ½ preview");
        // It does follow the motion: far from a crossfade.
        let rt = Runtime::for_project(&p);
        let smooth = run(plan_at(&p, &rt, s(1.5), Quality::FULL));
        p.video_tracks[0].events[1].transition = None;
        let crossfade = run(plan_at(&p, &rt, s(1.5), Quality::FULL));
        assert!(diff(&smooth, &crossfade).0 > 0.01, "the smooth cut looks like a crossfade: {:?}", diff(&smooth, &crossfade));
    }

    #[test]
    fn optical_flow_resampling_matches_the_cpu() {
        let Some(g) = gpu() else { return };
        // A clock at 30 fps (its hand turns 12° and its ball moves 9 px from one frame to the
        // next), slowed down to 25 %: three frames of four are made between two of the source;
        // frames larger than the flow grid, so that the GPU reduces them first.
        let mut p = project(480, 270);
        let ck = p.add_media("clock", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.clock", values([("rate", ParamValue::Choice(0))])), width: 480, height: 270 });
        let ids: Vec<Id> = (0..2).map(|_| p.new_id()).collect();
        let mut v1 = VideoTrack::new(ids[0], "V1");
        v1.add(VideoEvent::new(ids[1], ck, Time::ZERO, s(4.0)).with_velocity(Envelope::constant(0.25)).with_resample(rveg_engine::Resample::OpticalFlow));
        p.video_tracks.push(v1);
        let rate = p.settings.frame_rate;
        let rt = Runtime::for_project(&p);
        // Each engine estimates its own flow (they are kept for the next frames otherwise).
        let both = |f: i64, q: Quality, what: &str| {
            rveg_engine::forget_flows();
            let gpu = g.render(plan_at(&p, &rt, rate.time_of_frame(f), q)).unwrap_or_else(|e| panic!("{what}: {e}"));
            rveg_engine::forget_flows();
            let cpu = run(plan_at(&p, &rt, rate.time_of_frame(f), q));
            let (mean, max) = diff(&cpu, &gpu);
            assert!(mean <= TIGHT.0 && max <= TIGHT.1, "{what}: mean difference {mean}, maximum {max}");
        };
        for f in [9, 10, 11, 37] {
            both(f, Quality::FULL, &format!("optical flow, frame {f}"));
        }
        both(10, Quality::preview(0.5), "optical flow at ½ preview");
        // A flow kept by one engine serves the other.
        compare(&g, &p, rate.time_of_frame(11), Quality::FULL, TIGHT, "optical flow, flow kept");
        // The motion blur of the project, along the flow: a single instant, several (sped up), and
        // with a grade, which comes before the light adds up.
        let whole = |p: &Project, f: i64, what: &str| {
            rveg_engine::forget_flows();
            let gpu = g.render(plan_frame(p, &rt, f, Quality::FULL)).unwrap_or_else(|e| panic!("{what}: {e}"));
            rveg_engine::forget_flows();
            let cpu = run(plan_frame(p, &rt, f, Quality::FULL));
            let (mean, max) = diff(&cpu, &gpu);
            assert!(mean <= TIGHT.0 && max <= TIGHT.1, "{what}: mean difference {mean}, maximum {max}");
            cpu
        };
        let mut blurred = p.clone();
        blurred.settings.motion_blur = Some(rveg_engine::MotionBlur::new(1.0));
        let e = &mut blurred.video_tracks[0].events[0];
        (e.velocity, e.resample) = (None, rveg_engine::Resample::Nearest);
        let soft = whole(&blurred, 10, "motion blur");
        e_speed(&mut blurred, 3.0);
        whole(&blurred, 10, "motion blur, sped up");
        e_speed(&mut blurred, 1.0);
        blurred.video_tracks[0].events[0].grade = Some(Grade { input: ColorSpace::SLog3, ..Grade::default() });
        whole(&blurred, 10, "motion blur, graded");
        blurred.settings.motion_blur = None;
        blurred.video_tracks[0].events[0].grade = None;
        assert!(diff(&soft, &whole(&blurred, 10, "sharp")).1 > 0.05, "the motion blur does not show");
        // The effect, around the frame and at the start of the clip.
        blurred.video_tracks[0].events[0].fx.push(PluginRef::new("rveg.motion_blur", values([("strength", 200.0.into())])));
        for f in [0, 10] {
            assert!(f == 0 || diff(&soft, &whole(&blurred, f, "motion blur effect")).1 > 0.05);
        }
        // On the picture as framed, at another size of the output too.
        blurred.video_tracks[0].events[0].pan_crop = Some(PanCrop::new(Envelope::constant(CropRect::full(480, 270).zoom(1.7))));
        whole(&blurred, 10, "motion blur effect, Pan/Crop");
        let small = || plan_frame(&blurred, &rt, 10, Quality { scale: 0.5, ..Quality::FULL });
        let (cpu, gpu) = (run(small()), g.render(small()).unwrap());
        assert_eq!((cpu.size(), gpu.size()), ((240, 135), (240, 135)));
        let (mean, max) = diff(&cpu, &gpu);
        assert!(mean <= TIGHT.0 && max <= TIGHT.1, "motion blur effect, smaller: mean difference {mean}, maximum {max}");
        // It does follow the motion: not the blend of the two frames.
        let flow = run(plan_at(&p, &rt, rate.time_of_frame(10), Quality::FULL));
        p.video_tracks[0].events[0].resample = rveg_engine::Resample::Blend;
        let blend = run(plan_at(&p, &rt, rate.time_of_frame(10), Quality::FULL));
        assert!(diff(&flow, &blend).1 > 0.05, "the optical flow looks like a blend: {:?}", diff(&flow, &blend));
    }

    #[test]
    fn frames_made_by_the_ai_match_the_cpu() {
        let Some(g) = gpu() else { return };
        // The same clock at 25 %, an odd size, and ways that go everywhere: across the edges too.
        let mut p = project(480, 270);
        let ck = p.add_media("clock", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.clock", values([("rate", ParamValue::Choice(0))])), width: 437, height: 251 });
        let ids: Vec<Id> = (0..2).map(|_| p.new_id()).collect();
        let mut v1 = VideoTrack::new(ids[0], "V1");
        v1.add(VideoEvent::new(ids[1], ck, Time::ZERO, s(4.0)).with_velocity(Envelope::constant(0.25)).with_resample(rveg_engine::Resample::Ai));
        p.video_tracks.push(v1);
        let rt = Runtime::for_project(&p);
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let told = seen.clone();
        // Looked at in small: the card reduces the pictures.
        rveg_engine::between::make_with(|w, h| (w / 2, h / 2), move |pair, t| {
            told.lock().unwrap().push((pair.width, pair.height, pair.pictures.clone()));
            let (w, h) = (pair.width.div_ceil(2) as usize, pair.height.div_ceil(2) as usize);
            let places = (0..w * h).flat_map(|i| {
                let (x, y) = ((i % w) as f32, (i / w) as f32);
                [(y * 0.3).sin() * 9.0 * t, (x * 0.2).cos() * 7.0, x * 0.05 - 2.0, -t * 3.0, (x * 0.4 + y * 0.1).sin() * 0.5 + 0.5]
            });
            rveg_video::between::Ways::new(w, h, [pair.width as f32 / 2.0, pair.height as f32 / 2.0], places.collect())
        });
        let rate = p.settings.frame_rate;
        for (f, q) in [(9, Quality::FULL), (10, Quality::FULL), (11, Quality::FULL), (10, Quality::preview(0.5)), (10, Quality::FULL)] {
            rveg_engine::between::forget();
            let gpu = g.render(plan_at(&p, &rt, rate.time_of_frame(f), q)).unwrap();
            rveg_engine::between::forget();
            let cpu = run(plan_at(&p, &rt, rate.time_of_frame(f), q));
            let (mean, max) = diff(&cpu, &gpu);
            assert!(mean <= TIGHT.0 && max <= TIGHT.1, "frame {f}: mean difference {mean}, maximum {max}");
        }
        // Both were shown the same pictures, but for a rounding.
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 10, "each engine asked for its own");
        for two in seen.chunks_exact(2) {
            assert_eq!((two[0].0, two[0].1), (two[1].0, two[1].1));
            let off = (0..2).flat_map(|k| two[0].2[k].iter().zip(&two[1].2[k])).map(|(a, b)| a.abs_diff(*b)).max();
            assert!(off <= Some(1), "{off:?}");
        }
    }

    fn e_speed(p: &mut Project, speed: f64) {
        p.video_tracks[0].events[0].velocity = Some(Envelope::constant(speed));
    }

    /// Blend modes of clips and tracks, clip opacity, track mattes and the light wrap: both
    /// engines give the same picture.
    #[test]
    fn compositing_matches_the_cpu() {
        let Some(g) = gpu() else { return };
        let mut p = project(96, 54);
        let (ph, ck) = (photo(&mut p), clock(&mut p));
        let ids: Vec<Id> = (0..8).map(|_| p.new_id()).collect();
        // From the top: a matte (a smaller clock), a picture in picture with two clips that
        // cross, the landscape at the bottom.
        let mut matte = VideoTrack::new(ids[0], "matte");
        matte.add(VideoEvent::new(ids[1], ck, Time::ZERO, s(3.0)).with_pan_crop(PanCrop::new(Envelope::constant(CropRect::full(160, 90).zoom(0.6)))));
        let mut fill = VideoTrack::new(ids[2], "fill");
        let pip = PanCrop::new(Envelope::constant(CropRect::full(160, 90).zoom(0.7)));
        let mut a = VideoEvent::new(ids[3], ck, Time::ZERO, s(2.0)).with_pan_crop(pip.clone());
        a.opacity = Envelope::ramp(Time::ZERO, 1.0, s(2.0), 0.4, Curve::Linear);
        fill.add(a);
        let mut b = VideoEvent::new(ids[4], ph, s(1.0), s(2.0)).with_pan_crop(pip);
        b.blend = BlendMode::Multiply;
        fill.add(b);
        let mut bottom = VideoTrack::new(ids[5], "bottom");
        bottom.add(VideoEvent::new(ids[6], ph, Time::ZERO, s(3.0)));
        p.video_tracks = vec![matte, fill, bottom];
        let matte_id = p.video_tracks[0].id;
        // The matte track is hidden as long as it is someone's matte.
        p.video_tracks[0].muted = true;
        for mode in BlendMode::all() {
            p.video_tracks[1].events[0].blend = mode;
            p.video_tracks[1].blend = if mode == BlendMode::Overlay { BlendMode::Difference } else { BlendMode::SourceAlpha };
            compare(&g, &p, s(0.5), Quality::FULL, TIGHT, &format!("clip in {mode:?}"));
        }
        compare(&g, &p, s(1.5), Quality::FULL, TIGHT, "a clip in multiply mode inside a crossfade");
        p.video_tracks[0].muted = false;
        for (kind, invert) in [(MatteKind::Alpha, false), (MatteKind::Alpha, true), (MatteKind::Luma, false), (MatteKind::Luma, true)] {
            p.video_tracks[1].matte = Some(Matte { track: matte_id, kind, invert });
            compare(&g, &p, s(0.5), Quality::FULL, TIGHT, &format!("matte {kind:?}, inverted {invert}"));
        }
        let rt = Runtime::for_project(&p);
        let hidden = run(plan_at(&p, &rt, s(0.5), Quality::FULL));
        p.video_tracks[1].matte = None;
        let whole = run(plan_at(&p, &rt, s(0.5), Quality::FULL));
        assert!(diff(&hidden, &whole).0 > 0.005, "the matte cuts the track out");
        // Light wrap on the picture in picture, alone and in a masked chain.
        p.video_tracks[0].events.clear();
        p.video_tracks[1].events[0].blend = BlendMode::SourceAlpha;
        p.video_tracks[1].events[0].fx = vec![PluginRef::new("rveg.light_wrap", values([("width", 12.0.into()), ("strength", 80.0.into())]))];
        compare(&g, &p, s(0.5), Quality::FULL, TIGHT, "light wrap");
        p.video_tracks[1].events[0].fx[0].params.insert("mode".into(), ParamValue::Choice(1));
        compare(&g, &p, s(0.5), Quality::preview(0.5), TIGHT, "light wrap, light and shadow, ½ preview");
        let wrapped = run(plan_at(&p, &rt, s(0.5), Quality::FULL));
        p.video_tracks[1].events[0].fx.clear();
        assert!(diff(&wrapped, &run(plan_at(&p, &rt, s(0.5), Quality::FULL))).0 > 1e-4, "the light wrap changes the edges");
    }

    /// Adjustment clips (alone, with Pan/Crop, over a fade), effects of time (echo in its three
    /// modes, choppy frame rate, strobe, mixed and masked) and frosted glass.
    #[test]
    fn layers_and_time_match_the_cpu() {
        let Some(g) = gpu() else { return };
        let mut p = project(96, 54);
        let (ph, ck) = (photo(&mut p), clock(&mut p));
        let adj = p.add_media("adjust", MediaSource::VideoGenerator { generator: PluginRef::new(rveg_video::generator::ADJUSTMENT_ID, Default::default()), width: 96, height: 54 });
        let ids: Vec<Id> = (0..6).map(|_| p.new_id()).collect();
        let mut top = VideoTrack::new(ids[0], "adjust");
        top.add(
            VideoEvent::new(ids[1], adj, Time::ZERO, s(3.0))
                .with_fx(PluginRef::new("rveg.invert", values([("amount", 0.7.into())])))
                .with_fades(Fade::new(s(1.0), Curve::Linear), Fade::NONE),
        );
        let mut middle = VideoTrack::new(ids[2], "pip");
        middle.add(VideoEvent::new(ids[3], ck, Time::ZERO, s(3.0)).with_pan_crop(PanCrop::new(Envelope::constant(CropRect::full(160, 90).zoom(0.6)))));
        let mut bottom = VideoTrack::new(ids[4], "bottom");
        bottom.add(VideoEvent::new(ids[5], ph, Time::ZERO, s(3.0)));
        p.video_tracks = vec![top, middle, bottom];
        compare(&g, &p, s(0.5), Quality::FULL, TIGHT, "adjustment clip fading in");
        p.video_tracks[0].events[0].pan_crop = Some(PanCrop::new(Envelope::constant(CropRect::full(96, 54).zoom(1.4).rotated(12.0))));
        p.video_tracks[0].events[0].blend = BlendMode::Screen;
        compare(&g, &p, s(1.5), Quality::FULL, TIGHT, "adjustment clip with Pan/Crop, in screen mode");
        compare(&g, &p, s(1.5), Quality::preview(0.5), TIGHT, "adjustment clip, ½ preview");
        // Effects of time on the moving clock (its hand turns).
        p.video_tracks[0].events.clear();
        let mask = Window { shape: Envelope::constant(WindowShape { x: 0.1, y: 0.0, width: 0.5, height: 0.6, angle: 0.0, soft: 0.1, ..WindowShape::default() }), ..Window::new(WindowKind::Ellipse) };
        for (id, params, masked) in [
            ("rveg.echo", values([("count", 5.0.into()), ("delay", 0.1.into())]), false),
            ("rveg.echo", values([("count", 4.0.into()), ("delay", 0.2.into()), ("mode", ParamValue::Choice(1))]), false),
            ("rveg.echo", values([("count", 3.0.into()), ("mode", ParamValue::Choice(2)), ("mix", 60.0.into())]), true),
            ("rveg.choppy", values([("rate", 4.0.into())]), false),
            ("rveg.choppy", values([("rate", 4.0.into()), ("mix", 50.0.into())]), true),
            ("rveg.strobe_light", values([("period", 1.0.into()), ("duration", 80.0.into()), ("color", ParamValue::Color([1.0, 0.3, 0.1, 1.0]))]), false),
        ] {
            let mut fx = PluginRef::new(id, params);
            if masked {
                fx.mask = vec![mask.clone()];
            }
            p.video_tracks[1].events[0].fx = vec![PluginRef::new("rveg.sepia", values([("amount", 0.5.into())])), fx];
            compare(&g, &p, s(1.43), Quality::FULL, TIGHT, &format!("{id}, masked {masked}"));
        }
        // Frosted glass on the picture in picture, full and at half preview.
        p.video_tracks[1].events[0].fx = vec![PluginRef::new("rveg.frosted_glass", values([("blur", 10.0.into()), ("tint", 30.0.into()), ("haze", 15.0.into())]))];
        compare(&g, &p, s(0.5), Quality::FULL, TIGHT, "frosted glass");
        compare(&g, &p, s(0.5), Quality::preview(0.5), TIGHT, "frosted glass, ½ preview");
    }

    /// The 7 kinds of particles and the light leaks in their 6 styles and 5 sides, on a picture in
    /// picture (framed: over the whole frame) and on an adjustment clip, full and at ½ preview.
    #[test]
    fn particles_and_light_match_the_cpu() {
        let Some(g) = gpu() else { return };
        let mut p = project(96, 54);
        let (ph, ck) = (photo(&mut p), clock(&mut p));
        let adj = p.add_media("adjust", MediaSource::VideoGenerator { generator: PluginRef::new(rveg_video::generator::ADJUSTMENT_ID, Default::default()), width: 96, height: 54 });
        let ids: Vec<Id> = (0..6).map(|_| p.new_id()).collect();
        let mut middle = VideoTrack::new(ids[2], "pip");
        middle.add(VideoEvent::new(ids[3], ck, Time::ZERO, s(3.0)).with_pan_crop(PanCrop::new(Envelope::constant(CropRect::full(160, 90).zoom(0.6)))));
        let mut bottom = VideoTrack::new(ids[4], "bottom");
        bottom.add(VideoEvent::new(ids[5], ph, Time::ZERO, s(3.0)));
        p.video_tracks = vec![middle, bottom];
        for kind in 0..7u32 {
            let fx = PluginRef::new("rveg.particles", values([("kind", ParamValue::Choice(kind)), ("amount", 100.0.into()), ("size", 250.0.into()), ("variety", 40.0.into()), ("wind", 20.0.into())]));
            p.video_tracks[0].events[0].fx = vec![fx];
            compare(&g, &p, s(1.3), Quality::FULL, TIGHT, &format!("particles {kind}"));
            compare(&g, &p, s(1.3), Quality::preview(0.5), TIGHT, &format!("particles {kind}, ½ preview"));
        }
        for (style, side) in [(0u32, 0u32), (1, 1), (2, 2), (3, 3), (4, 4), (5, 0), (5, 4)] {
            let fx = PluginRef::new("rveg.fx_light_leak", values([("style", ParamValue::Choice(style)), ("side", ParamValue::Choice(side)), ("intensity", 120.0.into())]));
            p.video_tracks[0].events[0].fx = vec![fx];
            compare(&g, &p, s(1.7), Quality::FULL, TIGHT, &format!("light leak {style}, side {side}"));
        }
        // On an adjustment clip, over everything beneath it, with the style "Party".
        let mut top = VideoTrack::new(ids[0], "adjust");
        let party = rveg_video::fx::FX_PRESETS.iter().find(|p| p.id == "fxpreset.party").expect("party");
        let mut e = VideoEvent::new(ids[1], adj, Time::ZERO, s(3.0));
        e.fx = party.plugins();
        top.add(e);
        p.video_tracks[0].events[0].fx.clear();
        p.video_tracks.insert(0, top);
        compare(&g, &p, s(2.2), Quality::FULL, TIGHT, "party on an adjustment clip");
        compare(&g, &p, s(2.2), Quality::preview(0.5), TIGHT, "party on an adjustment clip, ½ preview");
    }

    /// Open Flare: every ready-made flare, every element with unusual settings, every blending, and
    /// what it reads in the picture (the light around it, what is in front, onto the brightest part).
    #[test]
    fn open_flare_matches_the_cpu() {
        use rveg_video::flare::{self, Element, Kind, LOOKS};
        let Some(g) = gpu() else { return };
        let mut p = project(192, 108);
        let ph = photo(&mut p);
        let ids: Vec<Id> = (0..2).map(|_| p.new_id()).collect();
        let mut track = VideoTrack::new(ids[0], "photo");
        track.add(VideoEvent::new(ids[1], ph, Time::ZERO, s(3.0)));
        p.video_tracks = vec![track];
        let mut check = |fx: PluginRef, before: Option<PluginRef>, what: &str| {
            p.video_tracks[0].events[0].fx = before.into_iter().chain([fx]).collect();
            // A pixel on the point of a ray may round the other way.
            compare(&g, &p, s(1.3), Quality::FULL, (2e-5, 0.03), what);
        };
        for (i, look) in LOOKS.iter().enumerate() {
            let mut fx = look.plugin();
            // A light out of the picture, at the edge, in the middle.
            let (x, y) = [(-25.0, -20.0), (49.0, 10.0), (60.0, -30.0), (2.0, 1.0)][i % 4];
            fx.params.extend(values([("center_x", x.into()), ("center_y", y.into()), ("blend", ParamValue::Choice((i % 3) as u32)), ("edge_boost", 80.0.into())]));
            check(fx, None, look.id);
        }
        let hole = PluginRef::new("rveg.crop", values([("left", 20.0.into()), ("radius", 40.0.into()), ("feather", 6.0.into())]));
        let blue: Vec<u8> = (0..64 * 24).flat_map(|i| [(i % 64) as u8 * 4, (i / 64) as u8 * 9, 200]).collect();
        let own = rveg_core::pictures::keep(rveg_video::flare_matter::small(64, 24, &blue));
        for kind in Kind::ALL {
            let mut e = Element::new(kind);
            e.values = values([("stretch", 30.0.into()), ("rotation", 25.0.into()), ("offset_x", 6.0.into()), ("spectrum", 50.0.into()), ("spin", 40.0.into()), ("arc", 200.0.into()), ("texture", 50.0.into())]);
            if kind == Kind::Picture {
                e.values.insert("file".into(), own.as_str().into());
            }
            for lens in 0..match kind { Kind::Lens => 8, Kind::Picture => 2, _ => 1 } {
                e.values.insert("on_lens".into(), ParamValue::Choice(lens));
                e.values.insert("laid".into(), ParamValue::Choice(lens));
                let mut fx = PluginRef::new(flare::ID, values([("center_x", (-10.0).into()), ("hue", 40.0.into()), ("anamorphic", 40.0.into()), ("rotation", 12.0.into())]));
                flare::set_elements(&mut fx.params, &[e.clone()]);
                check(fx, Some(hole.clone()), &format!("{kind:?} {lens}, over transparency"));
            }
        }
        for (what, set) in [
            ("lit by the picture", values([("react", ParamValue::Choice(1)), ("zone", 20.0.into()), ("threshold", 50.0.into())])),
            ("behind the clip", values([("react", ParamValue::Choice(2)), ("zone", 30.0.into()), ("center_x", (-30.0).into())])),
            ("onto the brightest part, in its color", values([("stick", true.into()), ("sampled", 80.0.into()), ("zone", 30.0.into()), ("threshold", 40.0.into())])),
            ("alone, flickering", values([("blend", ParamValue::Choice(3)), ("flicker", 60.0.into())])),
        ] {
            let mut fx = LOOKS[0].plugin();
            fx.params.extend(set);
            check(fx, Some(hole.clone()), what);
        }
        // A flare for each light, over a few lamps.
        for (i, look) in LOOKS.iter().enumerate().step_by(4) {
            let mut fx = look.plugin();
            fx.params.extend(values([
                ("lights", [3.0, 16.0, 6.0][i / 4 % 3].into()), ("zone", 90.0.into()), ("threshold", 40.0.into()), ("contrast", [0.0, 15.0][i % 2].into()), ("depth", 80.0.into()),
                ("sampled", 70.0.into()), ("edge_boost", 60.0.into()), ("center_x", 5.0.into()), ("center_y", 5.0.into()),
            ]));
            check(fx, None, &format!("{} on several lights", look.id));
        }
        for lens in 0..8 {
            let mut e = Element::new(Kind::Lens);
            e.values = values([("on_lens", ParamValue::Choice(lens)), ("size", 60.0.into()), ("where", 40.0.into())]);
            let mut fx = PluginRef::new(flare::ID, values([("lights", 5.0.into()), ("zone", 90.0.into()), ("threshold", 40.0.into()), ("contrast", 0.0.into())]));
            flare::set_elements(&mut fx.params, &[e]);
            check(fx, None, &format!("lens {lens} on several lights"));
        }
    }

    /// The creative color effects in every palette, filter and channel, kept and changed colors
    /// (soft, hard, inverted), and the four styles that use them.
    #[test]
    fn creative_color_matches_the_cpu() {
        let Some(g) = gpu() else { return };
        let mut p = project(96, 54);
        let ph = photo(&mut p);
        let ids: Vec<Id> = (0..2).map(|_| p.new_id()).collect();
        let mut track = VideoTrack::new(ids[0], "photo");
        track.add(VideoEvent::new(ids[1], ph, Time::ZERO, s(3.0)));
        p.video_tracks = vec![track];
        let color = |c: [f32; 4]| ParamValue::Color(c);
        let mut cases: Vec<(String, PluginRef)> = Vec::new();
        for k in 0..8u32 {
            cases.push((format!("gradient map {k}"), PluginRef::new("rveg.gradient_map", values([("palette", ParamValue::Choice(k)), ("reverse", ParamValue::Toggle(k == 3))]))));
        }
        for (tolerance, softness, invert) in [(25.0, 20.0, false), (40.0, 0.0, false), (15.0, 30.0, true)] {
            let set = [("color", color([0.2, 0.5, 0.9, 1.0])), ("tolerance", tolerance.into()), ("softness", softness.into()), ("invert", ParamValue::Toggle(invert)), ("amount", 80.0.into())];
            cases.push((format!("keep color {tolerance} {softness} {invert}"), PluginRef::new("rveg.keep_color", values(set))));
        }
        for (from, to) in [([0.2, 0.5, 0.9, 1.0], [0.95, 0.4, 0.1, 1.0]), ([0.9, 0.2, 0.1, 1.0], [0.3, 0.9, 0.3, 1.0])] {
            cases.push((format!("change color {from:?}"), PluginRef::new("rveg.change_color", values([("from", color(from)), ("to", color(to)), ("tolerance", 50.0.into())]))));
        }
        for channel in 0..4u32 {
            let set = [("channel", ParamValue::Choice(channel)), ("in_black", 0.1.into()), ("in_white", 0.85.into()), ("gamma", 1.6.into()), ("out_black", 0.05.into()), ("out_white", 0.9.into())];
            cases.push((format!("levels {channel}"), PluginRef::new("rveg.levels", values(set))));
        }
        cases.push(("channel mixer".into(), PluginRef::new("rveg.channel_mixer", values([("rr", 40.0.into()), ("rg", 80.0.into()), ("gb", (-30.0).into()), ("br", 120.0.into())]))));
        for filter in 0..9u32 {
            let set = [("filter", ParamValue::Choice(filter)), ("density", 60.0.into()), ("luminosity", ParamValue::Toggle(filter % 2 == 0)), ("color", color([0.3, 0.9, 0.5, 1.0]))];
            cases.push((format!("photo filter {filter}"), PluginRef::new("rveg.photo_filter", values(set))));
        }
        for (hue, saturation, lightness) in [(120.0, 150.0, 20.0), (-60.0, 40.0, -35.0)] {
            cases.push((format!("hue {hue}"), PluginRef::new("rveg.hue_saturation", values([("hue", hue.into()), ("saturation", saturation.into()), ("lightness", lightness.into())]))));
        }
        for (name, fx) in cases {
            p.video_tracks[0].events[0].fx = vec![fx];
            compare(&g, &p, s(1.0), Quality::FULL, TIGHT, &name);
        }
        for id in ["fxpreset.red_accent", "fxpreset.heat_vision", "fxpreset.night_vision_goggles", "fxpreset.faded_summer"] {
            let style = rveg_video::fx::FX_PRESETS.iter().find(|p| p.id == id).expect(id);
            p.video_tracks[0].events[0].fx = style.plugins();
            compare(&g, &p, s(1.0), Quality::FULL, TIGHT, id);
            compare(&g, &p, s(1.0), Quality::preview(0.5), TIGHT, &format!("{id}, ½ preview"));
        }
    }

    /// Noise reduction, skin smoothing (skin only and everywhere), clarity and dehaze both ways, at
    /// full quality and at ½ preview, and the four styles that use them.
    #[test]
    fn enhancements_match_the_cpu() {
        let Some(g) = gpu() else { return };
        let mut p = project(96, 54);
        let ph = photo(&mut p);
        let ids: Vec<Id> = (0..2).map(|_| p.new_id()).collect();
        let mut track = VideoTrack::new(ids[0], "photo");
        track.add(VideoEvent::new(ids[1], ph, Time::ZERO, s(3.0)));
        p.video_tracks = vec![track];
        let cases: Vec<(&str, PluginRef)> = vec![
            ("noise reduction", PluginRef::new("rveg.noise_reduction", values([("strength", 80.0.into()), ("radius", 3.0.into())]))),
            ("skin smoothing", PluginRef::new("rveg.skin_smoothing", values([("smoothing", 90.0.into()), ("brighten", 40.0.into())]))),
            ("skin smoothing everywhere", PluginRef::new("rveg.skin_smoothing", values([("skin_only", ParamValue::Toggle(false))]))),
            ("clarity", PluginRef::new("rveg.clarity", values([("amount", 100.0.into()), ("radius", 12.0.into())]))),
            ("clarity soften", PluginRef::new("rveg.clarity", values([("amount", (-80.0).into())]))),
            ("dehaze", PluginRef::new("rveg.dehaze", values([("amount", 90.0.into())]))),
            ("fog", PluginRef::new("rveg.dehaze", values([("amount", (-100.0).into()), ("haze", ParamValue::Color([0.7, 0.8, 0.95, 1.0]))]))),
        ];
        for (name, fx) in cases {
            p.video_tracks[0].events[0].fx = vec![fx];
            compare(&g, &p, s(1.0), Quality::FULL, TIGHT, name);
            compare(&g, &p, s(1.0), Quality::preview(0.5), TIGHT, &format!("{name}, ½ preview"));
        }
        for id in ["fxpreset.portrait_retouch", "fxpreset.landscape_pop", "fxpreset.low_light_cleanup", "fxpreset.misty_morning"] {
            let style = rveg_video::fx::FX_PRESETS.iter().find(|p| p.id == id).expect(id);
            p.video_tracks[0].events[0].fx = style.plugins();
            compare(&g, &p, s(1.0), Quality::FULL, TIGHT, id);
        }
    }

    #[test]
    fn artistic_effects_match_the_cpu() {
        let Some(g) = gpu() else { return };
        let mut p = project(96, 54);
        let ph = photo(&mut p);
        let ids: Vec<Id> = (0..2).map(|_| p.new_id()).collect();
        let mut track = VideoTrack::new(ids[0], "photo");
        track.add(VideoEvent::new(ids[1], ph, Time::ZERO, s(3.0)));
        p.video_tracks = vec![track];
        let choice = |id: &'static str, v: u32| (id, ParamValue::Choice(v));
        let cases: Vec<(&str, PluginRef)> = vec![
            ("oil paint", PluginRef::new("rveg.oil_paint", values([("size", 6.0.into()), ("canvas", 60.0.into())]))),
            ("oil paint, wide brush", PluginRef::new("rveg.oil_paint", values([("size", 18.0.into()), ("sharpness", 100.0.into())]))),
            ("watercolor", PluginRef::new("rveg.watercolor", values([("bleed", 8.0.into())]))),
            ("halftone", PluginRef::new("rveg.halftone", values([("size", 6.0.into())]))),
            ("halftone cmyk lines", PluginRef::new("rveg.halftone", values([choice("inks", 1), choice("shape", 1), ("size", 5.0.into()), ("angle", 20.0.into())]))),
            ("halftone color diamonds", PluginRef::new("rveg.halftone", values([choice("inks", 2), choice("shape", 2), ("softness", 60.0.into())]))),
            ("retro screen", PluginRef::new("rveg.retro_screen", values([("flicker", 60.0.into()), ("curvature", 80.0.into())]))),
            ("retro screen, shadow mask", PluginRef::new("rveg.retro_screen", values([choice("mask", 2), ("spacing", 6.0.into())]))),
            ("retro screen, slot mask", PluginRef::new("rveg.retro_screen", values([choice("mask", 3), ("spacing", 5.0.into()), ("mask_amount", 90.0.into())]))),
            ("pixel art", PluginRef::new("rveg.pixel_art", values([("size", 3.0.into())]))),
            ("pixel art, retro palette", PluginRef::new("rveg.pixel_art", values([choice("palette", 5), ("size", 2.0.into())]))),
            ("pixel art, noise", PluginRef::new("rveg.pixel_art", values([choice("palette", 1), choice("dither", 2), ("size", 1.0.into())]))),
            ("threshold", PluginRef::new("rveg.threshold", values([("level", 40.0.into()), ("dark", ParamValue::Color([0.1, 0.0, 0.3, 1.0]))]))),
            ("solarize", PluginRef::new("rveg.solarize", values([("threshold", 65.0.into())]))),
        ];
        for (name, fx) in cases {
            p.video_tracks[0].events[0].fx = vec![fx];
            compare(&g, &p, s(1.0), Quality::FULL, TIGHT, name);
            compare(&g, &p, s(1.0), Quality::preview(0.5), TIGHT, &format!("{name}, ½ preview"));
        }
        for id in ["fxpreset.retro_arcade", "fxpreset.comic_print", "fxpreset.old_master", "fxpreset.security_monitor"] {
            let style = rveg_video::fx::FX_PRESETS.iter().find(|p| p.id == id).expect(id);
            p.video_tracks[0].events[0].fx = style.plugins();
            compare(&g, &p, s(1.0), Quality::FULL, TIGHT, id);
        }
    }

    #[test]
    fn transform_effects_match_the_cpu() {
        let Some(g) = gpu() else { return };
        let mut p = project(96, 54);
        let (ph, ck) = (photo(&mut p), clock(&mut p));
        let ids: Vec<Id> = (0..2).map(|_| p.new_id()).collect();
        let mut track = VideoTrack::new(ids[0], "photo");
        track.add(VideoEvent::new(ids[1], ph, Time::ZERO, s(3.0)));
        p.video_tracks = vec![track];
        let choice = |id: &'static str, v: u32| (id, ParamValue::Choice(v));
        let cases: Vec<(&str, PluginRef)> = vec![
            ("3d transform", PluginRef::new("rveg.transform_3d", values([("tilt", 35.0.into()), ("swivel", (-25.0).into()), ("rotation", 12.0.into()), ("scale", 80.0.into())]))),
            ("3d transform, small and far", PluginRef::new("rveg.transform_3d", values([("swivel", 60.0.into()), ("scale", 40.0.into()), ("perspective", 100.0.into()), ("position_x", 20.0.into())]))),
            ("3d transform, back hidden", PluginRef::new("rveg.transform_3d", values([("swivel", 150.0.into()), ("back", false.into())]))),
            ("3d transform, back shown", PluginRef::new("rveg.transform_3d", values([("swivel", 150.0.into()), ("tilt", 20.0.into())]))),
            ("3d transform, floating", PluginRef::new("rveg.transform_3d", values([choice("motion", 3), ("motion_amount", 40.0.into()), ("position_y", (-10.0).into())]))),
            ("corner pin", PluginRef::new("rveg.corner_pin", values([("top_left_x", (-35.0).into()), ("top_right_y", (-30.0).into()), ("bottom_right_x", 70.0.into())]))),
            ("video wall", PluginRef::new("rveg.video_wall", values([("columns", 3.0.into()), ("radius", 20.0.into()), choice("mirror", 3)]))),
            ("video wall, whole pictures", PluginRef::new("rveg.video_wall", values([("columns", 3.0.into()), ("rows", 1.0.into()), choice("fit", 1), ("gap", 2.0.into())]))),
            ("video wall 4 × 4", PluginRef::new("rveg.video_wall", values([("columns", 4.0.into()), ("rows", 4.0.into()), ("gap", 1.0.into()), ("gap_color", ParamValue::Color([0.9, 0.2, 0.1, 0.5]))]))),
            ("split screen", PluginRef::new("rveg.video_wall", values([("rows", 1.0.into()), ("gap", 0.0.into())]))),
            ("tiles", PluginRef::new("rveg.tile", values([("size", 30.0.into()), ("offset_x", 20.0.into()), ("scroll_y", 37.0.into())]))),
            ("tiles, mirrored", PluginRef::new("rveg.tile", values([("size", 45.0.into()), ("mirror", true.into()), ("scroll_x", (-60.0).into())]))),
            ("little planet", PluginRef::new("rveg.little_planet", values([("rotation", 30.0.into())]))),
            ("tunnel", PluginRef::new("rveg.little_planet", values([choice("mode", 1), ("seamless", false.into()), ("spin", 45.0.into()), ("center_x", 10.0.into()), ("zoom", 150.0.into())]))),
            ("magnifier", PluginRef::new("rveg.magnifier", values([("center_x", 15.0.into()), ("center_y", (-10.0).into()), ("size", 30.0.into())]))),
            ("magnifier, square", PluginRef::new("rveg.magnifier", values([choice("shape", 1), ("zoom", 400.0.into()), ("border", 0.0.into()), ("shadow", 90.0.into())]))),
            ("flip", PluginRef::new("rveg.flip_picture", values([("vertical", true.into())]))),
        ];
        for (name, fx) in cases {
            p.video_tracks[0].events[0].fx = vec![fx];
            compare(&g, &p, s(1.0), Quality::FULL, TIGHT, name);
            compare(&g, &p, s(1.0), Quality::preview(0.5), TIGHT, &format!("{name}, ½ preview"));
        }
        for id in ["fxpreset.photo_card", "fxpreset.tv_wall", "fxpreset.dream_planet", "fxpreset.lying_flat"] {
            let style = rveg_video::fx::FX_PRESETS.iter().find(|p| p.id == id).expect(id);
            p.video_tracks[0].events[0].fx = style.plugins();
            compare(&g, &p, s(1.0), Quality::FULL, TIGHT, id);
        }
        // Each screen a moment later, on a clock that moves: the instants the engine plans.
        p.video_tracks[0].events[0].media = ck;
        for (name, fx) in [
            ("delayed wall", PluginRef::new("rveg.video_wall", values([("columns", 3.0.into()), ("delay", 0.2.into())]))),
            ("comic strip", rveg_video::fx::FX_PRESETS.iter().find(|p| p.id == "fxpreset.comic_strip").unwrap().plugins()[1].clone()),
        ] {
            p.video_tracks[0].events[0].fx = vec![fx];
            compare(&g, &p, s(1.5), Quality::FULL, TIGHT, name);
            compare(&g, &p, s(0.1), Quality::preview(0.5), TIGHT, &format!("{name}, at the start, ½ preview"));
        }
        let mixed = PluginRef::new("rveg.video_wall", values([("columns", 2.0.into()), ("delay", 0.3.into()), ("mix", 60.0.into())]));
        p.video_tracks[0].events[0].fx = vec![mixed];
        compare(&g, &p, s(1.5), Quality::FULL, TIGHT, "delayed wall, mixed");
    }

    #[test]
    fn generate_effects_match_the_cpu() {
        let Some(g) = gpu() else { return };
        let mut p = project(96, 54);
        let ph = photo(&mut p);
        let ids: Vec<Id> = (0..2).map(|_| p.new_id()).collect();
        let mut track = VideoTrack::new(ids[0], "photo");
        track.add(VideoEvent::new(ids[1], ph, Time::ZERO, s(3.0)));
        p.video_tracks = vec![track];
        let choice = |id: &'static str, v: u32| (id, ParamValue::Choice(v));
        let color = |id: &'static str, c: [f32; 4]| (id, ParamValue::Color(c));
        // A cut-out picture, for drawing inside it or under it.
        let key = || PluginRef::new("rveg.luma_key", values([("amount", 0.45.into())]));
        let cases: Vec<(&str, Vec<PluginRef>)> = vec![
            ("gradient", vec![PluginRef::new("rveg.gradient", values([]))]),
            ("gradient, radial, mirrored", vec![PluginRef::new("rveg.gradient", values([choice("shape", 1), ("start_y", 0.0.into()), ("end_x", 20.0.into()), ("end_y", 10.0.into()), ("colors", 3.0.into()), choice("repeat", 2)]))]),
            ("gradient, angular", vec![PluginRef::new("rveg.gradient", values([choice("shape", 2), ("start_x", 7.0.into()), ("start_y", 3.0.into()), ("colors", 4.0.into())]))]),
            ("gradient, diamond, repeated", vec![PluginRef::new("rveg.gradient", values([choice("shape", 3), ("start_y", 0.0.into()), ("end_x", 13.0.into()), ("end_y", 9.0.into()), choice("repeat", 1)]))]),
            ("gradient, four corners over", vec![PluginRef::new("rveg.gradient", values([choice("shape", 4), color("color_4", [0.2, 0.9, 0.3, 0.0]), choice("draw", 1)]))]),
            ("gradient, soft light", vec![PluginRef::new("rveg.gradient", values([("start_x", (-50.0).into()), ("end_x", 50.0.into()), ("end_y", (-50.0).into()), choice("draw", 8)]))]),
            ("gradient inside", vec![key(), PluginRef::new("rveg.gradient", values([choice("draw", 3)]))]),
            ("gradient under", vec![key(), PluginRef::new("rveg.gradient", values([choice("draw", 2), choice("shape", 1)]))]),
            ("fractal noise", vec![PluginRef::new("rveg.fractal_noise", values([]))]),
            ("fractal noise, turbulent, screen", vec![PluginRef::new("rveg.fractal_noise", values([choice("kind", 1), ("scroll_x", 40.0.into()), ("size", 60.0.into()), color("color_2", [1.0, 0.6, 0.2, 0.8]), choice("draw", 5)]))]),
            ("fractal noise, ridged", vec![PluginRef::new("rveg.fractal_noise", values([choice("kind", 2), ("complexity", 8.0.into()), ("contrast", 180.0.into())]))]),
            ("fractal noise, marble, multiply", vec![PluginRef::new("rveg.fractal_noise", values([choice("kind", 3), ("brightness", 20.0.into()), ("speed", (-120.0).into()), choice("draw", 6)]))]),
            ("turbulent displace", vec![PluginRef::new("rveg.turbulent_displace", values([]))]),
            ("turbulent displace, fine", vec![PluginRef::new("rveg.turbulent_displace", values([("amount", 60.0.into()), ("size", 40.0.into()), ("complexity", 4.0.into()), ("scroll_y", (-50.0).into())]))]),
            ("grid, turned", vec![PluginRef::new("rveg.grid", values([("size", 13.0.into()), ("thickness", 1.5.into()), ("rotation", 20.0.into()), ("scroll_x", 30.0.into())]))]),
            ("grid, dots", vec![PluginRef::new("rveg.grid", values([choice("pattern", 1), ("size", 11.0.into()), ("thickness", 5.0.into()), ("center_x", 7.0.into())]))]),
            ("grid, checkerboard", vec![PluginRef::new("rveg.grid", values([choice("pattern", 2), ("size", 9.5.into()), ("rotation", 10.0.into()), color("background", [0.1, 0.1, 0.2, 1.0])]))]),
            ("grid, graph paper", vec![PluginRef::new("rveg.grid", values([choice("pattern", 3), ("size", 4.5.into()), ("thickness", 0.7.into()), choice("draw", 7)]))]),
            ("cells, bubbles", vec![PluginRef::new("rveg.cells", values([("size", 23.0.into())]))]),
            ("cells, crystals", vec![PluginRef::new("rveg.cells", values([choice("style", 1), ("size", 17.0.into()), ("randomness", 100.0.into()), ("contrast", 400.0.into()), ("brightness", 100.0.into())]))]),
            ("cells, outlines", vec![PluginRef::new("rveg.cells", values([choice("style", 2), ("size", 19.0.into()), ("thickness", 2.0.into()), choice("draw", 1), color("color_1", [0.0, 0.0, 0.0, 0.0])]))]),
            ("cells, mosaic", vec![PluginRef::new("rveg.cells", values([choice("style", 3), ("size", 14.0.into()), ("speed", 200.0.into())]))]),
            ("sunburst", vec![PluginRef::new("rveg.sunburst", values([]))]),
            ("sunburst, twisted and soft", vec![PluginRef::new("rveg.sunburst", values([("rays", 9.0.into()), ("twist", 200.0.into()), ("softness", 70.0.into()), ("width", 30.0.into()), ("center_x", (-20.0).into()), choice("draw", 4)]))]),
            ("fill", vec![key(), PluginRef::new("rveg.fill", values([]))]),
        ];
        for (name, chain) in cases {
            p.video_tracks[0].events[0].fx = chain;
            compare(&g, &p, s(1.0), Quality::FULL, TIGHT, name);
            compare(&g, &p, s(1.0), Quality::preview(0.5), TIGHT, &format!("{name}, ½ preview"));
        }
    }

    #[test]
    fn animations_match_the_cpu() {
        let Some(g) = gpu() else { return };
        let mut p = project(96, 54);
        let ph = photo(&mut p);
        let ids: Vec<Id> = (0..2).map(|_| p.new_id()).collect();
        let mut track = VideoTrack::new(ids[0], "photo");
        // A clip of 3 s, placed smaller by its Pan/Crop: the animations move the framed picture.
        let rect = CropRect::full(192, 108).zoom(0.8);
        track.add(VideoEvent::new(ids[1], ph, Time::ZERO, s(3.0)).with_pan_crop(PanCrop::new(Envelope::constant(rect))));
        p.video_tracks = vec![track];
        let choice = |id: &'static str, v: u32| (id, ParamValue::Choice(v));
        let anim = |id: &str, v| PluginRef::new(id, v);
        // The instant, the animations.
        let cases: Vec<(&str, f64, Vec<PluginRef>)> = vec![
            ("slide in from the left, blurred", 0.15, vec![anim("rveg.anim_in", values([]))]),
            ("slide in from the bottom, sharp, overshoot", 0.3, vec![anim("rveg.anim_in", values([choice("side", 3), choice("easing", 3), ("motion_blur", 0.0.into())]))]),
            ("zoom in, faded", 0.2, vec![anim("rveg.anim_in", values([choice("kind", 2), ("fade", ParamValue::Toggle(true))]))]),
            ("spin in, elastic", 0.25, vec![anim("rveg.anim_in", values([choice("kind", 3), choice("easing", 5), ("duration", 1.0.into())]))]),
            ("swing in from the top", 0.2, vec![anim("rveg.anim_in", values([choice("kind", 4), choice("side", 2)]))]),
            ("flip in", 0.2, vec![anim("rveg.anim_in", values([choice("kind", 5), choice("side", 1), ("strength", 150.0.into())]))]),
            ("stretch in", 0.1, vec![anim("rveg.anim_in", values([choice("kind", 6), choice("side", 2), choice("easing", 4)]))]),
            ("wipe in", 0.2, vec![anim("rveg.anim_in", values([choice("kind", 7), choice("side", 1)]))]),
            ("blur in", 0.2, vec![anim("rveg.anim_in", values([choice("kind", 8), ("fade", ParamValue::Toggle(true))]))]),
            ("fade out", 2.8, vec![anim("rveg.anim_out", values([choice("kind", 0)]))]),
            ("slide out to the top", 2.75, vec![anim("rveg.anim_out", values([choice("side", 2), choice("easing", 1)]))]),
            ("pulse", 0.6, vec![anim("rveg.anim_loop", values([]))]),
            ("shake", 1.3, vec![anim("rveg.anim_loop", values([choice("kind", 4), ("cycle", 0.5.into()), ("strength", 300.0.into())]))]),
            ("pendulum", 0.4, vec![anim("rveg.anim_loop", values([choice("kind", 5), ("strength", 200.0.into())]))]),
            ("spin", 0.9, vec![anim("rveg.anim_loop", values([choice("kind", 6), ("cycle", 2.0.into())]))]),
            ("sway in 3D", 0.5, vec![anim("rveg.anim_loop", values([choice("kind", 8)]))]),
            ("loop, entrance and exit together", 0.2, vec![anim("rveg.anim_loop", values([choice("kind", 3)])), anim("rveg.anim_out", values([("duration", 2.95.into())])), anim("rveg.anim_in", values([choice("kind", 2)]))]),
        ];
        for (name, t, chain) in cases {
            p.video_tracks[0].events[0].fx = chain;
            compare(&g, &p, s(t), Quality::FULL, TIGHT, name);
            compare(&g, &p, s(t), Quality::preview(0.5), TIGHT, &format!("{name}, ½ preview"));
        }
    }

    /// Titles: plain, outlined, hollow, glowing, with a soft or hard shadow, on a rounded
    /// background, turned, under the picture, filled by a gradient, on a clip and on a clip of
    /// their own, on several lines and with characters from another font.
    #[test]
    fn titles_match_the_cpu() {
        let Some(g) = gpu() else { return };
        if rveg_video::font::family("Arial").is_none() {
            return;
        }
        let mut p = project(96, 54);
        let ph = photo(&mut p);
        let ids: Vec<Id> = (0..2).map(|_| p.new_id()).collect();
        let mut track = VideoTrack::new(ids[0], "photo");
        track.add(VideoEvent::new(ids[1], ph, Time::ZERO, s(3.0)));
        p.video_tracks = vec![track];
        let text = |t: &str| ("text", ParamValue::Text(t.into()));
        let arial = ("font", ParamValue::Text("Arial".into()));
        let color = |id: &'static str, c: [f32; 4]| (id, ParamValue::Color(c));
        let title = |v| PluginRef::new("rveg.title", v);
        let cases: Vec<(&str, Vec<PluginRef>)> = vec![
            ("plain", vec![title(values([text("Hello"), arial.clone(), ("size", 30.0.into())]))]),
            ("outlined, bold, two lines, left", vec![title(values([text("Two\nlines"), arial.clone(), ("weight", ParamValue::Choice(6)), ("outline", 12.0.into()), ("align", ParamValue::Choice(0)), ("size", 22.0.into())]))]),
            ("hollow and turned", vec![title(values([text("O"), arial.clone(), ("size", 50.0.into()), color("color", [1.0, 1.0, 1.0, 0.0]), ("outline", 6.0.into()), color("outline_color", [1.0, 0.8, 0.2, 1.0]), ("angle", 25.0.into())]))]),
            ("glowing", vec![title(values([text("Neon"), arial.clone(), ("size", 28.0.into()), ("glow", 90.0.into()), ("glow_size", 30.0.into())]))]),
            ("soft shadow", vec![title(values([text("Shadow"), arial.clone(), ("size", 24.0.into()), ("shadow", 80.0.into()), ("shadow_softness", 15.0.into()), ("shadow_distance", 10.0.into())]))]),
            ("hard shadow, tracked, off center", vec![title(values([text("Hard"), arial.clone(), ("size", 26.0.into()), ("shadow", 100.0.into()), ("shadow_softness", 0.0.into()), ("tracking", 20.0.into()), ("center_x", 18.0.into()), ("center_y", (-12.0).into())]))]),
            ("on a rounded background, turned", vec![title(values([text("Box"), arial.clone(), ("size", 20.0.into()), color("box", [0.1, 0.3, 0.9, 0.8]), ("angle", (-12.0).into()), ("shadow", 60.0.into())]))]),
            ("under the picture", vec![title(values([text("Under"), arial.clone(), ("size", 30.0.into()), ("draw", ParamValue::Choice(2))]))]),
            ("another font for a character", vec![title(values([text("A漢Ж"), arial.clone(), ("size", 30.0.into())]))]),
            ("italic, filled by a gradient", vec![
                title(values([text("Gold"), arial.clone(), ("italic", ParamValue::Toggle(true)), ("size", 34.0.into())])),
                PluginRef::new("rveg.gradient", values([("draw", ParamValue::Choice(3))])),
            ]),
            ("half off the frame", vec![title(values([text("Edge"), arial.clone(), ("size", 40.0.into()), ("center_x", 48.0.into()), ("outline", 8.0.into()), ("shadow", 70.0.into())]))]),
            // Animated (the clip is 3 s long, compared at 1 s).
            ("typed, with its cursor", vec![title(values([text("Typing"), arial.clone(), ("size", 26.0.into()), ("anim_in", ParamValue::Choice(1)), ("in_duration", 2.0.into()), ("cursor", ParamValue::Toggle(true))]))]),
            ("letters popping, outlined, with a shadow", vec![title(values([text("Pop!"), arial.clone(), ("size", 30.0.into()), ("anim_in", ParamValue::Choice(5)), ("in_duration", 2.0.into()), ("outline", 8.0.into()), ("shadow", 70.0.into())]))]),
            ("words rising from the center, lit, glowing", vec![title(values([text("one two three"), arial.clone(), ("size", 14.0.into()), ("anim_in", ParamValue::Choice(3)), ("anim_by", ParamValue::Choice(1)), ("anim_order", ParamValue::Choice(2)), ("in_duration", 2.0.into()), ("highlight", ParamValue::Choice(1)), ("glow", 50.0.into())]))]),
            ("spinning out", vec![title(values([text("Spin"), arial.clone(), ("size", 30.0.into()), ("anim_out", ParamValue::Choice(7)), ("out_duration", 2.5.into())]))]),
            ("scrambled, the highlight sweeping", vec![title(values([text("DECODE"), arial.clone(), ("size", 24.0.into()), ("anim_in", ParamValue::Choice(9)), ("in_duration", 2.0.into()), ("highlight", ParamValue::Choice(3))]))]),
            ("lines slammed in, at random", vec![title(values([text("Two\nlines"), arial.clone(), ("size", 20.0.into()), ("anim_in", ParamValue::Choice(6)), ("anim_by", ParamValue::Choice(2)), ("anim_order", ParamValue::Choice(4)), ("in_duration", 2.0.into()), ("box", ParamValue::Color([0.1, 0.1, 0.1, 0.7]))]))]),
            ("credits rolling", vec![title(values([text("Directed by\nSomeone\n\nMusic\nSomebody"), arial.clone(), ("size", 9.0.into()), ("roll", ParamValue::Choice(1)), ("shadow", 60.0.into())]))]),
            ("a wave, flickering", vec![
                title(values([text("Wave"), arial.clone(), ("size", 30.0.into()), ("letters_loop", ParamValue::Choice(1)), ("glow", 60.0.into())])),
                title(values([text("Neon"), arial.clone(), ("size", 20.0.into()), ("center_y", 30.0.into()), ("letters_loop", ParamValue::Choice(4)), ("loop_amount", 300.0.into())])),
            ]),
        ];
        for (name, chain) in cases {
            p.video_tracks[0].events[0].fx = chain;
            compare(&g, &p, s(1.0), Quality::FULL, TIGHT, name);
            compare(&g, &p, s(1.0), Quality::preview(0.5), TIGHT, &format!("{name}, ½ preview"));
        }
        // On a clip of its own: a transparent solid under the title, over the photo.
        let solid = p.add_media("title", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.solid", values([("color", ParamValue::Color([0.0; 4]))])), width: 96, height: 54 });
        let (tid, eid) = (p.new_id(), p.new_id());
        let mut top = VideoTrack::new(tid, "title");
        let mut e = VideoEvent::new(eid, solid, Time::ZERO, s(3.0));
        e.fx = vec![title(values([text("Own clip"), arial, ("size", 18.0.into()), ("outline", 10.0.into())]))];
        top.add(e);
        p.video_tracks[0].events[0].fx.clear();
        p.video_tracks.insert(0, top);
        compare(&g, &p, s(1.0), Quality::FULL, TIGHT, "a clip of its own");
    }

    /// The repairs: deflicker, dust and dead pixels, temporal noise reduction (still and along
    /// the optical flow, the camera panning) and the patch, on a clip whose effects before them
    /// change from frame to frame (a strobe, damaged film, grain).
    #[test]
    fn repairs_match_the_cpu() {
        let Some(g) = gpu() else { return };
        let mut p = project(96, 54);
        let ph = photo(&mut p);
        let ids: Vec<Id> = (0..2).map(|_| p.new_id()).collect();
        let mut track = VideoTrack::new(ids[0], "photo");
        // The camera pans to the right over 3 s.
        let pan = Envelope::from_keys([
            rveg_core::Keyframe::new(Time::ZERO, CropRect::full(192, 108).zoom(1.3).centered_at(80.0, 54.0), Curve::Linear),
            rveg_core::Keyframe::new(s(3.0), CropRect::full(192, 108).zoom(1.3).centered_at(112.0, 50.0), Curve::Linear),
        ]);
        track.add(VideoEvent::new(ids[1], ph, Time::ZERO, s(3.0)).with_pan_crop(PanCrop::new(pan)));
        p.video_tracks = vec![track];
        let fx = |id: &str, v| PluginRef::new(id, v);
        let strobe = fx("rveg.strobe_light", values([("period", 0.1.into()), ("duration", 40.0.into()), ("strength", 50.0.into()), ("chance", 50.0.into())]));
        let damage = fx("rveg.film_damage", values([]));
        let grain = fx("rveg.film_grain", values([("amount", 0.6.into())]));
        let toggle = |id: &'static str, v: bool| (id, ParamValue::Toggle(v));
        let patch = |v, kind: WindowKind| {
            let mut r = fx("rveg.patch", v);
            r.mask = vec![Window { shape: Envelope::constant(WindowShape { x: 0.15, y: -0.1, width: 0.35, height: 0.3, angle: 10.0, soft: 0.06, ..WindowShape::default() }), ..Window::new(kind) }];
            r
        };
        let cases: Vec<(&str, f64, Vec<PluginRef>)> = vec![
            ("deflicker by regions", 1.0, vec![strobe.clone(), fx("rveg.deflicker", values([]))]),
            ("deflicker of the whole picture, half strength", 1.5, vec![strobe.clone(), fx("rveg.deflicker", values([("area", ParamValue::Choice(1)), ("strength", 50.0.into()), ("frames", 7.0.into())]))]),
            ("deflicker at the start of the clip", 0.0, vec![strobe, fx("rveg.deflicker", values([("frames", 2.0.into())]))]),
            ("dust", 1.2, vec![damage.clone(), fx("rveg.dust", values([("sensitivity", 80.0.into())]))]),
            ("dust shown, dead pixels too", 1.2, vec![damage.clone(), fx("rveg.dust", values([("sensitivity", 80.0.into()), toggle("show", true)]))]),
            ("dust at the end of the clip", 2.98, vec![damage, fx("rveg.dust", values([toggle("pixels", false)]))]),
            ("temporal noise reduction, still", 1.0, vec![grain.clone(), fx("rveg.temporal_nr", values([toggle("follow", false)]))]),
            ("temporal noise reduction along the flow", 1.0, vec![grain.clone(), fx("rveg.temporal_nr", values([("frames", 3.0.into()), ("strength", 80.0.into())]))]),
            ("temporal noise reduction, masked and mixed", 1.4, vec![grain, PluginRef { mask: vec![Window::new(WindowKind::Ellipse)], ..fx("rveg.temporal_nr", values([("mix", 70.0.into())])) }]),
            ("patch from another part", 1.0, vec![patch(values([]), WindowKind::Ellipse)]),
            ("patch filled from the surroundings", 1.0, vec![patch(values([("mode", ParamValue::Choice(1))]), WindowKind::Rectangle)]),
            ("patch half matched, from below", 2.0, vec![patch(values([("source_x", 0.0.into()), ("source_y", 35.0.into()), ("match", 50.0.into())]), WindowKind::Ellipse)]),
        ];
        for (name, t, chain) in cases {
            p.video_tracks[0].events[0].fx = chain;
            compare(&g, &p, s(t), Quality::FULL, TIGHT, name);
            compare(&g, &p, s(t), Quality::preview(0.5), TIGHT, &format!("{name}, ½ preview"));
        }
        // They do repair: the deflicker changes the flashing picture, the patch the picture.
        let rt = Runtime::for_project(&p);
        let patched = run(plan_at(&p, &rt, s(1.0), Quality::FULL));
        p.video_tracks[0].events[0].fx.clear();
        let plain = run(plan_at(&p, &rt, s(1.0), Quality::FULL));
        assert!(diff(&patched, &plain).1 > 0.02, "the patch changed nothing");
    }

    /// What a Pan/Crop does besides placing the picture: a trail while it moves, bars filled with
    /// the blurred picture or a color, a frame that follows a subject.
    #[test]
    fn moving_frames_and_filled_bars_match_the_cpu() {
        use rveg_core::Keyframe;
        use rveg_core::window::Motion;
        use rveg_video::{Bars, Follow};
        let Some(g) = gpu() else { return };
        let mut p = project(96, 54);
        let ph = photo(&mut p);
        let ids: Vec<Id> = (0..2).map(|_| p.new_id()).collect();
        let full = CropRect::fit(192, 108, 16.0 / 9.0);
        let keys = |a: CropRect, b: CropRect| Envelope::ramp(Time::ZERO, a, s(0.4), b, Curve::Linear);
        let whip = PanCrop { motion_blur: 0.5, ..PanCrop::new(keys(full.zoom(2.0).centered_at(50.0, 40.0), full.zoom(1.5).centered_at(130.0, 60.0).rotated(20.0))) };
        let small = PanCrop { bars: Bars::BLUR, ..PanCrop::new(Envelope::constant(CropRect { height: 108.0, width: 192.0, ..full }.zoom(0.6).rotated(8.0))) };
        let narrow = PanCrop { bars: Bars::Color([0.2, 0.4, 0.1]), motion_blur: 1.0, ..PanCrop::new(keys(full.zoom(0.7), full.zoom(0.5).centered_at(150.0, 50.0))) };
        let mut follow = Follow { size: true, ..Follow::default() };
        follow.window.track = Some(Envelope::from_keys((0..10).map(|k| Keyframe::new(s(k as f64 / 10.0), Motion { x: 0.05 * k as f32, y: -0.02 * k as f32, scale: 1.0 + 0.03 * k as f32, angle: 0.0 }, Curve::Linear))));
        let carried = PanCrop { follow: Some(follow), motion_blur: 0.5, ..PanCrop::new(Envelope::constant(full.zoom(2.2))) };
        let cases = [
            ("a fast move leaves a trail", whip.clone()),
            ("mirrored", PanCrop { flip_h: true, ..whip }),
            ("blurred bars", small.clone()),
            ("bars barely blurred", PanCrop { bars: Bars::Blur { blur: 0.05, dim: 0.0 }, ..small }),
            ("colored bars, moving", narrow),
            ("following a subject", carried),
        ];
        let mut v = VideoTrack::new(ids[0], "V");
        v.add(VideoEvent::new(ids[1], ph, Time::ZERO, s(1.0)));
        p.video_tracks.push(v);
        for (name, pc) in cases {
            p.video_tracks[0].events[0].pan_crop = Some(pc);
            compare(&g, &p, s(0.2), Quality::FULL, TIGHT, name);
            compare(&g, &p, s(0.2), Quality::preview(0.5), TIGHT, &format!("{name}, ½ preview"));
        }
    }

    /// A detail wanders and leaves the frame, with a clip, the light of a flare, a loupe that grows
    /// and the window of a mask attached to it.
    #[test]
    fn what_goes_with_an_object_matches_the_cpu() {
        use rveg_core::attach::Attach;
        let Some(g) = gpu() else { return };
        let mut p = project(96, 54);
        let (ph, film) = (photo(&mut p), clock(&mut p));
        let ids: Vec<Id> = (0..5).map(|_| p.new_id()).collect();
        for (track, event, media) in [(ids[0], ids[1], ph), (ids[2], ids[3], film)] {
            let mut v = VideoTrack::new(track, "V");
            v.add(VideoEvent::new(event, media, Time::ZERO, s(2.0)));
            p.video_tracks.push(v);
        }
        let mut cross = rveg_engine::cross::Cross::new(ids[4], [0.1, 0.05], 0);
        let way: Vec<Option<Motion>> = (0..60).map(|k| k as f32).map(|t| Some(Motion { x: 0.1 + 0.03 * t, y: 0.05 - 0.004 * t, scale: 1.0 + 0.01 * t, angle: t })).collect();
        cross.learn(0, &way[..1], &way);
        p.media.iter_mut().find(|m| m.id == film).expect("its media").crosses.push(cross);
        let goes = Attach { size: true, rotation: true, ..Attach::new(film, ids[4], Motion { x: 0.1, y: 0.05, ..Motion::IDENTITY }) };
        let of = |plugin: &str| PluginRef { attach: [("center".to_owned(), goes.clone())].into(), ..PluginRef::new(plugin, Default::default()) };
        let window = Window { attach: Some(goes.clone()), ..Window::new(WindowKind::Ellipse) };
        let masked = PluginRef { mask: vec![window], ..PluginRef::new("rveg.pixelate", Default::default()) };
        let small = PanCrop::new(Envelope::constant(CropRect { width: 192.0 * 3.0, height: 108.0 * 3.0, ..CropRect::full(192, 108) }));
        let look = |p: &Project, name: &str| {
            for t in [0.0, 0.3, 0.6] {
                compare(&g, p, s(t), Quality::FULL, TIGHT, &format!("{name}, at {t}"));
                compare(&g, p, s(t), Quality::preview(0.5), TIGHT, &format!("{name}, at {t}, ½ preview"));
            }
        };
        p.video_tracks[0].events[0].pan_crop = Some(small.clone());
        p.video_tracks[0].events[0].attach = Some(goes.clone());
        look(&p, "a small picture");
        p.video_tracks[0].events[0].pan_crop = Some(PanCrop { motion_blur: 1.0, ..small });
        look(&p, "a small picture and its trail");
        p.video_tracks[0].events.clear();
        for (name, fx) in [("a flare", of("rveg.fx_lens_flare")), ("a loupe", of("rveg.magnifier")), ("a mask", masked)] {
            p.video_tracks[1].events[0].fx = vec![fx];
            look(&p, name);
        }
    }

    /// A picture laid on a surface that turns and comes closer: as it is, past its edges, much shrunk, with its own
    /// frame, with an outline made there first, and with the trail it leaves.
    #[test]
    fn what_is_laid_on_a_surface_matches_the_cpu() {
        use rveg_core::{Attach, Fill, Lay};
        use rveg_engine::cross::Cross;
        let Some(g) = gpu() else { return };
        let mut p = project(96, 54);
        let (ph, film) = (photo(&mut p), clock(&mut p));
        let ids: Vec<Id> = (0..5).map(|_| p.new_id()).collect();
        for (track, event, media) in [(ids[0], ids[1], ph), (ids[2], ids[3], film)] {
            let mut v = VideoTrack::new(track, "V");
            v.add(VideoEvent::new(event, media, Time::ZERO, s(2.0)));
            p.video_tracks.push(v);
        }
        let corners = |t: f32| [[-0.5 + 0.02 * t, -0.3], [0.3 + 0.01 * t, -0.2 - 0.004 * t], [0.28 + 0.012 * t, 0.25], [-0.45 + 0.01 * t, 0.35 + 0.003 * t]];
        let mut cross = Cross::on_surface(ids[4], &corners(0.0), 0).expect("a surface");
        let way: Vec<_> = (0..60).map(|k| Some(corners(k as f32))).collect();
        cross.learn_surface(0, &way[..1], &way);
        p.media.iter_mut().find(|m| m.id == film).expect("its media").crosses.push(cross);
        let goes = |fill: Fill, cut: bool| Some(Attach { lay: Some(Lay { fill, cut, ..Lay::default() }), ..Attach::new(film, ids[4], Motion::IDENTITY) });
        let look = |p: &Project, name: &str| {
            for t in [0.0, 0.3, 0.6] {
                compare(&g, p, s(t), Quality::FULL, TIGHT, &format!("{name}, at {t}"));
                compare(&g, p, s(t), Quality::preview(0.5), TIGHT, &format!("{name}, at {t}, ½ preview"));
            }
        };
        for (fill, cut, name) in [(Fill::Cover, true, "on a surface"), (Fill::Cover, false, "past its edges"), (Fill::Whole, true, "whole"), (Fill::Stretch, true, "stretched")] {
            p.video_tracks[0].events[0].attach = goes(fill, cut);
            look(&p, name);
        }
        let turned = PanCrop::new(Envelope::constant(CropRect::full(192, 108).zoom(1.4).rotated(12.0)));
        p.video_tracks[0].events[0].pan_crop = Some(PanCrop { flip_h: true, ..turned.clone() });
        look(&p, "its own frame");
        p.video_tracks[0].events[0].pan_crop = Some(PanCrop { bars: Bars::BLUR, ..PanCrop::new(Envelope::constant(CropRect::full(192, 108).zoom(0.5))) });
        look(&p, "its bars");
        p.video_tracks[0].events[0].pan_crop = Some(turned);
        p.video_tracks[0].events[0].fx = vec![PluginRef::new("rveg.stroke", Default::default())];
        look(&p, "its outline");
        p.video_tracks[0].events[0].fx.clear();
        // Round corners, edges that fade, then what passes in front of it and its light.
        p.video_tracks[0].events[0].pan_crop = None;
        let lay = |p: &mut Project, lay: Lay, round: f32| {
            p.video_tracks[0].events[0].attach = Some(Attach { lay: Some(lay), ..Attach::new(film, ids[4], Motion::IDENTITY) });
            p.media.iter_mut().flat_map(|m| &mut m.crosses).filter_map(|c| c.surface.as_mut()).for_each(|s| s.round = round);
        };
        lay(&mut p, Lay::default(), 0.4);
        look(&p, "its corners are round");
        lay(&mut p, Lay { soft: 0.2, ..Lay::default() }, 0.0);
        look(&p, "its edges fade");
        use rveg_core::outline::{Outline, SIDE};
        use rveg_engine::cutout::{Cutout, Seen, Shown};
        let seen = |k: i64| Outline::of(&(0..SIDE * SIDE).map(|i| ((i % SIDE) as f32 - 90.0 - 2.0 * k as f32).hypot((i / SIDE) as f32 - 120.0) - 40.0).collect::<Vec<_>>());
        let mut cutout = Cutout::new(p.new_id(), Shown::default(), 2, seen(0));
        cutout.extend(true, (1..20).map(seen));
        cutout.surface = Some(Seen { cross: ids[4], on: corners(0.0) });
        p.media.iter_mut().find(|m| m.id == film).expect("its media").cutouts.push(cutout);
        lay(&mut p, Lay { front: true, ..Lay::default() }, 0.0);
        look(&p, "behind what passes");
        lay(&mut p, Lay { light: 0.8, shine: 0.5, ..Lay::default() }, 0.0);
        look(&p, "in the light");
        lay(&mut p, Lay { front: true, light: 0.5, shine: 0.5, soft: 0.05, ..Lay::default() }, 0.5);
        look(&p, "all of it");
        p.video_tracks[1].muted = true;
        look(&p, "all of it, the film hidden");
        p.video_tracks[1].muted = false;
        p.settings.motion_blur = Some(rveg_engine::model::MotionBlur::new(1.0));
        let rt = Runtime::for_project(&p);
        for front in [true, false] {
            for i in [0, 9, 20] {
                let cpu = run(plan_frame(&p, &rt, i, Quality::FULL));
                let gpu = g.render(plan_frame(&p, &rt, i, Quality::FULL)).unwrap();
                let (mean, max) = diff(&cpu, &gpu);
                assert!(mean <= TIGHT.0 && max <= 2.0 * TIGHT.1, "its trail (behind what passes: {front}), picture {i}: {mean} {max}");
            }
            p.video_tracks[0].events[0].attach = goes(Fill::Cover, true);
        }
    }

    /// A picture put on the ground a camera walks over, until half of it is behind the camera; on a wall that goes away; and a
    /// title, drawn as large as it is seen.
    #[test]
    fn what_is_put_in_a_scene_matches_the_cpu() {
        use rveg_core::space::{Eye, Lens, Turn};
        use rveg_engine::filming::{self, Filming, Spotted, Stance};
        use rveg_video::camera::{Camera, Kind};
        use rveg_video::ground::{On, Under};
        let Some(g) = gpu() else { return };
        let mut p = project(96, 54);
        let (ph, film) = (photo(&mut p), clock(&mut p));
        let ids: Vec<Id> = (0..5).map(|_| p.new_id()).collect();
        for (track, event, media) in [(ids[0], ids[1], ph), (ids[2], ids[3], film)] {
            let mut v = VideoTrack::new(track, "V");
            v.add(VideoEvent::new(event, media, Time::ZERO, s(1.0)));
            p.video_tracks.push(v);
        }
        let rt = Runtime::for_project(&p);
        // Two meters in a second, looking a little down.
        let count = (rt.video(film).frame_rate().fps() + 2.0) as i64;
        let eye = |i: i64| Some((Eye { turn: Turn::around([0.25, 0.02, 0.0]), at: [0.0, -1.6, 2.0 * i as f64 / count as f64] }, Lens { focal: 0.8, bend: 0.0 }));
        let (ground, wall) = (Under { at: [0.0, 0.0, 3.0], out: [0.0, -1.0, 0.0], on: On::Level }, Under { at: [-1.2, -1.0, 4.0], out: [1.0, 0.0, 0.0], on: On::Wall });
        for (under, size, bend, name) in [(ground, 3.0, 0.0, "on the ground"), (wall, 2.5, 0.0, "on a wall"), (ground, 3.0, -0.2, "on the ground, with a wide lens"), (wall, 2.5, -0.2, "on a wall, with a wide lens")] {
            let mut p = p.clone();
            let eyes = (0..count).map(|i| eye(i).map(|(e, l)| (e, Lens { bend, ..l }))).collect();
            let camera = Camera { kind: Kind::Moves, eyes, zooms: false, spots: Vec::new(), off: 0.0 };
            p.media.iter_mut().find(|m| m.id == film).expect("its media").filmings.push(Filming::new(ids[4], 0, camera));
            let there = Spotted { media: film, filming: ids[4], picture: 0, under, stance: Stance::Flat, size };
            filming::put(&mut p, &rt, ids[1], &there, Time::ZERO).expect("put there");
            for t in [0.0, 0.3, 0.6, 0.9] {
                compare(&g, &p, s(t), Quality::FULL, TIGHT, &format!("{name}, at {t}"));
                compare(&g, &p, s(t), Quality::preview(0.5), TIGHT, &format!("{name}, at {t}, ½ preview"));
            }
        }
    }

    /// A green screen in its frame, a hand with a narrow gap between two fingers in front: what the screen left past its
    /// edges goes away, and the gap is seen by its color.
    #[test]
    fn what_is_laid_on_a_green_screen_matches_the_cpu() {
        use rveg_core::outline::{Figure, Outline, SIDE};
        use rveg_video::film::Film;
        use rveg_video::laid::{Laid, Place};
        let Some(g) = gpu() else { return };
        let (w, h) = (240u32, 136u32);
        let corners = [[50.0, 30.0], [190.0, 22.0], [200.0, 110.0], [44.0, 118.0]];
        let (on, seen) = (Warp::onto(&corners).expect("a surface"), corners.map(|[x, y]| [(x - 120.0) / 136.0, (y - 68.0) / 136.0]));
        let back = on.inverse().expect("a surface");
        let screen = Frame::from_fn(w, h, |x, y| {
            let p = [f64::from(x) + 0.5, f64::from(y) + 0.5];
            let inside = back.apply(p).is_some_and(|q| q.iter().all(|v| (0.0..=1.0).contains(v)));
            let hand = (100..150).contains(&x) && y > 60 && !(120..123).contains(&x);
            if hand { Rgba::rgb(0.8, 0.6, 0.5) } else if inside { Rgba::rgb(0.28, 0.7, 0.48) } else { Rgba::rgb(0.07, 0.07, 0.09) }
        });
        let film = rveg_video::fx::gaussian_blur(&screen, 0.8);
        let figure = Figure::of(&Outline::of(&(0..SIDE * SIDE).map(|i| {
            let p = [((i % SIDE) as f64 + 0.5) / SIDE as f64 * f64::from(w), ((i / SIDE) as f64 + 0.5) / SIDE as f64 * f64::from(h)];
            let inside = back.apply(p).is_some_and(|q| q.iter().all(|v| (0.0..=1.0).contains(v)));
            if inside && !((100.0..150.0).contains(&p[0]) && p[1] > 60.0) { 1.0 } else { -1.0 }
        }).collect::<Vec<_>>()), w as f32 / h as f32);
        let place = Place::new(&on, &Warp::placed([64.0, 36.0], [0.0; 2])).expect("a surface");
        for (round, front) in [(0.0, false), (0.0, true), (0.2, true)] {
            let laid = Laid { wide: 1.6, round, ..Laid::plain(vec![place], true) };
            let mut on = Film::new(&corners, &seen, (1.6, f64::from(round)), front.then(|| std::sync::Arc::new(figure.clone()))).expect("a surface");
            (on.hem, on.tones) = (1.0, [[0.29, 0.71, 0.49], [0.27, 0.69, 0.47]]);
            let node = || Node::Lay {
                input: Box::new(Node::Image(Frame::filled(64, 36, Rgba::rgb(0.9, 0.2, 0.1)))),
                laid: laid.clone(),
                film: Some((Box::new(on.clone()), Box::new(Node::Image(film.clone())))),
                width: w,
                height: h,
            };
            let (cpu, gpu) = (run(node()), g.render(node()).expect("rendered"));
            let (mean, max) = diff(&cpu, &gpu);
            assert!(mean <= TIGHT.0 && max <= TIGHT.1, "round {round}, behind what passes {front}: {mean} {max}");
            assert!(!front || cpu.get(121, 80).a > 0.5 && cpu.get(110, 80).a < 0.05, "{:?} {:?}", cpu.get(121, 80), cpu.get(110, 80));
        }
    }

    #[test]
    fn pan_crop_fades_transitions_and_stacking_match_the_cpu() {
        let Some(g) = gpu() else { return };
        let mut p = project(96, 54);
        let (ph, ck) = (photo(&mut p), clock(&mut p));
        let ids: Vec<Id> = (0..6).map(|_| p.new_id()).collect();
        let mut v1 = VideoTrack::new(ids[0], "V1");
        let rect = CropRect::fill(192, 108, 16.0 / 9.0).zoom(1.6).rotated(17.0).centered_at(80.0, 60.0);
        v1.add(VideoEvent::new(ids[1], ph, Time::ZERO, s(2.0)).with_pan_crop(PanCrop::new(Envelope::constant(rect))).with_fades(Fade::new(s(0.5), Curve::Smooth), Fade::NONE));
        v1.add(VideoEvent::new(ids[2], ck, s(1.0), s(2.0)));
        let mut v2 = VideoTrack::new(ids[3], "V2");
        v2.opacity = 0.6.into();
        v2.blend = BlendMode::Screen;
        v2.add(VideoEvent::new(ids[4], ck, Time::ZERO, s(3.0)).with_pan_crop(PanCrop::new(Envelope::constant(CropRect::full(160, 90).zoom(0.5)))));
        p.video_tracks.push(v2);
        p.video_tracks.push(v1);
        compare(&g, &p, s(0.25), Quality::FULL, TIGHT, "fade-in, rotated Pan/Crop, track in screen mode");
        // Mirrored: left to right (both tracks), and upside down too (the rotated one).
        let mut flipped = p.clone();
        for t in &mut flipped.video_tracks {
            for e in &mut t.events {
                if let Some(pc) = &mut e.pan_crop {
                    pc.flip_h = true;
                    pc.flip_v = pc.frame.value_at(Time::ZERO).rotation != 0.0;
                }
            }
        }
        compare(&g, &flipped, s(0.25), Quality::FULL, TIGHT, "Pan/Crop flipped, rotated and upside down");
        compare(&g, &flipped, s(0.25), Quality::preview(0.5), TIGHT, "Pan/Crop flipped, ½ preview");
        for (id, params) in [
            ("rveg.crossfade", values([])),
            ("rveg.dip_to_color", values([])),
            ("rveg.linear_wipe", values([("angle", 30.0.into())])),
            ("rveg.linear_wipe", values([("angle", (-150.0).into()), ("border", 2.0.into()), ("border_color", ParamValue::Color([0.2, 1.0, 0.4, 0.8]))])),
            ("rveg.iris", values([])),
            ("rveg.iris", values([("center_x", (-30.0).into()), ("center_y", 20.0.into()), ("border", 3.0.into()), ("reverse", ParamValue::Toggle(true))])),
            ("rveg.clock_wipe", values([])),
            ("rveg.clock_wipe", values([("center_x", 20.0.into()), ("border", 2.0.into()), ("feather", 0.0.into())])),
            ("rveg.push", values([])),
            ("rveg.slide", values([("direction", ParamValue::Choice(5)), ("motion", ParamValue::Choice(1))])),
            ("rveg.zoom", values([])),
            ("rveg.zoom", values([("center_x", 25.0.into()), ("center_y", (-10.0).into()), ("reverse", ParamValue::Toggle(true))])),
            ("rveg.additive_dissolve", values([])),
            ("rveg.blur_dissolve", values([("amount", 4.0.into())])),
            ("rveg.noise_dissolve", values([])),
            ("rveg.noise_dissolve", values([("grain", 0.0.into())])),
            ("rveg.flash", values([])),
            ("rveg.flash", values([("color", ParamValue::Color([1.0, 0.5, 0.1, 1.0]))])),
            ("rveg.barn_doors", values([("opening", ParamValue::Choice(1))])),
            ("rveg.barn_doors", values([("border", 1.5.into()), ("reverse", ParamValue::Toggle(true))])),
            ("rveg.shape_iris", values([("shape", ParamValue::Choice(1))])),
            ("rveg.shape_iris", values([("shape", ParamValue::Choice(1)), ("center_x", 15.0.into()), ("border", 2.0.into())])),
            ("rveg.shape_iris", values([("shape", ParamValue::Choice(2))])),
            ("rveg.shape_iris", values([("shape", ParamValue::Choice(0)), ("center_y", (-20.0).into()), ("border", 2.0.into())])),
            ("rveg.shape_iris", values([("shape", ParamValue::Choice(2)), ("center_x", (-10.0).into()), ("border", 2.0.into())])),
            ("rveg.blinds", values([("orientation", ParamValue::Choice(1)), ("count", 7.0.into())])),
            ("rveg.blinds", values([("count", 5.0.into()), ("border", 1.0.into())])),
            ("rveg.checkerboard", values([])),
            ("rveg.checkerboard", values([("border", 1.0.into()), ("reverse", ParamValue::Toggle(true))])),
            ("rveg.luma_wipe", values([])),
            ("rveg.luma_wipe", values([("order", ParamValue::Choice(1))])),
            ("rveg.slide", values([("direction", ParamValue::Choice(3))])),
            ("rveg.slide", values([("motion", ParamValue::Choice(1))])),
            ("rveg.slide", values([("direction", ParamValue::Choice(6)), ("blur", 1.0.into())])),
            ("rveg.push", values([("direction", ParamValue::Choice(2)), ("blur", 0.0.into())])),
            ("rveg.whip_pan", values([])),
            ("rveg.whip_pan", values([("direction", ParamValue::Choice(3))])),
            ("rveg.spin", values([("turns", (-1.0).into())])),
            ("rveg.spin", values([("center_x", 20.0.into()), ("center_y", 10.0.into())])),
            ("rveg.glitch", values([])),
            ("rveg.glitch", values([("strength", 1.0.into())])),
            ("rveg.mosaic", values([])),
            ("rveg.ripple", values([])),
            ("rveg.ripple", values([("center_x", (-25.0).into()), ("center_y", 15.0.into())])),
            ("rveg.cube", values([])),
            ("rveg.cube", values([("direction", ParamValue::Choice(2))])),
            ("rveg.flip", values([])),
            ("rveg.flip", values([("direction", ParamValue::Choice(3))])),
            ("rveg.doors", values([])),
            ("rveg.doors", values([("opening", ParamValue::Choice(1)), ("reverse", ParamValue::Toggle(true))])),
            ("rveg.swap", values([])),
            // On a stage: the camera pulls back over a mirror floor, the faces glint.
            ("rveg.cube", values([("pull_back", 60.0.into()), ("reflection", 80.0.into()), ("gloss", 90.0.into())])),
            ("rveg.flip", values([("direction", ParamValue::Choice(2)), ("pull_back", 40.0.into()), ("reflection", 100.0.into()), ("gloss", 100.0.into())])),
            ("rveg.doors", values([("gloss", 100.0.into())])),
            ("rveg.swap", values([("pull_back", 50.0.into()), ("reflection", 70.0.into()), ("gloss", 60.0.into())])),
            ("rveg.page_curl", values([])),
            ("rveg.page_curl", values([("direction", ParamValue::Choice(0)), ("radius", 25.0.into())])),
            ("rveg.tile_flip", values([])),
            ("rveg.tile_flip", values([("order", ParamValue::Choice(0))])),
            ("rveg.tiles", values([])),
            ("rveg.tiles", values([("order", ParamValue::Choice(2))])),
            ("rveg.fx_light_leak", values([])),
            ("rveg.film_burn", values([])),
            ("rveg.light_sweep", values([])),
            ("rveg.clock_wipe", values([("blades", 4.0.into()), ("border", 1.5.into()), ("center_y", 15.0.into())])),
            ("rveg.dots", values([])),
            ("rveg.dots", values([("spread", 0.0.into()), ("size", 20.0.into()), ("border", 1.0.into()), ("center_x", (-30.0).into())])),
            ("rveg.kaleidoscope", values([])),
            ("rveg.kaleidoscope", values([("segments", 3.0.into()), ("spin", (-1.5).into()), ("center_x", 20.0.into())])),
            ("rveg.drip", values([])),
            ("rveg.drip", values([("columns", 7.0.into()), ("irregularity", 100.0.into()), ("variation", 5.0.into())])),
            ("rveg.color_phase", values([])),
            ("rveg.color_phase", values([("spread", 90.0.into()), ("order", ParamValue::Choice(1))])),
            ("rveg.lens_flare", values([])),
            ("rveg.lens_flare", values([("center_x", 30.0.into()), ("center_y", 10.0.into()), ("strength", 2.5.into())])),
            ("rveg.lens_flare", values([("travel", (-120.0).into()), ("look", "flare.widescreen".into()), ("burn", 30.0.into())])),
            ("rveg.light_rays", values([])),
            ("rveg.light_rays", values([("center_x", 40.0.into()), ("center_y", (-50.0).into()), ("length", 100.0.into()), ("strength", 3.0.into())])),
            ("rveg.strobe", values([])),
            ("rveg.bounce", values([])),
            ("rveg.stretch", values([])),
            ("rveg.quake", values([])),
            ("rveg.swirl", values([])),
            ("rveg.lens", values([("amount", (-0.8).into())])),
            ("rveg.rgb_split", values([])),
            ("rveg.ink", values([("border", 1.0.into())])),
            ("rveg.honeycomb", values([])),
            ("rveg.honeycomb", values([("order", ParamValue::Choice(1)), ("border", 1.0.into())])),
            ("rveg.liquid", values([])),
            ("rveg.wind", values([])),
            ("rveg.slices", values([])),
            ("rveg.slices", values([("orientation", ParamValue::Choice(1))])),
            ("rveg.star", values([])),
            ("rveg.heart", values([("border", 1.0.into())])),
            ("rveg.wave_wipe", values([("border", 1.0.into())])),
            ("rveg.smooth_cut", values([])),
            ("rveg.smooth_cut", values([("amount", 60.0.into())])),
        ] {
            p.video_tracks[1].events[1].transition = Some(PluginRef::new(id, params));
            // Before and after the cut (glitch, flash and pixelate change image at the middle).
            compare(&g, &p, s(1.4), Quality::FULL, TIGHT, id);
            compare(&g, &p, s(1.65), Quality::preview(0.5), TIGHT, &format!("{id} in preview ½"));
        }
        for mode in [BlendMode::SourceAlpha, BlendMode::Add, BlendMode::Multiply] {
            p.video_tracks[0].blend = mode;
            compare(&g, &p, s(1.7), Quality::preview(0.5), TIGHT, &format!("preview ½, mode {mode:?}"));
        }
        // Transitions from and to black, played by the fades (over the track below), and a
        // progress with points.
        for (fade_in, id) in [(true, "rveg.push"), (true, "rveg.iris"), (false, "rveg.zoom")] {
            let e = &mut p.video_tracks[1].events[if fade_in { 0 } else { 1 }];
            e.fade_out = Fade::new(s(0.5), Curve::Smooth);
            *e.fade_transition_mut(fade_in) = Some(PluginRef::new(id, values([])));
            compare(&g, &p, if fade_in { s(0.3) } else { s(2.8) }, Quality::FULL, TIGHT, &format!("{id} from or to black"));
        }
        p.video_tracks[1].events[1].transition_keys = vec![rveg_engine::ProgressKey::new(0.3, 0.6, Curve::Linear)];
        compare(&g, &p, s(1.45), Quality::FULL, TIGHT, "progress with a point");
        // Before / after and motion blur.
        let split = Quality { compare: Some(0.4), ..Quality::FULL };
        compare(&g, &p, s(0.7), split, TIGHT, "before / after");
        p.settings.motion_blur = Some(MotionBlur::new(0.5));
        let rt = Runtime::for_project(&p);
        let (cpu, gpu) = (run(plan_frame(&p, &rt, 20, Quality::FULL)), g.render(plan_frame(&p, &rt, 20, Quality::FULL)).unwrap());
        let (mean, max) = diff(&cpu, &gpu);
        assert!(mean <= TIGHT.0 && max <= TIGHT.1, "motion blur: {mean} {max}");
    }

    /// A timeline inside another is made on the card too, transparent where nothing is: moved, faded,
    /// with an effect, of another size, inside another one again.
    #[test]
    fn timelines_inside_timelines_match_the_cpu() {
        use rveg_engine::timelines;
        let Some(g) = gpu() else { return };
        let mut p = project(96, 54);
        let (ph, ck) = (photo(&mut p), clock(&mut p));
        let ids: Vec<Id> = (0..6).map(|_| p.new_id()).collect();
        let mut top = VideoTrack::new(ids[0], "Top");
        top.opacity = 0.8.into();
        top.blend = BlendMode::Screen;
        top.add(VideoEvent::new(ids[1], ck, s(0.5), s(3.0)).with_pan_crop(PanCrop::new(Envelope::constant(CropRect::full(160, 90).zoom(0.4).rotated(20.0)))));
        let mut under = VideoTrack::new(ids[2], "Under");
        under.add(VideoEvent::new(ids[3], ck, Time::ZERO, s(3.5)).with_pan_crop(PanCrop::new(Envelope::constant(CropRect::full(160, 90).zoom(0.6)))));
        let mut back = VideoTrack::new(ids[4], "Back");
        back.add(VideoEvent::new(ids[5], ph, Time::ZERO, s(4.0)));
        p.video_tracks.extend([top, under, back]);
        let made = timelines::nest(&mut p, &[ids[1], ids[3]], "Card").unwrap();
        for (t, q) in [(0.2, Quality::FULL), (1.3, Quality::FULL), (1.3, Quality::preview(0.5))] {
            compare(&g, &p, s(t), q, TIGHT, "a timeline over a photo");
        }
        let clip = rveg_engine::edit::video_event_mut(&mut p, made.clips[0]).unwrap();
        clip.pan_crop = Some(PanCrop::new(Envelope::constant(CropRect::full(96, 54).zoom(2.5).rotated(-10.0))));
        clip.fade_in = Fade::new(s(2.0), Curve::Smooth);
        clip.fx.push(PluginRef::new("rveg.gaussian_blur", values([("radius", 1.0.into())])));
        compare(&g, &p, s(1.2), Quality::FULL, TIGHT, "enlarged, turned, blurred and faded");
        // All of it inside another one, slowed down, with a motion blur of its own.
        let all: Vec<Id> = p.video_tracks.iter().flat_map(|t| &t.events).map(|e| e.id).collect();
        let made = timelines::nest(&mut p, &all, "Whole").unwrap();
        rveg_engine::edit::video_event_mut(&mut p, made.clips[0]).unwrap().playback_rate = 0.5;
        compare(&g, &p, s(2.4), Quality::FULL, TIGHT, "two timelines deep");
        p.settings.motion_blur = Some(MotionBlur::new(0.5));
        compare(&g, &p, s(2.4), Quality::FULL, TIGHT, "two timelines deep, motion blur");
        (p.settings.width, p.settings.height) = (54, 96);
        compare(&g, &p, s(2.4), Quality::FULL, TIGHT, "in a frame of another shape");
    }

    #[test]
    fn exports_of_another_size_and_shape_match_the_cpu() {
        use rveg_engine::order::{Framing, Order, Shape};
        let Some(g) = gpu() else { return };
        // 640 × 360: titles, transitions, a video wall… made at 1.5 times, and at less than half.
        let p = rveg_engine::demo::build();
        let rt = Runtime::for_project(&p);
        for (shape, framing, lines, t) in [(Shape::Project, Framing::Blur, 540, 1.0), (Shape::Tall, Framing::Blur, 270, 4.0), (Shape::Tall, Framing::Fill, 360, 6.5), (Shape::Square, Framing::Black, 150, 9.2)] {
            let order = Order { shape, framing, at: 0.3, ..Order::default() };
            let (cpu, gpu) = (run(order.glimpse(&p, &rt, s(t), lines)), g.render(order.glimpse(&p, &rt, s(t), lines)).unwrap());
            assert_eq!(cpu.size(), gpu.size());
            let (mean, max) = diff(&cpu, &gpu);
            assert!(mean <= 1e-3 && max <= 0.06, "{shape:?} {framing:?} {lines}: {mean} {max}");
        }
    }

    #[test]
    fn shared_and_large_sources_match_the_cpu() {
        let Some(g) = gpu() else { return };
        let mut p = project(160, 90);
        // 1600 × 900: 23 MB, sent in two chunks.
        let big = p.add_media("large", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.landscape", Default::default()), width: 1600, height: 900 });
        let ids: Vec<Id> = (0..4).map(|_| p.new_id()).collect();
        let mut v1 = VideoTrack::new(ids[0], "V1");
        v1.add(VideoEvent::new(ids[1], big, Time::ZERO, s(2.0)).with_fx(PluginRef::new("rveg.invert", values([("amount", 0.0.into())]))));
        let mut v2 = VideoTrack::new(ids[2], "V2");
        v2.opacity = 0.5.into();
        v2.add(VideoEvent::new(ids[3], big, Time::ZERO, s(2.0)).with_pan_crop(PanCrop::new(Envelope::constant(CropRect::full(1600, 900).zoom(2.0)))));
        p.video_tracks.push(v2);
        p.video_tracks.push(v1);
        p.settings.motion_blur = Some(MotionBlur::new(0.5));
        let rt = Runtime::for_project(&p);
        // Still image, two tracks: one instant, unless a shake moves it, a single source uploaded.
        let sources = |p: &Project| {
            let plan = plan_frame(p, &rt, 10, Quality::FULL);
            let (sources, frames) = Sources::find(&plan);
            (frames.len(), sources.order.len())
        };
        assert_eq!(sources(&p), (1, 2));
        p.video_tracks[0].events[0].fx.push(PluginRef::new("rveg.shake", values([])));
        assert_eq!(sources(&p), (1, 32));
        let (cpu, gpu) = (run(plan_frame(&p, &rt, 10, Quality::FULL)), g.render(plan_frame(&p, &rt, 10, Quality::FULL)).unwrap());
        let (mean, max) = diff(&cpu, &gpu);
        assert!(mean <= TIGHT.0 && max <= TIGHT.1, "shared source: {mean} {max}");
        // Without blur: the large source also goes through the CPU fallback (timecode).
        p.settings.motion_blur = None;
        p.video_tracks[0].events[0].fx.clear();
        p.video_tracks[1].events[0].fx.push(PluginRef::new("rveg.timecode", values([])));
        compare(&g, &p, s(0.5), Quality::FULL, TIGHT, "large source and CPU fallback");
    }

    #[test]
    fn every_builtin_effect_matches_the_cpu_and_unported_ones_fall_back() {
        let Some(g) = gpu() else { return };
        let mut p = project(80, 45);
        let ph = photo(&mut p);
        let (tid, eid) = (p.new_id(), p.new_id());
        let mut track = VideoTrack::new(tid, "V1");
        track.add(VideoEvent::new(eid, ph, Time::ZERO, s(2.0)));
        p.video_tracks.push(track);
        let cases = [
            ("rveg.brightness_contrast", values([("brightness", 0.1.into()), ("contrast", 0.3.into())])),
            ("rveg.color_corrector", values([("saturation", 1.4.into()), ("gamma", 1.3.into()), ("offset", 0.05.into())])),
            ("rveg.black_white", values([("amount", 0.7.into())])),
            ("rveg.sepia", values([])),
            ("rveg.invert", values([("amount", 0.4.into())])),
            ("rveg.gaussian_blur", values([("radius", 7.0.into())])),
            ("rveg.sharpen", values([("amount", 1.5.into()), ("radius", 3.0.into())])),
            ("rveg.glow", values([("threshold", 0.5.into())])),
            ("rveg.chroma_key", values([("key", [0.3, 0.5, 0.8, 1.0].into()), ("shrink", 2.5.into()), ("soften", 4.0.into()), ("spill", 1.0.into())])),
            ("rveg.chroma_key", values([("key", [0.2, 0.4, 0.25, 1.0].into()), ("shrink", (-1.5).into()), ("tolerance", 0.6.into())])),
            ("rveg.chroma_key", values([("key", [0.6, 0.3, 0.5, 1.0].into()), ("view", ParamValue::Choice(1))])),
            ("rveg.luma_key", values([("amount", 0.4.into())])),
            ("rveg.luma_key", values([("remove", ParamValue::Choice(1)), ("amount", 0.3.into()), ("softness", 0.3.into())])),
            ("rveg.crop", values([("left", 10.0.into()), ("bottom", 15.0.into()), ("radius", 30.0.into()), ("feather", 3.0.into())])),
            ("rveg.vignette", values([])),
            ("rveg.pixelate", values([("size", 6.0.into())])),
            ("rveg.shake", values([("rotation", 3.0.into())])),
            ("rveg.timecode", values([])),
            ("rveg.directional_blur", values([("angle", 30.0.into()), ("length", 12.0.into())])),
            ("rveg.radial_blur", values([("angle", 15.0.into()), ("center_x", 10.0.into())])),
            ("rveg.zoom_blur", values([("amount", 30.0.into()), ("center_y", (-10.0).into()), ("linear", false.into())])),
            ("rveg.lens_blur", values([("radius", 6.0.into()), ("shape", ParamValue::Choice(2)), ("highlights", 3.0.into())])),
            ("rveg.lens_blur", values([("radius", 20.0.into()), ("threshold", 0.5.into())])),
            ("rveg.tilt_shift", values([("radius", 10.0.into()), ("angle", 10.0.into()), ("band", 10.0.into())])),
            ("rveg.bloom", values([("threshold", 0.4.into()), ("radius", 10.0.into()), ("tint", [1.0, 0.6, 0.4, 1.0].into())])),
            ("rveg.fx_light_rays", values([("threshold", 0.4.into()), ("length", 50.0.into())])),
            ("rveg.fx_lens_flare", values([])),
            ("rveg.chromatic_aberration", values([("amount", 5.0.into())])),
            ("rveg.chromatic_aberration", values([("amount", 5.0.into()), ("mode", ParamValue::Choice(1)), ("angle", 30.0.into())])),
            ("rveg.lens_distortion", values([("amount", 70.0.into())])),
            ("rveg.lens_distortion", values([("amount", 50.0.into()), ("fill", false.into())])),
            ("rveg.lens_distortion", values([("amount", (-80.0).into())])),
            ("rveg.twirl", values([("angle", 200.0.into()), ("center_x", 10.0.into())])),
            ("rveg.bulge", values([("amount", 70.0.into())])),
            ("rveg.bulge", values([("amount", (-90.0).into()), ("radius", 80.0.into())])),
            ("rveg.wave", values([("amplitude", 4.0.into()), ("wavelength", 20.0.into()), ("angle", 30.0.into())])),
            ("rveg.wave", values([("shape", ParamValue::Choice(1)), ("amplitude", 4.0.into()), ("wavelength", 16.0.into())])),
            ("rveg.mirror", values([("angle", 60.0.into()), ("center_y", 10.0.into())])),
            ("rveg.fx_kaleidoscope", values([("segments", 7.0.into()), ("rotation", 20.0.into())])),
            ("rveg.film_grain", values([("amount", 0.6.into())])),
            ("rveg.film_grain", values([("color", true.into()), ("size", 4.0.into())])),
            ("rveg.film_damage", values([("scratches", 1.0.into()), ("dust", 1.0.into()), ("weave", 4.0.into())])),
            ("rveg.vhs", values([("noise", 1.0.into()), ("tracking", 1.0.into())])),
            ("rveg.fx_glitch", values([("amount", 1.0.into()), ("block", 15.0.into())])),
            ("rveg.posterize", values([("levels", 4.0.into())])),
            ("rveg.cartoon", values([])),
            ("rveg.find_edges", values([])),
            ("rveg.find_edges", values([("look", ParamValue::Choice(1))])),
            ("rveg.find_edges", values([("look", ParamValue::Choice(2)), ("width", 2.0.into())])),
        ];
        for (id, params) in cases {
            p.video_tracks[0].events[0].fx = vec![PluginRef::new(id, params)];
            compare(&g, &p, s(0.6), Quality::FULL, TIGHT, id);
            compare(&g, &p, s(0.6), Quality::preview(0.5), TIGHT, &format!("{id} at preview ½"));
        }
        // Framed effects, on a picture in picture: after Pan/Crop, below a crop done before it.
        let pip = CropRect { width: 192.0 * 1.8, height: 108.0 * 1.8, ..CropRect::full(192, 108) }.centered_at(80.0, 60.0);
        p.video_tracks[0].events[0].pan_crop = Some(PanCrop::new(Envelope::constant(pip)));
        let chains = [
            vec![PluginRef::new("rveg.drop_shadow", values([]))],
            vec![PluginRef::new("rveg.stroke", values([("width", 5.5.into()), ("softness", 3.0.into()), ("color", [1.0, 0.8, 0.2, 0.9].into())]))],
            vec![
                PluginRef::new("rveg.crop", values([("radius", 40.0.into())])),
                PluginRef::new("rveg.stroke", values([("width", 3.0.into())])),
                PluginRef::new("rveg.drop_shadow", values([("distance", 30.0.into()), ("angle", (-60.0).into()), ("softness", 10.0.into())])),
                PluginRef::new("rveg.sepia", values([])),
            ],
        ];
        for chain in chains {
            let what = chain.iter().map(|r| r.plugin.as_str()).collect::<Vec<_>>().join(" + ");
            p.video_tracks[0].events[0].fx = chain;
            compare(&g, &p, s(0.6), Quality::FULL, TIGHT, &what);
            compare(&g, &p, s(0.6), Quality::preview(0.5), TIGHT, &format!("{what} at preview ½"));
        }
        p.video_tracks[0].events[0].pan_crop = None;
        // Mixed with the picture they receive, on the GPU and on the processor (timecode).
        for id in ["rveg.glow", "rveg.shake", "rveg.timecode"] {
            p.video_tracks[0].events[0].fx = vec![PluginRef::new(id, values([("mix", 40.0.into())]))];
            compare(&g, &p, s(0.6), Quality::FULL, TIGHT, &format!("{id} mixed at 40 %"));
        }
        // Limited to the area of a mask: soft, rotated, inverted, polygon and gradient windows,
        // mixed, on an effect computed by the processor, on a picture in picture.
        let shape = |x: f32, y: f32, width: f32, height: f32, angle: f32, soft: f32| Envelope::constant(WindowShape { x, y, width, height, angle, soft, ..WindowShape::default() });
        let ellipse = Window { shape: shape(0.1, -0.05, 0.6, 0.45, 25.0, 0.1), ..Window::new(WindowKind::Ellipse) };
        let inverted = Window { invert: true, shape: shape(-0.2, 0.1, 0.5, 0.3, -10.0, 0.04), ..Window::new(WindowKind::Rectangle) };
        let polygon = Window { shape: shape(0.3, 0.1, 0.5, 0.6, 15.0, 0.05), ..Window::new(WindowKind::Polygon) };
        let gradient = Window::new(WindowKind::Gradient);
        let masks = [
            ("rveg.gaussian_blur", 100.0, vec![ellipse.clone()]),
            ("rveg.pixelate", 100.0, vec![inverted.clone(), polygon.clone()]),
            ("rveg.sepia", 60.0, vec![gradient, Window { enabled: false, ..ellipse.clone() }]),
            ("rveg.timecode", 100.0, vec![polygon.clone()]),
            ("rveg.black_white", 100.0, vec![polygon.clone(), Window { join: Join::Subtract, ..ellipse.clone() }]),
        ];
        for (id, mix, mask) in masks {
            p.video_tracks[0].events[0].fx = vec![PluginRef { mask, ..PluginRef::new(id, values([("mix", mix.into())])) }];
            compare(&g, &p, s(0.6), Quality::FULL, TIGHT, &format!("{id} masked"));
            compare(&g, &p, s(0.6), Quality::preview(0.5), TIGHT, &format!("{id} masked at preview ½"));
        }
        // The mask that cuts out: curves, a grown edge, joined windows, its edge settled on what is
        // there, what is outside kept a little, its matte, mixed, over the track beneath.
        let heart = READY_SHAPES.iter().find(|s| s.id == "heart").unwrap();
        let curved = Window { shape: Envelope::constant(WindowShape { grow: 0.03, ..shape(-0.1, 0.05, 0.7, 0.6, 12.0, 0.03).value_at(Time::ZERO) }), ..Window::ready(heart, 0.6) };
        let band = Window { join: Join::Intersect, ..Window::new(WindowKind::Rectangle) };
        for (name, values, mask) in [
            ("a heart", values([]), vec![curved.clone()]),
            ("a heart within a band, half outside", values([("outside", 45.0.into())]), vec![curved.clone(), band]),
            ("without an ellipse, smart edge", values([("edge", 12.0.into())]), vec![Window { join: Join::Subtract, ..ellipse.clone() }]),
            ("wide smart edge, matte", values([("edge", 60.0.into()), ("view", ParamValue::Choice(1))]), vec![curved.clone()]),
            ("mixed", values([("edge", 20.0.into()), ("mix", 35.0.into())]), vec![curved]),
        ] {
            p.video_tracks[0].events[0].fx = vec![PluginRef { mask, ..PluginRef::new("rveg.mask", values) }];
            compare(&g, &p, s(0.6), Quality::FULL, TIGHT, &format!("mask: {name}"));
            compare(&g, &p, s(0.6), Quality::preview(0.5), TIGHT, &format!("mask: {name}, at preview ½"));
        }
        // Drawn on a surface, in perspective: seen from the side, and so close that some of it is behind the eye.
        for (seen, warp) in [("from the side", [0.9, 0.1, 0.05, -0.1, 1.1, -0.02, 0.5, 0.15, 1.0]), ("close", [0.9, 0.0, 0.2, -0.1, 1.1, 0.0, 1.9, 0.3, 1.0])] {
            let on = |w: &Window| Window { warp: Some(Warp(warp)), ..w.clone() };
            for (id, mask) in [
                ("rveg.mask", vec![on(&polygon), on(&Window { join: Join::Subtract, ..ellipse.clone() })]),
                ("rveg.invert", vec![on(&ellipse), Window { join: Join::Add, ..polygon.clone() }]),
                ("rveg.pixelate", vec![on(&inverted)]),
                ("rveg.sepia", vec![on(&Window::new(WindowKind::Gradient))]),
            ] {
                p.video_tracks[0].events[0].fx = vec![PluginRef { mask, ..PluginRef::new(id, values([])) }];
                compare(&g, &p, s(0.6), Quality::FULL, TIGHT, &format!("{id} on a surface {seen}"));
                compare(&g, &p, s(0.6), Quality::preview(0.5), TIGHT, &format!("{id} on a surface {seen}, at preview ½"));
            }
        }
        // Around an object that was cut out, between two of its outlines: alone, larger and soft, with a
        // smart edge, outside of it, with a shape, as the area of an effect.
        let outline = |k: f32| {
            let place = |i: usize| (i as f32 + 0.5) / SIDE as f32;
            let body = |x: f32, y: f32| (0.22 - (x - 0.45 - 0.05 * k).hypot(0.8 * (y - 0.5))).max(0.06 - (x - 0.7).abs().max((y - 0.3 - 0.1 * k).abs()));
            Outline::of(&(0..SIDE * SIDE).map(|i| 40.0 * body(place(i % SIDE), place(i / SIDE))).collect::<Vec<_>>())
        };
        let (media, id) = (p.video_tracks[0].events[0].media, p.new_id());
        let mut cutout = Cutout::new(id, Shown::default(), 25, outline(0.0));
        cutout.extend(true, (1..6).map(|k| outline(k as f32)));
        p.media.iter_mut().find(|m| m.id == media).unwrap().cutouts.push(cutout);
        let object = Window::around(Object { media, cutout: id });
        let edge = |grow: f32, soft: f32| Window { shape: Envelope::constant(WindowShape { grow, soft, ..object.shape.value_at(Time::ZERO) }), ..object.clone() };
        for (name, plugin, values, mask) in [
            ("alone", "rveg.mask", values([]), vec![object.clone()]),
            ("larger and soft", "rveg.mask", values([("outside", 20.0.into())]), vec![edge(0.04, 0.08)]),
            ("smaller, smart edge", "rveg.mask", values([("edge", 6.0.into())]), vec![edge(-0.02, 0.0)]),
            ("outside, with an ellipse", "rveg.mask", values([]), vec![Window { invert: true, ..object.clone() }, Window { join: Join::Subtract, ..ellipse.clone() }]),
            ("the area of an effect", "rveg.pixelate", values([]), vec![edge(0.0, 0.02)]),
        ] {
            p.video_tracks[0].events[0].fx = vec![PluginRef { mask, ..PluginRef::new(plugin, values) }];
            compare(&g, &p, s(0.6), Quality::FULL, TIGHT, &format!("an object: {name}"));
            compare(&g, &p, s(0.6), Quality::preview(0.5), TIGHT, &format!("an object: {name}, at preview ½"));
        }
        p.video_tracks[0].events[0].pan_crop = Some(PanCrop::new(Envelope::constant(pip)));
        p.video_tracks[0].events[0].fx = vec![PluginRef { mask: vec![object], ..PluginRef::new("rveg.mask", values([])) }];
        compare(&g, &p, s(0.6), Quality::FULL, TIGHT, "an object on a picture in picture");
        p.video_tracks[0].events[0].fx = vec![PluginRef { mask: vec![ellipse], ..PluginRef::new("rveg.invert", values([])) }, PluginRef { mask: vec![inverted], ..PluginRef::new("rveg.drop_shadow", values([])) }];
        compare(&g, &p, s(0.6), Quality::FULL, TIGHT, "masked effects on a picture in picture");
        p.video_tracks[0].events[0].pan_crop = None;
        // Stabilized: smoothed with the edges hidden, on a tripod with the edges showing.
        p.video_tracks[0].events[0].fx.clear();
        let path: Vec<Motion> = (0..60)
            .map(|k| {
                let t = k as f32;
                Motion { x: 0.03 * (t * 1.7).sin(), y: 0.02 * (t * 2.3).cos(), scale: 1.0 + 0.01 * (t * 0.9).sin(), angle: 2.0 * (t * 1.3).sin() }
            })
            .collect();
        for (mode, crop) in [(StabilizeMode::Smooth, true), (StabilizeMode::Tripod, false)] {
            let mut stab = Stabilize { path: path.clone(), fps: 25.0, aspect: 80.0 / 45.0, mode, crop, smoothing: 0.4, ..Stabilize::default() };
            stab.refresh();
            p.video_tracks[0].events[0].stabilize = Some(stab);
            compare(&g, &p, s(0.6), Quality::FULL, TIGHT, &format!("stabilized {mode:?}"));
            compare(&g, &p, s(0.6), Quality::preview(0.5), TIGHT, &format!("stabilized {mode:?} at preview ½"));
        }
        p.video_tracks[0].events[0].stabilize = None;
        // On the track and the output too.
        p.video_tracks[0].fx = vec![PluginRef::new("rveg.vignette", values([])), PluginRef { mask: vec![polygon], ..PluginRef::new("rveg.black_white", values([])) }];
        p.video_output_fx = vec![PluginRef::new("rveg.timecode", values([])), PluginRef::new("rveg.sepia", values([]))];
        compare(&g, &p, s(0.6), Quality::FULL, TIGHT, "track and output effects");
    }

    #[test]
    fn grades_match_the_cpu_for_every_camera_space_curve_and_lut() {
        let Some(g) = gpu() else { return };
        let mut p = project(64, 36);
        let ph = photo(&mut p);
        let (tid, eid) = (p.new_id(), p.new_id());
        let mut track = VideoTrack::new(tid, "V1");
        track.add(VideoEvent::new(eid, ph, Time::ZERO, s(2.0)));
        p.video_tracks.push(track);
        let look = Grade {
            exposure: Envelope::constant(0.4),
            temperature: Envelope::constant(0.3),
            contrast: Envelope::constant(1.2),
            lift: Envelope::constant(Wheel { x: 0.05, y: -0.03, master: 0.02 }),
            gamma: Envelope::constant(Wheel { x: -0.02, y: 0.04, master: 0.1 }),
            gain: Envelope::constant(Wheel { x: 0.0, y: 0.05, master: -0.1 }),
            shadows: Envelope::constant(Wheel { x: 0.1, y: 0.0, master: 0.0 }),
            highlights: Envelope::constant(Wheel { x: 0.0, y: 0.1, master: 0.0 }),
            saturation: Envelope::constant(1.3),
            vibrance: Envelope::constant(0.2),
            intensity: Envelope::constant(0.85),
            ..Grade::default()
        };
        let mut look = look;
        look.curves.master = vec![[0.0, 0.05], [0.5, 0.55], [1.0, 0.95]];
        look.curves.red = vec![[0.0, 0.0], [0.4, 0.45], [1.0, 1.0]];
        look.curves.hue_sat = vec![[0.0, 0.7], [0.33, 0.4], [0.66, 0.5]];
        look.curves.hue_hue = vec![[0.1, 0.55], [0.6, 0.45]];
        look.curves.hue_lum = vec![[0.3, 0.6]];
        look.curves.lum_sat = vec![[0.0, 0.3], [1.0, 0.6]];
        look.curves.sat_sat = vec![[0.0, 0.5], [1.0, 0.7]];
        for space in ColorSpace::ALL {
            p.video_tracks[0].events[0].grade = Some(Grade { input: space, ..look.clone() });
            compare(&g, &p, s(0.5), Quality::FULL, (2e-4, 6e-3), space.short());
        }
        // HDR output (linear renders, shoulder, HLG).
        for (space, transfer) in [(ColorSpace::Pq, rveg_video::color::HdrTransfer::Pq), (ColorSpace::SLog3, rveg_video::color::HdrTransfer::Pq), (ColorSpace::Hlg, rveg_video::color::HdrTransfer::Hlg)] {
            p.settings.hdr = Some(Hdr { transfer, peak: 1000.0 });
            p.video_tracks[0].events[0].grade = Some(Grade { input: space, ..Grade::default() });
            compare(&g, &p, s(0.5), Quality::FULL, (2e-4, 6e-3), &format!("HDR from {}", space.short()));
        }
        p.settings.hdr = None;
        // 3D and 1D LUT (source and output), through a .cube file.
        let dir = std::env::temp_dir().join(format!("rustyveg-gpu-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let op = rveg_video::color::GradeOp::new(&Grade { saturation: Envelope::constant(0.6), gamma: Envelope::constant(Wheel { x: 0.0, y: 0.0, master: 0.3 }), ..Grade::default() }, Time::ZERO, ColorSpace::Rec709, None);
        let cube = dir.join("look.cube");
        std::fs::write(&cube, op.bake(17).to_cube()).unwrap();
        for stage in [rveg_video::color::LutStage::Source, rveg_video::color::LutStage::Output] {
            let lut = rveg_video::color::LutRef { path: cube.to_string_lossy().into_owned(), intensity: Envelope::constant(0.8), stage };
            p.video_tracks[0].events[0].grade = Some(Grade { lut: Some(lut), ..look.clone() });
            compare(&g, &p, s(0.5), Quality::FULL, (2e-4, 6e-3), &format!("LUT {stage:?}"));
        }
        let _ = std::fs::remove_dir_all(&dir);
        // Track and output, and a correction layer.
        p.video_tracks[0].events[0].grade = None;
        p.video_tracks[0].grade = Some(look.clone());
        p.video_output_grade = Some(Grade { saturation: Envelope::constant(0.5), ..Grade::default() });
        compare(&g, &p, s(0.5), Quality::FULL, (2e-4, 6e-3), "track and output");
        use rveg_video::secondary::{Layer, Window, WindowKind};
        let layer = Layer { windows: vec![Window::new(WindowKind::Ellipse)], correction: Grade { saturation: Envelope::constant(0.0), ..Grade::default() }, ..Layer::default() };
        p.video_tracks[0].grade = Some(Grade { layers: vec![layer], ..look });
        compare(&g, &p, s(0.5), Quality::FULL, (2e-4, 6e-3), "correction layer");
    }

    #[test]
    fn correction_layers_and_their_masks_match_the_cpu() {
        use rveg_engine::GradeSlot;
        use rveg_video::secondary::{Layer, MaskStyle, Qualifier};
        let Some(g) = gpu() else { return };
        let c = Envelope::constant;
        let mut p = project(192, 108);
        let ph = photo(&mut p);
        let (tid, eid) = (p.new_id(), p.new_id());
        let mut track = VideoTrack::new(tid, "V1");
        track.add(VideoEvent::new(eid, ph, Time::ZERO, s(2.0)));
        p.video_tracks.push(track);
        let mut grey = Grade { saturation: c(0.0), ..Grade::default() };
        grey.curves.master = vec![[0.0, 0.1], [0.5, 0.45], [1.0, 1.0]];
        let warm = Grade { gain: Envelope::constant(Wheel { x: 0.2, y: 0.05, master: 0.1 }), exposure: c(0.3), intensity: c(0.7), ..Grade::default() };
        let by_color = Qualifier { hue_center: 0.55, hue_width: 0.3, use_lum: true, lum_low: 0.2, lum_high: 0.9, ..Qualifier::default() };
        let window = |kind, x: f64, invert, join| {
            let shape = WindowShape { x: x as f32, y: 0.05, width: 0.7, height: 0.5, soft: 0.15, angle: 20.0, ..WindowShape::default() };
            Window { shape: Envelope::constant(shape), invert, join, ..Window::new(kind) }
        };
        let masked = Layer { qualifier: Some(by_color.clone()), windows: vec![window(WindowKind::Ellipse, -0.2, false, Join::Add), window(WindowKind::Rectangle, 0.3, false, Join::Add), window(WindowKind::Gradient, 0.0, true, Join::Intersect)], correction: grey.clone(), opacity: c(0.9), ..Layer::default() };
        let on_a_surface = Layer { qualifier: None, windows: masked.windows.iter().map(|w| Window { warp: Some(Warp([1.1, -0.1, 0.0, 0.05, 0.9, 0.1, -0.4, 0.2, 1.0])), ..w.clone() }).collect(), ..masked.clone() };
        let blurred = Layer { qualifier: Some(Qualifier { blur: 6.0, clean_black: 0.1, clean_white: 0.15, invert: true, ..by_color.clone() }), correction: warm.clone(), ..Layer::default() };
        let beside = |l: &Layer| Layer { parallel: true, ..l.clone() };
        let plain = Layer { correction: warm.clone(), opacity: c(0.6), ..Layer::default() };
        let primary = Grade { contrast: c(1.2), temperature: c(0.2), intensity: c(0.8), ..Grade::default() };
        for (layers, what) in [
            (vec![plain.clone()], "a layer over the whole picture"),
            (vec![masked.clone()], "a color and three windows"),
            (vec![on_a_surface], "three windows on a surface"),
            (vec![blurred.clone()], "a blurred and cleaned mask, everything but a color"),
            (vec![blurred.clone(), masked.clone(), plain.clone()], "three layers in series"),
            (vec![masked.clone(), beside(&blurred), beside(&plain), beside(&blurred)], "four layers on the same picture"),
            (vec![Layer { enabled: false, ..plain.clone() }, beside(&masked), blurred.clone(), beside(&plain)], "a layer switched off, and two groups"),
        ] {
            for (base, of) in [(Grade::default(), "alone"), (primary.clone(), "after the primary grade")] {
                p.video_tracks[0].events[0].grade = Some(Grade { layers: layers.clone(), ..base });
                for (q, size) in [(Quality::FULL, "full"), (Quality::preview(0.5), "half")] {
                    compare(&g, &p, s(0.5), q, (1e-4, 6e-3), &format!("{what}, {of}, {size} size"));
                }
                // The mask of each of them in place of the picture.
                for (layer, style) in (0..layers.len()).flat_map(|l| [MaskStyle::Matte, MaskStyle::Highlight, MaskStyle::Input].map(|s| (l, s))) {
                    let q = Quality { mask_view: Some((GradeSlot::Event(eid), MaskView { layer, style })), ..Quality::FULL };
                    compare(&g, &p, s(0.5), q, (1e-4, 6e-3), &format!("{style:?} of layer {layer}: {what}, {of}"));
                }
            }
        }
        // A picture with transparent parts, and the grades of the track and of the output.
        p.video_tracks[0].events[0].grade = Some(Grade { layers: vec![blurred.clone(), masked.clone()], ..primary.clone() });
        p.video_tracks[0].events[0].fx = vec![PluginRef::new("rveg.mask", Default::default())];
        p.video_tracks[0].events[0].fx[0].mask = vec![window(WindowKind::Ellipse, 0.0, false, Join::Add)];
        p.video_tracks[0].grade = Some(Grade { layers: vec![masked], ..Grade::default() });
        p.video_output_grade = Some(Grade { layers: vec![blurred], ..primary });
        compare(&g, &p, s(0.5), Quality::FULL, (1e-4, 6e-3), "layers on a clip cut out, its track and the output");
        // Every ready-made look.
        (p.video_tracks[0].grade, p.video_output_grade) = (None, None);
        for look in &rveg_video::looks::LOOKS {
            let mut grade = Grade::default();
            rveg_video::looks::apply(&mut grade, look);
            p.video_tracks[0].events[0].grade = Some(grade);
            compare(&g, &p, s(0.5), Quality::FULL, (1e-4, 6e-3), look.name);
        }
    }

    #[test]
    fn the_display_pixels_match_the_cpu_preview_in_sdr_and_hdr() {
        let Some(g) = gpu() else { return };
        let mut p = project(64, 36);
        let ph = photo(&mut p);
        let (tid, eid) = (p.new_id(), p.new_id());
        let mut track = VideoTrack::new(tid, "V1");
        track.add(VideoEvent::new(eid, ph, Time::ZERO, s(2.0)).with_fx(PluginRef::new("rveg.brightness_contrast", values([("brightness", 0.6.into())]))));
        p.video_tracks.push(track);
        for hdr in [None, Some(Hdr::default())] {
            p.settings.hdr = hdr;
            let rt = Runtime::for_project(&p);
            let frame = run(plan_at(&p, &rt, s(0.5), Quality::FULL));
            let picture = g.render_display(plan_at(&p, &rt, s(0.5), Quality::FULL), hdr.as_ref(), 0).unwrap();
            assert!(picture.measure.is_none());
            let (shown, signal) = picture.here().unwrap();
            let want = crate::preview::display_image(&frame, hdr.as_ref());
            let close = |a: &egui::ColorImage, b: &egui::ColorImage| a.pixels().iter().zip(b.pixels()).all(|(x, y)| (0..3).all(|k| x[k].abs_diff(y[k]) <= 1));
            assert_eq!(shown.resolution(), want.resolution());
            assert!(close(shown, &want), "preview {hdr:?}");
            assert_eq!(signal.is_some(), hdr.is_some());
            if let (Some(sig), Some(h)) = (signal, hdr.as_ref()) {
                assert!(close(sig, &crate::preview::signal_image(&frame, h)), "HDR signal");
            }
        }
    }

    #[test]
    fn a_card_still_compiling_its_shaders_makes_the_frames_it_can() {
        let _tour = SEUL.lock().unwrap_or_else(|e| e.into_inner());
        let Ok(g) = Gpu::new(std::env::var_os("RUSTYVEG_GPU_LOGICIEL").is_some()) else { return };
        let mut p = project(192, 108);
        let ph = photo(&mut p);
        let (tid, eid) = (p.new_id(), p.new_id());
        let mut track = VideoTrack::new(tid, "V1");
        track.add(VideoEvent::new(eid, ph, Time::ZERO, s(2.0)));
        p.video_tracks.push(track);
        let frame = |p: &Project| g.render_display(plan_at(p, &Runtime::for_project(p), s(0.5), Quality::FULL), None, 15);
        // A clip, moved, that fades in over another one, its color and the scopes: at once.
        p.video_tracks[0].events[0].grade = Some(Grade { contrast: Envelope::constant(1.2), ..Grade::default() });
        assert!(frame(&p).unwrap().measure.is_some());
        let mut over = p.video_tracks[0].events[0].clone();
        (over.id, over.fade_in.length, over.pan_crop) = (p.new_id(), s(1.0), Some(PanCrop::new(Envelope::constant(CropRect { center_x: 90.0, center_y: 50.0, width: 150.0, height: 84.0, rotation: 8.0 }))));
        let mut track = VideoTrack::new(p.new_id(), "V2");
        track.add(over);
        p.video_tracks.insert(0, track);
        assert!(frame(&p).unwrap().measure.is_some());
        // Not by chance: these are the ones it waits for when it opens.
        let asked = g.passes.asked.lock().unwrap().clone();
        assert!(asked.iter().all(|e| FIRST.contains(e)), "{asked:?}");
        // The heaviest effect: refused or right, never wrong, and the card goes on.
        p.video_tracks[0].events[0].fx.push(rveg_video::flare::LOOKS[0].plugin());
        let early = frame(&p);
        g.passes.wait(g.passes.list.len(), &g.failed);
        let late = frame(&p).unwrap();
        assert!(g.failure().is_none() && g.passes.list.iter().all(|(_, pipe)| pipe.get().is_some()));
        match early {
            Ok(early) => assert_eq!(early.here(), late.here()),
            Err(e) => assert!(e.contains("still being compiled"), "{e}"),
        }
    }

    #[test]
    fn the_scopes_match_the_cpu_in_sdr_and_hdr() {
        use rveg_video::scope::{HISTOGRAM, PARADE, VECTOR, WAVEFORM};
        let Some(g) = plain_gpu() else { return };
        let mut p = project(192, 108);
        let ph = photo(&mut p);
        let (tid, eid) = (p.new_id(), p.new_id());
        let mut track = VideoTrack::new(tid, "V1");
        track.add(VideoEvent::new(eid, ph, Time::ZERO, s(2.0)));
        // Well past white, and under black.
        track.events[0].grade = Some(Grade { lift: Envelope::constant(Wheel { x: 0.0, y: 0.0, master: -0.8 }), gain: Envelope::constant(Wheel { x: 0.1, y: 0.0, master: 1.5 }), ..Grade::default() });
        p.video_tracks.push(track);
        for hdr in [None, Some(Hdr::default())] {
            p.settings.hdr = hdr;
            let rt = Runtime::for_project(&p);
            let frame = run(plan_at(&p, &rt, s(0.5), Quality::FULL));
            for wanted in [WAVEFORM | PARADE | VECTOR | HISTOGRAM, PARADE, HISTOGRAM] {
                let card = g.render_display(plan_at(&p, &rt, s(0.5), Quality::FULL), hdr.as_ref(), wanted).unwrap().measure.unwrap();
                let cpu = Picture::of(&frame, hdr.as_ref(), wanted).measure.unwrap();
                assert!(card.has(wanted) && card.waveform.is_some() == (wanted & WAVEFORM != 0) && card.histogram.is_some() == (wanted & HISTOGRAM != 0));
                // A level between two rows may fall on either.
                for (a, b) in [(&card.waveform, &cpu.waveform), (&card.parade, &cpu.parade), (&card.vector, &cpu.vector)] {
                    let (Some(a), Some(b)) = (a, b) else { continue };
                    assert_eq!((a.w, a.h), (b.w, b.h));
                    let (sum, off) = a.light.iter().zip(&b.light).fold((0u64, 0u64), |(s, o), (x, y)| (s + *y as u64, o + x.abs_diff(*y) as u64));
                    assert!(sum > 10_000 && off * 50 < sum, "{hdr:?}: {off} of {sum}");
                }
                if let (Some(a), Some(b)) = (&card.histogram, &cpu.histogram) {
                    assert!(b.white > 0.01 && (a.white - b.white).abs() < 1e-3 && (a.black - b.black).abs() < 1e-3, "{hdr:?}: {} {}, {} {}", a.white, b.white, a.black, b.black);
                    for (x, y) in a.bins.iter().zip(&b.bins) {
                        assert_eq!(x.iter().sum::<u32>(), 192 * 108);
                        assert!(x.iter().zip(y).map(|(x, y)| x.abs_diff(*y)).sum::<u32>() < 192 * 108 / 50);
                    }
                }
            }
        }
    }

    /// What draws the interface on the card of `g`, as eframe makes it, without a window.
    fn interface(g: &Gpu) -> RenderState {
        use eframe::egui_wgpu::{RendererOptions, WgpuConfiguration, WgpuSetup, WgpuSetupCreateNew};
        let (software, mut setup) = (g.software, WgpuSetupCreateNew::without_display_handle());
        setup.instance_descriptor.backends = backends(true)[0];
        if software {
            setup.native_adapter_selector = Some(Arc::new(|all, _| all.iter().find(|a| a.get_info().device_type == wgpu::DeviceType::Cpu).cloned().ok_or_else(|| "no software card".into())));
        }
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = backends(true)[0];
        let config = WgpuConfiguration { wgpu_setup: WgpuSetup::CreateNew(setup), ..Default::default() };
        block_on(RenderState::create(&config, &wgpu::Instance::new(desc), None, RendererOptions::default())).expect("the interface's device")
    }

    /// The pixels of what the interface would draw.
    fn drawn(render: &RenderState, shown: &direct::Shown) -> egui::ColorImage {
        let crate::direct::Shown::Direct(canvas) = shown else { panic!("sent from the memory") };
        assert!(render.renderer.read().texture(&shown.id()).is_some());
        let (texture, [w, h]) = (canvas.texture(), shown.resolution().map(|v| v as u32));
        let row = (w * 4).next_multiple_of(256);
        let buffer = render.device.create_buffer(&wgpu::BufferDescriptor { label: None, size: row as u64 * h as u64, usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let mut enc = render.device.create_command_encoder(&Default::default());
        let layout = wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: None };
        enc.copy_texture_to_buffer(texture.as_image_copy(), wgpu::TexelCopyBufferInfo { buffer: &buffer, layout }, texture.size());
        render.queue.submit([enc.finish()]);
        buffer.slice(..).map_async(wgpu::MapMode::Read, |r| r.unwrap());
        render.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        let data = buffer.get_mapped_range(..).unwrap().to_vec();
        let pixels: Vec<u8> = data.chunks(row as usize).flat_map(|r| r[..w as usize * 4].to_vec()).collect();
        direct::image_of([w, h], &pixels)
    }

    /// A clip of a picture, well past white.
    fn bright(w: u32, h: u32) -> Project {
        let mut p = project(w, h);
        let ph = p.add_media("photo", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.landscape", Default::default()), width: w, height: h });
        let (tid, eid) = (p.new_id(), p.new_id());
        let mut track = VideoTrack::new(tid, "V1");
        track.add(VideoEvent::new(eid, ph, Time::ZERO, s(2.0)));
        track.events[0].grade = Some(Grade { gain: Envelope::constant(Wheel { x: 0.1, y: 0.0, master: 1.5 }), ..Grade::default() });
        p.video_tracks.push(track);
        p
    }

    #[test]
    fn a_picture_left_on_the_card_is_shown_to_the_pixel() {
        let Some(g) = plain_gpu() else { return };
        let (render, ctx) = (interface(&g), egui::Context::default());
        // Vulkan, on a PC without DirectX 12: through the memory.
        let window = match direct::Window::open(&render, &g) {
            Ok(w) => w,
            Err(e) if render.adapter.get_info().backend != wgpu::Backend::Dx12 => return eprintln!("skipped: {e}"),
            Err(e) => panic!("{e}"),
        };
        let (mut screen, mut zebras) = (direct::Screen::default(), direct::Screen::default());
        for ((w, h), hdr) in [((64, 36), None), ((37, 23), None), ((1, 1), None), ((1080, 1920), None), ((1920, 1080), Some(Hdr::default())), ((1366, 768), Some(Hdr::default()))] {
            let mut p = bright(w, h);
            p.settings.hdr = hdr;
            let rt = Runtime::for_project(&p);
            let node = || plan_at(&p, &rt, s(0.5), Quality::FULL);
            let want = g.render_display(node(), hdr.as_ref(), 15).unwrap();
            let card = g.gpu.render_for(&window, [w, h], node(), hdr.as_ref(), 15).unwrap();
            assert!(matches!(card.at, At::OnCard(_)) && card.here().is_none() && card.measure == want.measure);
            screen.show(&ctx, &card);
            let threshold = crate::scopes::zebra_threshold(hdr.as_ref());
            zebras.zebra(&ctx, &card, threshold, |_, _| panic!("read back"));
            assert!(card.here().is_none(), "shown without being read back");
            let (image, signal) = want.here().unwrap();
            assert_eq!(signal.is_some(), hdr.is_some());
            assert!(drawn(&render, screen.shown().unwrap()) == **image, "{w} × {h}");
            assert!(drawn(&render, zebras.shown().unwrap()) == crate::scopes::zebra_image(signal.as_ref().unwrap_or(image), threshold), "zebras, {w} × {h}");
            // Then read back: the same.
            assert!(card.pixels() == want.here() && card.here() == want.here());
            // From the memory, then from the card again.
            let before = screen.shown().unwrap().id();
            screen.show(&ctx, &want);
            assert!(matches!(screen.shown(), Some(direct::Shown::Sent(_))));
            screen.show(&ctx, &card);
            assert_eq!(screen.shown().unwrap().id(), before);
        }
        // Given back once nothing uses them.
        render.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        assert_eq!(g.on_card.load(Ordering::Relaxed), 0);
        assert!(g.failure().is_none());
    }

    #[test]
    fn pictures_shown_while_others_are_rendered_stay_themselves() {
        let Some(g) = plain_gpu() else { return };
        let (render, ctx) = (interface(&g), egui::Context::default());
        let Ok(window) = direct::Window::open(&render, &g) else { return };
        let (w, h) = (320, 180);
        // Every frame has its own grey.
        let color = |k: usize| (k % 250) as f32 / 255.0;
        let make = |k: usize| {
            let mut p = project(w, h);
            let params = values([("color", ParamValue::Color([color(k), color(k), color(k), 1.0]))]);
            let m = p.add_media("color", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.solid", params), width: w, height: h });
            let (tid, eid) = (p.new_id(), p.new_id());
            let mut track = VideoTrack::new(tid, "V1");
            track.add(VideoEvent::new(eid, m, Time::ZERO, s(2.0)));
            p.video_tracks.push(track);
            g.gpu.render_for(&window, [w, h], plan_at(&p, &Runtime::for_project(&p), s(0.5), Quality::FULL), None, 0).unwrap()
        };
        const EACH: usize = 60;
        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        std::thread::scope(|threads| {
            for t in 0..4 {
                let (tx, make) = (tx.clone(), &make);
                threads.spawn(move || (0..EACH).for_each(|k| tx.send((t * EACH + k, make(t * EACH + k))).unwrap()));
            }
            drop(tx);
            let (mut screen, mut count) = (direct::Screen::default(), 0);
            while let Ok((k, picture)) = rx.recv() {
                screen.show(&ctx, &picture);
                // Its memory is free for another frame as soon as the card has gone through it.
                drop(picture);
                let seen = drawn(&render, screen.shown().unwrap());
                let grey = (color(k) * 255.0 + 0.5) as u8;
                assert!(seen.pixels().iter().all(|p| *p == egui::Color32::from_gray(grey)), "frame {k}: {:?} for {grey}", seen.pixels()[0]);
                count += 1;
            }
            assert_eq!(count, 4 * EACH);
        });
        render.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        assert_eq!(g.on_card.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn the_preview_leaves_its_pictures_on_the_card_until_they_are_read() {
        use crate::preview::{Preview, Use};
        let Some(g) = plain_gpu() else { return };
        let (render, ctx) = (interface(&g), egui::Context::default());
        let Ok(window) = direct::Window::open(&render, &g) else { return };
        let shared = super::Shared { state: Arc::new(Mutex::new(State::Ready(g.gpu.clone()))), enabled: Arc::new(AtomicBool::new(true)), window: Arc::new(window.into()) };
        let p = bright(320, 180);
        let rt = Arc::new(Runtime::for_project(&p));
        let want = |f: i64| g.render_display(plan_frame(&p, &rt, f, Quality::FULL), None, 0).unwrap();
        let mut preview = Preview::new(&ctx, shared);
        preview.set_content(1, Quality::FULL, true, || (Arc::new(p.clone()), rt.clone()));
        let wait = |preview: &mut Preview, f: i64, done: &dyn Fn(&mut Preview) -> bool| {
            let start = Instant::now();
            loop {
                preview.request(&ctx, &[f], Use::Still);
                if preview.is_ready(f) && preview.texture(&ctx, f).is_some() && done(preview) {
                    return;
                }
                assert!(start.elapsed().as_secs() < 60, "frame {f}");
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        (0..3).for_each(|f| wait(&mut preview, f, &|_| true));
        let (_, shown) = preview.shown().unwrap();
        assert!(matches!(shown.at, At::OnCard(_)) && shown.here().is_none());
        assert!(drawn(&render, preview.texture(&ctx, 2).unwrap()) == *want(2).here().unwrap().0);
        // The scopes, opened on a frame that is there: read back once, at once.
        preview.set_scopes(15);
        assert!(preview.measured().is_some_and(|(_, m)| m.has(15)));
        assert!(preview.shown().unwrap().1.here() == want(2).here());
        // The RAM preview has its pictures in the memory: those that were on the card are read back, the
        // others never stay on it.
        preview.set_scopes(0);
        let budget = crate::memory::Budget { most: 1 << 28, now: 1 << 28 };
        preview.build_ram(0, 20, 1, budget);
        wait(&mut preview, 2, &|p| p.ram_status().is_some_and(|r| r.ready == 21));
        assert_eq!(preview.ram_status().unwrap().bytes, 21 * 320 * 180 * 4);
        for f in [0, 2, 20] {
            preview.texture(&ctx, f);
            let (_, shown) = preview.shown().unwrap();
            assert!(matches!(shown.at, At::Here(_)) && shown.here() == want(f).here(), "frame {f}");
        }
        // Nothing left behind.
        drop(preview);
        render.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        assert_eq!(g.on_card.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_full_card_or_one_that_refuses_shows_the_same_pictures() {
        use crate::preview::{Preview, Use};
        let Some(g) = plain_gpu() else { return };
        let (render, ctx) = (interface(&g), egui::Context::default());
        let Ok(window) = direct::Window::open(&render, &g) else { return };
        let p = bright(320, 180);
        let (rt, each) = (Arc::new(Runtime::for_project(&p)), 320 * 180 * 4);
        let want = g.render_display(plan_frame(&p, &rt, 0, Quality::FULL), None, 0).unwrap();
        let render_for = || g.gpu.render_for(&window, [320, 180], plan_frame(&p, &rt, 0, Quality::FULL), None, 0).unwrap();
        // Room for so many pictures, whatever Windows says.
        let room = |pictures: u64| *g.room.lock().unwrap() = Some((Instant::now() + Duration::from_secs(3600), pictures * each));
        room(1);
        let first = render_for();
        assert!(matches!(first.at, At::OnCard(_)) && g.is_crowded());
        let second = render_for();
        assert!(matches!(second.at, At::Here(_)) && second.here() == want.here());
        drop(first);
        assert!(!g.is_crowded());

        // Playing with room for a few: those that were played leave, and the others still go on the card.
        room(12);
        let shared = super::Shared { state: Arc::new(Mutex::new(State::Ready(g.gpu.clone()))), enabled: Arc::new(AtomicBool::new(true)), window: Arc::new(window.clone().into()) };
        let mut preview = Preview::new(&ctx, shared);
        preview.set_content(1, Quality::FULL, true, || (Arc::new(p.clone()), rt.clone()));
        let (mut on_card, mut most) = (0, 0);
        for f in 0..40 {
            let ahead: Vec<i64> = (f..f + 4).collect();
            let start = Instant::now();
            loop {
                preview.request(&ctx, &ahead, Use::Playing { each: 1000.0, any_copy: false });
                most = most.max(g.on_card.load(Ordering::Relaxed) / each);
                if preview.is_ready(f) {
                    break;
                }
                assert!(start.elapsed().as_secs() < 60, "frame {f}");
                std::thread::sleep(Duration::from_millis(1));
            }
            preview.texture(&ctx, f);
            on_card += usize::from(matches!(preview.shown().unwrap().1.at, At::OnCard(_)));
        }
        // One more for each render thread, and for what is on its way to the screen.
        assert!(on_card >= 36 && most <= 12 + 8 + 3, "{on_card} on the card, {most} at most");
        drop(preview);

        // The card refuses: what it kept is read back, what comes goes through the memory.
        room(12);
        let (kept, gone, mut screen) = (render_for(), render_for(), direct::Screen::default());
        screen.show(&ctx, &kept);
        assert!(matches!(screen.shown(), Some(crate::direct::Shown::Direct(_))));
        window.refuse();
        screen.show(&ctx, &kept);
        assert!(matches!(screen.shown(), Some(crate::direct::Shown::Sent(_))) && kept.here() == want.here());
        assert!(matches!(render_for().at, At::Here(_)));
        // The engine itself stops: what was not read back is lost, the rest is not.
        *g.failed.lock().unwrap() = Some("stopped".into());
        assert!(gone.is_lost() && !kept.is_lost() && gone.pixels().is_none());
        screen.show(&ctx, &gone);
        assert!(matches!(screen.shown(), Some(crate::direct::Shown::Sent(_))), "what was there stays");
    }

    /// What the way to the screen costs on this graphics card, on the render threads and on that of the
    /// interface: `cargo test --release -p rustyveg-app what_showing_costs -- --ignored --nocapture`.
    #[test]
    #[ignore = "measure"]
    fn what_showing_costs() {
        let Some(g) = plain_gpu() else { return };
        let (render, ctx) = (interface(&g), egui::Context::default());
        let window = direct::Window::open(&render, &g).unwrap();
        let time = |f: &mut dyn FnMut()| {
            (0..3).for_each(|_| f());
            let t0 = Instant::now();
            (0..20).for_each(|_| f());
            t0.elapsed().as_secs_f64() * 50.0
        };
        for ((w, h), hdr) in [((1920, 1080), None), ((3840, 2160), None), ((3840, 2160), Some(Hdr::default()))] {
            let mut p = bright(w, h);
            p.settings.hdr = hdr;
            let rt = Runtime::for_project(&p);
            let node = || plan_at(&p, &rt, s(0.5), Quality::FULL);
            let plan = time(&mut || drop(node()));
            let memory = time(&mut || drop(g.render_display(node(), hdr.as_ref(), 0).unwrap())) - plan;
            let card = time(&mut || drop(g.gpu.render_for(&window, [w, h], node(), hdr.as_ref(), 0).unwrap())) - plan;
            // On the thread of the interface: what egui does to send a picture, and the pass over one
            // that is on the card; then the wait for the card, apart.
            let image = g.render_display(node(), hdr.as_ref(), 0).unwrap().here().unwrap().0.clone();
            let id = egui::TextureId::Managed(7);
            let settle = || assert!(render.device.poll(wgpu::PollType::wait_indefinitely()).is_ok());
            let sent = time(&mut || {
                let delta = egui::epaint::ImageDelta::full(image.clone(), egui::TextureOptions::LINEAR);
                render.renderer.write().update_texture(&render.device, &render.queue, id, &delta);
                render.queue.submit([]);
            });
            settle();
            let picture = g.gpu.render_for(&window, [w, h], node(), hdr.as_ref(), 0).unwrap();
            let mut screen = direct::Screen::default();
            let shown = time(&mut || screen.show(&ctx, &picture));
            settle();
            let whole = time(&mut || { screen.show(&ctx, &picture); settle(); });
            let mut back = 0.0;
            for _ in 0..10 {
                let p = g.gpu.render_for(&window, [w, h], node(), hdr.as_ref(), 0).unwrap();
                let t0 = Instant::now();
                p.pixels().unwrap();
                back += t0.elapsed().as_secs_f64() * 100.0;
            }
            println!("{w} × {h}{}: a frame {memory:.1} ms through the memory, {card:.1} ms left on the card; the interface {sent:.2} ms to send it, {shown:.2} ms to show it from the card ({whole:.2} ms with the card); read back on demand {back:.1} ms", if hdr.is_some() { ", HDR" } else { "" });
        }
    }

    /// What the color grades cost on this graphics card: `cargo test --release -p rustyveg-app
    /// what_the_color_costs -- --ignored --nocapture`.
    #[test]
    #[ignore = "measure"]
    fn what_the_color_costs() {
        use rveg_video::secondary::{Layer, Qualifier, Window, WindowKind};
        use rveg_video::yuv::Colors;
        let opening = std::time::Instant::now();
        let since = |what: &str| println!("{what} after {:.0} ms", opening.elapsed().as_secs_f64() * 1000.0);
        drop(Gpu::new(std::env::var_os("RUSTYVEG_GPU_LOGICIEL").is_some()).map(|g| { since("ready for the first frames"); g.passes.wait(g.passes.list.len(), &g.failed); since("every pass compiled") }));
        let Some(g) = gpu() else { return };
        for (w, h) in [(1920, 1080), (3840, 2160)] {
            let mut p = project(w, h);
            let ph = p.add_media("photo", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.landscape", Default::default()), width: w, height: h });
            let (tid, eid) = (p.new_id(), p.new_id());
            let mut track = VideoTrack::new(tid, "V1");
            track.add(VideoEvent::new(eid, ph, Time::ZERO, s(2.0)));
            p.video_tracks.push(track);
            let primary = Grade { exposure: Envelope::constant(0.3), contrast: Envelope::constant(1.2), saturation: Envelope::constant(1.2), ..Grade::default() };
            let mut look = primary.clone();
            rveg_video::looks::apply(&mut look, &rveg_video::looks::LOOKS[0]);
            let secondary = Layer {
                qualifier: Some(Qualifier { hue_center: 0.6, hue_width: 0.3, blur: 1.0, ..Qualifier::default() }),
                windows: vec![Window::new(WindowKind::Ellipse), Window::new(WindowKind::Rectangle)],
                correction: Grade { saturation: Envelope::constant(0.0), ..Grade::default() },
                ..Layer::default()
            };
            let heavy = Grade { layers: vec![secondary], ..look.clone() };
            for (name, grade) in [("no grade", None), ("primary", Some(primary.clone())), ("a look", Some(look.clone())), ("a masked color", Some(heavy))] {
                p.video_tracks[0].events[0].grade = grade;
                let rt = Runtime::for_project(&p);
                let time = |f: &dyn Fn()| {
                    f();
                    f();
                    let t0 = std::time::Instant::now();
                    (0..10).for_each(|_| f());
                    t0.elapsed().as_secs_f64() * 100.0
                };
                let card = time(&|| {
                    g.render_display(plan_at(&p, &rt, s(0.5), Quality::FULL), None, 0).unwrap();
                });
                let scopes = time(&|| {
                    g.render_display(plan_at(&p, &rt, s(0.5), Quality::FULL), None, 15).unwrap();
                });
                let coded = time(&|| {
                    let c = Coding { deep: false, tall: false, hdr: None, colors: Colors::Halved };
                    g.render_coded(plan_at(&p, &rt, s(0.5), Quality::FULL), &c).unwrap();
                });
                let plan = time(&|| drop(plan_at(&p, &rt, s(0.5), Quality::FULL)));
                println!("{w} × {h}, {name}: {:.1} ms for the screen, {:.1} ms with the four scopes, {:.1} ms for a file, its source apart ({plan:.1} ms)", card - plan, scopes - plan, coded - plan);
            }
        }
    }
}
