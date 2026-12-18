//! Mixage audio par blocs : événements → FX de piste → volume/pan de piste → bus maître.
//!
//! Contrairement à la vidéo, l'audio a de l'état (réverbération, compresseur…) : le rendu est
//! séquentiel et [`AudioRenderer::reset`] doit être appelé à chaque saut de lecture.
//!
//! Le moteur reçoit le projet **à chaque bloc** : pendant la lecture, l'interface peut modifier
//! un réglage (volume, paramètre d'effet) et l'effet est immédiat. Les processeurs DSP ne sont
//! recréés que si la structure (pistes, chaînes d'effets) change.

use rveg_audio::{AudioBuffer, AudioContext, AudioProcessor, db_to_gain};
use rveg_core::{Params, PluginRef, Time};

use crate::model::{AudioEvent, AudioTrack, Id, Project};
use crate::runtime::Runtime;

/// Taille de bloc par défaut (≈ 10,7 ms à 48 kHz).
pub const BLOCK: usize = 512;

type Chain = Vec<Option<Box<dyn AudioProcessor>>>;

#[derive(Default)]
pub struct AudioRenderer {
    /// Signature de la structure pour laquelle les processeurs ont été créés.
    layout: Vec<(Id, Vec<String>)>,
    format: (u32, usize),
    track_fx: Vec<Chain>,
    master_fx: Chain,
    track_buf: AudioBuffer,
    event_buf: AudioBuffer,
    /// Crêtes mesurées depuis la dernière lecture de [`AudioRenderer::take_levels`].
    levels: Levels,
}

/// Crêtes (valeur absolue maximale, par canal gauche / droite) pour les vu-mètres du mixeur.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Levels {
    /// Sortie du bus maître, après son volume (au-delà de 1.0 : saturation).
    pub master: [f32; 2],
    /// Chaque piste audio (par identifiant), après effets, volume et panoramique.
    pub tracks: Vec<(Id, [f32; 2])>,
}

impl Levels {
    /// Garde le maximum de `self` et `other`.
    pub fn merge(&mut self, other: &Levels) {
        for c in 0..2 {
            self.master[c] = self.master[c].max(other.master[c]);
        }
        for (id, peak) in &other.tracks {
            match self.tracks.iter_mut().find(|(i, _)| i == id) {
                Some((_, p)) => {
                    p[0] = p[0].max(peak[0]);
                    p[1] = p[1].max(peak[1]);
                }
                None => self.tracks.push((*id, *peak)),
            }
        }
    }

    pub fn track(&self, id: Id) -> [f32; 2] {
        self.tracks.iter().find(|(i, _)| *i == id).map_or([0.0; 2], |(_, p)| *p)
    }
}

/// Crête d'un tampon, en stéréo (un tampon mono donne la même valeur aux deux côtés).
fn peaks(buf: &AudioBuffer) -> [f32; 2] {
    let peak = |ch: usize| buf.channel(ch).iter().fold(0.0f32, |m, x| m.max(x.abs()));
    match buf.channels() {
        0 => [0.0; 2],
        1 => [peak(0); 2],
        _ => [peak(0), peak(1)],
    }
}

fn layout_of(project: &Project) -> Vec<(Id, Vec<String>)> {
    let ids = |chain: &[PluginRef]| chain.iter().map(|r| r.plugin.clone()).collect();
    let mut l: Vec<_> = project.audio_tracks.iter().map(|t| (t.id, ids(&t.fx))).collect();
    l.push((Id(0), ids(&project.master_fx)));
    l
}

