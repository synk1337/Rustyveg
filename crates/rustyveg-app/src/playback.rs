//! Lecture temps réel : l'audio est l'horloge maîtresse.
//!
//! Trois fils se partagent le travail :
//! - l'**interface** demande lecture, arrêt et vitesse (`J` / `K` / `L`), et lit la position ;
//! - le fil de **rendu** mixe le projet bloc par bloc, le rééchantillonne à la fréquence de la
//!   carte son et à la vitesse demandée (ralenti, accéléré, marche arrière), puis dépose le
//!   résultat dans un anneau de tranches préallouées ;
//! - le fil **audio** (cpal) ne fait que recopier ces tranches : ni verrou, ni allocation, ni
//!   calcul. Un projet trop lourd fait manquer des tranches (un silence) ; il ne bloque jamais la
//!   carte son.
//!
//! La position de lecture est celle de la dernière tranche envoyée à la carte son. La vidéo la
//! suit (et saute des images si l'aperçu ne suit pas), jamais l'inverse.
//!
//! Sans carte son utilisable, une horloge murale prend le relais (lecture muette).

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use rveg_audio::AudioBuffer;
use rveg_core::Time;
use rveg_engine::render_audio::BLOCK;
use rveg_engine::{AudioRenderer, Levels, Project, Runtime};

/// Trames de sortie par tranche de l'anneau.
const CHUNK: usize = 256;
/// Tranches de l'anneau : ~85 ms d'avance à 48 kHz, le délai avant qu'un réglage s'entende.
const SLOTS: usize = 16;
/// Au-delà de cette vitesse, la navette est muette : le mixage coûterait cher pour un son
/// inaudible.
pub const MAX_AUDIBLE_SPEED: f64 = 2.0;

/// Anneau à un producteur (le fil de rendu écrit la tranche `head`) et un consommateur (le fil
/// audio lit la tranche `tail`), sans verrou. Tout y est atomique : pas de code `unsafe`.
struct Ring {
    /// Canaux de la carte son.
    channels: usize,
    /// `SLOTS` tranches de `CHUNK` trames entrelacées (bits des `f32`).
    data: Box<[AtomicU32]>,
    /// Par tranche : position du projet (échantillons, bits d'un `f64`) de sa première trame.
    start: Box<[AtomicU64]>,
    /// Par tranche : avance par trame en échantillons du projet (négative en marche arrière).
    step: Box<[AtomicU64]>,
    /// Par tranche : génération de lecture. Celle d'une génération dépassée est jetée.
    generation: Box<[AtomicU64]>,
    /// Tranches écrites depuis le début (compteur, jamais remis à zéro).
    head: AtomicUsize,
    /// Tranches entièrement lues.
    tail: AtomicUsize,
}

impl Ring {
    fn new(channels: usize) -> Ring {
        let atomics64 = || (0..SLOTS).map(|_| AtomicU64::new(0)).collect();
        Ring {
            channels,
            data: (0..SLOTS * CHUNK * channels).map(|_| AtomicU32::new(0)).collect(),
            start: atomics64(),
            step: atomics64(),
            generation: atomics64(),
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
        }
    }

    /// Le producteur peut-il écrire une tranche de plus ?
    fn has_room(&self) -> bool {
        self.head.load(Ordering::Relaxed) - self.tail.load(Ordering::Acquire) < SLOTS
    }

    /// Publie une tranche (côté rendu) : `samples` = `CHUNK` trames entrelacées.
    fn push(&self, samples: &[f32], start: f64, step: f64, generation: u64) {
        let head = self.head.load(Ordering::Relaxed);
        let slot = head % SLOTS;
        let base = slot * CHUNK * self.channels;
        for (d, s) in self.data[base..base + CHUNK * self.channels].iter().zip(samples) {
            d.store(s.to_bits(), Ordering::Relaxed);
        }
        self.start[slot].store(start.to_bits(), Ordering::Relaxed);
        self.step[slot].store(step.to_bits(), Ordering::Relaxed);
        self.generation[slot].store(generation, Ordering::Relaxed);
        self.head.store(head + 1, Ordering::Release);
    }
}

