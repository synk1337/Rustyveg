//! Rendu vidéo d'une image de la timeline.
//!
//! Le rendu est une **fonction pure** du projet, des médias et du temps : aucune image ne dépend
//! de la précédente. On peut donc rendre dans n'importe quel ordre et en parallèle, et l'aperçu
//! est garanti identique à l'export (à la résolution près).
//!
//! Il se fait en deux temps. [`plan_frame`] lit les sources (décodage, vélocité) et décrit le
//! reste du calcul sous forme d'un **graphe de rendu** ([`Node`]) : étalonnages, effets, Pan/Crop,
//! transitions, fondus, composition des pistes. [`run`] exécute ce graphe sur le processeur ; le
//! moteur GPU de l'application exécute le même graphe sur la carte graphique, ce qui garantit
//! qu'ils rendent la même image.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rveg_core::{ParamValues, Params, PluginRef, Time};
use rveg_video::color::{ColorSpace, Grade, GradeOp, Hdr, Lut};
use rveg_video::matching::{ColorStats, Matched, SAMPLE, match_shot, reduce};
use rveg_video::pancrop::render_rect;
use rveg_video::secondary::MaskView;
use rveg_video::transition::{CROSSFADE_ID, TransitionFx};
use rveg_video::{CropRect, Frame, FxContext, Rgba, VideoFx, VideoSource};

use crate::model::{BlendMode, Id, Project, ProjectSettings, Resample, VideoEvent, VideoTrack};
use crate::runtime::Runtime;

/// Qualité de rendu : pleine pour l'export, réduite pour l'aperçu.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Quality {
    /// Résolution relative à celle du projet (1 = pleine, 0,5 = demie…).
    pub scale: f32,
    pub motion_blur: bool,
    /// Étalonnages appliqués (sinon : seulement l'interprétation des sources).
    pub grades: bool,
    /// Comparaison avant / après : à gauche de cette fraction de la largeur, l'image sans
    /// étalonnage.
    pub compare: Option<f32>,
    /// Masque d'une couche de correction montré à la place du résultat (panneau Couleur).
    pub mask_view: Option<(GradeSlot, MaskView)>,
}

/// Où se trouve un étalonnage.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum GradeSlot {
    Event(Id),
    Track(Id),
    Output,
}

impl Quality {
    pub const FULL: Quality = Quality { scale: 1.0, motion_blur: true, grades: true, compare: None, mask_view: None };

    /// Aperçu : résolution réduite, sans flou de mouvement.
    pub fn preview(scale: f32) -> Quality {
        Quality { scale: scale.clamp(0.05, 1.0), motion_blur: false, grades: true, compare: None, mask_view: None }
    }
}

/// Graphe de rendu d'une image : ce qu'il reste à calculer une fois les sources lues.
pub enum Node {
    /// Image toute prête (source décodée, vélocité et rééchantillonnage appliqués).
    Image(Frame),
    /// Réduction par moyenne de zone (aperçu à résolution réduite).
    Downscale { input: Box<Node>, width: u32, height: u32 },
    /// Étalonnage ; `view` : le masque d'une couche montré à la place du résultat.
    Grade { input: Box<Node>, op: Box<GradeOp>, view: Option<MaskView> },
    /// Un effet vidéo.
    Fx { input: Box<Node>, fx: Arc<dyn VideoFx>, params: ParamValues, ctx: FxContext },
    /// Pan/Crop : le cadre `rect` de la source posé dans une image `width × height`.
    Place { input: Box<Node>, rect: CropRect, stretch: bool, width: u32, height: u32 },
    /// Transition de `a` vers `b` (fondu enchaîné sans plug-in).
    Transition { a: Box<Node>, b: Box<Node>, fx: Option<Arc<dyn TransitionFx>>, params: ParamValues, progress: f32, ctx: FxContext },
    /// Opacité (fondus d'entrée et de sortie).
    Gain { input: Box<Node>, gain: f32 },
    /// Pistes composées sur du noir, de la plus basse à la plus haute : (image, opacité, mode).
    Stack { width: u32, height: u32, layers: Vec<(Node, f32, BlendMode)> },
    /// Avant / après : les colonnes à gauche de `x` viennent de `before`.
    Split { before: Box<Node>, after: Box<Node>, x: u32 },
    /// Moyenne de plusieurs instants (flou de mouvement).
    Average(Vec<Node>),
}

impl Node {
    fn boxed(self) -> Box<Node> {
        Box::new(self)
    }
}

/// Étalonnage prêt à appliquer (LUT lue sur le disque ; absente ou illisible, elle est ignorée).
pub fn grade_op(rt: &Runtime, g: &Grade, t: Time, detected: ColorSpace, hdr: Option<&Hdr>) -> GradeOp {
    GradeOp::new(g, t, detected, grade_lut(rt, g)).for_output(hdr)
}

fn grade_lut(rt: &Runtime, g: &Grade) -> Option<std::sync::Arc<Lut>> {
    g.lut.as_ref().and_then(|l| rveg_video::color::load_cube(&rt.resolve(std::path::Path::new(&l.path))).ok())
}

/// Instant local d'un événement pour l'instant `t` du projet, ramené dans l'événement.
fn local_in(e: &VideoEvent, t: Time) -> Time {
    (t - e.start).max(Time::ZERO).min((e.length - Time(1)).max(Time::ZERO))
}