impl AudioRenderer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Recrée les processeurs si la structure du projet a changé.
    fn prepare(&mut self, project: &Project, rt: &Runtime) {
        let format = (project.settings.sample_rate, project.settings.channels);
        let layout = layout_of(project);
        if layout == self.layout && format == self.format {
            return;
        }
        let build = |chain: &[PluginRef]| -> Chain {
            chain.iter().map(|r| rt.registry.audio_fx(&r.plugin).map(|fx| fx.instantiate(format.0, format.1))).collect()
        };
        self.track_fx = project.audio_tracks.iter().map(|t| build(&t.fx)).collect();
        self.master_fx = build(&project.master_fx);
        self.layout = layout;
        self.format = format;
    }

    /// Oublie l'état des effets (à appeler après un saut de lecture).
    pub fn reset(&mut self) {
        self.track_fx.iter_mut().flatten().flatten().for_each(|p| p.reset());
        self.master_fx.iter_mut().flatten().for_each(|p| p.reset());
    }

    /// Crêtes mesurées depuis l'appel précédent (remises à zéro).
    pub fn take_levels(&mut self) -> Levels {
        std::mem::take(&mut self.levels)
    }

    /// Rend `out.frames()` échantillons à partir de l'échantillon `start` de la timeline.
    pub fn render(&mut self, project: &Project, rt: &Runtime, start: i64, out: &mut AudioBuffer) {
        self.prepare(project, rt);
        let s = &project.settings;
        let (sr, n) = (s.sample_rate, out.frames());
        let ctx = AudioContext { sample_rate: sr, time: Time::from_samples(start, sr) };
        if out.channels() != s.channels {
            out.resize(s.channels, n);
        }
        out.clear();
        let solo = project.audio_tracks.iter().any(|t| t.solo);
        let mut levels = Levels::default();
        for (ti, track) in project.audio_tracks.iter().enumerate() {
            if !track.plays(solo) {
                levels.tracks.push((track.id, [0.0; 2]));
                continue;
            }
            self.track_buf.resize(s.channels, n);
            for (ei, event) in track.events.iter().enumerate() {
                self.mix_event(project, rt, track, ei, event, start);
            }
            run_chain(rt, &track.fx, &mut self.track_fx[ti], &mut self.track_buf, &ctx);
            levels.tracks.push((track.id, apply_volume_pan(track, &self.track_buf, out, &ctx)));
        }
        run_chain(rt, &project.master_fx, &mut self.master_fx, out, &ctx);
        let (g0, g1) = (db_to_gain(project.master_volume_db.value_at(ctx.time)), db_to_gain(project.master_volume_db.value_at(ctx.end(n))));
        for ch in out.channels_mut() {
            for (i, x) in ch.iter_mut().enumerate() {
                *x *= g0 + (g1 - g0) * i as f32 / n as f32;
                // Garde-fou : un effet qui diverge ne doit jamais envoyer NaN aux enceintes.
                if !x.is_finite() {
                    *x = 0.0;
                }
            }
        }
        levels.master = peaks(out);
        self.levels.merge(&levels);
    }

    /// Ajoute la part de `event` qui tombe dans le bloc au tampon de piste.
    fn mix_event(&mut self, project: &Project, rt: &Runtime, track: &AudioTrack, index: usize, event: &AudioEvent, block_start: i64) {
        let sr = project.settings.sample_rate;
        let n = self.track_buf.frames() as i64;
        let (ev_start, ev_end) = (event.start.to_samples(sr), event.end().to_samples(sr));
        let (from, to) = (block_start.max(ev_start), (block_start + n).min(ev_end));
        if from >= to {
            return;
        }
        let Some(src) = rt.audio(event.media) else { return };
        let src_channels = src.channels().max(1);
        self.event_buf.resize(src_channels, (to - from) as usize);
        src.read(event.take_offset.to_samples(sr) + (from - ev_start), &mut self.event_buf);

        // Un chevauchement sur la piste devient un fondu enchaîné automatique : le son qui entre
        // suit la courbe du chevauchement, celui qui sort sa réciproque (retournée dans le temps).
        let prev = index.checked_sub(1).map(|i| &track.events[i]).filter(|p| p.end() > event.start);
        let next = track.events.get(index + 1).filter(|nx| nx.start < event.end());
        let (fade_in_len, fade_in_curve) = match prev {
            Some(p) => (p.end().min(event.end()) - event.start, event.transition_curve),
            None => (event.fade_in.length, event.fade_in.curve),
        };
        let (fade_out_len, fade_out_curve) = match next {
            Some(nx) => (event.end() - nx.start, nx.transition_curve.reciprocal()),
            None => (event.fade_out.length, event.fade_out.curve),
        };
        let gain = db_to_gain(event.gain_db);
        for i in 0..(to - from) as usize {
            let local = Time::from_samples(from - ev_start + i as i64, sr);
            let mut g = gain;
            if local < fade_in_len {
                g *= fade_in_curve.shape(local.seconds() / fade_in_len.seconds()) as f32;
            }
            let remaining = event.length - local;
            if remaining < fade_out_len {
                g *= 1.0 - fade_out_curve.shape(1.0 - remaining.seconds() / fade_out_len.seconds()) as f32;
            }
            let dst = (from - block_start) as usize + i;
            for ch in 0..self.track_buf.channels() {
                // Source mono → envoyée sur tous les canaux.
                let sample = self.event_buf.channel(ch.min(src_channels - 1))[i];
                self.track_buf.channel_mut(ch)[dst] += sample * g;
            }
        }
    }
}

