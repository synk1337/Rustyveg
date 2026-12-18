//! Moteur de rendu GPU : exécute sur la carte graphique (wgpu) le graphe de rendu du moteur
//! ([`Node`]), avec les shaders WGSL de `rveg_video::gpu`.
//!
//! Il rend la même image que le moteur CPU (tests GPU = CPU plus bas) : chaque passe est le
//! portage d'une fonction CPU. Ce qui n'est pas encore porté (couches de correction, vue d'un
//! masque, code temporel, plug-ins sans équivalent GPU) est calculé sur le processeur au milieu
//! du graphe : l'image redescend, est traitée, puis remonte. Sans carte graphique utilisable, ou
//! après une erreur de la carte, l'éditeur repasse sur le processeur.
//!
//! Plusieurs fils de rendu partagent la carte : chacun lit ses sources (décodage) et les prépare
//! en parallèle, puis les images sont calculées sur la carte tant que leur mémoire vidéo tient
//! dans [`BUDGET`] (beaucoup de petites images à la fois, une seule très grande).

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::task::{Context, Poll, Wake};
use std::time::Duration;

use eframe::egui;
use eframe::wgpu;
use eframe::wgpu::util::DeviceExt;
use rveg_core::Params;
use rveg_engine::{BlendMode, Node, Project, Quality, Runtime, plan_frame};
use rveg_video::color::Hdr;
use rveg_video::gpu::{self as wg, FxKernel, K, PARAMS};
use rveg_video::{Direction, Frame, Rgba, Transition};

/// Image pour l'écran et, en HDR, son signal (voir [`crate::preview`]).
pub type Picture = (egui::ColorImage, Option<egui::ColorImage>);

/// Taille d'un tampon d'envoi (octets) : une image plus grande part en plusieurs morceaux.
const STAGING: u64 = 16 << 20;
/// Tampons d'envoi gardés pour les images suivantes.
const STAGING_KEPT: usize = 24;

/// Mémoire vidéo des images calculées en même temps (octets).
const BUDGET: u64 = 768 << 20;
/// Mémoire gardée en réserve pour les images suivantes (octets).
const POOL_BYTES: u64 = 512 << 20;

/// Passes du module principal (prélude + `kernels.wgsl`).
const KERNELS: [&str; 19] = [
    "downscale",
    "place",
    "gain",
    "add",
    "fill",
    "split",
    "composite",
    "transition",
    "fx_affine",
    "fx_color_corrector",
    "fx_chroma_key",
    "fx_vignette",
    "fx_blur",
    "fx_sharpen",
    "fx_glow_bright",
    "fx_glow_add",
    "fx_pixelate_blocks",
    "fx_pixelate_fill",
    "fx_shake",
];