/// Image source d'un événement à l'instant `t` du projet (avant étalonnage, effets et Pan/Crop),
/// réduite pour que son plus grand côté ne dépasse pas `max`, et l'espace de couleur repéré dans
/// son fichier.
pub fn event_source(rt: &Runtime, e: &VideoEvent, t: Time, max: u32) -> (Frame, ColorSpace) {
    let src = rt.video(e.media);
    let frame = source_frame(src.as_ref(), e, local_in(e, t));
    (reduce(&frame, max), src.color_space())
}

/// Image d'un événement avec son étalonnage (couches comprises), sans effets ni Pan/Crop : la
/// référence d'une égalisation sur ce plan. `hdr` : la sortie HDR du projet.
pub fn event_graded(rt: &Runtime, e: &VideoEvent, t: Time, max: u32, hdr: Option<&Hdr>) -> Frame {
    let (mut frame, detected) = event_source(rt, e, t, max);
    let local = local_in(e, t);
    match e.grade.as_ref().filter(|g| g.enabled) {
        Some(g) => grade_op(rt, g, local, detected, hdr).apply(&mut frame),
        None if detected != ColorSpace::Rec709 => grade_op(rt, &Grade::default(), local, detected, hdr).apply(&mut frame),
        None => {}
    }
    frame
}

/// Égalise un événement sur des statistiques de référence, mesurées à l'instant `t` du projet :
/// les roues et la saturation à poser à l'instant local renvoyé. Un étalonnage désactivé est
/// compté comme actif (l'égalisation le réactive).
pub fn match_event(rt: &Runtime, e: &VideoEvent, t: Time, target: &ColorStats) -> Option<(Time, Matched)> {
    let (source, detected) = event_source(rt, e, t, SAMPLE);
    let grade = e.grade.clone().unwrap_or_default();
    let local = local_in(e, t);
    match_shot(&grade, local, detected, grade_lut(rt, &grade), &source, target).map(|m| (local, m))
}

/// Taille de l'image rendue pour une qualité donnée.
pub fn output_size(s: &ProjectSettings, q: Quality) -> (u32, u32) {
    if q.scale >= 1.0 {
        return (s.width, s.height);
    }
    (((s.width as f32 * q.scale).round() as u32).max(2), ((s.height as f32 * q.scale).round() as u32).max(2))
}

struct Ctx<'a> {
    project: &'a Project,
    rt: &'a Runtime,
    width: u32,
    height: u32,
    scale: f32,
    grades: bool,
    mask_view: Option<(GradeSlot, MaskView)>,
}

impl Ctx<'_> {
    /// Vue du masque demandée pour cet étalonnage.
    fn view(&self, slot: GradeSlot) -> Option<MaskView> {
        self.mask_view.filter(|(s, _)| *s == slot).map(|(_, v)| v)
    }

    fn fx(&self, time: Time, scale: f32) -> FxContext {
        FxContext { time, scale, frame_rate: self.project.settings.frame_rate }
    }

    /// Ajoute une chaîne d'effets ; les effets désactivés ou inconnus sont ignorés.
    fn chain(&self, chain: &[PluginRef], mut node: Node, ctx: FxContext) -> Node {
        for r in chain.iter().filter(|r| r.enabled) {
            if let Some(fx) = self.rt.registry.video_fx(&r.plugin) {
                node = Node::Fx { input: node.boxed(), fx: fx.clone(), params: r.params.clone(), ctx };
            }
        }
        node
    }
}

/// Ajoute un étalonnage, s'il change quelque chose à l'image.
fn graded(node: Node, op: GradeOp, view: Option<MaskView>) -> Node {
    if op.changes(view) { Node::Grade { input: node.boxed(), op: Box::new(op), view } } else { node }
}

/// Rend l'image numéro `index` du projet.
pub fn render_frame(project: &Project, rt: &Runtime, index: i64, q: Quality) -> Frame {
    run(plan_frame(project, rt, index, q))
}

/// Graphe de rendu de l'image numéro `index` (flou de mouvement compris si la qualité le demande).
pub fn plan_frame(project: &Project, rt: &Runtime, index: i64, q: Quality) -> Node {
    let s = &project.settings;
    let t = s.frame_rate.time_of_frame(index);
    match s.motion_blur {
        Some(mb) if q.motion_blur && mb.samples > 1 && mb.shutter > 0.0 => {
            let open = s.frame_rate.frame_duration().scale(mb.shutter as f64);
            let n = mb.samples;
            Node::Average((0..n).map(|k| plan_at(project, rt, t + open.scale(k as f64 / n as f64), q)).collect())
        }
        _ => plan_at(project, rt, t, q),
    }
}

/// Rend plusieurs images en parallèle (une par cœur), dans l'ordre demandé.
pub fn render_frames(project: &Project, rt: &Runtime, indices: &[i64], q: Quality) -> Vec<Frame> {
    render_frames_with(indices, |index| render_frame(project, rt, index, q))
}

/// Rend plusieurs images en parallèle avec `render` (moteur CPU, carte graphique…), dans l'ordre.
pub fn render_frames_with(indices: &[i64], render: impl Fn(i64) -> Frame + Sync) -> Vec<Frame> {
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(indices.len().max(1));
    let next = AtomicUsize::new(0);
    let results: Mutex<Vec<Option<Frame>>> = Mutex::new(vec![None; indices.len()]);
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(&index) = indices.get(i) else { break };
                    let frame = render(index);
                    results.lock().expect("verrou empoisonné")[i] = Some(frame);
                }
            });
        }
    });
    results.into_inner().expect("verrou empoisonné").into_iter().map(|f| f.expect("image rendue")).collect()
}