/// Ce que se partagent l'interface, le fil de rendu et le fil audio.
struct Shared {
    ring: Ring,
    playing: AtomicBool,
    /// Change à chaque départ, saut ou changement de vitesse.
    generation: AtomicU64,
    /// Départ (échantillons du projet) et vitesse (bits d'un `f64`) de la génération courante.
    from: AtomicI64,
    speed: AtomicU64,
    /// Position entendue, en échantillons du projet.
    position: AtomicI64,
    quit: AtomicBool,
    /// Projet à jouer : seuls l'interface et le fil de rendu y touchent, jamais le fil audio.
    content: Mutex<(Arc<Project>, Arc<Runtime>)>,
    /// Crêtes mixées depuis la dernière lecture par l'interface (vu-mètres).
    levels: Mutex<Levels>,
}

impl Shared {
    fn new(channels: usize, project: Arc<Project>, rt: Arc<Runtime>) -> Shared {
        Shared {
            ring: Ring::new(channels),
            playing: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            from: AtomicI64::new(0),
            speed: AtomicU64::new(1f64.to_bits()),
            position: AtomicI64::new(0),
            quit: AtomicBool::new(false),
            content: Mutex::new((project, rt)),
            levels: Mutex::new(Levels::default()),
        }
    }
}

pub struct Playback {
    shared: Arc<Shared>,
    stream: Option<cpal::Stream>,
    render: Option<JoinHandle<()>>,
    pub device: String,
    /// Horloge murale de secours : (instant de départ, position de départ).
    wall: Option<(Instant, i64)>,
    sample_rate: u32,
    /// Vitesse de la lecture en cours (1 = normale, négative = marche arrière).
    speed: f64,
    /// Où la lecture a commencé (Espace ramène le curseur ici, comme dans Vegas).
    pub started_at: Time,
}

impl Playback {
    pub fn new(project: Arc<Project>, rt: Arc<Runtime>) -> Playback {
        let sample_rate = project.settings.sample_rate;
        let output = pick_output(sample_rate);
        let channels = output.as_ref().map_or(2, |(_, config, _)| config.channels as usize);
        let shared = Arc::new(Shared::new(channels, project, rt));
        let started = output.and_then(|(device, config, name)| {
            let device_rate = config.sample_rate;
            let stream = build_stream(&device, config, shared.clone())?;
            let worker = shared.clone();
            let render = std::thread::Builder::new()
                .name("rustyveg-rendu-audio".into())
                .spawn(move || render_loop(&worker, device_rate))
                .map_err(|e| e.to_string())?;
            Ok((stream, render, name))
        });
        let (stream, render, device) = match started {
            Ok((s, r, name)) => (Some(s), Some(r), name),
            Err(e) => (None, None, format!("aucune sortie audio ({e}) : lecture muette")),
        };
        Playback { shared, stream, render, device, wall: None, sample_rate, speed: 1.0, started_at: Time::ZERO }
    }

    pub fn is_playing(&self) -> bool {
        self.shared.playing.load(Ordering::Relaxed)
    }

    /// Vitesse de la lecture en cours.
    pub fn speed(&self) -> f64 {
        self.speed
    }

    /// Nouveau contenu du projet (modifié pendant la lecture : entendu ~85 ms plus tard).
    pub fn update(&mut self, project: Arc<Project>, rt: Arc<Runtime>) {
        let rate = project.settings.sample_rate;
        {
            let mut content = self.shared.content.lock().expect("contenu audio");
            if Arc::ptr_eq(&content.0, &project) && Arc::ptr_eq(&content.1, &rt) {
                return;
            }
            *content = (project, rt);
        }
        // Autre fréquence : la position en échantillons change d'échelle ; on repart du même instant.
        if rate != self.sample_rate {
            let (t, playing) = (self.position(), self.is_playing());
            self.sample_rate = rate;
            if playing {
                let started_at = self.started_at;
                self.shuttle(t, self.speed);
                self.started_at = started_at;
            }
        }
    }

    /// Lecture à vitesse normale depuis `from`.
    pub fn play(&mut self, from: Time) {
        self.shuttle(from, 1.0);
        self.started_at = from;
    }

