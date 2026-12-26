//! Block-based audio mixing: events (their own FX, gain and fades) → track FX → track
//! volume/pan → master bus.
//!
//! Unlike video, audio has state (reverb, compressor…): rendering is sequential and
//! [`AudioRenderer::reset`] must be called on every playback jump.
//!
//! The engine receives the project **on every block**: during playback, the interface can change
//! a setting (volume, effect parameter) and the effect is immediate. The DSP processors are
//! only recreated if the structure (tracks, effect chains) changes.

use rveg_audio::stretch::{Map, Stretch, Taped, tape};
use rveg_audio::{AudioBuffer, AudioContext, AudioProcessor, db_to_gain};
use rveg_core::{Envelope, Params, PluginRef, Time, VelocityMap};

use crate::model::{AudioEvent, AudioTrack, Id, Pitch, Project};
use crate::runtime::Runtime;

/// Default block size (≈ 10.7 ms at 48 kHz).
pub const BLOCK: usize = 512;

type Chain = Vec<Option<Box<dyn AudioProcessor>>>;

#[derive(Default)]
pub struct AudioRenderer {
        /// Signature of the structure the processors were created for.
    layout: Vec<(Id, Vec<String>)>,
    format: (u32, usize),
    track_fx: Vec<Chain>,
    master_fx: Chain,
        /// The chains of the events that have effects, by event.
    event_fx: Vec<(Id, Chain)>,
    track_buf: AudioBuffer,
    event_buf: AudioBuffer,
    /// The events that play at another speed while their pitch stays, or at another pitch: where
    /// each one is.
    voices: Vec<Voice>,
    /// Blocks asked for backward: see [`AudioRenderer::scrub`].
    scrub: bool,
        /// An event's samples in the block, at the project's channels, for its effects.
    clip_buf: AudioBuffer,
        /// Peaks measured since the last call to [`AudioRenderer::take_levels`].
    levels: Levels,
}

struct Voice {
    event: Id,
    media: Id,
    /// Moved in pitch after having played like a tape: its speed then (offset, rate, velocity). What
    /// was computed from the sound only holds as long as it stays.
    tape: Option<(Time, f64, Option<Envelope<f64>>)>,
    sound: Stretch,
}

/// Peaks (maximum absolute value, per left / right channel) for the mixer's VU meters.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Levels {
        /// Master bus output, after its volume (above 1.0: clipping).
    pub master: [f32; 2],
        /// Each audio track (by identifier), after effects, volume and pan.
    pub tracks: Vec<(Id, [f32; 2])>,
}

impl Levels {
        /// Keeps the maximum of `self` and `other`.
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

/// Peak of a buffer, in stereo (a mono buffer gives the same value to both sides).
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
    l.extend(project.audio_tracks.iter().flat_map(|t| &t.events).filter(|e| !e.fx.is_empty()).map(|e| (e.id, ids(&e.fx))));
    l
}

impl AudioRenderer {
    pub fn new() -> Self {
        Self::default()
    }