/// Attend un futur sur le fil courant (wgpu natif les résout sans boucle d'événements).
fn block_on<F: Future>(f: F) -> F::Output {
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
    /// Nom de la carte et de l'interface graphique (« NVIDIA GeForce … · Dx12 »).
    pub name: String,
    /// Rendu logiciel (pas de vraie carte graphique) : plus lent que le moteur CPU.
    pub software: bool,
    layout: wgpu::BindGroupLayout,
    display_layout: wgpu::BindGroupLayout,
    pipes: Vec<(&'static str, wgpu::ComputePipeline)>,
    display: wgpu::ComputePipeline,
    dummy: wgpu::Buffer,
    pool: Mutex<Vec<wgpu::Buffer>>,
    staging: Mutex<Vec<wgpu::Buffer>>,
    /// Tampons d'envoi prêts à écrire (mémoire visible du processeur), réutilisés : une
    /// mémoire neuve à chaque envoi coûte cher (mesuré : 133 Mo envoyés à 1,3 Go/s, contre
    /// 12 Go/s dans une mémoire déjà servie).
    uploads: Arc<Mutex<Vec<wgpu::Buffer>>>,
    /// Erreur de la carte (pilote, mémoire, carte perdue) : on ne s'en sert plus.
    failed: Arc<Mutex<Option<String>>>,
    /// Mémoire vidéo réservée par les images en cours (octets).
    slots: (Mutex<u64>, Condvar),
    /// Images en cours de rendu (sur la carte ou en préparation).
    active: std::sync::atomic::AtomicUsize,
    /// Plus grand tableau de pixels qu'une passe peut lire (octets).
    max_binding: u64,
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

/// Fils pour convertir une image : plusieurs quand la carte n'a qu'une ou deux images en cours
/// (image par image, glisser), un seul quand beaucoup se rendent déjà en parallèle (export).
fn threads_for(pixels: usize, active: usize) -> usize {
    if pixels < 1 << 16 || active > 2 { 1 } else { std::thread::available_parallelism().map_or(4, |n| n.get()).min(8) }
}

/// Écrit `px` dans `out` tels que les lit le GPU (4 flottants petit-boutistes par pixel), par
/// petits morceaux : sans copie intermédiaire de toute l'image.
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

/// Image relue de la carte (4 flottants petit-boutistes par pixel).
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
    /// Ouvre la carte graphique la plus puissante. `software` : accepter un rendu logiciel
    /// (WARP…) faute de vraie carte (tests).
    pub fn new(software: bool) -> Result<Gpu, String> {
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        // WGPU_BACKEND=dx12, vulkan… : choisir l'interface graphique (dépannage).
        desc.backends = wgpu::Backends::from_env().unwrap_or(wgpu::Backends::PRIMARY);
        let instance = wgpu::Instance::new(desc);
        let options = |fallback| wgpu::RequestAdapterOptions { power_preference: wgpu::PowerPreference::HighPerformance, force_fallback_adapter: fallback, ..Default::default() };
        // Essais : RUSTYVEG_GPU_LOGICIEL=1 force le rendu logiciel (celui des machines d'intégration).
        let forced = software && std::env::var_os("RUSTYVEG_GPU_LOGICIEL").is_some();
        let adapter = match block_on(instance.request_adapter(&options(forced))) {
            Ok(a) => a,
            Err(_) if software => block_on(instance.request_adapter(&options(true))).map_err(|e| format!("aucune carte graphique ({e})"))?,
            Err(e) => return Err(format!("aucune carte graphique ({e})")),
        };
        let info = adapter.get_info();
        let is_software = info.device_type == wgpu::DeviceType::Cpu;
        if is_software && !software {
            return Err(format!("{} : rendu logiciel, plus lent que le processeur", info.name));
        }
        let limits = adapter.limits();
        let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor { label: Some("rustyveg"), required_limits: limits.clone(), ..Default::default() }))
            .map_err(|e| format!("{} : {e}", info.name))?;
        let failed: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let on_error = failed.clone();
        device.on_uncaptured_error(Arc::new(move |e: wgpu::Error| {
            on_error.lock().expect("état de la carte").get_or_insert_with(|| e.to_string());
        }));
        let on_lost = failed.clone();
        device.set_device_lost_callback(move |_, msg| {
            on_lost.lock().expect("état de la carte").get_or_insert_with(|| format!("carte graphique perdue : {msg}"));
        });
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("passe"),
            entries: &[storage(0, true), storage(1, true), storage(2, false), uniform(3), storage(4, true)],
        });
        let display_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("affichage"),
            entries: &[storage(0, true), storage(2, false), uniform(3), storage(4, true)],
        });
        let pipeline_layout = |l: &wgpu::BindGroupLayout| device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(l)], immediate_size: 0 });
        let module = |label: &str, src: String| device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some(label), source: wgpu::ShaderSource::Wgsl(src.into()) });
        let kernels = module("passes", format!("{}\n{}", wg::PRELUDE, wg::KERNELS));
        let grade = module("étalonnage", format!("{}\n{}", wg::PRELUDE, wg::GRADE));
        let display = module("affichage", wg::DISPLAY.to_owned());
        let (main, disp) = (pipeline_layout(&layout), pipeline_layout(&display_layout));
        let pipe = |m: &wgpu::ShaderModule, l: &wgpu::PipelineLayout, entry: &str| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: Some(l),
                module: m,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        let mut pipes: Vec<(&'static str, wgpu::ComputePipeline)> = KERNELS.iter().map(|e| (*e, pipe(&kernels, &main, e))).collect();
        pipes.push(("grade", pipe(&grade, &main, "grade")));
        let display = pipe(&display, &disp, "display");
        if let Some(e) = block_on(scope.pop()) {
            return Err(format!("shaders refusés par {} : {e}", info.name));
        }
        let dummy = device.create_buffer(&wgpu::BufferDescriptor { label: Some("vide"), size: 16, usage: wgpu::BufferUsages::STORAGE, mapped_at_creation: false });
        let name = format!("{} · {:?}", info.name, info.backend);
        let max_binding = limits.max_storage_buffer_binding_size.min(limits.max_buffer_size);
        Ok(Gpu {
            device,
            queue,
            name,
            software: is_software,
            layout,
            display_layout,
            pipes,
            display,
            dummy,
            pool: Mutex::new(Vec::new()),
            staging: Mutex::new(Vec::new()),
            uploads: Default::default(),
            failed,
            slots: (Mutex::new(0), Condvar::new()),
            active: Default::default(),
            max_binding,
        })
    }

    /// Erreur de la carte survenue depuis l'ouverture : il faut repasser sur le processeur.
    pub fn failure(&self) -> Option<String> {
        self.failed.lock().expect("état de la carte").clone()
    }

    /// Rend un graphe en image flottante (export, tests).
    pub fn render(&self, node: Node) -> Result<Frame, String> {
        let (w, h, data) = self.frame(node, |x, img| {
            let (w, h) = (img.w, img.h);
            let data = x.read(&img.buf, image_bytes(w, h))?;
            x.free(img);
            Ok((w, h, data))
        })?;
        // Conversion après avoir libéré la place sur la carte.
        let threads = threads_for((w * h) as usize, self.active.load(Ordering::Relaxed));
        Ok(bytes_frame(w, h, &data, threads))
    }

    /// Rend un graphe en pixels pour l'écran de l'éditeur, et en HDR le signal des oscilloscopes.
    pub fn render_display(&self, node: Node, hdr: Option<&Hdr>) -> Result<Picture, String> {
        let (size, shown, signal) = self.frame(node, |x, img| {
            let shown = x.display(&img, hdr.map_or(0, |_| 1), hdr)?;
            let signal = match hdr {
                Some(h) => Some(x.display(&img, 2, Some(h))?),
                None => None,
            };
            let size = [img.w as usize, img.h as usize];
            x.free(img);
            Ok((size, shown, signal))
        })?;
        let image = |data: Vec<u8>| egui::ColorImage::from_rgba_premultiplied(size, &data[..size[0] * size[1] * 4]);
        Ok((image(shown), signal.map(image)))
    }

    /// Une image : ses sources préparées, puis une place sur la carte pour calculer `node` et
    /// relire le résultat avec `f` ; les erreurs de la carte relevées.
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
        // Les sources identiques (flou de mouvement d'une image fixe, même image de la vidéo)
        // ne sont envoyées qu'une fois.
        let (sources, frames) = Sources::find(&node);
        let need = sources.peak;
        let (lock, cv) = &self.slots;
        {
            let mut used = lock.lock().expect("places sur la carte");
            while *used > 0 && *used + need > BUDGET {
                used = cv.wait(used).expect("places sur la carte");
            }
            *used += need;
        }
        let oom = self.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let validation = self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        let mut x = Exec { gpu: self, enc: self.encoder(), dead: Vec::new(), staged: Vec::new(), sources };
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
        *lock.lock().expect("places sur la carte") -= need;
        cv.notify_all();
        if let Some(e) = errors.into_iter().flatten().next() {
            let msg = e.to_string();
            self.failed.lock().expect("état de la carte").get_or_insert_with(|| msg.clone());
            return Err(msg);
        }
        result
    }

    fn encoder(&self) -> wgpu::CommandEncoder {
        self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("image") })
    }

    fn pipe(&self, entry: &str) -> &wgpu::ComputePipeline {
        &self.pipes.iter().find(|(e, _)| *e == entry).expect("passe connue").1
    }

    /// Un tampon d'envoi de [`STAGING`] octets, prêt à écrire.
    fn upload_buffer(&self) -> wgpu::Buffer {
        // Récupère les tampons que la carte a fini de lire.
        let _ = self.device.poll(wgpu::PollType::Poll);
        if let Some(b) = self.uploads.lock().expect("tampons d'envoi").pop() {
            return b;
        }
        self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("envoi"),
            size: STAGING,
            usage: wgpu::BufferUsages::MAP_WRITE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: true,
        })
    }

    /// Tampon d'image d'au moins `bytes` octets (réserve, sinon neuf).
    fn take(&self, bytes: u64) -> wgpu::Buffer {
        let mut pool = self.pool.lock().expect("réserve d'images");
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

    /// Rend des tampons à la réserve (seulement après l'envoi des commandes qui s'en servent).
    fn give(&self, bufs: impl IntoIterator<Item = wgpu::Buffer>) {
        let mut pool = self.pool.lock().expect("réserve d'images");
        for b in bufs {
            pool.push(b);
        }
        // Les plus anciens partent d'abord si la réserve grossit trop.
        let mut total: u64 = pool.iter().map(|b| b.size()).sum();
        while total > POOL_BYTES && !pool.is_empty() {
            total -= pool.remove(0).size();
        }
    }
}