/// Rend la timeline à l'instant exact `t` (sans flou de mouvement).
pub fn render_at(project: &Project, rt: &Runtime, t: Time, q: Quality) -> Frame {
    run(plan_at(project, rt, t, q))
}

/// Graphe de rendu de la timeline à l'instant exact `t` (sans flou de mouvement).
pub fn plan_at(project: &Project, rt: &Runtime, t: Time, q: Quality) -> Node {
    if let Some(split) = q.compare {
        let after = plan_at(project, rt, t, Quality { compare: None, ..q });
        let before = plan_at(project, rt, t, Quality { compare: None, grades: false, ..q });
        let (w, _) = output_size(&project.settings, q);
        let x = (split.clamp(0.0, 1.0) * w as f32).round() as u32;
        return Node::Split { before: before.boxed(), after: after.boxed(), x };
    }
    let (width, height) = output_size(&project.settings, q);
    let c = Ctx { project, rt, width, height, scale: q.scale.min(1.0), grades: q.grades, mask_view: q.mask_view.filter(|_| q.grades) };
    let hdr = project.settings.hdr.as_ref();
    let mut layers = Vec::new();
    // De la piste du bas vers celle du haut.
    let solo = project.video_tracks.iter().any(|t| t.solo);
    for track in project.video_tracks.iter().rev().filter(|t| t.plays(solo)) {
        if let Some(mut layer) = plan_track(&c, track, t) {
            if let Some(g) = track.grade.as_ref().filter(|g| g.enabled && c.grades) {
                layer = graded(layer, grade_op(rt, g, t, ColorSpace::Rec709, hdr), c.view(GradeSlot::Track(track.id)));
            }
            layer = c.chain(&track.fx, layer, c.fx(t, c.scale));
            let opacity = track.opacity.value_at(t).clamp(0.0, 1.0);
            layers.push((layer, opacity, track.blend));
        }
    }
    let mut out = Node::Stack { width, height, layers };
    if let Some(g) = project.video_output_grade.as_ref().filter(|g| g.enabled && c.grades) {
        out = graded(out, grade_op(rt, g, t, ColorSpace::Rec709, hdr), c.view(GradeSlot::Output));
    }
    c.chain(&project.video_output_fx, out, c.fx(t, c.scale))
}

/// Couche d'une piste à l'instant `t` : un événement, une transition, ou rien.
fn plan_track(c: &Ctx, track: &VideoTrack, t: Time) -> Option<Node> {
    let events = &track.events;
    let active = |e: &&VideoEvent| e.start <= t && t < e.end();
    // L'événement le plus récent qui couvre `t`, et éventuellement un plus ancien encore actif
    // (si plus de deux se chevauchent pendant un glisser, seuls les deux derniers comptent).
    let i = events.iter().rposition(|e| active(&e))?;
    let earlier = events[..i].iter().rposition(|e| active(&e));
    let a = &events[earlier.unwrap_or(i)];
    if let Some(b) = earlier.map(|_| &events[i]) {
        // Chevauchement : transition de `a` vers `b`.
        let (from, to) = (b.start, a.end().min(b.end()));
        let x = ((t - from).seconds() / (to - from).seconds()).clamp(0.0, 1.0);
        let progress = b.transition_curve.shape(x) as f32;
        let reg = &c.rt.registry;
        let chosen = b.transition.as_ref().filter(|r| r.enabled);
        let fx = chosen.and_then(|r| reg.transition(&r.plugin)).or_else(|| reg.transition(CROSSFADE_ID)).cloned();
        let params = chosen.map(|r| r.params.clone()).unwrap_or_default();
        let (na, nb) = (plan_event(c, a, t), plan_event(c, b, t));
        return Some(Node::Transition { a: na.boxed(), b: nb.boxed(), fx, params, progress, ctx: c.fx(t - b.start, c.scale) });
    }
    let node = plan_event(c, a, t);
    // Les fondus propres à l'événement ne s'appliquent pas du côté d'un chevauchement.
    let overlaps_prev = events[..i].iter().any(|e| e.end() > a.start);
    let overlaps_next = events[i + 1..].iter().any(|n| n.start < a.end());
    let mut gain = 1.0;
    if !overlaps_prev {
        gain *= a.fade_in.gain_in(t - a.start);
    }
    if !overlaps_next {
        gain *= a.fade_out.gain_out(a.end() - t);
    }
    Some(if gain < 1.0 { Node::Gain { input: node.boxed(), gain } } else { node })
}

/// Image source d'un événement à l'instant local `local` (vélocité et rééchantillonnage compris).
fn source_frame(src: &dyn VideoSource, e: &VideoEvent, local: Time) -> Frame {
    let pos = source_position(src, e, local);
    match e.resample {
        Resample::Nearest => src.frame(clamp_index(src, e, (pos + 1e-6).floor() as i64)),
        Resample::Blend => {
            let f0 = pos.floor();
            let w = (pos - f0) as f32;
            let i0 = clamp_index(src, e, f0 as i64);
            let i1 = clamp_index(src, e, f0 as i64 + 1);
            if w < 1e-3 || i0 == i1 {
                src.frame(i0)
            } else if w > 1.0 - 1e-3 {
                src.frame(i1)
            } else {
                src.frame(i0).lerp(&src.frame(i1), w)
            }
        }
    }
}