        /// Recreates the processors if the project's structure changed.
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
        // An event keeps its processors (and their state) while its chain stays the same.
        let mut old = std::mem::take(&mut self.event_fx);
        let kept = |id: Id, chain: &[PluginRef]| self.layout.iter().any(|(i, l)| *i == id && l.iter().eq(chain.iter().map(|r| &r.plugin)));
        for e in project.audio_tracks.iter().flat_map(|t| &t.events).filter(|e| !e.fx.is_empty()) {
            let procs = match old.iter().position(|(i, _)| *i == e.id).filter(|_| kept(e.id, &e.fx) && format == self.format) {
                Some(i) => old.swap_remove(i).1,
                None => build(&e.fx),
            };
            self.event_fx.push((e.id, procs));
        }
        self.layout = layout;
        self.format = format;
    }

        /// Forgets the effects' state (to call after a playback jump).
    pub fn reset(&mut self) {
        self.track_fx.iter_mut().flatten().flatten().for_each(|p| p.reset());
        self.master_fx.iter_mut().flatten().for_each(|p| p.reset());
        self.event_fx.iter_mut().flat_map(|(_, c)| c).flatten().for_each(|p| p.reset());
        self.voices.clear();
    }

    /// The blocks to come are asked for backward (shuttle), each on its own: a pitch cannot be
    /// kept from one to the next, all sounds play like a tape.
    pub fn scrub(&mut self, on: bool) {
        self.scrub = on;
    }

        /// Peaks measured since the previous call (reset to zero).
    pub fn take_levels(&mut self) -> Levels {
        std::mem::take(&mut self.levels)
    }

        /// Renders `out.frames()` samples starting at timeline sample `start`.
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
                // Safeguard: a diverging effect must never send NaN to the speakers.
                if !x.is_finite() {
                    *x = 0.0;
                }
            }
        }
        levels.master = peaks(out);
        self.levels.merge(&levels);
    }

        /// Adds the part of `event` that falls in the block to the track buffer.
    fn mix_event(&mut self, project: &Project, rt: &Runtime, track: &AudioTrack, index: usize, event: &AudioEvent, block_start: i64) {
        let sr = project.settings.sample_rate;
        let n = self.track_buf.frames() as i64;
        let (ev_start, ev_end) = (event.start.to_samples(sr), event.end().to_samples(sr));
        let (from, to) = (block_start.max(ev_start), (block_start + n).min(ev_end));
        if from >= to {
            return;
        }
        let Some(src) = rt.sound(event.media, event.stream) else { return };
        let src_channels = src.channels().max(1);
        self.event_buf.resize(src_channels, (to - from) as usize);
        let shift = event.shift();
        if event.at_own_speed() && (shift.is_none() || self.scrub) {
            src.read(event.take_offset.to_samples(sr) + (from - ev_start), &mut self.event_buf);
        } else {
            // Position in the media (samples) at each sample of the clip.
            let speeds = event.velocity.as_ref().map(|v| VelocityMap::new(v.clone()));
            let (offset, rate, per_second) = (event.take_offset.seconds(), event.playback_rate, f64::from(sr));
            let map: Map = &|t: f64| {
                let local = t / per_second;
                (offset + rate * speeds.as_ref().map_or(local, |v| v.source_offset(Time::from_seconds(local)))) * per_second
            };
            // The speed of another clock is no reason to work on the pitch: nobody hears it move.
            let like_tape = !event.at_own_speed() && (event.pitch == Pitch::Tape || event.at_clock_speed());
            if self.scrub || (like_tape && shift.is_none()) {
                tape(&*src, map, from - ev_start, &mut self.event_buf);
            } else {
                let speed = like_tape.then(|| (event.take_offset, event.playback_rate, event.velocity.clone()));
                self.voices.retain(|v| v.event != event.id || (v.media == event.media && v.tape == speed));
                let i = self.voices.iter().position(|v| v.event == event.id).unwrap_or_else(|| {
                    self.voices.push(Voice { event: event.id, media: event.media, tape: speed, sound: Stretch::new(sr, src_channels) });
                    self.voices.len() - 1
                });
                let voice = &mut self.voices[i].sound;
                if like_tape {
                    voice.shift(&Taped { src: &*src, map }, &|t| t, shift, from - ev_start, &mut self.event_buf);
                } else {
                    voice.shift(&*src, map, shift, from - ev_start, &mut self.event_buf);
                }
                if to == ev_end {
                    self.voices.swap_remove(i);
                }
            }
        }

        // An overlap on the track becomes an automatic crossfade: the incoming sound
        // follows the overlap's curve, the outgoing one its reciprocal (reversed in time).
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
        // The event's sound in the block, at the project's channels (a mono source on all of
        // them), through its own effects, which see the clip's time.
        let channels = self.track_buf.channels();
        let len = (to - from) as usize;
        self.clip_buf.resize(channels, len);
        for ch in 0..channels {
            for i in 0..len {
                self.clip_buf.channel_mut(ch)[i] = self.event_buf.channel(ch.min(src_channels - 1))[i];
            }
        }
        if let Some((_, procs)) = self.event_fx.iter_mut().find(|(id, _)| *id == event.id) {
            let ctx = AudioContext { sample_rate: sr, time: Time::from_samples(from - ev_start, sr) };
            run_chain(rt, &event.fx, procs, &mut self.clip_buf, &ctx);
        }
        // A volume that moves is read every `STEP` samples of the clip, whatever the blocks.
        const STEP: i64 = 64;
        let gain = db_to_gain(event.gain_db);
        let volume = event.volume.as_ref().map(|v| move |step: i64| db_to_gain(v.value_at(Time::from_samples(step * STEP, sr))));
        let (mut step, mut ends) = (i64::MIN, (gain, gain));
        for i in 0..len {
            let sample = from - ev_start + i as i64;
            let local = Time::from_samples(sample, sr);
            let mut g = gain;
            if let Some(at) = &volume {
                let now = sample.div_euclid(STEP);
                if now != step {
                    ends = (if now == step.wrapping_add(1) { ends.1 } else { at(now) }, at(now + 1));
                    step = now;
                }
                g = ends.0 + (ends.1 - ends.0) * (sample - now * STEP) as f32 / STEP as f32;
            }
            if local < fade_in_len {
                g *= fade_in_curve.shape(local.seconds() / fade_in_len.seconds()) as f32;
            }
            let remaining = event.length - local;
            if remaining < fade_out_len {
                g *= 1.0 - fade_out_curve.shape(1.0 - remaining.seconds() / fade_out_len.seconds()) as f32;
            }
            let dst = (from - block_start) as usize + i;
            for ch in 0..channels {
                self.track_buf.channel_mut(ch)[dst] += self.clip_buf.channel(ch)[i] * g;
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

/// Pan of a stereo sample, `pan` from −1 (left) to +1 (right).
///
/// As in Vegas ("add channels" mode, the default), the side being left folds
/// into the other instead of disappearing: a lone guitar on the right stays audible when you
/// pull the track left. Vegas adds without compensating, so a centered (mono) sound rises
/// +6 dB at full left and clips quickly (measured on Vegas Pro 2026); here everything is divided by
/// `√(1 + pan²)`, which keeps the power of a centered sound exactly (+3 dB on the chosen side,
/// same perceived loudness). At center, unity gain.
fn balance(l: f32, r: f32, pan: f32) -> (f32, f32) {
    let u = pan.abs().min(1.0);
    let g = 1.0 / (1.0 + u * u).sqrt();
    if pan < 0.0 { ((l + u * r) * g, (1.0 - u) * r * g) } else { ((1.0 - u) * l * g, (r + u * l) * g) }
}

/// Track volume and pan ([`balance`]), ramped over the block to avoid clicks when
/// the envelope moves. Returns the peak of what the track adds (left, right).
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

/// Renders all the audio between `start` and `end` (offline, in blocks of [`BLOCK`]).
pub fn render_audio(project: &Project, rt: &Runtime, start: Time, end: Time) -> AudioBuffer {
    let s = &project.settings;
    let total = (end.to_samples(s.sample_rate) - start.to_samples(s.sample_rate)).max(0) as usize;
    let mut out = AudioBuffer::new(s.channels, total);
    let mut pos = 0;
    let _ = render_audio_to(project, rt, start, end, |block| {
        out.write_at(pos, block);
        pos += block.frames();
        Ok::<(), ()>(())
    });
    out
}

/// [`render_audio`], block after block: `take` receives each one, and stops everything with an
/// error.
pub fn render_audio_to<E>(project: &Project, rt: &Runtime, start: Time, end: Time, mut take: impl FnMut(&AudioBuffer) -> Result<(), E>) -> Result<(), E> {
    let s = &project.settings;
    let (mut pos, last) = (start.to_samples(s.sample_rate), end.to_samples(s.sample_rate));
    let mut renderer = AudioRenderer::new();
    let mut block = AudioBuffer::new(s.channels, BLOCK);
    while pos < last {
        let len = BLOCK.min((last - pos) as usize);
        if block.frames() != len {
            block.resize(s.channels, len);
        }
        renderer.render(project, rt, pos, &mut block);
        take(&block)?;
        pos += len as i64;
    }
    Ok(())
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

        /// Project with a 1 kHz tone at −6 dB (amplitude ≈ 0.5) and one track.
    fn project() -> (Project, Id, Id) {
        let mut p = Project::new(ProjectSettings { width: 32, height: 18, ..Default::default() });
        let tone = p.add_media(
            "beep",
            MediaSource::AudioGenerator { generator: PluginRef::new("rveg.gen.tone", values([("level", (-6.0206).into()), ("length", 3.0.into())])) },
        );
        let track = p.add_audio_track("A1").id;
        (p, tone, track)
    }

    fn peak(buf: &AudioBuffer, ch: usize, from: f64, to: f64) -> f32 {
        buf.channel(ch)[(from * SR as f64) as usize..(to * SR as f64) as usize].iter().fold(0.0, |m, x| m.max(x.abs()))
    }

    #[test]
    fn a_clips_own_effects_act_on_it_alone_in_its_time() {
        let (mut p, tone, _) = project();
        let (a, b) = (p.new_id(), p.new_id());
        // −12 dB at the clip's start, 0 dB one second into it: the clip's time, not the project's.
        let ramp = rveg_core::Envelope::from_keys([rveg_core::Keyframe::at(0.0, -12.0f32, Curve::Linear), rveg_core::Keyframe::at(1.0, 0.0, Curve::Linear)]);
        let gain = PluginRef::new("rveg.gain", values([("gain", rveg_core::ParamValue::Float(ramp))]));
        p.audio_tracks[0].add(AudioEvent::new(a, tone, s(1.0), s(1.0)).with_fx(gain));
        p.audio_tracks[0].add(AudioEvent::new(b, tone, s(2.5), s(0.5)));
        let rt = Runtime::for_project(&p);
        let out = render_audio(&p, &rt, Time::ZERO, s(3.0));
        // At the clip's start, −12 dB of 0.5; near its end, almost 0.5; the other clip untouched.
        assert!((peak(&out, 0, 1.0, 1.01) - 0.5 * 0.2512).abs() < 0.01, "{}", peak(&out, 0, 1.0, 1.01));
        assert!((peak(&out, 0, 1.95, 1.99) - 0.5).abs() < 0.02);
        assert!((peak(&out, 0, 2.6, 2.9) - 0.5).abs() < 2e-3);
        // Played in blocks with a jump, the same sound (the renderer keeps the clip's processors).
        let mut r = AudioRenderer::new();
        let mut block = AudioBuffer::new(2, BLOCK);
        r.render(&p, &rt, s(1.9).to_samples(SR), &mut block);
        let reference = render_audio(&p, &rt, s(1.9), s(1.9) + Time::from_samples(BLOCK as i64, SR));
        assert_eq!(block.channel(0), reference.channel(0));
    }

    #[test]
    fn a_clips_volume_follows_its_points_whatever_the_blocks() {
        let (mut p, tone, _) = project();
        let id = p.new_id();
        let mut e = AudioEvent::new(id, tone, s(0.5), s(2.0));
        // Down to a quarter in half a second, silence at once at 1 s, back at 1.5 s.
        e.volume = Some(rveg_core::Envelope::from_keys([(0.0, 0.0f32, Curve::Linear), (0.5, -12.0412, Curve::Hold), (1.0, -96.0, Curve::Hold), (1.5, 0.0, Curve::Linear)].map(|(t, v, c)| rveg_core::Keyframe::at(t, v, c))));
        p.audio_tracks[0].add(e);
        let rt = Runtime::for_project(&p);
        let out = render_audio(&p, &rt, Time::ZERO, s(3.0));
        for (from, to, level) in [(0.5, 0.502, 0.5), (0.749, 0.751, 0.25), (1.1, 1.4, 0.125), (1.51, 1.99, 0.0), (2.01, 2.4, 0.5)] {
            let heard = peak(&out, 0, from, to);
            assert!((heard - level).abs() < 0.01, "{from}: {heard}");
        }
        // From anywhere, in blocks of any size: the same samples.
        let mut r = AudioRenderer::new();
        for (from, size) in [(30_001i64, 777usize), (30_778, 64), (40_000, 1)] {
            let mut block = AudioBuffer::new(2, size);
            r.render(&p, &rt, from, &mut block);
            for i in 0..size {
                assert!((block.channel(0)[i] - out.channel(0)[from as usize + i]).abs() < 1e-6, "{from} + {i}");
            }
        }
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
    fn a_faster_event_reads_more_media_and_rises_in_pitch() {
        let (mut p, tone, _) = project();
        let id = p.new_id();
        let mut e = AudioEvent::new(id, tone, Time::ZERO, s(1.0));
        (e.playback_rate, e.pitch) = (2.0, Pitch::Tape);
        p.audio_tracks[0].add(e);
        let rt = Runtime::for_project(&p);
        let out = render_audio(&p, &rt, Time::ZERO, s(1.5));
        // Twice the frequency of the 1 kHz tone: 4000 sign changes per second.
        assert!((crossings(&out, 0.1, 0.9) - 3200.0).abs() < 20.0);
        // Same level, and silence once the event ends.
        assert!((peak(&out, 0, 0.1, 0.9) - 0.5).abs() < 0.01);
        assert_eq!(peak(&out, 0, 1.01, 1.5), 0.0);
    }

    /// Sign changes between two instants.
    fn crossings(out: &AudioBuffer, from: f64, to: f64) -> f64 {
        let c = &out.channel(0)[(from * SR as f64) as usize..(to * SR as f64) as usize];
        c.windows(2).filter(|w| (w[0] < 0.0) != (w[1] < 0.0)).count() as f64
    }

    /// Frequency of a tone, from its rises through zero over a second.
    fn frequency(out: &AudioBuffer, from: usize) -> usize {
        out.channel(0)[from..from + SR as usize].windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count()
    }

    #[test]
    fn a_clip_moves_by_semitones_at_any_speed_without_changing_length() {
        let (mut p, tone, _) = project();
        let id = p.new_id();
        p.audio_tracks[0].add(AudioEvent::new(id, tone, Time::ZERO, s(1.4)));
        let rt = Runtime::for_project(&p);
        for (semitones, rate, pitch, expected) in [
            (12.0f32, 1.0, Pitch::Kept, 2000.0),
            (12.0, 1.0, Pitch::Tape, 2000.0),
            (-5.0, 1.0, Pitch::Kept, 749.2),
            (7.0, 0.5, Pitch::Kept, 1498.3),
            (7.0, 0.5, Pitch::Tape, 749.2),
            (-12.0, 2.0, Pitch::Tape, 1000.0),
            // More than two octaves: two octaves.
            (99.0, 1.0, Pitch::Kept, 4000.0),
        ] {
            let e = &mut p.audio_tracks[0].events[0];
            (e.semitones, e.playback_rate, e.pitch) = (semitones, rate, pitch);
            let out = render_audio(&p, &rt, Time::ZERO, s(1.6));
            let f = frequency(&out, 9600);
            assert!((f as f64 - expected).abs() <= 2.0, "{semitones} at x{rate}, {pitch:?}: {f} Hz instead of {expected}");
            assert!(peak(&out, 0, 1.3, 1.39) > 0.4 && peak(&out, 0, 1.401, 1.6) == 0.0, "its length stays");
        }
        // A change while it plays is heard at once, from that point, without a gap.
        let mut r = AudioRenderer::new();
        let mut block = AudioBuffer::new(2, 24_000);
        (p.audio_tracks[0].events[0].semitones, p.audio_tracks[0].events[0].playback_rate) = (0.0, 1.0);
        for (i, semitones) in [0.0f32, 12.0].into_iter().enumerate() {
            p.audio_tracks[0].events[0].semitones = semitones;
            r.render(&p, &rt, i as i64 * 24_000, &mut block);
            let rises = block.channel(0).windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
            assert!(rises.abs_diff(if i == 0 { 500 } else { 1000 }) <= 2, "{semitones}: {rises}");
        }
        // Back to nothing: not in the file, and the sound untouched.
        p.audio_tracks[0].events[0].semitones = 0.0;
        assert!(!serde_json::to_string(&p.audio_tracks[0].events[0]).unwrap().contains("semitones"));
    }

    #[test]
    fn a_speed_ramp_is_heard_and_keeps_the_pitch() {
        let (mut p, tone, _) = project();
        let id = p.new_id();
        // Full speed, then a stop from 1 s to 1.5 s, then backward.
        let keys = [rveg_core::Keyframe::at(0.0, 1.0, Curve::Linear), rveg_core::Keyframe::at(1.0, 0.0, Curve::Hold), rveg_core::Keyframe::at(1.5, -0.5, Curve::Hold)];
        p.audio_tracks[0].add(AudioEvent::new(id, tone, Time::ZERO, s(2.4)).with_velocity(rveg_core::Envelope::from_keys(keys)));
        let rt = Runtime::for_project(&p);
        let out = render_audio(&p, &rt, Time::ZERO, s(2.5));
        // 1 kHz all along, silent at the stop.
        assert!((crossings(&out, 0.1, 0.8) - 1400.0).abs() < 20.0, "{}", crossings(&out, 0.1, 0.8));
        assert!((crossings(&out, 1.6, 2.3) - 1400.0).abs() < 20.0, "{}", crossings(&out, 1.6, 2.3));
        assert!(peak(&out, 0, 0.1, 0.8) > 0.45 && peak(&out, 0, 1.05, 1.45) == 0.0 && peak(&out, 0, 1.6, 2.3) > 0.45);
        // Like a tape: half the speed, half the pitch.
        p.audio_tracks[0].events[0].pitch = Pitch::Tape;
        let tape = render_audio(&p, &rt, Time::ZERO, s(2.5));
        assert!((crossings(&tape, 1.6, 2.3) - 700.0).abs() < 10.0, "{}", crossings(&tape, 1.6, 2.3));
        // Shuttle backward: each block stands on its own, at the same place as when played whole.
        p.audio_tracks[0].events[0].pitch = Pitch::Kept;
        let mut r = AudioRenderer::new();
        r.scrub(true);
        let mut block = AudioBuffer::new(2, BLOCK);
        r.render(&p, &rt, s(1.8).to_samples(SR), &mut block);
        let at = s(1.8).to_samples(SR) as usize;
        assert!(block.channel(0).iter().zip(&tape.channel(0)[at..]).all(|(a, b)| (a - b).abs() < 1e-4));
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
        assert!((level(&p) - 0.75).abs() < 5e-3, "both tracks");
        // Solo on the second: only it is heard.
        p.audio_tracks[1].solo = true;
        assert!((level(&p) - 0.25).abs() < 5e-3);
        // Two tracks soloed: both.
        p.audio_tracks[0].solo = true;
        assert!((level(&p) - 0.75).abs() < 5e-3);
        // Mute wins over solo.
        p.audio_tracks[0].muted = true;
        assert!((level(&p) - 0.25).abs() < 5e-3);

        // VU meters: peak of each track (after volume) and of the master.
        let mut r = AudioRenderer::new();
        let mut block = AudioBuffer::new(p.settings.channels, BLOCK);
        r.render(&p, &rt, (0.2 * SR as f64) as i64, &mut block);
        let l = r.take_levels();
        assert_eq!(l.track(p.audio_tracks[0].id), [0.0; 2], "muted track");
        assert!((l.track(p.audio_tracks[1].id)[0] - 0.25).abs() < 5e-3);
        assert!((l.master[0] - 0.25).abs() < 5e-3 && (l.master[1] - 0.25).abs() < 5e-3);
        assert_eq!(r.take_levels().master, [0.0; 2], "reset after reading");
    }

        /// Two takes of the same sound, in phase, overlapping by one second (from 1 to 2 s).
    fn coherent_overlap(curve: Option<Curve>) -> (Project, Runtime) {
        let (mut p, tone, _) = project();
        let (a, b) = (p.new_id(), p.new_id());
        p.audio_tracks[0].add(AudioEvent::new(a, tone, Time::ZERO, s(2.0)));
        // Same phase: take offset by one second to stay consistent with the first.
        let mut ev = AudioEvent::new(b, tone, s(1.0), s(2.0));
        ev.take_offset = s(1.0);
        if let Some(c) = curve {
            ev.transition_curve = c;
        }
        p.audio_tracks[0].add(ev);
        let rt = Runtime::for_project(&p);
        (p, rt)
    }

        /// Level (peak of the −6 dB beep × gain) around `t`.
    fn level_at(out: &AudioBuffer, t: f64) -> f32 {
        peak(out, 0, t - 0.003, t + 0.003)
    }

        /// Default crossfade: Vegas Pro 2026's fast / slow pair. On the same in-phase sound,
        /// the sum of gains measured in Vegas rises to 1.5 in the middle; on two different
        /// sounds, the power stays within 0.5 dB of a single one's.
    #[test]
    fn default_crossfade_matches_vegas_2026() {
        let (p, rt) = coherent_overlap(None);
        assert_eq!(p.audio_tracks[0].events[1].transition_curve, Curve::Fast);
        let vegas = [1.0, 1.18, 1.32, 1.42, 1.48, 1.5, 1.48, 1.42, 1.32, 1.18, 1.0];
        let out = render_audio(&p, &rt, Time::ZERO, s(3.0));
        for (k, want) in vegas.iter().enumerate().skip(1).take(9) {
            let t = 1.0 + k as f64 / 10.0;
            assert!((level_at(&out, t) - 0.5 * want).abs() < 0.01, "at {t} s: {} instead of {}", level_at(&out, t), 0.5 * want);
        }
        // Each side alone: the entry follows the curve, the exit its reciprocal.
        let mut only_b = p.clone();
        only_b.audio_tracks[0].events[0].gain_db = -200.0;
        let mut only_a = p.clone();
        only_a.audio_tracks[0].events[1].gain_db = -200.0;
        let (ob, oa) = (render_audio(&only_b, &rt, Time::ZERO, s(3.0)), render_audio(&only_a, &rt, Time::ZERO, s(3.0)));
        for k in 1..10 {
            let x = k as f64 / 10.0;
            let (gi, go) = (level_at(&ob, 1.0 + x) / 0.5, level_at(&oa, 1.0 + x) / 0.5);
            assert!((gi - Curve::Fast.shape(x) as f32).abs() < 0.02 && (go - Curve::Fast.shape(1.0 - x) as f32).abs() < 0.02, "at {x}: in {gi}, out {go}");
            let power = gi * gi + go * go;
            assert!((0.98..1.15).contains(&power), "power {power} at {x}");
        }
    }

        /// Smooth (like linear): the level of the same sound spliced together stays constant.
    #[test]
    fn smooth_crossfade_keeps_the_level_of_one_sound() {
        let (p, rt) = coherent_overlap(Some(Curve::Smooth));
        let out = render_audio(&p, &rt, Time::ZERO, s(3.0));
        for k in 0..10 {
            let t = 1.0 + k as f64 * 0.1;
            assert!((peak(&out, 0, t, t + 0.05) - 0.5).abs() < 5e-3, "at {t} s");
        }
    }

        /// Pan: the side being left folds into the other, and a centered sound keeps its power.
    #[test]
    fn balance_moves_the_sound_without_getting_louder() {
        for k in 0..=20 {
            let pan = -1.0 + k as f32 / 10.0;
            let (l, r) = balance(0.5, 0.5, pan);
            assert!((l * l + r * r - 0.5).abs() < 1e-6, "centered sound, pan {pan}: {l} {r}");
        }
        assert_eq!(balance(0.3, -0.2, 0.0), (0.3, -0.2), "unity gain at the center");
        // Full left: the right alone ends up on the left, nothing comes out on the right.
        let (l, r) = balance(0.0, 0.5, -1.0);
        assert!((l - 0.5 / 2f32.sqrt()).abs() < 1e-6 && r == 0.0);
        // Vegas: half-left = (L + R/2, R/2); here the same split, compensated.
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
        // Linear fade at mid-course (0.25), mono sound full left: +3 dB on the left.
        assert!((peak(&out, 0, 0.49, 0.51) - 0.25 * 2f32.sqrt()).abs() < 0.01, "linear fade halfway");
        assert_eq!(peak(&out, 1, 0.0, 2.0), 0.0, "pan hard left");

        // The same engine, block after block: a volume change is picked up immediately.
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
        // The echo arrives 100 ms later, when the event is already over.
        assert!(peak(&out, 0, 0.11, 0.14) > 0.2);
        assert!(peak(&out, 0, 0.16, 0.3) < 1e-6);
    }
}