/// Deux images identiques ? Une centaine de pixels répartis d'abord : deux images différentes
/// sont écartées sans tout comparer.
fn same(a: &Frame, b: &Frame) -> bool {
    if a.size() != b.size() {
        return false;
    }
    let (pa, pb) = (a.pixels(), b.pixels());
    let step = (pa.len() / 97).max(1);
    (0..pa.len()).step_by(step).all(|i| pa[i] == pb[i]) && pa == pb
}

/// Une image sur la carte : `w × h` pixels RVBA flottants.
struct Img {
    buf: wgpu::Buffer,
    w: u32,
    h: u32,
    /// Source envoyée une fois et lue à plusieurs endroits : rendue à la fin de l'image.
    shared: bool,
}

/// Sources d'un graphe, prêtes à envoyer : leurs octets, sans doublons.
struct Sources {
    /// Pour chaque source, dans l'ordre où [`Exec::exec`] les rencontre : son envoi.
    order: Vec<usize>,
    next: usize,
    data: Vec<Upload>,
    /// Mémoire vidéo estimée au plus fort du calcul : les sources, et quelques images de la
    /// plus grande taille du graphe pour les étapes intermédiaires.
    peak: u64,
}

struct Upload {
    w: u32,
    h: u32,
    uses: usize,
    /// La source sur la carte.
    buf: Option<wgpu::Buffer>,
}