    /// Lecture depuis `from` à la vitesse `speed` (2 = deux fois plus vite, −1 = marche arrière).
    pub fn shuttle(&mut self, from: Time, speed: f64) {
        let pos = from.to_samples(self.sample_rate);
        if !self.is_playing() {
            self.started_at = from;
        }
        let sh = &self.shared;
        sh.from.store(pos, Ordering::Relaxed);
        sh.speed.store(speed.to_bits(), Ordering::Relaxed);
        sh.position.store(pos, Ordering::Relaxed);
        // La nouvelle génération publie départ et vitesse (Release) ; ce qui était déjà dans
        // l'anneau est jeté par le fil audio.
        sh.generation.fetch_add(1, Ordering::Release);
        sh.playing.store(true, Ordering::Release);
        self.speed = speed;
        self.wall = if self.stream.is_some() { None } else { Some((Instant::now(), pos)) };
        if let Some(r) = &self.render {
            r.thread().unpark();
        }
    }

    pub fn stop(&mut self) {
        self.shared.playing.store(false, Ordering::Release);
        self.wall = None;
    }

    /// Crêtes (maître et pistes) depuis l'appel précédent, pour les vu-mètres du mixeur.
    pub fn take_levels(&self) -> Levels {
        self.shared.levels.lock().map(|mut l| std::mem::take(&mut *l)).unwrap_or_default()
    }

    /// Position de lecture actuelle.
    pub fn position(&self) -> Time {
        let samples = match self.wall {
            Some((t0, p0)) => p0 + (t0.elapsed().as_secs_f64() * self.sample_rate as f64 * self.speed) as i64,
            None => self.shared.position.load(Ordering::Relaxed),
        };
        Time::from_samples(samples, self.sample_rate)
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        self.shared.playing.store(false, Ordering::Release);
        self.shared.quit.store(true, Ordering::Release);
        if let Some(s) = &self.stream {
            let _ = s.pause();
        }
        if let Some(r) = self.render.take() {
            r.thread().unpark();
            let _ = r.join();
        }
    }
}

/// Périphérique de sortie et configuration : la fréquence du projet si possible, sinon celle du
/// périphérique (avec rééchantillonnage).
fn pick_output(project_rate: u32) -> Result<(cpal::Device, cpal::StreamConfig, String), String> {
    let host = cpal::default_host();
    let device = host.default_output_device().ok_or("pas de périphérique de sortie")?;
    let name = device.description().map(|d| d.name().to_string()).unwrap_or_else(|_| "sortie audio".into());
    let default = device.default_output_config().map_err(|e| e.to_string())?;
    let config = device
        .supported_output_configs()
        .ok()
        .and_then(|mut it| {
            it.find(|c| c.sample_format() == cpal::SampleFormat::F32 && c.min_sample_rate() <= project_rate && project_rate <= c.max_sample_rate())
        })
        .map(|c| c.with_sample_rate(project_rate))
        .unwrap_or(default);
    let mut config = config.config();
    config.buffer_size = cpal::BufferSize::Default;
    let label = format!("{name} — {} Hz, {} canaux", config.sample_rate, config.channels);
    Ok((device, config, label))
}

fn build_stream(device: &cpal::Device, config: cpal::StreamConfig, shared: Arc<Shared>) -> Result<cpal::Stream, String> {
    // Tests automatiques : on avance sans rien envoyer aux haut-parleurs (lu une fois ici : le
    // fil audio, lui, n'alloue rien).
    let mute = std::env::var_os("RUSTYVEG_MUTE").is_some();
    let mut offset = 0usize;
    let stream = device
        .build_output_stream::<f32, _, _>(config, move |data: &mut [f32], _| fill(data, &shared, &mut offset, mute), |e| eprintln!("erreur audio : {e}"), None)
        .map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;
    Ok(stream)
}