/// Image d'un événement à la taille de sortie : vélocité → étalonnage → FX d'événement → Pan/Crop.
fn plan_event(c: &Ctx, e: &VideoEvent, t: Time) -> Node {
    let src = c.rt.video(e.media);
    let local = t - e.start;
    let frame = source_frame(src.as_ref(), e, local);
    let (sw, sh) = frame.size();
    let mut node = Node::Image(frame);
    // Aperçu réduit : la source est réduite avant les effets (bien plus rapide), et les
    // paramètres en pixels comme le cadre Pan/Crop sont mis à la même échelle.
    let mut k = 1.0f64;
    if c.scale < 1.0 && sw > 4 && sh > 4 {
        let nw = ((sw as f32 * c.scale).round() as u32).max(2);
        let nh = ((sh as f32 * c.scale).round() as u32).max(2);
        node = Node::Downscale { input: node.boxed(), width: nw, height: nh };
        k = nw as f64 / sw as f64;
    }
    // Étalonnage. Sans étalonnage (ou en comparaison « avant »), une source HDR est tout de même
    // ramenée à l'écran : c'est son interprétation, pas une correction.
    let detected = src.color_space();
    let hdr = c.project.settings.hdr.as_ref();
    let op = match e.grade.as_ref().filter(|g| g.enabled) {
        Some(g) if c.grades => Some(grade_op(c.rt, g, local, detected, hdr)),
        Some(g) => Some(grade_op(c.rt, &g.input_only(), local, detected, hdr)),
        None if detected != ColorSpace::Rec709 => Some(grade_op(c.rt, &Grade::default(), local, detected, hdr)),
        None => None,
    };
    if let Some(op) = op {
        node = graded(node, op, c.view(GradeSlot::Event(e.id)));
    }
    node = c.chain(&e.fx, node, c.fx(local, k as f32));
    let s = &c.project.settings;
    let (rect, stretch) = match &e.pan_crop {
        Some(pc) => (pc.frame.value_at(local), pc.stretch_to_fill),
        None => (CropRect::fit(sw, sh, s.width as f64 / s.height as f64), false),
    };
    Node::Place { input: node.boxed(), rect: rect.scaled(k), stretch, width: c.width, height: c.height }
}

/// Position fractionnaire (en images source) atteinte à l'instant local `local`.
fn source_position(src: &dyn VideoSource, e: &VideoEvent, local: Time) -> f64 {
    let mut secs = e.source_seconds(local);
    if let Some(d) = src.duration() {
        let d = d.seconds();
        secs = if e.loop_media { secs.rem_euclid(d) } else { secs.clamp(0.0, d) };
    }
    secs * src.frame_rate().fps()
}

/// Ramène un numéro d'image dans le média (bouclé ou bloqué sur la première/dernière image).
fn clamp_index(src: &dyn VideoSource, e: &VideoEvent, index: i64) -> i64 {
    match src.duration() {
        None => index.max(0),
        Some(d) => {
            let count = src.frame_rate().frame_at(d).max(1);
            if e.loop_media { index.rem_euclid(count) } else { index.clamp(0, count - 1) }
        }
    }
}

/// Exécute un graphe de rendu sur le processeur : le moteur de référence.
pub fn run(node: Node) -> Frame {
    match node {
        Node::Image(frame) => frame,
        Node::Downscale { input, width, height } => run(*input).downscale(width, height),
        Node::Grade { input, op, view } => {
            let mut frame = run(*input);
            op.apply_with(&mut frame, view);
            frame
        }
        Node::Fx { input, fx, params, ctx } => {
            let mut frame = run(*input);
            fx.apply(&mut frame, &Params::new(fx.info().params, &params), &ctx);
            frame
        }
        Node::Place { input, rect, stretch, width, height } => render_rect(&run(*input), &rect, stretch, width, height),
        Node::Transition { a, b, fx, params, progress, ctx } => {
            let (fa, fb) = (run(*a), run(*b));
            match fx {
                Some(tr) => tr.apply(&fa, &fb, progress, &Params::new(tr.info().params, &params), &ctx),
                None => fa.lerp(&fb, progress),
            }
        }
        Node::Gain { input, gain } => {
            let mut frame = run(*input);
            frame.map_in_place(|p| p.scale(gain));
            frame
        }
        Node::Stack { width, height, layers } => {
            let mut out = Frame::filled(width, height, Rgba::BLACK);
            for (node, opacity, mode) in layers {
                composite(&mut out, &run(node), opacity, mode);
            }
            out
        }
        Node::Split { before, after, x } => {
            let (before, after) = (run(*before), run(*after));
            let (w, h) = after.size();
            Frame::from_fn(w, h, |px, py| if px < x { before.get(px, py) } else { after.get(px, py) })
        }
        Node::Average(nodes) => {
            let n = nodes.len().max(1) as f32;
            let mut acc: Option<Frame> = None;
            for node in nodes {
                let sub = run(node);
                match &mut acc {
                    None => acc = Some(sub),
                    Some(a) => {
                        for (p, q) in a.pixels_mut().iter_mut().zip(sub.pixels()) {
                            *p = *p + *q;
                        }
                    }
                }
            }
            let mut acc = acc.unwrap_or_else(|| Frame::new(2, 2));
            acc.map_in_place(|p| p.scale(1.0 / n));
            acc
        }
    }
}