impl Sources {
    /// Les sources de `node`, et les images à envoyer (une par source distincte).
    fn find(node: &Node) -> (Sources, Vec<&Frame>) {
        fn collect<'a>(node: &'a Node, out: &mut Vec<&'a Frame>, largest: &mut u64) {
            let mut collect = |n, out: &mut Vec<&'a Frame>| collect(n, out, largest);
            match node {
                Node::Image(f) => out.push(f),
                Node::Downscale { input, width, height } | Node::Place { input, width, height, .. } => {
                    collect(input, out);
                    *largest = (*largest).max(image_bytes(*width, *height));
                }
                Node::Stack { width, height, layers } => {
                    layers.iter().for_each(|l| collect(&l.0, out));
                    *largest = (*largest).max(image_bytes(*width, *height));
                }
                Node::Grade { input, .. } | Node::Fx { input, .. } | Node::Gain { input, .. } => collect(input, out),
                Node::Transition { a, b, .. } => {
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
        let mut unique: Vec<(&Frame, usize)> = Vec::new();
        let order = frames
            .into_iter()
            .map(|f| match unique.iter().position(|(u, _)| same(u, f)) {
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
        let data: Vec<Upload> = unique.iter().map(|(f, uses)| Upload { w: f.width(), h: f.height(), uses: *uses, buf: None }).collect();
        let sources: u64 = data.iter().map(|u| image_bytes(u.w, u.h)).sum();
        let largest = data.iter().map(|u| image_bytes(u.w, u.h)).fold(largest, u64::max);
        (Sources { order, next: 0, data, peak: sources + 5 * largest }, unique.into_iter().map(|(f, _)| f).collect())
    }

    /// La prochaine source du graphe (son envoi), dans l'ordre de parcours.
    fn next(&mut self) -> Option<usize> {
        let i = self.order.get(self.next).copied();
        self.next += 1;
        i
    }
}

fn image_bytes(w: u32, h: u32) -> u64 {
    (w as u64 * h as u64 * 16).max(16)
}

/// Exécution d'un graphe : les passes s'enregistrent dans `enc`, envoyé à la fin ou quand une
/// image doit redescendre.
struct Exec<'g> {
    gpu: &'g Gpu,
    enc: wgpu::CommandEncoder,
    /// Images mortes depuis le dernier envoi : réutilisables par les passes de cet envoi
    /// (les commandes s'exécutent dans l'ordre), pas pour un envoi de pixels.
    dead: Vec<wgpu::Buffer>,
    /// Tampons d'envoi utilisés par les commandes en cours d'enregistrement.
    staged: Vec<wgpu::Buffer>,
    sources: Sources,
}

impl Exec<'_> {
    fn alloc(&mut self, w: u32, h: u32) -> Result<Img, String> {
        let bytes = image_bytes(w, h);
        if bytes > self.gpu.max_binding {
            return Err(format!("image de {w}×{h} trop grande pour la carte"));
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

    /// Source du graphe, déjà envoyée (partagée si elle revient plusieurs fois).
    fn source(&mut self, frame: Frame) -> Result<Img, String> {
        let Some(i) = self.sources.next() else { return self.upload(&frame) };
        let u = &mut self.sources.data[i];
        let found = match &u.buf {
            Some(buf) if (u.w, u.h) == frame.size() && u.uses > 1 => Some(Img { buf: buf.clone(), w: u.w, h: u.h, shared: true }),
            Some(_) if (u.w, u.h) == frame.size() => u.buf.take().map(|buf| Img { buf, w: u.w, h: u.h, shared: false }),
            _ => None,
        };
        match found {
            Some(img) => Ok(img),
            None => self.upload(&frame),
        }
    }

    fn upload(&mut self, frame: &Frame) -> Result<Img, String> {
        let (w, h) = frame.size();
        Ok(Img { buf: self.send(frame)?, w, h, shared: false })
    }

    /// Envoie une image dans un tampon neuf ou de la réserve : écrite dans des tampons d'envoi,
    /// puis recopiée par la carte avant les passes suivantes.
    fn send(&mut self, frame: &Frame) -> Result<wgpu::Buffer, String> {
        let (w, h) = frame.size();
        let bytes = image_bytes(w, h);
        if bytes > self.gpu.max_binding {
            return Err(format!("image de {w}×{h} trop grande pour la carte"));
        }
        let buf = self.gpu.take(bytes);
        const PIXELS: usize = STAGING as usize / 16;
        for (k, px) in frame.pixels().chunks(PIXELS).enumerate() {
            let n = px.len() as u64 * 16;
            let staging = self.gpu.upload_buffer();
            write_pixels(staging.get_mapped_range_mut(..n).map_err(|e| e.to_string())?.slice(..), px);
            staging.unmap();
            self.enc.copy_buffer_to_buffer(&staging, 0, &buf, k as u64 * STAGING, n);
            self.staged.push(staging);
        }
        Ok(buf)
    }

    /// Envoie les commandes enregistrées ; les images mortes retournent à la réserve.
    fn submit(&mut self) -> wgpu::SubmissionIndex {
        let enc = std::mem::replace(&mut self.enc, self.gpu.encoder());
        let index = self.gpu.queue.submit([enc.finish()]);
        self.gpu.give(self.dead.drain(..));
        // Les tampons d'envoi reviennent dans la réserve quand la carte les a lus.
        for staging in self.staged.drain(..) {
            let (pool, b) = (self.gpu.uploads.clone(), staging.clone());
            staging.map_async(wgpu::MapMode::Write, .., move |r| {
                let mut pool = pool.lock().expect("tampons d'envoi");
                if r.is_ok() && pool.len() < STAGING_KEPT {
                    pool.push(b);
                }
            });
        }
        index
    }

    /// Relit `bytes` octets d'un tampon (attend la fin des calculs).
    fn read(&mut self, buf: &wgpu::Buffer, bytes: u64) -> Result<Vec<u8>, String> {
        let staging = {
            let mut pool = self.gpu.staging.lock().expect("réserve de relecture");
            match pool.iter().position(|b| b.size() == bytes) {
                Some(i) => pool.swap_remove(i),
                None => self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("relecture"),
                    size: bytes,
                    usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }),
            }
        };
        self.enc.copy_buffer_to_buffer(buf, 0, &staging, 0, bytes);
        let index = self.submit();
        let (tx, rx) = std::sync::mpsc::channel();
        staging.slice(..).map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        self.gpu.device.poll(wgpu::PollType::Wait { submission_index: Some(index), timeout: Some(Duration::from_secs(20)) }).map_err(|e| e.to_string())?;
        let mut mapped = None;
        for _ in 0..2000 {
            match rx.try_recv() {
                Ok(r) => {
                    mapped = Some(r);
                    break;
                }
                Err(_) => {
                    let _ = self.gpu.device.poll(wgpu::PollType::Poll);
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        }
        match mapped {
            Some(Ok(())) => {}
            Some(Err(e)) => return Err(e.to_string()),
            None => return Err("la carte graphique ne répond plus".into()),
        }
        let data = staging.get_mapped_range(..).map_err(|e| e.to_string())?.to_vec();
        staging.unmap();
        let mut pool = self.gpu.staging.lock().expect("réserve de relecture");
        if pool.len() < 8 {
            pool.push(staging);
        }
        Ok(data)
    }

    fn download(&mut self, img: Img) -> Result<Frame, String> {
        let data = self.read(&img.buf, image_bytes(img.w, img.h))?;
        let frame = bytes_frame(img.w, img.h, &data, threads_for((img.w * img.h) as usize, 1));
        self.free(img);
        Ok(frame)
    }

    /// Une passe : `out` ← `entry`(`a`, `b`) avec ses réglages (à partir de `K`) et ses tables.
    fn pass(&mut self, entry: &str, out: &Img, a: Option<&Img>, b: Option<&Img>, params: &[f32], tables: &[f32]) {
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
        cp.set_pipeline(self.gpu.pipe(entry));
        cp.set_bind_group(0, &bg, &[]);
        cp.dispatch_workgroups(out.w.div_ceil(16), out.h.div_ceil(16), 1);
    }

    /// Passe à une entrée vers une nouvelle image de même taille ; `a` est libérée.
    fn map(&mut self, entry: &str, a: Img, params: &[f32], tables: &[f32]) -> Result<Img, String> {
        let out = self.alloc(a.w, a.h)?;
        self.pass(entry, &out, Some(&a), None, params, tables);
        self.free(a);
        Ok(out)
    }

    /// Calcule `input` sur la carte, puis `f` sur le processeur (calcul pas encore porté).
    fn on_cpu(&mut self, input: Node, f: impl FnOnce(&mut Frame)) -> Result<Img, String> {
        let mut frame = match input {
            Node::Image(frame) => {
                self.sources.next();
                frame
            }
            other => {
                let img = self.exec(other)?;
                self.download(img)?
            }
        };
        f(&mut frame);
        self.upload(&frame)
    }

    fn exec(&mut self, node: Node) -> Result<Img, String> {
        match node {
            Node::Image(frame) => self.source(frame),
            Node::Downscale { input, width, height } => {
                let a = self.exec(*input)?;
                let out = self.alloc(width, height)?;
                self.pass("downscale", &out, Some(&a), None, &[], &[]);
                self.free(a);
                Ok(out)
            }
            Node::Grade { input, op, view } => match (view, op.gpu()) {
                (None, Some(block)) => {
                    let a = self.exec(*input)?;
                    self.map("grade", a, &block.params, &block.tables)
                }
                _ => self.on_cpu(*input, |f| op.apply_with(f, view)),
            },
            Node::Fx { input, fx, params, ctx } => {
                let p = Params::new(fx.info().params, &params);
                match fx.kernel(&p, &ctx) {
                    Some(k) => {
                        let a = self.exec(*input)?;
                        self.fx(k, a)
                    }
                    None => self.on_cpu(*input, |f| fx.apply(f, &p, &ctx)),
                }
            }
            Node::Place { input, rect, stretch, width, height } => {
                let a = self.exec(*input)?;
                let (mut sx, mut sy) = (width as f64 / rect.width, height as f64 / rect.height);
                if !stretch {
                    let s = sx.min(sy);
                    (sx, sy) = (s, s);
                }
                let (sin, cos) = rect.rotation.to_radians().sin_cos();
                let n = ((1.0 / sx.min(sy)).ceil() as usize).clamp(1, 4);
                let out = self.alloc(width, height)?;
                let params = [sx as f32, sy as f32, sin as f32, cos as f32, rect.center_x as f32, rect.center_y as f32, n as f32];
                self.pass("place", &out, Some(&a), None, &params, &[]);
                self.free(a);
                Ok(out)
            }
            Node::Transition { a, b, fx, params, progress, ctx } => {
                let kind = match &fx {
                    None => Some(Transition::CrossFade),
                    Some(t) => t.builtin(&Params::new(t.info().params, &params), &ctx),
                };
                let (ia, ib) = (self.exec(*a)?, self.exec(*b)?);
                match kind {
                    Some(tr) => {
                        let out = self.alloc(ia.w, ia.h)?;
                        self.pass("transition", &out, Some(&ia), Some(&ib), &transition_params(tr, progress, ia.w, ia.h), &[]);
                        self.free(ia);
                        self.free(ib);
                        Ok(out)
                    }
                    None => {
                        let t = fx.expect("transition sans équivalent GPU");
                        let (fa, fb) = (self.download(ia)?, self.download(ib)?);
                        self.upload(&t.apply(&fa, &fb, progress, &Params::new(t.info().params, &params), &ctx))
                    }
                }
            }
            Node::Gain { input, gain } => {
                let a = self.exec(*input)?;
                self.map("gain", a, &[gain], &[])
            }
            Node::Stack { width, height, layers } => {
                let out = self.alloc(width, height)?;
                self.pass("fill", &out, None, None, &[0.0, 0.0, 0.0, 1.0], &[]);
                for (node, opacity, mode) in layers {
                    let layer = self.exec(node)?;
                    let mode = match mode {
                        BlendMode::SourceAlpha => 0.0,
                        BlendMode::Add => 1.0,
                        BlendMode::Multiply => 2.0,
                        BlendMode::Screen => 3.0,
                    };
                    self.pass("composite", &out, Some(&layer), None, &[opacity, mode], &[]);
                    self.free(layer);
                }
                Ok(out)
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
                        None => sub,
                        Some(a) => {
                            let out = self.alloc(a.w, a.h)?;
                            self.pass("add", &out, Some(&a), Some(&sub), &[], &[]);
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
                self.map("gain", acc, &[1.0 / n], &[])
            }
        }
    }

    /// Flou gaussien séparable de `a` (gardée).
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
            FxKernel::ChromaKey { kb, kr, tolerance, softness } => self.map("fx_chroma_key", a, &[kb, kr, tolerance, softness], &[]),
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
        }
    }

    /// Pixels 8 bits (RVBA) pour l'écran : `mode` 0 SDR, 1 aperçu HDR, 2 signal HDR.
    fn display(&mut self, img: &Img, mode: u32, hdr: Option<&Hdr>) -> Result<Vec<u8>, String> {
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
            let mut cp = self.enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("affichage"), timestamp_writes: None });
            cp.set_pipeline(&self.gpu.display);
            cp.set_bind_group(0, &bg, &[]);
            cp.dispatch_workgroups(w.div_ceil(16), h.div_ceil(16), 1);
        }
        let data = self.read(&out, bytes)?;
        self.gpu.give([out]);
        Ok(data)
    }
}