fn run_chain(rt: &Runtime, chain: &[PluginRef], procs: &mut Chain, buf: &mut AudioBuffer, ctx: &AudioContext) {
    for (r, proc) in chain.iter().zip(procs.iter_mut()) {
        if let (true, Some(proc), Some(fx)) = (r.enabled, proc.as_mut(), rt.registry.audio_fx(&r.plugin)) {
            proc.process(buf, &Params::new(fx.info().params, &r.params), ctx);
        }
    }
}

/// Balance d'un échantillon stéréo, `pan` de −1 (gauche) à +1 (droite).
///
/// Comme dans Vegas (mode « ajouter les canaux », celui par défaut), le côté qu'on quitte se
/// replie dans l'autre au lieu de disparaître : une guitare seule à droite reste audible quand on
/// tire la piste à gauche. Vegas ajoute sans compenser, si bien qu'un son centré (mono) monte de
/// +6 dB tout à gauche et sature vite (mesuré sur Vegas Pro 2026) ; ici l'ensemble est divisé par
/// `√(1 + pan²)`, ce qui garde exactement la puissance d'un son centré (+3 dB du côté choisi,
/// même sensation de volume). Au centre, gain unité.
fn balance(l: f32, r: f32, pan: f32) -> (f32, f32) {
    let u = pan.abs().min(1.0);
    let g = 1.0 / (1.0 + u * u).sqrt();
    if pan < 0.0 { ((l + u * r) * g, (1.0 - u) * r * g) } else { ((1.0 - u) * l * g, (r + u * l) * g) }
}

/// Volume et balance de piste ([`balance`]), en rampe sur le bloc pour éviter les clics quand
/// l'enveloppe bouge. Renvoie la crête de ce que la piste ajoute (gauche, droite).
fn apply_volume_pan(track: &AudioTrack, src: &AudioBuffer, out: &mut AudioBuffer, ctx: &AudioContext) -> [f32; 2] {
    let n = src.frames();
    let t1 = ctx.end(n);
    let (v0, v1) = (db_to_gain(track.volume_db.value_at(ctx.time)), db_to_gain(track.volume_db.value_at(t1)));
    let (p0, p1) = (track.pan.value_at(ctx.time).clamp(-1.0, 1.0), track.pan.value_at(t1).clamp(-1.0, 1.0));
    let stereo = out.channels() >= 2;
    let mut peak = [0.0f32; 2];
    for i in 0..n {
        let k = i as f32 / n as f32;
        let (v, p) = (v0 + (v1 - v0) * k, p0 + (p1 - p0) * k);
        let lr = stereo.then(|| balance(src.channel(0)[i], src.channel(1)[i], p));
        for ch in 0..out.channels() {
            let x = v * match (lr, ch) {
                (Some((l, _)), 0) => l,
                (Some((_, r)), 1) => r,
                _ => src.channel(ch)[i],
            };
            out.channel_mut(ch)[i] += x;
            let side = ch.min(1);
            peak[side] = peak[side].max(x.abs());
        }
    }
    if out.channels() == 1 {
        peak[1] = peak[0];
    }
    peak
}