/// Remplit le tampon de la carte son (fil audio) : recopie des tranches prêtes, rien d'autre.
/// `offset` : trames déjà lues dans la tranche courante.
fn fill(data: &mut [f32], shared: &Shared, offset: &mut usize, mute: bool) {
    data.fill(0.0);
    if !shared.playing.load(Ordering::Acquire) {
        return;
    }
    let ring = &shared.ring;
    let ch = ring.channels;
    let generation = shared.generation.load(Ordering::Acquire);
    let frames = data.len() / ch;
    let mut done = 0;
    let mut heard = None;
    while done < frames {
        let tail = ring.tail.load(Ordering::Relaxed);
        if tail == ring.head.load(Ordering::Acquire) {
            break; // rien de prêt : le reste est du silence
        }
        let slot = tail % SLOTS;
        if ring.generation[slot].load(Ordering::Relaxed) != generation {
            // Tranche d'avant un saut ou un changement de vitesse.
            *offset = 0;
            ring.tail.store(tail + 1, Ordering::Release);
            continue;
        }
        let n = (CHUNK - *offset).min(frames - done);
        let src = &ring.data[(slot * CHUNK + *offset) * ch..(slot * CHUNK + *offset + n) * ch];
        for (d, s) in data[done * ch..(done + n) * ch].iter_mut().zip(src) {
            *d = f32::from_bits(s.load(Ordering::Relaxed)).clamp(-1.0, 1.0);
        }
        *offset += n;
        done += n;
        let start = f64::from_bits(ring.start[slot].load(Ordering::Relaxed));
        let step = f64::from_bits(ring.step[slot].load(Ordering::Relaxed));
        heard = Some(start + *offset as f64 * step);
        if *offset == CHUNK {
            *offset = 0;
            ring.tail.store(tail + 1, Ordering::Release);
        }
    }
    if mute {
        data.fill(0.0);
    }
    // Pas de position périmée si l'interface vient de relancer la lecture ailleurs.
    if let Some(p) = heard.filter(|_| shared.generation.load(Ordering::Acquire) == generation) {
        shared.position.store(p.round() as i64, Ordering::Relaxed);
    }
}

/// Fil de rendu : garde l'anneau plein tant que la lecture dure.
fn render_loop(shared: &Shared, device_rate: u32) {
    let ring = &shared.ring;
    let mut mixdown = Mixdown::default();
    let mut chunk = vec![0.0f32; CHUNK * ring.channels];
    let mut generation = u64::MAX;
    let (mut pos, mut speed) = (0.0f64, 1.0f64);
    while !shared.quit.load(Ordering::Acquire) {
        if !shared.playing.load(Ordering::Acquire) {
            std::thread::park_timeout(Duration::from_millis(20));
            continue;
        }
        let g = shared.generation.load(Ordering::Acquire);
        if g != generation {
            generation = g;
            pos = shared.from.load(Ordering::Relaxed) as f64;
            speed = f64::from_bits(shared.speed.load(Ordering::Relaxed));
            mixdown.forget();
        }
        if !ring.has_room() {
            std::thread::park_timeout(Duration::from_millis(2));
            continue;
        }
        let (project, rt) = {
            let c = shared.content.lock().expect("contenu audio");
            (c.0.clone(), c.1.clone())
        };
        let step = speed * project.settings.sample_rate as f64 / device_rate as f64;
        let start = pos;
        let mut levels = Levels::default();
        mixdown.chunk(&project, &rt, &mut pos, step, speed.abs() <= MAX_AUDIBLE_SPEED, &mut chunk, ring.channels, &mut levels);
        if let Ok(mut l) = shared.levels.lock() {
            l.merge(&levels);
        }
        ring.push(&chunk, start, step, generation);
    }
}

/// Mixage du projet à n'importe quelle position fractionnaire, dans les deux sens : garde les
/// derniers blocs rendus (alignés sur `BLOCK`) et interpole entre deux échantillons.
#[derive(Default)]
struct Mixdown {
    renderer: AudioRenderer,
    /// (premier échantillon, bloc mixé), le plus récent en dernier.
    blocks: Vec<(i64, AudioBuffer)>,
    /// Dernier bloc rendu : le suivant est-il contigu (effets sans coupure) ?
    last: Option<i64>,
}