/// Réglages de la passe `transition` (voir `kernels.wgsl`).
fn transition_params(t: Transition, progress: f32, w: u32, h: u32) -> Vec<f32> {
    let (wf, hf) = (w as f32, h as f32);
    match t {
        Transition::CrossFade => vec![0.0, progress],
        Transition::DipToColor { color } => vec![1.0, progress, color.r, color.g, color.b, color.a],
        Transition::LinearWipe { angle, feather } => {
            let (sin, cos) = angle.to_radians().sin_cos();
            vec![2.0, progress, sin, cos, feather]
        }
        Transition::Iris { feather } => vec![3.0, progress, feather],
        Transition::ClockWipe { feather } => vec![4.0, progress, feather],
        Transition::Push { direction } => {
            let (dx, dy) = match direction {
                Direction::Left => (-wf, 0.0),
                Direction::Right => (wf, 0.0),
                Direction::Up => (0.0, -hf),
                Direction::Down => (0.0, hf),
            };
            vec![5.0, progress, dx, dy]
        }
        Transition::Zoom { amount, blur_samples } => vec![6.0, progress, amount, blur_samples as f32],
    }
}

/// Carte partagée par l'éditeur, ouverte en arrière-plan au démarrage.
#[derive(Clone, Default)]
pub struct Shared {
    state: Arc<Mutex<State>>,
    /// Moteur choisi : carte graphique (si elle est prête) ou processeur.
    pub enabled: Arc<AtomicBool>,
}