/// Compose `layer` sur `out` (tout est prémultiplié ; `out` est opaque).
pub fn composite(out: &mut Frame, layer: &Frame, opacity: f32, mode: BlendMode) {
    for (dst, src) in out.pixels_mut().iter_mut().zip(layer.pixels()) {
        let s = src.scale(opacity);
        if s.a <= 0.0 && mode != BlendMode::Add {
            continue;
        }
        let d = *dst;
        *dst = match mode {
            BlendMode::SourceAlpha => s.over(d),
            BlendMode::Add => Rgba { r: d.r + s.r, g: d.g + s.g, b: d.b + s.b, a: d.a },
            BlendMode::Multiply => Rgba {
                r: s.r * d.r + d.r * (1.0 - s.a),
                g: s.g * d.g + d.g * (1.0 - s.a),
                b: s.b * d.b + d.b * (1.0 - s.a),
                a: d.a,
            },
            BlendMode::Screen => Rgba { r: s.r + d.r - s.r * d.r, g: s.g + d.g - s.g * d.g, b: s.b + d.b - s.b * d.b, a: d.a },
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit;
    use crate::model::*;
    use rveg_core::params::values;
    use rveg_core::{Curve, Envelope, FrameRate, Keyframe};
    use rveg_video::PanCrop;

    fn settings() -> ProjectSettings {
        ProjectSettings { width: 32, height: 18, frame_rate: FrameRate::FPS_30, sample_rate: 48_000, channels: 2, motion_blur: None, hdr: None }
    }

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    fn solid(p: &mut Project, rgba: [f32; 4]) -> Id {
        let generator = PluginRef::new("rveg.gen.solid", values([("color", rgba.into())]));
        p.add_media("couleur", MediaSource::VideoGenerator { generator, width: 32, height: 18 })
    }

    /// Mire horloge à 30 i/s : l'aiguille fait un tour par seconde ; on lit l'image source via le
    /// compteur rouge d'une source de test injectée dans le registre.
    #[derive(Debug)]
    struct Counter;
    impl VideoSource for Counter {
        fn size(&self) -> (u32, u32) {
            (32, 18)
        }
        fn frame_rate(&self) -> FrameRate {
            FrameRate::FPS_30
        }
        fn duration(&self) -> Option<Time> {
            Some(s(10.0))
        }
        fn frame(&self, index: i64) -> Frame {
            Frame::filled(32, 18, Rgba::rgb(index as f32 / 1000.0, 0.0, 0.0))
        }
    }

    #[derive(Debug)]
    struct CounterGen;
    static COUNTER: rveg_core::PluginInfo = rveg_core::PluginInfo { id: "test.counter", name: "Compteur", category: "Test", params: &[] };
    impl rveg_video::VideoGenerator for CounterGen {
        fn info(&self) -> &'static rveg_core::PluginInfo {
            &COUNTER
        }
        fn create(&self, _: &Params, _: u32, _: u32, _: FrameRate) -> std::sync::Arc<dyn VideoSource> {
            std::sync::Arc::new(Counter)
        }
    }

    fn counter_project() -> (Project, Runtime, Id) {
        let mut p = Project::new(settings());
        let m = p.add_media("compteur", MediaSource::VideoGenerator { generator: PluginRef::new("test.counter", Default::default()), width: 32, height: 18 });
        let mut reg = crate::Registry::builtin();
        reg.video_generators.push(std::sync::Arc::new(CounterGen));
        let mut rt = Runtime::new(std::sync::Arc::new(reg));
        rt.sync(&p);
        (p, rt, m)
    }

    fn red_at(p: &Project, rt: &Runtime, frame: i64) -> f32 {
        render_frame(p, rt, frame, Quality::FULL).get(16, 9).r * 1000.0
    }

    #[test]
    fn velocity_drives_the_source_frame() {
        let (mut p, rt, m) = counter_project();
        let (tid, eid) = (p.new_id(), p.new_id());
        let mut track = VideoTrack::new(tid, "V1");
        // 1 s à 100 %, puis 1 s à 50 %, puis 1 s à −100 %.
        track.add(VideoEvent::new(eid, m, Time::ZERO, s(3.0)).with_resample(Resample::Nearest).with_velocity(Envelope::from_keys([
            Keyframe::at(0.0, 1.0, Curve::Hold),
            Keyframe::at(1.0, 0.5, Curve::Hold),
            Keyframe::at(2.0, -1.0, Curve::Hold),
        ])));
        p.video_tracks.push(track);
        assert!((red_at(&p, &rt, 15) - 15.0).abs() < 0.01); // 0,5 s → image 15
        assert!((red_at(&p, &rt, 45) - 37.0).abs() < 0.01); // 1 s + 0,5 s × 50 % = 1,25 s → image 37
        assert!((red_at(&p, &rt, 75) - 30.0).abs() < 0.01); // 1,5 s − 0,5 s = 1 s → image 30
    }

    #[test]
    fn blend_resampling_mixes_neighbour_frames() {
        let (mut p, rt, m) = counter_project();
        let (tid, eid) = (p.new_id(), p.new_id());
        let mut track = VideoTrack::new(tid, "V1");
        track.add(VideoEvent::new(eid, m, Time::ZERO, s(2.0)).with_velocity(Envelope::constant(0.5)));
        p.video_tracks.push(track);
        // Image 1 à 50 % → source 0,5 : moitié image 0, moitié image 1.
        assert!((red_at(&p, &rt, 1) - 0.5).abs() < 0.01);
    }

    #[test]
    fn overlap_creates_a_transition() {
        let mut p = Project::new(settings());
        let red = solid(&mut p, [1.0, 0.0, 0.0, 1.0]);
        let blue = solid(&mut p, [0.0, 0.0, 1.0, 1.0]);
        let ids: Vec<Id> = (0..3).map(|_| p.new_id()).collect();
        let mut track = VideoTrack::new(ids[0], "V1");
        track.add(VideoEvent::new(ids[1], red, Time::ZERO, s(2.0)));
        track.add(VideoEvent::new(ids[2], blue, s(1.0), s(2.0)));
        p.video_tracks.push(track);
        let rt = Runtime::for_project(&p);
        let mid = render_at(&p, &rt, s(1.5), Quality::FULL).get(5, 5);
        assert!((mid.r - 0.5).abs() < 1e-3 && (mid.b - 0.5).abs() < 1e-3, "fondu enchaîné par défaut");
        assert_eq!(render_at(&p, &rt, s(0.5), Quality::FULL).get(5, 5), Rgba::rgb(1.0, 0.0, 0.0));
        assert_eq!(render_at(&p, &rt, s(2.5), Quality::FULL).get(5, 5), Rgba::rgb(0.0, 0.0, 1.0));
        // Volet linéaire choisi : à mi-parcours, gauche = nouvelle image, droite = ancienne.
        p.video_tracks[0].events[1].transition = Some(PluginRef::new("rveg.linear_wipe", values([("feather", 0.0.into())])));
        let f = render_at(&p, &rt, s(1.5), Quality::FULL);
        assert!(f.get(2, 9).b > 0.99 && f.get(29, 9).r > 0.99);
    }

    #[test]
    fn fades_and_track_stacking() {
        let mut p = Project::new(settings());
        let white = solid(&mut p, [1.0; 4]);
        let ids: Vec<Id> = (0..4).map(|_| p.new_id()).collect();
        let mut top = VideoTrack::new(ids[0], "Haut");
        top.opacity = 0.5.into();
        top.add(VideoEvent::new(ids[1], white, Time::ZERO, s(1.0)));
        let mut bottom = VideoTrack::new(ids[2], "Bas");
        bottom.add(VideoEvent::new(ids[3], white, Time::ZERO, s(2.0)).with_fades(Fade::new(s(1.0), Curve::Linear), Fade::NONE));
        p.video_tracks.push(top);
        p.video_tracks.push(bottom);
        let rt = Runtime::for_project(&p);
        // t = 0,5 s : fond à 50 % (fondu), puis blanc à 50 % d'opacité par-dessus → 0,75.
        assert!((render_at(&p, &rt, s(0.5), Quality::FULL).get(1, 1).r - 0.75).abs() < 1e-3);
        assert_eq!(render_at(&p, &rt, s(5.0), Quality::FULL).get(1, 1), Rgba::BLACK);

        // Solo sur la piste du haut : le fond disparaît (blanc à 50 % sur noir) ; sur celle du
        // bas : seul le fond reste (fondu à 50 %). Muette l'emporte sur solo.
        let at = |p: &Project| render_at(p, &rt, s(0.5), Quality::FULL).get(1, 1).r;
        p.video_tracks[0].solo = true;
        assert!((at(&p) - 0.5).abs() < 1e-3);
        p.video_tracks[0].solo = false;
        p.video_tracks[1].solo = true;
        assert!((at(&p) - 0.5).abs() < 1e-3);
        p.video_tracks[1].muted = true;
        assert!(at(&p) < 1e-3, "la seule piste en solo est muette : rien");
    }

    #[test]
    fn grades_apply_per_event_track_and_output_and_compare_splits_the_image() {
        use rveg_video::color::{Grade, Wheel};
        let mut p = Project::new(settings());
        let grey = solid(&mut p, [0.5, 0.5, 0.5, 1.0]);
        let (tid, eid) = (p.new_id(), p.new_id());
        let mut track = VideoTrack::new(tid, "V1");
        let g = Grade { exposure: Envelope::constant(1.0), ..Grade::default() };
        track.add(VideoEvent { grade: Some(g), ..VideoEvent::new(eid, grey, Time::ZERO, s(2.0)) });
        p.video_tracks.push(track);
        let rt = Runtime::for_project(&p);
        let at = |p: &Project, q: Quality, x: u32| render_at(p, &rt, s(0.5), q).get(x, 4);
        // Un diaph de plus : 0,5 → 0,5 × 2^(1/2,4) ≈ 0,667 (gamma 2,4).
        let brighter = at(&p, Quality::FULL, 4);
        assert!((brighter.r - 0.667).abs() < 0.01 && (brighter.r - brighter.b).abs() < 1e-4, "{brighter:?}");
        // Avant / après : la moitié gauche sans étalonnage.
        let split = Quality { compare: Some(0.5), ..Quality::FULL };
        assert!((at(&p, split, 4).r - 0.5).abs() < 1e-4);
        assert!((at(&p, split, 28).r - brighter.r).abs() < 1e-4);
        // Désactivé : rien.
        p.video_tracks[0].events[0].grade.as_mut().unwrap().enabled = false;
        assert!((at(&p, Quality::FULL, 4).r - 0.5).abs() < 1e-4);
        // Piste puis sortie : un gain vers le rouge, puis la sortie désaturée.
        p.video_tracks[0].grade = Some(Grade { gain: Envelope::constant(Wheel { x: -0.1, y: 0.6, master: 0.0 }), ..Grade::default() });
        let warm = at(&p, Quality::FULL, 4);
        assert!(warm.r > 0.52 && warm.b < 0.49, "{warm:?}");
        p.video_output_grade = Some(Grade { saturation: Envelope::constant(0.0), ..Grade::default() });
        let out = at(&p, Quality::FULL, 4);
        assert!((out.r - out.g).abs() < 1e-4 && (out.g - out.b).abs() < 1e-4, "{out:?}");
        // Le fichier garde tout.
        let back = crate::document::from_json(&crate::document::to_json(&p)).unwrap();
        assert_eq!(back, p);
        // Couper l'événement garde son étalonnage des deux côtés.
        p.video_tracks[0].events[0].grade.as_mut().unwrap().enabled = true;
        crate::edit::split(&mut p, eid, s(1.0));
        assert!(p.video_tracks[0].events.iter().all(|e| e.grade.as_ref().is_some_and(|g| (g.exposure.value_at(Time::ZERO) - 1.0).abs() < 1e-6)));
    }

    #[test]
    fn a_shot_is_matched_to_another_through_its_grade() {
        use rveg_video::color::{Grade, Wheel};
        let mut p = Project::new(settings());
        let warm = solid(&mut p, [0.62, 0.45, 0.28, 1.0]);
        let cool = solid(&mut p, [0.3, 0.42, 0.55, 1.0]);
        let (tid, a, b) = (p.new_id(), p.new_id(), p.new_id());
        let mut track = VideoTrack::new(tid, "V1");
        track.add(VideoEvent::new(a, warm, Time::ZERO, s(1.0)));
        // La référence a déjà son étalonnage : c'est son image étalonnée qu'on vise.
        let look = Grade { gain: Envelope::constant(Wheel { x: 0.0, y: 0.2, master: 0.1 }), ..Grade::default() };
        track.add(VideoEvent { grade: Some(look), ..VideoEvent::new(b, cool, s(1.0), s(1.0)) });
        p.video_tracks.push(track);
        let rt = Runtime::for_project(&p);
        let reference = edit::video_event(&p, b).unwrap().clone();
        let target = ColorStats::of(&event_graded(&rt, &reference, s(1.5), SAMPLE, None)).unwrap();
        let shot = edit::video_event(&p, a).unwrap().clone();
        let (local, m) = match_event(&rt, &shot, s(0.5), &target).unwrap();
        assert_eq!(local, s(0.5));
        assert!(m.after < m.before / 10.0, "{m:?}");
        let mut g = Grade::default();
        (g.lift, g.gamma, g.gain, g.saturation) = (Envelope::constant(m.lift), Envelope::constant(m.gamma), Envelope::constant(m.gain), Envelope::constant(m.saturation));
        edit::video_event_mut(&mut p, a).unwrap().grade = Some(g);
        let (got, want) = (render_at(&p, &rt, s(0.5), Quality::FULL).get(8, 8), render_at(&p, &rt, s(1.5), Quality::FULL).get(8, 8));
        for (x, y) in [(got.r, want.r), (got.g, want.g), (got.b, want.b)] {
            assert!((x - y).abs() < 0.01, "plan égalisé {got:?}, référence {want:?}");
        }
        // Hors de l'événement, l'instant est ramené dedans.
        assert_eq!(match_event(&rt, &shot, s(9.0), &target).unwrap().0, s(1.0) - Time(1));
    }

    #[test]
    fn correction_layers_render_in_preview_and_export_and_show_their_mask() {
        use rveg_video::color::Grade;
        use rveg_video::secondary::{Layer, MaskStyle, MaskView, Window, WindowKind};
        let mut p = Project::new(settings());
        let red = solid(&mut p, [0.8, 0.2, 0.15, 1.0]);
        let (tid, eid) = (p.new_id(), p.new_id());
        let mut track = VideoTrack::new(tid, "V1");
        // Une fenêtre elliptique au centre, qui désature.
        let layer = Layer { windows: vec![Window::new(WindowKind::Ellipse)], correction: Grade { saturation: Envelope::constant(0.0), ..Grade::default() }, ..Layer::default() };
        track.add(VideoEvent { grade: Some(Grade { layers: vec![layer], ..Grade::default() }), ..VideoEvent::new(eid, red, Time::ZERO, s(2.0)) });
        p.video_tracks.push(track);
        let rt = Runtime::for_project(&p);
        let full = render_at(&p, &rt, s(0.5), Quality::FULL);
        let (centre, corner) = (full.get(16, 9), full.get(0, 0));
        assert!((centre.r - centre.g).abs() < 1e-3, "centre désaturé : {centre:?}");
        assert!((corner.r - 0.8).abs() < 1e-4, "coin intact : {corner:?}");
        // L'aperçu ½ donne la même chose, réduite.
        let half = render_at(&p, &rt, s(0.5), Quality::preview(0.5));
        assert!((half.get(8, 4).r - half.get(8, 4).g).abs() < 0.02);
        // Vue du masque : seulement pour l'étalonnage visé.
        let view = |slot| Quality { mask_view: Some((slot, MaskView { layer: 0, style: MaskStyle::Matte })), ..Quality::FULL };
        let matte = render_at(&p, &rt, s(0.5), view(GradeSlot::Event(eid)));
        assert!(matte.get(16, 9).r > 0.99 && matte.get(0, 0).r < 0.01);
        assert_eq!(render_at(&p, &rt, s(0.5), view(GradeSlot::Track(tid))), full, "la piste n'a pas de couche");
        // Le fichier garde les couches.
        let back = crate::document::from_json(&crate::document::to_json(&p)).unwrap();
        assert_eq!(back, p);
    }

    #[test]
    fn effects_are_resolved_and_unknown_ones_ignored() {
        let mut p = Project::new(settings());
        let grey = solid(&mut p, [0.25, 0.25, 0.25, 1.0]);
        let (tid, eid) = (p.new_id(), p.new_id());
        let mut track = VideoTrack::new(tid, "V1");
        track.add(
            VideoEvent::new(eid, grey, Time::ZERO, s(1.0))
                .with_fx(PluginRef::new("rveg.invert", Default::default()))
                .with_fx(PluginRef::new("plugin.qui.nexiste.pas", Default::default())),
        );
        p.video_tracks.push(track);
        let rt = Runtime::for_project(&p);
        assert!((render_at(&p, &rt, s(0.5), Quality::FULL).get(4, 4).r - 0.75).abs() < 1e-4);
        p.video_tracks[0].events[0].fx[0].enabled = false;
        assert!((render_at(&p, &rt, s(0.5), Quality::FULL).get(4, 4).r - 0.25).abs() < 1e-4);
    }

    #[test]
    fn preview_matches_full_render_downscaled() {
        let mut p = Project::new(ProjectSettings { width: 64, height: 36, ..settings() });
        let photo = p.add_media(
            "photo",
            MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.landscape", Default::default()), width: 256, height: 144 },
        );
        let (tid, eid) = (p.new_id(), p.new_id());
        let mut track = VideoTrack::new(tid, "V1");
        let rect = CropRect::fill(256, 144, 16.0 / 9.0).zoom(1.5).centered_at(100.0, 60.0);
        track.add(
            VideoEvent::new(eid, photo, Time::ZERO, s(1.0))
                .with_pan_crop(PanCrop::new(Envelope::constant(rect)))
                .with_fx(PluginRef::new("rveg.gaussian_blur", values([("radius", 6.0.into())]))),
        );
        p.video_tracks.push(track);
        let rt = Runtime::for_project(&p);
        let full = render_at(&p, &rt, s(0.5), Quality::FULL).downscale(32, 18);
        let half = render_at(&p, &rt, s(0.5), Quality::preview(0.5));
        assert_eq!(half.size(), (32, 18));
        let err: f32 = half.pixels().iter().zip(full.pixels()).map(|(a, b)| (a.r - b.r).abs() + (a.g - b.g).abs()).sum::<f32>() / (32.0 * 18.0);
        assert!(err < 0.04, "écart moyen aperçu/export : {err}");
    }

    #[test]
    fn pan_crop_and_motion_blur_render_in_parallel() {
        let mut settings = settings();
        settings.motion_blur = Some(MotionBlur { samples: 4, shutter: 0.5 });
        let mut p = Project::new(settings);
        let clock = p.add_media("horloge", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.clock", Default::default()), width: 64, height: 36 });
        let (tid, eid) = (p.new_id(), p.new_id());
        let mut track = VideoTrack::new(tid, "V1");
        track.add(VideoEvent::new(eid, clock, Time::ZERO, s(1.0)).with_pan_crop(PanCrop::new(Envelope::ramp(
            Time::ZERO,
            CropRect::full(64, 36),
            s(1.0),
            CropRect::full(64, 36).zoom(2.0).rotated(20.0),
            Curve::Smooth,
        ))));
        p.video_tracks.push(track);
        let rt = Runtime::for_project(&p);
        let frames = render_frames(&p, &rt, &[0, 10, 20], Quality::FULL);
        assert_eq!(frames.len(), 3);
        assert!(frames.iter().all(|f| f.size() == (32, 18)));
        assert_ne!(frames[0], frames[2]);
        assert_eq!(frames[1], render_frame(&p, &rt, 10, Quality::FULL), "le rendu parallèle est déterministe");
    }

    #[test]
    fn validation_reports_problems_instead_of_crashing() {
        let mut p = Project::new(settings());
        let (tid, eid) = (p.new_id(), p.new_id());
        let mut track = VideoTrack::new(tid, "V1");
        track.add(VideoEvent::new(eid, Id(999), Time::ZERO, Time::ZERO));
        p.video_tracks.push(track);
        let errors = p.validate().unwrap_err();
        assert_eq!(errors.len(), 2, "{errors:?}");
        // Le rendu d'un projet invalide ne plante pas : mire hors ligne.
        let rt = Runtime::for_project(&p);
        let _ = render_at(&p, &rt, s(0.0), Quality::FULL);
    }
}