impl Mixdown {
    /// Oublie les blocs rendus (saut ou changement de vitesse). Un réglage modifié pendant la
    /// lecture, lui, s'entend dès le bloc suivant : les blocs gardés couvrent quelques ms.
    fn forget(&mut self) {
        self.blocks.clear();
        self.last = None;
    }

    /// Échantillon `i` du canal `ch` du mixage (silence avant le début).
    fn sample(&mut self, project: &Project, rt: &Runtime, levels: &mut Levels, i: i64, ch: usize) -> f32 {
        if i < 0 {
            return 0.0;
        }
        let start = i.div_euclid(BLOCK as i64) * BLOCK as i64;
        let k = match self.blocks.iter().position(|(s, _)| *s == start) {
            Some(k) => k,
            None => {
                // Bloc non contigu (marche arrière, saut) : les effets repartent de zéro.
                if self.last != Some(start - BLOCK as i64) {
                    self.renderer.reset();
                }
                let mut buf = if self.blocks.len() >= 3 { self.blocks.remove(0).1 } else { AudioBuffer::new(project.settings.channels, BLOCK) };
                self.renderer.render(project, rt, start, &mut buf);
                levels.merge(&self.renderer.take_levels());
                self.last = Some(start);
                self.blocks.push((start, buf));
                self.blocks.len() - 1
            }
        };
        let block = &self.blocks[k].1;
        if ch < block.channels() { block.channel(ch)[(i - start) as usize] } else { 0.0 }
    }