/// Rend tout l'audio entre `start` et `end` (hors ligne, par blocs de [`BLOCK`]).
pub fn render_audio(project: &Project, rt: &Runtime, start: Time, end: Time) -> AudioBuffer {
    let s = &project.settings;
    let (first, last) = (start.to_samples(s.sample_rate), end.to_samples(s.sample_rate));
    let total = (last - first).max(0) as usize;
    let mut out = AudioBuffer::new(s.channels, total);
    let mut renderer = AudioRenderer::new();
    let mut block = AudioBuffer::new(s.channels, BLOCK);
    let mut pos = 0;
    while pos < total {
        let len = BLOCK.min(total - pos);
        if block.frames() != len {
            block.resize(s.channels, len);
        }
        renderer.render(project, rt, first + pos as i64, &mut block);
        out.write_at(pos, &block);
        pos += len;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::*;
    use rveg_core::Curve;
    use rveg_core::params::values;

    const SR: u32 = 48_000;

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    /// Projet avec une tonalité de 1 kHz à −6 dB (amplitude ≈ 0,5) et une piste.
    fn project() -> (Project, Id, Id) {
        let mut p = Project::new(ProjectSettings { width: 32, height: 18, ..Default::default() });
        let tone = p.add_media(
            "bip",
            MediaSource::AudioGenerator { generator: PluginRef::new("rveg.gen.tone", values([("level", (-6.0206).into()), ("length", 3.0.into())])) },
        );
        let track = p.add_audio_track("A1").id;
        (p, tone, track)
    }

    fn peak(buf: &AudioBuffer, ch: usize, from: f64, to: f64) -> f32 {
        buf.channel(ch)[(from * SR as f64) as usize..(to * SR as f64) as usize].iter().fold(0.0, |m, x| m.max(x.abs()))
    }

    #[test]
    fn event_lands_at_its_position_with_gain() {
        let (mut p, tone, _) = project();
        let id = p.new_id();
        p.audio_tracks[0].add(AudioEvent::new(id, tone, s(0.5), s(1.0)).with_gain(-6.0206));
        let rt = Runtime::for_project(&p);
        let out = render_audio(&p, &rt, Time::ZERO, s(2.0));
        assert_eq!(peak(&out, 0, 0.0, 0.499), 0.0);
        assert!((peak(&out, 0, 0.6, 1.4) - 0.25).abs() < 2e-3);
        assert_eq!(peak(&out, 0, 1.501, 2.0), 0.0);
    }

    #[test]
    fn solo_mute_and_levels() {
        let (mut p, tone, _) = project();
        p.add_audio_track("A2");
        let (a, b) = (p.new_id(), p.new_id());
        p.audio_tracks[0].add(AudioEvent::new(a, tone, Time::ZERO, s(1.0)));
        p.audio_tracks[1].add(AudioEvent::new(b, tone, Time::ZERO, s(1.0)).with_gain(-6.0206));
        let rt = Runtime::for_project(&p);
        let level = |p: &Project| peak(&render_audio(p, &rt, Time::ZERO, s(0.5)), 0, 0.1, 0.5);
        assert!((level(&p) - 0.75).abs() < 5e-3, "les deux pistes");
        // Solo sur la seconde : on n'entend qu'elle.
        p.audio_tracks[1].solo = true;
        assert!((level(&p) - 0.25).abs() < 5e-3);
        // Deux pistes en solo : les deux.
        p.audio_tracks[0].solo = true;
        assert!((level(&p) - 0.75).abs() < 5e-3);
        // Muette l'emporte sur solo.
        p.audio_tracks[0].muted = true;
        assert!((level(&p) - 0.25).abs() < 5e-3);

        // Vu-mètres : crête de chaque piste (après volume) et du maître.
        let mut r = AudioRenderer::new();
        let mut block = AudioBuffer::new(p.settings.channels, BLOCK);
        r.render(&p, &rt, (0.2 * SR as f64) as i64, &mut block);
        let l = r.take_levels();
        assert_eq!(l.track(p.audio_tracks[0].id), [0.0; 2], "piste muette");
        assert!((l.track(p.audio_tracks[1].id)[0] - 0.25).abs() < 5e-3);
        assert!((l.master[0] - 0.25).abs() < 5e-3 && (l.master[1] - 0.25).abs() < 5e-3);
        assert_eq!(r.take_levels().master, [0.0; 2], "remis à zéro après lecture");
    }

    /// Deux prises du même son, en phase, qui se chevauchent d'une seconde (de 1 à 2 s).
    fn coherent_overlap(curve: Option<Curve>) -> (Project, Runtime) {
        let (mut p, tone, _) = project();
        let (a, b) = (p.new_id(), p.new_id());
        p.audio_tracks[0].add(AudioEvent::new(a, tone, Time::ZERO, s(2.0)));
        // Même phase : prise décalée d'une seconde pour rester cohérent avec le premier.
        let mut ev = AudioEvent::new(b, tone, s(1.0), s(2.0));
        ev.take_offset = s(1.0);
        if let Some(c) = curve {
            ev.transition_curve = c;
        }
        p.audio_tracks[0].add(ev);
        let rt = Runtime::for_project(&p);
        (p, rt)
    }

    /// Niveau (crête du bip à −6 dB × gain) autour de `t`.
    fn level_at(out: &AudioBuffer, t: f64) -> f32 {
        peak(out, 0, t - 0.003, t + 0.003)
    }

    /// Fondu enchaîné par défaut : la paire rapide / lente de Vegas Pro 2026. Sur un même son en
    /// phase, la somme des gains relevée dans Vegas monte à 1,5 au milieu ; sur deux sons
    /// différents, la puissance reste à 0,5 dB près celle d'un seul.
    #[test]
    fn default_crossfade_matches_vegas_2026() {
        let (p, rt) = coherent_overlap(None);
        assert_eq!(p.audio_tracks[0].events[1].transition_curve, Curve::Fast);
        let vegas = [1.0, 1.18, 1.32, 1.42, 1.48, 1.5, 1.48, 1.42, 1.32, 1.18, 1.0];
        let out = render_audio(&p, &rt, Time::ZERO, s(3.0));
        for (k, want) in vegas.iter().enumerate().skip(1).take(9) {
            let t = 1.0 + k as f64 / 10.0;
            assert!((level_at(&out, t) - 0.5 * want).abs() < 0.01, "à {t} s : {} au lieu de {}", level_at(&out, t), 0.5 * want);
        }
        // Chaque côté seul : l'entrée suit la courbe, la sortie sa réciproque.
        let mut only_b = p.clone();
        only_b.audio_tracks[0].events[0].gain_db = -200.0;
        let mut only_a = p.clone();
        only_a.audio_tracks[0].events[1].gain_db = -200.0;
        let (ob, oa) = (render_audio(&only_b, &rt, Time::ZERO, s(3.0)), render_audio(&only_a, &rt, Time::ZERO, s(3.0)));
        for k in 1..10 {
            let x = k as f64 / 10.0;
            let (gi, go) = (level_at(&ob, 1.0 + x) / 0.5, level_at(&oa, 1.0 + x) / 0.5);
            assert!((gi - Curve::Fast.shape(x) as f32).abs() < 0.02 && (go - Curve::Fast.shape(1.0 - x) as f32).abs() < 0.02, "à {x} : entrée {gi}, sortie {go}");
            let power = gi * gi + go * go;
            assert!((0.98..1.15).contains(&power), "puissance {power} à {x}");
        }
    }

    /// Douce (comme linéaire) : le niveau d'un même son raccordé reste constant.
    #[test]
    fn smooth_crossfade_keeps_the_level_of_one_sound() {
        let (p, rt) = coherent_overlap(Some(Curve::Smooth));
        let out = render_audio(&p, &rt, Time::ZERO, s(3.0));
        for k in 0..10 {
            let t = 1.0 + k as f64 * 0.1;
            assert!((peak(&out, 0, t, t + 0.05) - 0.5).abs() < 5e-3, "à {t} s");
        }
    }

    /// Balance : le côté quitté se replie dans l'autre, et un son centré garde sa puissance.
    #[test]
    fn balance_moves_the_sound_without_getting_louder() {
        for k in 0..=20 {
            let pan = -1.0 + k as f32 / 10.0;
            let (l, r) = balance(0.5, 0.5, pan);
            assert!((l * l + r * r - 0.5).abs() < 1e-6, "son centré, balance {pan} : {l} {r}");
        }
        assert_eq!(balance(0.3, -0.2, 0.0), (0.3, -0.2), "gain unité au centre");
        // Tout à gauche : la droite seule se retrouve à gauche, rien ne sort à droite.
        let (l, r) = balance(0.0, 0.5, -1.0);
        assert!((l - 0.5 / 2f32.sqrt()).abs() < 1e-6 && r == 0.0);
        // Vegas : mi-gauche = (L + R/2, R/2) ; ici le même partage, compensé.
        let (l, r) = balance(0.5, 0.5, -0.5);
        assert!((l / r - 3.0).abs() < 1e-5);
    }

    #[test]
    fn pan_fades_and_live_parameter_changes() {
        let (mut p, tone, _) = project();
        let id = p.new_id();
        p.audio_tracks[0].pan = (-1.0).into();
        p.audio_tracks[0].add(AudioEvent::new(id, tone, Time::ZERO, s(2.0)).with_fades(Fade::new(s(1.0), Curve::Linear), Fade::NONE));
        let rt = Runtime::for_project(&p);
        let out = render_audio(&p, &rt, Time::ZERO, s(2.0));
        // Fondu linéaire à mi-course (0,25), son mono tout à gauche : +3 dB à gauche.
        assert!((peak(&out, 0, 0.49, 0.51) - 0.25 * 2f32.sqrt()).abs() < 0.01, "fondu linéaire à mi-course");
        assert_eq!(peak(&out, 1, 0.0, 2.0), 0.0, "pan tout à gauche");

        // Le même moteur, bloc après bloc : un changement de volume est pris en compte aussitôt.
        let mut r = AudioRenderer::new();
        let mut block = AudioBuffer::new(2, BLOCK);
        r.render(&p, &rt, SR as i64 * 3 / 2, &mut block);
        let before = block.peak();
        p.audio_tracks[0].volume_db = (-96.0).into();
        r.render(&p, &rt, SR as i64 * 3 / 2, &mut block);
        assert!(before > 0.4 && block.peak() == 0.0);
    }

    #[test]
    fn track_fx_tail_rings_after_the_event() {
        let (mut p, tone, _) = project();
        let id = p.new_id();
        p.audio_tracks[0].fx.push(PluginRef::new("rveg.delay", values([("time", 100.0.into()), ("feedback", 0.0.into()), ("mix", 0.5.into())])));
        p.audio_tracks[0].add(AudioEvent::new(id, tone, Time::ZERO, s(0.05)));
        let rt = Runtime::for_project(&p);
        let out = render_audio(&p, &rt, Time::ZERO, s(0.3));
        // L'écho arrive 100 ms plus tard, alors que l'événement est terminé.
        assert!(peak(&out, 0, 0.11, 0.14) > 0.2);
        assert!(peak(&out, 0, 0.16, 0.3) < 1e-6);
    }
}