#[derive(Default)]
enum State {
    #[default]
    Opening,
    Ready(Arc<Gpu>),
    Unavailable(String),
}

impl Shared {
    /// Ouvre la carte sur un fil à part (la compilation des shaders prend un moment) ;
    /// `enabled` : moteur choisi. `RUSTYVEG_GPU=0` ou `1` impose le processeur ou la carte.
    pub fn open(ctx: &egui::Context, enabled: bool) -> Shared {
        let shared = Shared::default();
        let enabled = match std::env::var("RUSTYVEG_GPU").as_deref() {
            Ok("0") => false,
            Ok("1") => true,
            _ => enabled,
        };
        shared.enabled.store(enabled, Ordering::Relaxed);
        let (state, ctx) = (shared.state.clone(), ctx.clone());
        let _ = std::thread::Builder::new().name("carte-graphique".into()).spawn(move || {
            let opened = std::panic::catch_unwind(|| Gpu::new(false)).unwrap_or_else(|_| Err("le pilote graphique a planté à l'ouverture".into()));
            *state.lock().expect("carte graphique") = match opened {
                Ok(g) => {
                    eprintln!("Rendu sur la carte graphique : {}", g.name);
                    State::Ready(Arc::new(g))
                }
                Err(e) => {
                    eprintln!("Carte graphique indisponible, rendu sur le processeur : {e}");
                    State::Unavailable(e)
                }
            };
            ctx.request_repaint();
        });
        shared
    }

    /// La carte, si elle est prête, choisie et sans erreur.
    pub fn get(&self) -> Option<Arc<Gpu>> {
        if !self.enabled.load(Ordering::Relaxed) {
            return None;
        }
        match &*self.state.lock().expect("carte graphique") {
            State::Ready(g) if g.failure().is_none() => Some(g.clone()),
            _ => None,
        }
    }

    /// Image `index` de la timeline, sur la carte si possible (sinon sur le processeur) ;
    /// `true` si la carte l'a rendue.
    pub fn render_frame(&self, project: &Project, rt: &Runtime, index: i64, q: Quality) -> (Frame, bool) {
        if let Some(g) = self.get()
            && let Ok(frame) = g.render(plan_frame(project, rt, index, q))
        {
            return (frame, true);
        }
        (rveg_engine::render_frame(project, rt, index, q), false)
    }

    /// Image `index` prête pour l'écran de l'éditeur (voir [`crate::preview`]).
    pub fn render_display(&self, project: &Project, rt: &Runtime, index: i64, q: Quality) -> (Picture, bool) {
        let hdr = project.settings.hdr.as_ref();
        if let Some(g) = self.get()
            && let Ok(picture) = g.render_display(plan_frame(project, rt, index, q), hdr)
        {
            return (picture, true);
        }
        let frame = rveg_engine::render_frame(project, rt, index, q);
        ((crate::preview::display_image(&frame, hdr), hdr.map(|h| crate::preview::signal_image(&frame, h))), false)
    }