    /// Remplit `out` (trames entrelacées sur `out_channels`) depuis `pos`, qui avance de `step`
    /// échantillons du projet par trame. Sans son si `audible` est faux (navette rapide).
    #[allow(clippy::too_many_arguments)]
    fn chunk(&mut self, project: &Project, rt: &Runtime, pos: &mut f64, step: f64, audible: bool, out: &mut [f32], out_channels: usize, levels: &mut Levels) {
        let channels = project.settings.channels;
        for frame in out.chunks_exact_mut(out_channels) {
            if audible {
                let i = pos.floor() as i64;
                let t = (*pos - i as f64) as f32;
                let mut at = |ch: usize| {
                    let a = self.sample(project, rt, levels, i, ch);
                    let b = self.sample(project, rt, levels, i + 1, ch);
                    a + (b - a) * t
                };
                if out_channels == 1 && channels >= 2 {
                    frame[0] = 0.5 * (at(0) + at(1));
                } else {
                    for (oc, v) in frame.iter_mut().enumerate() {
                        *v = if oc < channels { at(oc) } else { 0.0 };
                    }
                }
            } else {
                frame.fill(0.0);
            }
            *pos += step;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared(channels: usize) -> Shared {
        let project = Arc::new(Project::new(Default::default()));
        let rt = Arc::new(Runtime::new(Arc::new(rveg_engine::Registry::builtin())));
        let sh = Shared::new(channels, project, rt);
        sh.playing.store(true, Ordering::Relaxed);
        sh.generation.store(1, Ordering::Relaxed);
        sh
    }

    #[test]
    fn audio_thread_copies_ready_chunks_and_drops_stale_ones() {
        let sh = shared(2);
        let mut offset = 0;
        let mut out = vec![1.0f32; 2 * 100];
        // Rien de prêt : silence, position inchangée.
        fill(&mut out, &sh, &mut offset, false);
        assert!(out.iter().all(|v| *v == 0.0));
        // Une tranche périmée (génération 0) puis une bonne (génération 1), en marche arrière.
        sh.ring.push(&[0.9; CHUNK * 2], 0.0, 1.0, 0);
        sh.ring.push(&[0.25; CHUNK * 2], 1000.0, -2.0, 1);
        fill(&mut out, &sh, &mut offset, false);
        assert!(out.iter().all(|v| *v == 0.25), "la tranche périmée est jetée");
        assert_eq!(sh.position.load(Ordering::Relaxed), 1000 - 200, "marche arrière : la position recule");
        assert_eq!(offset, 100);
        // La suite de la même tranche, puis plus rien : silence au-delà.
        let mut long = vec![1.0f32; 2 * 300];
        fill(&mut long, &sh, &mut offset, false);
        assert!(long[..2 * (CHUNK - 100)].iter().all(|v| *v == 0.25));
        assert!(long[2 * (CHUNK - 100)..].iter().all(|v| *v == 0.0));
        assert_eq!(sh.ring.tail.load(Ordering::Relaxed), 2, "les deux tranches sont rendues à l'anneau");
        // Lecture arrêtée : silence, même avec des tranches prêtes.
        sh.ring.push(&[0.5; CHUNK * 2], 0.0, 1.0, 1);
        sh.playing.store(false, Ordering::Relaxed);
        fill(&mut out, &sh, &mut offset, false);
        assert!(out.iter().all(|v| *v == 0.0));
    }

    #[test]
    fn the_ring_never_overwrites_unread_chunks() {
        let sh = shared(1);
        for k in 0..SLOTS {
            assert!(sh.ring.has_room());
            sh.ring.push(&[k as f32; CHUNK], 0.0, 1.0, 1);
        }
        assert!(!sh.ring.has_room(), "anneau plein : le rendu attend");
        let mut offset = 0;
        let mut out = vec![9.0f32; CHUNK];
        fill(&mut out, &sh, &mut offset, false);
        assert!(sh.ring.has_room());
        assert!(out.iter().all(|v| *v == 0.0), "première tranche : des zéros, intacts");
        fill(&mut out, &sh, &mut offset, false);
        assert!(out.iter().all(|v| *v == 1.0), "deuxième tranche, dans l'ordre");
    }

    #[test]
    fn shuttle_mixes_forward_backward_and_fast() {
        let mut project = rveg_engine::demo::build();
        // Sans effets (dont l'état dépend du sens de lecture), l'arrière est l'avant retourné.
        project.master_fx.clear();
        project.audio_tracks.iter_mut().for_each(|t| t.fx.clear());
        let mut rt = Runtime::new(Arc::new(rveg_engine::Registry::builtin()));
        rt.sync(&project);
        let (ch, sr) = (project.settings.channels, project.settings.sample_rate);
        let start = sr as f64 * 1.5;
        let reference = rveg_engine::render_audio::render_audio(&project, &rt, Time::from_samples(start as i64, sr), Time::from_samples(start as i64 + 2 * CHUNK as i64, sr));
        assert!(reference.channel(0).iter().any(|v| v.abs() > 1e-3), "la démo a du son à 1,5 s");
        let run = |pos: f64, step: f64, audible: bool| {
            let mut out = vec![7.0; CHUNK * ch];
            let mut p = pos;
            Mixdown::default().chunk(&project, &rt, &mut p, step, audible, &mut out, ch, &mut Levels::default());
            (out, p)
        };

        // Avant, vitesse 1 : le mixage lui-même.
        let (fwd, end) = run(start, 1.0, true);
        assert_eq!(end, start + CHUNK as f64);
        for (f, frame) in fwd.chunks_exact(ch).enumerate() {
            assert!((frame[0] - reference.channel(0)[f]).abs() < 1e-5, "trame {f}");
        }
        // Arrière : les mêmes échantillons, dans l'autre sens.
        let (back, _) = run(start + (CHUNK - 1) as f64, -1.0, true);
        for f in 0..CHUNK {
            assert!((back[f * ch] - fwd[(CHUNK - 1 - f) * ch]).abs() < 1e-5, "trame {f} à l'envers");
        }
        // Deux fois plus vite : un échantillon sur deux.
        let (fast, _) = run(start, 2.0, true);
        for f in 0..CHUNK {
            assert!((fast[f * ch] - reference.channel(0)[2 * f]).abs() < 1e-5);
        }
        // Navette rapide : muette, mais la position avance.
        let (silent, end) = run(start, 8.0, false);
        assert!(silent.iter().all(|v| *v == 0.0));
        assert_eq!(end, start + 8.0 * CHUNK as f64);
        // Avant le début du projet : silence.
        let (before, _) = run(-300.0, 1.0, true);
        assert!(before[..ch * 200].iter().all(|v| *v == 0.0));
    }
}