    /// La carte est-elle encore en cours d'ouverture ?
    pub fn opening(&self) -> bool {
        matches!(*self.state.lock().expect("carte graphique"), State::Opening)
    }

    /// Pour la barre d'état : (prête à l'emploi, description).
    pub fn status(&self) -> (bool, String) {
        match &*self.state.lock().expect("carte graphique") {
            State::Opening => (false, "Ouverture de la carte graphique…".into()),
            State::Unavailable(e) => (false, format!("Carte graphique indisponible : {e}")),
            State::Ready(g) => match g.failure() {
                Some(e) => (false, format!("Erreur de la carte graphique, rendu sur le processeur : {e}")),
                None if g.software => (true, format!("{} (rendu logiciel)", g.name)),
                None => (true, g.name.clone()),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_core::params::values;
    use rveg_core::{Curve, Envelope, FrameRate, PluginRef, Time};
    use rveg_engine::model::*;
    use rveg_engine::{plan_at, run};
    use rveg_video::PanCrop;
    use rveg_video::color::{ColorSpace, Grade, Wheel};
    use rveg_video::CropRect;

    /// Un seul essai GPU à la fois : plusieurs rendus logiciels (WARP) ouverts ensemble dans le
    /// même programme ont planté sur les machines d'intégration GitHub (violation d'accès).
    static SEUL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// La carte d'un essai et son tour : la carte est fermée avant de rendre la main.
    struct Essai {
        gpu: Gpu,
        _tour: std::sync::MutexGuard<'static, ()>,
    }

    impl std::ops::Deref for Essai {
        type Target = Gpu;
        fn deref(&self) -> &Gpu {
            &self.gpu
        }
    }

    /// La carte de la machine. Le rendu logiciel (WARP) seulement avec RUSTYVEG_GPU_LOGICIEL=1 ;
    /// l'essai échoue alors s'il ne peut pas l'ouvrir, pour que la CI ne le saute pas en silence.
    fn gpu() -> Option<Essai> {
        let tour = SEUL.lock().unwrap_or_else(|e| e.into_inner());
        let software = std::env::var_os("RUSTYVEG_GPU_LOGICIEL").is_some();
        match Gpu::new(software) {
            Ok(gpu) => {
                eprintln!("essai sur {}", gpu.name);
                Some(Essai { gpu, _tour: tour })
            }
            Err(e) if software => panic!("RUSTYVEG_GPU_LOGICIEL=1, mais le rendu logiciel ne s'ouvre pas : {e}"),
            Err(e) => {
                eprintln!("pas de carte graphique, test ignoré : {e}");
                None
            }
        }
    }

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    /// Écart moyen et maximal entre deux images.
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
        p.add_media("horloge", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.clock", Default::default()), width: 160, height: 90 })
    }

    /// Le même instant rendu par les deux moteurs.
    fn compare(g: &Gpu, p: &Project, t: Time, q: Quality, tol: (f32, f32), what: &str) {
        let rt = Runtime::for_project(p);
        let cpu = run(plan_at(p, &rt, t, q));
        let gpu = g.render(plan_at(p, &rt, t, q)).unwrap_or_else(|e| panic!("{what} : {e}"));
        let (mean, max) = diff(&cpu, &gpu);
        assert!(mean <= tol.0 && max <= tol.1, "{what} : écart moyen {mean}, maximal {max}");
    }

    const TIGHT: (f32, f32) = (2e-5, 2e-3);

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
        compare(&g, &p, s(0.25), Quality::FULL, TIGHT, "fondu d'entrée, Pan/Crop tourné, piste en mode écran");
        for (id, params) in [
            ("rveg.crossfade", values([])),
            ("rveg.dip_to_color", values([])),
            ("rveg.linear_wipe", values([("angle", 30.0.into())])),
            ("rveg.iris", values([])),
            ("rveg.clock_wipe", values([])),
            ("rveg.push", values([])),
            ("rveg.zoom", values([])),
        ] {
            p.video_tracks[1].events[1].transition = Some(PluginRef::new(id, params));
            compare(&g, &p, s(1.4), Quality::FULL, TIGHT, id);
        }
        for mode in [BlendMode::SourceAlpha, BlendMode::Add, BlendMode::Multiply] {
            p.video_tracks[0].blend = mode;
            compare(&g, &p, s(1.7), Quality::preview(0.5), TIGHT, &format!("aperçu ½, mode {mode:?}"));
        }
        // Avant / après et flou de mouvement.
        let split = Quality { compare: Some(0.4), ..Quality::FULL };
        compare(&g, &p, s(0.7), split, TIGHT, "avant / après");
        p.settings.motion_blur = Some(MotionBlur { samples: 3, shutter: 0.5 });
        let rt = Runtime::for_project(&p);
        let (cpu, gpu) = (run(plan_frame(&p, &rt, 20, Quality::FULL)), g.render(plan_frame(&p, &rt, 20, Quality::FULL)).unwrap());
        let (mean, max) = diff(&cpu, &gpu);
        assert!(mean <= TIGHT.0 && max <= TIGHT.1, "flou de mouvement : {mean} {max}");
    }

    #[test]
    fn shared_and_large_sources_match_the_cpu() {
        let Some(g) = gpu() else { return };
        let mut p = project(160, 90);
        // 1600 × 900 : 23 Mo, envoyés en deux morceaux.
        let big = p.add_media("grande", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.landscape", Default::default()), width: 1600, height: 900 });
        let ids: Vec<Id> = (0..4).map(|_| p.new_id()).collect();
        let mut v1 = VideoTrack::new(ids[0], "V1");
        v1.add(VideoEvent::new(ids[1], big, Time::ZERO, s(2.0)).with_fx(PluginRef::new("rveg.invert", values([("amount", 0.0.into())]))));
        let mut v2 = VideoTrack::new(ids[2], "V2");
        v2.opacity = 0.5.into();
        v2.add(VideoEvent::new(ids[3], big, Time::ZERO, s(2.0)).with_pan_crop(PanCrop::new(Envelope::constant(CropRect::full(1600, 900).zoom(2.0)))));
        p.video_tracks.push(v2);
        p.video_tracks.push(v1);
        p.settings.motion_blur = Some(MotionBlur { samples: 4, shutter: 0.5 });
        let rt = Runtime::for_project(&p);
        // Image fixe, deux pistes, quatre instants : une seule source envoyée.
        let plan = plan_frame(&p, &rt, 10, Quality::FULL);
        let (sources, frames) = Sources::find(&plan);
        assert_eq!((frames.len(), sources.order.len()), (1, 8));
        let (cpu, gpu) = (run(plan_frame(&p, &rt, 10, Quality::FULL)), g.render(plan_frame(&p, &rt, 10, Quality::FULL)).unwrap());
        let (mean, max) = diff(&cpu, &gpu);
        assert!(mean <= TIGHT.0 && max <= TIGHT.1, "source partagée : {mean} {max}");
        // Sans flou : la grande source passe aussi par le repli processeur (code temporel).
        p.settings.motion_blur = None;
        p.video_tracks[1].events[0].fx.push(PluginRef::new("rveg.timecode", values([])));
        compare(&g, &p, s(0.5), Quality::FULL, TIGHT, "grande source et repli processeur");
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
            ("rveg.chroma_key", values([("key", [0.3, 0.5, 0.8, 1.0].into())])),
            ("rveg.vignette", values([])),
            ("rveg.pixelate", values([("size", 6.0.into())])),
            ("rveg.shake", values([("rotation", 3.0.into())])),
            ("rveg.timecode", values([])),
        ];
        for (id, params) in cases {
            p.video_tracks[0].events[0].fx = vec![PluginRef::new(id, params)];
            compare(&g, &p, s(0.6), Quality::FULL, TIGHT, id);
            compare(&g, &p, s(0.6), Quality::preview(0.5), TIGHT, &format!("{id} en aperçu ½"));
        }
        // Sur la piste et la sortie aussi.
        p.video_tracks[0].events[0].fx.clear();
        p.video_tracks[0].fx = vec![PluginRef::new("rveg.vignette", values([]))];
        p.video_output_fx = vec![PluginRef::new("rveg.timecode", values([])), PluginRef::new("rveg.sepia", values([]))];
        compare(&g, &p, s(0.6), Quality::FULL, TIGHT, "effets de piste et de sortie");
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
        // Sortie HDR (rendus linéaire, épaulement, HLG).
        for (space, transfer) in [(ColorSpace::Pq, rveg_video::color::HdrTransfer::Pq), (ColorSpace::SLog3, rveg_video::color::HdrTransfer::Pq), (ColorSpace::Hlg, rveg_video::color::HdrTransfer::Hlg)] {
            p.settings.hdr = Some(Hdr { transfer, peak: 1000.0 });
            p.video_tracks[0].events[0].grade = Some(Grade { input: space, ..Grade::default() });
            compare(&g, &p, s(0.5), Quality::FULL, (2e-4, 6e-3), &format!("HDR depuis {}", space.short()));
        }
        p.settings.hdr = None;
        // LUT 3D et 1D (source et sortie), par un fichier .cube.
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
        // Piste et sortie, et une couche de correction (calculée sur le processeur).
        p.video_tracks[0].events[0].grade = None;
        p.video_tracks[0].grade = Some(look.clone());
        p.video_output_grade = Some(Grade { saturation: Envelope::constant(0.5), ..Grade::default() });
        compare(&g, &p, s(0.5), Quality::FULL, (2e-4, 6e-3), "piste et sortie");
        use rveg_video::secondary::{Layer, Window, WindowKind};
        let layer = Layer { windows: vec![Window::new(WindowKind::Ellipse)], correction: Grade { saturation: Envelope::constant(0.0), ..Grade::default() }, ..Layer::default() };
        p.video_tracks[0].grade = Some(Grade { layers: vec![layer], ..look });
        compare(&g, &p, s(0.5), Quality::FULL, (2e-4, 6e-3), "couche de correction (repli processeur)");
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
            let (shown, signal) = g.render_display(plan_at(&p, &rt, s(0.5), Quality::FULL), hdr.as_ref()).unwrap();
            let want = crate::preview::display_image(&frame, hdr.as_ref());
            let close = |a: &egui::ColorImage, b: &egui::ColorImage| a.pixels().iter().zip(b.pixels()).all(|(x, y)| (0..3).all(|k| x[k].abs_diff(y[k]) <= 1));
            assert_eq!(shown.resolution(), want.resolution());
            assert!(close(&shown, &want), "aperçu {hdr:?}");
            assert_eq!(signal.is_some(), hdr.is_some());
            if let (Some(sig), Some(h)) = (signal, hdr.as_ref()) {
                assert!(close(&sig, &crate::preview::signal_image(&frame, h)), "signal HDR");
            }
        }
    }
}
