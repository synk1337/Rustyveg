//! The sound effects: nine families (whooshes, impacts, risers, interface, cartoon and game,
//! objects, glitches, drums, ambiences), each a generator with a style and the same settings:
//! length, pitch, space, reversed, variation. Everything is computed here: no sound file, nothing
//! to license.
//!
//! [`library`] lists them ready to use, and [`moment`] finds where a sound strikes: what one
//! wants on the cut.

use std::f32::consts::{PI, TAU};
use std::sync::Arc;

use rveg_core::i18n::n_;
use rveg_core::{Envelope, ParamSpec, ParamValue, Params, PluginInfo, PluginRef, Time};

use crate::AudioBuffer;
use crate::source::{AudioGenerator, AudioSource, sfx};
use crate::synth::{Pass, Sweep, Take, Wave, glide, hit, swell};

/// One sound of a family.
#[derive(Debug)]
struct Style {
    name: &'static str,
    /// Length (s) and space (%) it sounds best with.
    length: f32,
    space: f32,
    /// Loudness of its strongest 50 ms (dB).
    level: f32,
    make: fn(&mut Take),
}

const fn style(name: &'static str, length: f32, space: f32, level: f32, make: fn(&mut Take)) -> Style {
    Style { name, length, space, level, make }
}

/// A family of sounds, as a generator plug-in.
#[derive(Debug)]
struct Family {
    info: &'static PluginInfo,
    styles: &'static [Style],
    /// The styles start after this many older sounds, kept as they were (`classic`).
    classic: Option<fn(u32, f32, u32) -> crate::source::Clip>,
    /// An ambience: made once, then repeated without a seam.
    looped: bool,
}

/// Names of the styles, for the Style setting.
const fn names<const N: usize>(styles: &[Style]) -> [&'static str; N] {
    let mut out = [""; N];
    let mut i = 0;
    // The first ones are the classic sound's, when there is one.
    let first = N - styles.len();
    while i < N {
        out[i] = if i < first { n_("Classic") } else { styles[i - first].name };
        i += 1;
    }
    out
}

/// How long an ambience is before it repeats, and how long the two ends are mixed (s).
const PERIOD: f32 = 19.0;
const SEAM: f32 = 1.5;

macro_rules! family {
    ($info:ident, $names:ident, $id:literal, $name:expr, $styles:ident, $extra:literal, $length:literal, $max:literal, $seed:literal) => {
        static $names: [&str; $styles.len() + $extra] = names(&$styles);
        static $info: PluginInfo = PluginInfo {
            id: $id,
            name: $name,
            category: n_("Sound effects"),
            params: &[
                ParamSpec::choice("style", n_("Style"), &$names, 0),
                ParamSpec::float("length", n_("Length"), n_("s"), 0.05, $max, $length),
                ParamSpec::float("pitch", n_("Pitch"), n_("st"), -24.0, 24.0, 0.0),
                ParamSpec::float("space", n_("Reverb"), "%", 0.0, 100.0, 0.0),
                ParamSpec::toggle("reverse", n_("Reversed"), false),
                ParamSpec::float("seed", n_("Variation"), "", 1.0, 9999.0, $seed),
            ],
        };
    };
}

family!(WHOOSH, WHOOSH_NAMES, "rveg.gen.whoosh", n_("Whoosh"), WHOOSHES, 1, 0.9, 10.0, 7.0);
family!(IMPACT, IMPACT_NAMES, "rveg.gen.impact", n_("Impact"), IMPACTS, 1, 1.4, 10.0, 11.0);
family!(RISER, RISER_NAMES, "rveg.gen.riser", n_("Riser"), RISERS, 0, 3.0, 60.0, 1.0);
family!(INTERFACE, INTERFACE_NAMES, "rveg.gen.interface", n_("Interface sound"), INTERFACES, 0, 0.4, 10.0, 1.0);
family!(CARTOON, CARTOON_NAMES, "rveg.gen.cartoon", n_("Cartoon and game sound"), CARTOONS, 0, 0.8, 10.0, 1.0);
family!(OBJECT, OBJECT_NAMES, "rveg.gen.object", n_("Object"), OBJECTS, 0, 2.0, 60.0, 1.0);
family!(GLITCH, GLITCH_NAMES, "rveg.gen.glitch", n_("Glitch"), GLITCHES, 0, 0.8, 30.0, 1.0);
family!(DRUM, DRUM_NAMES, "rveg.gen.drum", n_("Drum"), DRUMS, 0, 0.6, 20.0, 1.0);
family!(AMBIENCE, AMBIENCE_NAMES, "rveg.gen.ambience", n_("Ambience"), AMBIENCES, 0, 20.0, 3600.0, 1.0);

static FAMILIES: [Family; 9] = [
    Family { info: &WHOOSH, styles: &WHOOSHES, classic: Some(sfx::whoosh), looped: false },
    Family { info: &IMPACT, styles: &IMPACTS, classic: Some(sfx::impact), looped: false },
    Family { info: &RISER, styles: &RISERS, classic: None, looped: false },
    Family { info: &INTERFACE, styles: &INTERFACES, classic: None, looped: false },
    Family { info: &CARTOON, styles: &CARTOONS, classic: None, looped: false },
    Family { info: &OBJECT, styles: &OBJECTS, classic: None, looped: false },
    Family { info: &GLITCH, styles: &GLITCHES, classic: None, looped: false },
    Family { info: &DRUM, styles: &DRUMS, classic: None, looped: false },
    Family { info: &AMBIENCE, styles: &AMBIENCES, classic: None, looped: true },
];

impl AudioGenerator for &'static Family {
    fn info(&self) -> &'static PluginInfo {
        self.info
    }

    fn create(&self, p: &Params, sample_rate: u32) -> Arc<dyn AudioSource> {
        const Z: Time = Time::ZERO;
        let (length, seed) = (p.float("length", Z), p.float("seed", Z) as u32);
        let (pitch, space) = (p.float("pitch", Z), p.float("space", Z) / 100.0);
        let (choice, reverse) = (p.choice("style") as usize, p.toggle("reverse"));
        let first = usize::from(self.classic.is_some());
        if let (Some(classic), 0) = (self.classic, choice) {
            let clip = classic(sample_rate, length, seed);
            if !reverse && space <= 0.0 {
                return Arc::new(clip);
            }
            let mut take = Take::new(sample_rate, length, length, 0.0, seed);
            take.l.copy_from_slice(clip.data.channel(0));
            take.r.copy_from_slice(clip.data.channel(1));
            if reverse {
                take.reverse();
            }
            if space > 0.0 {
                take.room(space);
            }
            return Arc::new(take.into_clip());
        }
        let style = &self.styles[choice.saturating_sub(first).min(self.styles.len() - 1)];
        // The echo rings within the length asked, after the sound itself.
        let total = if self.looped { PERIOD } else { length };
        let tail = if space > 0.0 && !self.looped { (0.2 + 1.6 * space).min(length * 0.3) } else { 0.0 };
        let mut take = Take::new(sample_rate, total - tail, total, pitch, seed.wrapping_mul(0x9E37_79B1) ^ (choice as u32 + 1).wrapping_mul(0x85EB_CA6B));
        (style.make)(&mut take);
        if reverse {
            take.reverse();
        }
        if space > 0.0 {
            take.room(space);
        }
        if self.looped {
            // Levelled without a fade: the seam does it.
            take.even_out(style.level);
            return Arc::new(take.into_loop(SEAM, length));
        }
        take.finish(style.level);
        Arc::new(take.into_clip())
    }
}

/// The generators of this module.
pub(crate) fn generators() -> Vec<Arc<dyn AudioGenerator>> {
    FAMILIES.iter().map(|f| Arc::new(f) as Arc<dyn AudioGenerator>).collect()
}

// ---- Whooshes ----------------------------------------------------------------------------------

static WHOOSHES: [Style; 9] = [
    style(n_("Soft whoosh"), 0.9, 12.0, -17.0, |s| {
        s.sweep(Sweep { gain: 1.0, pass: Pass::Band, low: 220.0, high: 1900.0, q: 0.8, peak: 0.5, rise: 2.0, fall: 2.2, pan: (-0.5, 0.5), width: 0.6 });
        s.sweep(Sweep { gain: 0.5, pass: Pass::Low, low: 120.0, high: 500.0, q: 0.7, peak: 0.52, rise: 2.0, fall: 1.8, pan: (-0.3, 0.3), width: 0.5 });
    }),
    style(n_("Fast whoosh"), 0.45, 10.0, -14.0, |s| {
        s.sweep(Sweep { gain: 1.0, pass: Pass::Band, low: 450.0, high: 5200.0, q: 0.9, peak: 0.52, rise: 3.0, fall: 2.6, pan: (-0.9, 0.9), width: 0.3 });
        s.sweep(Sweep { gain: 0.35, pass: Pass::High, low: 3000.0, high: 8000.0, q: 0.7, peak: 0.52, rise: 4.0, fall: 3.0, pan: (-0.9, 0.9), width: 0.4 });
        s.sweep(Sweep { gain: 0.8, pass: Pass::Low, low: 150.0, high: 700.0, q: 0.8, peak: 0.54, rise: 3.0, fall: 2.0, pan: (-0.5, 0.5), width: 0.3 });
    }),
    style(n_("Deep whoosh"), 1.4, 22.0, -15.0, |s| {
        s.sweep(Sweep { gain: 1.4, pass: Pass::Low, low: 60.0, high: 420.0, q: 1.3, peak: 0.5, rise: 2.4, fall: 1.9, pan: (-0.4, 0.4), width: 0.4 });
        s.sweep(Sweep { gain: 0.4, pass: Pass::Band, low: 200.0, high: 1400.0, q: 0.7, peak: 0.5, rise: 3.0, fall: 2.6, pan: (-0.6, 0.6), width: 0.6 });
        let body = s.body;
        s.tone(0.0, body, 0.5, 0.0, Wave::Sine, |t| glide(38.0, 78.0, swell(t / body, 0.5, 1.0, 1.0)), |t| swell(t / body, 0.5, 2.0, 1.6));
        s.drive(1.4);
    }),
    style(n_("Airy whoosh"), 1.2, 25.0, -20.0, |s| {
        s.sweep(Sweep { gain: 1.0, pass: Pass::High, low: 1800.0, high: 6000.0, q: 0.6, peak: 0.5, rise: 1.8, fall: 2.0, pan: (-0.3, 0.3), width: 1.0 });
        s.sweep(Sweep { gain: 0.8, pass: Pass::Band, low: 700.0, high: 3000.0, q: 0.7, peak: 0.45, rise: 1.8, fall: 2.0, pan: (0.4, -0.4), width: 1.0 });
    }),
    style(n_("Metallic whoosh"), 0.9, 25.0, -16.0, |s| {
        for (i, ratio) in [1.0f32, 1.47, 2.09, 2.96, 4.12, 5.31].into_iter().enumerate() {
            let side = if i % 2 == 0 { 0.7 } else { -0.7 };
            s.sweep(Sweep { gain: 1.6 / (1.0 + i as f32 * 0.4), pass: Pass::Band, low: 330.0 * ratio, high: 1250.0 * ratio, q: 14.0, peak: 0.5, rise: 2.4, fall: 2.0, pan: (-side, side), width: 0.3 });
        }
        s.sweep(Sweep { gain: 0.35, pass: Pass::Band, low: 400.0, high: 4000.0, q: 0.8, peak: 0.5, rise: 3.0, fall: 2.6, pan: (-0.6, 0.6), width: 0.6 });
    }),
    style(n_("Spinning whoosh"), 1.2, 12.0, -16.0, |s| {
        s.sweep(Sweep { gain: 1.0, pass: Pass::Band, low: 260.0, high: 1500.0, q: 0.9, peak: 0.55, rise: 1.5, fall: 1.8, pan: (-0.6, 0.6), width: 0.3 });
        s.sweep(Sweep { gain: 0.7, pass: Pass::Low, low: 120.0, high: 500.0, q: 0.8, peak: 0.55, rise: 1.5, fall: 1.6, pan: (0.0, 0.0), width: 0.3 });
        // Blades that go by, faster towards the middle.
        let body = s.body;
        s.shape(|t| {
            let x = (t / body).min(1.0);
            let turns = body * (9.0 * x + 13.0 * (x * x - x * x * x / 1.5));
            0.12 + 0.88 * (0.5 - 0.5 * (TAU * turns).cos()).powf(1.6)
        });
    }),
    style(n_("Whip"), 0.5, 18.0, -12.0, |s| {
        s.sweep(Sweep { gain: 0.6, pass: Pass::Band, low: 500.0, high: 7000.0, q: 1.0, peak: 0.6, rise: 5.0, fall: 9.0, pan: (-0.6, 0.2), width: 0.2 });
        let at = s.body * 0.6;
        s.hiss(at, 0.12, 3.0, 0.2, Pass::High, 0.8, |t| 5000.0 - 20_000.0 * t.min(0.15), |t| hit(t, 0.0004, 0.006));
        s.hiss(at, 0.2, 1.4, 0.3, Pass::Band, 0.9, |t| glide(3200.0, 700.0, t / 0.08), |t| hit(t, 0.0006, 0.022));
        s.drive(1.5);
    }),
    style(n_("Inhale"), 0.8, 0.0, -15.0, |s| {
        s.sweep(Sweep { gain: 1.0, pass: Pass::Band, low: 180.0, high: 3800.0, q: 0.9, peak: 0.985, rise: 2.6, fall: 0.6, pan: (0.0, 0.0), width: 0.8 });
        s.sweep(Sweep { gain: 0.7, pass: Pass::Low, low: 60.0, high: 380.0, q: 1.0, peak: 0.985, rise: 2.4, fall: 0.6, pan: (0.0, 0.0), width: 0.2 });
    }),
    style(n_("Double whoosh"), 0.8, 10.0, -14.0, |s| {
        for (at, len, side) in [(0.0, 0.52, -0.8), (0.44, 0.56, 0.8)] {
            let (at, len) = (at * s.body, len * s.body);
            let env = move |t: f32| swell(t / len, 0.52, 2.8, 2.4);
            s.moving_hiss(at, len, 1.0, 0.3, Pass::Band, 0.9, |t| glide(400.0, 4200.0, env(t).powf(0.6)), env, move |t| -side + 2.0 * side * t / len);
            s.hiss(at, len, 0.6, 0.3, Pass::Low, 0.8, |t| glide(140.0, 600.0, env(t)), env);
        }
    }),
];

// ---- Impacts -----------------------------------------------------------------------------------

/// A falling low note: the body of an impact.
fn thump(s: &mut Take, gain: f32, from: f32, to: f32, fall: f32, decay: f32) {
    let len = s.body;
    s.tone(0.0, len, gain, 0.0, Wave::Sine, |t| to + (from - to) * (-t / fall).exp(), |t| hit(t, 0.002, decay) * swell(t / len, 0.0, 1.0, 0.5));
}

static IMPACTS: [Style; 10] = [
    style(n_("Cinematic impact"), 2.6, 45.0, -12.0, |s| {
        thump(s, 1.2, 130.0, 34.0, 0.08, 0.55);
        s.ring(0.0, 0.5, 0.0, &[(71.0, 0.5, 1.0), (108.0, 0.32, 0.7), (163.0, 0.2, 0.5), (241.0, 0.12, 0.35)]);
        s.hiss(0.0, 1.2, 1.1, 0.7, Pass::Low, 0.7, |t| glide(5200.0, 240.0, t / 0.5), |t| hit(t, 0.001, 0.13));
        s.drive(1.7);
    }),
    style(n_("Deep boom"), 3.5, 60.0, -13.0, |s| {
        thump(s, 1.3, 78.0, 26.0, 0.22, 1.1);
        s.hiss(0.0, 3.0, 1.6, 0.8, Pass::Low, 0.8, |t| glide(420.0, 60.0, t / 1.6), |t| hit(t, 0.012, 0.6));
        s.drive(1.6);
    }),
    style(n_("Sub drop"), 2.2, 0.0, -12.0, |s| {
        let len = s.body;
        s.tone(0.0, len, 1.0, 0.0, Wave::Sine, |t| glide(125.0, 24.0, (t / len).powf(0.6)), |t| hit(t, 0.004, len * 0.9) * (1.0 - (t / len).powi(4)));
        s.hiss(0.0, 0.08, 0.35, 0.0, Pass::Low, 0.7, |_| 1800.0, |t| hit(t, 0.0005, 0.012));
        s.drive(1.8);
    }),
    style(n_("Punch"), 0.45, 10.0, -11.0, |s| {
        thump(s, 1.2, 210.0, 58.0, 0.022, 0.07);
        s.hiss(0.0, 0.3, 1.8, 0.2, Pass::Band, 0.8, |t| glide(1900.0, 700.0, t / 0.05), |t| hit(t, 0.0008, 0.022));
        s.hiss(0.0, 0.2, 0.9, 0.3, Pass::High, 0.7, |_| 3500.0, |t| hit(t, 0.0003, 0.007));
        s.drive(2.2);
    }),
    style(n_("Door slam"), 1.1, 35.0, -12.0, |s| {
        for (at, gain) in [(0.0, 1.0), (0.062, 0.35), (0.11, 0.12)] {
            s.ring(at, gain, 0.0, &[(94.0, 0.09, 1.0), (143.0, 0.07, 0.8), (212.0, 0.05, 0.6), (334.0, 0.035, 0.5), (521.0, 0.02, 0.35)]);
            s.hiss(at, 0.4, gain * 1.6, 0.4, Pass::Low, 0.7, |t| glide(2600.0, 400.0, t / 0.08), |t| hit(t, 0.0008, 0.035));
        }
        s.drive(1.8);
    }),
    style(n_("Metal hit"), 2.4, 35.0, -14.0, |s| {
        let base = 176.0;
        let mut modes = Vec::new();
        for (i, ratio) in [1.0f32, 1.42, 2.08, 2.57, 3.16, 4.19, 5.43, 6.79, 8.21, 10.4, 13.1].into_iter().enumerate() {
            let detune = s.random(0.985, 1.015);
            modes.push((base * ratio * detune, 0.95 / (1.0 + i as f32 * 0.42), 0.9 / (1.0 + i as f32 * 0.22)));
        }
        s.ring(0.0, 0.35, -0.25, &modes);
        let wider: Vec<_> = modes.iter().map(|(f, d, g)| (f * 1.004, *d, *g)).collect();
        s.ring(0.0, 0.35, 0.25, &wider);
        s.hiss(0.0, 0.2, 1.0, 0.4, Pass::Band, 0.8, |_| 3000.0, |t| hit(t, 0.0004, 0.01));
        thump(s, 0.5, 150.0, 70.0, 0.02, 0.06);
        s.drive(1.3);
    }),
    style(n_("Glass break"), 1.6, 22.0, -15.0, |s| {
        s.hiss(0.0, 0.5, 1.5, 0.6, Pass::High, 0.7, |_| 2800.0, |t| hit(t, 0.0005, 0.04));
        let mut at = 0.0;
        while at < s.body {
            let x = at / s.body;
            let (freq, decay) = (s.random(2300.0, 9500.0), s.random(0.012, 0.075));
            let (gain, pan) = (s.random(0.15, 0.8) * (1.0 - x).powf(2.2), s.random(-0.9, 0.9));
            s.ring(at, gain, pan, &[(freq, decay, 1.0), (freq * 1.53, decay * 0.7, 0.6), (freq * 2.27, decay * 0.4, 0.4)]);
            at += s.wait(260.0 * (1.0 - x).powi(3) + 6.0);
        }
    }),
    style(n_("Explosion"), 3.2, 40.0, -11.0, |s| {
        thump(s, 1.2, 110.0, 30.0, 0.12, 0.5);
        s.hiss(0.0, 3.0, 2.6, 0.7, Pass::Low, 0.8, |t| glide(4200.0, 110.0, (t / 1.5).powf(0.55)), |t| hit(t, 0.002, 0.55));
        // Debris.
        let mut at = 0.12;
        while at < s.body {
            let g = s.random(0.1, 0.6) * (1.0 - at / s.body).powi(2);
            let (f, d, w) = (s.random(400.0, 2600.0), s.random(0.004, 0.02), s.random(0.2, 1.0));
            s.hiss(at, 0.12, g * 2.0, w, Pass::Band, 1.6, |_| f, |t| hit(t, 0.0006, d));
            at += s.wait(22.0);
        }
        s.drive(2.4);
    }),
    style(n_("Thunder"), 5.0, 55.0, -13.0, |s| {
        for (at, g) in [(0.0, 1.0), (0.07, 0.6), (0.16, 0.8), (0.31, 0.4)] {
            s.hiss(at, 0.8, g * 1.8, 0.7, Pass::Band, 0.7, |t| glide(2600.0, 260.0, t / 0.35), |t| hit(t, 0.001, 0.07));
        }
        // It rolls on, by waves.
        let waves: Vec<(f32, f32, f32)> = (0..9).map(|_| (s.random(0.1, 0.75), s.random(0.12, 0.4), s.random(0.4, 1.0))).collect();
        let body = s.body;
        let roll = move |t: f32| waves.iter().map(|(at, w, g)| g * (-((t - at * body) / (w * body * 0.35)).powi(2)).exp()).sum::<f32>() * (-t / (body * 0.32)).exp();
        s.hiss(0.0, body, 2.6, 0.9, Pass::Low, 0.8, |t| glide(300.0, 70.0, t / body), roll);
        s.drive(1.6);
    }),
    style(n_("Reversed impact"), 1.8, 0.0, -13.0, |s| {
        thump(s, 1.1, 90.0, 38.0, 0.2, 0.5);
        s.hiss(0.0, s.body, 1.0, 0.7, Pass::Low, 0.7, |t| glide(6000.0, 180.0, t / 0.9), |t| hit(t, 0.004, 0.34));
        s.room(0.4);
        s.drive(1.5);
        s.reverse();
    }),
];

// ---- Risers ------------------------------------------------------------------------------------

static RISERS: [Style; 8] = [
    style(n_("Noise riser"), 3.0, 20.0, -14.0, |s| {
        let len = s.body;
        let up = move |t: f32| (t / len).powf(2.0);
        s.hiss(0.0, len, 1.0, 0.7, Pass::Band, 1.4, |t| glide(180.0, 9000.0, t / len), up);
        s.hiss(0.0, len, 0.4, 1.0, Pass::High, 0.7, |t| glide(1500.0, 7000.0, t / len), move |t| (t / len).powf(3.5));
    }),
    style(n_("Synth riser"), 4.0, 30.0, -14.0, |s| {
        let len = s.body;
        for (k, (detune, pan)) in [(0.992, -0.7), (1.0, 0.0), (1.009, 0.7), (2.004, -0.3), (1.5, 0.35)].into_iter().enumerate() {
            let gain = if k < 3 { 0.5 } else { 0.22 };
            s.tone(0.0, len, gain, pan, Wave::Saw, move |t| detune * glide(110.0, 440.0, (t / len).powf(1.3)), |_| 1.0);
        }
        s.filter(Pass::Low, 1.6, move |t| glide(180.0, 9000.0, (t / len).powf(1.2)));
        s.hiss(0.0, len, 0.3, 0.9, Pass::Band, 1.0, |t| glide(400.0, 8000.0, t / len), |t| (t / len).powi(3));
        s.shape(move |t| (t / len).min(1.0).powf(1.5) * if t < len { 1.0 } else { 0.0 });
    }),
    style(n_("Pulsing riser"), 4.0, 22.0, -14.0, |s| {
        let len = s.body;
        for (detune, pan) in [(0.995, -0.6), (1.006, 0.6)] {
            s.tone(0.0, len, 0.6, pan, Wave::Saw, move |t| detune * glide(98.0, 196.0, t / len), |_| 1.0);
        }
        s.hiss(0.0, len, 0.5, 0.7, Pass::Band, 1.2, |t| glide(300.0, 6000.0, t / len), |t| t / len);
        s.filter(Pass::Low, 1.8, move |t| glide(300.0, 8000.0, t / len));
        // Beats closer and closer: from 3 to 24 per second.
        s.shape(move |t| {
            let x = (t / len).min(1.0);
            let beats = 3.0 * len * (8f32.powf(x) - 1.0) / 8f32.ln();
            let beat = beats.fract();
            x.powf(1.1) * (1.0 - beat).powf(1.4) * (beat / 0.04).min(1.0) * if t < len { 1.0 } else { 0.0 }
        });
    }),
    style(n_("Endless riser"), 6.0, 35.0, -17.0, |s| {
        // Shepard's glissando: voices one octave apart, that come in at the bottom and go out at
        // the top. It seems to rise forever.
        let len = s.body;
        for voice in 0..7 {
            let at = move |t: f32| (voice as f32 + t / len * 2.0) % 7.0 / 7.0;
            let pan = if voice % 2 == 0 { -0.35 } else { 0.35 };
            s.tone(0.0, len, 0.4, pan, Wave::Triangle, move |t| glide(55.0, 55.0 * 128.0, at(t)), move |t| (PI * at(t)).sin().powi(2));
        }
        s.shape(move |t| if t < len { 0.06 + 0.94 * (t / len).powf(1.2) } else { 0.0 });
    }),
    style(n_("Reversed cymbal"), 2.2, 12.0, -15.0, |s| {
        crash(s, 1.0, s.body * 0.33);
        s.reverse();
    }),
    style(n_("Tension strings"), 4.0, 40.0, -16.0, |s| {
        let len = s.body;
        for k in 0..8 {
            let (detune, rate, pan) = (s.random(0.985, 1.015), s.random(5.0, 7.5), s.random(-0.9, 0.9));
            let interval = [1.0, 1.0595, 1.498, 2.0][k % 4];
            s.tone(0.0, len, 0.25, pan, Wave::Saw, move |t| 220.0 * interval * detune * glide(1.0, 1.6, (t / len).powi(2)) * (1.0 + 0.006 * (TAU * rate * t).sin()), |_| 1.0);
        }
        s.filter(Pass::Low, 0.8, move |t| glide(700.0, 6500.0, t / len));
        // Bows that tremble.
        s.shape(move |t| (t / len).min(1.0).powf(1.7) * (0.72 + 0.28 * (TAU * 11.0 * t).sin()) * if t < len { 1.0 } else { 0.0 });
    }),
    style(n_("Falling synth"), 2.5, 30.0, -14.0, |s| {
        let len = s.body;
        for (detune, pan) in [(0.992, -0.7), (1.0, 0.0), (1.009, 0.7)] {
            s.tone(0.0, len, 0.5, pan, Wave::Saw, move |t| detune * glide(660.0, 55.0, (t / len).powf(0.8)), |_| 1.0);
        }
        s.hiss(0.0, len, 0.3, 0.9, Pass::Band, 1.0, |t| glide(8000.0, 300.0, t / len), |t| 1.0 - t / len);
        s.filter(Pass::Low, 1.5, move |t| glide(8000.0, 150.0, t / len));
        s.shape(move |t| hit(t, 0.004, len * 0.5) * (1.0 - (t / len).min(1.0)).powf(0.7));
    }),
    style(n_("Falling noise"), 2.0, 20.0, -14.0, |s| {
        let len = s.body;
        s.hiss(0.0, len, 1.0, 0.7, Pass::Band, 1.3, |t| glide(9000.0, 160.0, t / len), |t| hit(t, 0.003, len) * (1.0 - t / len).powf(1.6));
    }),
];

// ---- Interface ---------------------------------------------------------------------------------

static INTERFACES: [Style; 10] = [
    style(n_("Click"), 0.15, 0.0, -20.0, |s| {
        for (at, gain, f) in [(0.0, 1.0, 1900.0), (0.075, 0.55, 2500.0)] {
            s.hiss(at, 0.03, gain * 1.5, 0.1, Pass::Band, 1.4, |_| f * 1.6, |t| hit(t, 0.0002, 0.0016));
            s.ring(at, gain * 0.6, 0.0, &[(f, 0.004, 1.0), (f * 2.3, 0.002, 0.6)]);
        }
    }),
    style(n_("Tick"), 0.1, 0.0, -22.0, |s| {
        s.ring(0.0, 1.0, 0.0, &[(3200.0, 0.006, 1.0), (5100.0, 0.003, 0.4)]);
    }),
    style(n_("Plop"), 0.18, 0.0, -17.0, |s| {
        s.tone(0.0, 0.16, 1.0, 0.0, Wave::Sine, |t| glide(330.0, 1150.0, t / 0.05), |t| hit(t, 0.003, 0.022));
        s.hiss(0.0, 0.02, 0.4, 0.0, Pass::Band, 1.0, |_| 1500.0, |t| hit(t, 0.0004, 0.002));
    }),
    style(n_("Bubble"), 0.6, 8.0, -18.0, |s| {
        let mut at = 0.0;
        while at < s.body - 0.08 {
            let (f, g, p) = (s.random(380.0, 900.0), s.random(0.5, 1.0), s.random(-0.4, 0.4));
            s.tone(at, 0.12, g, p, Wave::Sine, move |t| f * (1.0 + 9.0 * t), |t| hit(t, 0.004, 0.028));
            at += s.random(0.05, 0.15);
        }
    }),
    style(n_("Ding"), 1.6, 15.0, -18.0, |s| s.bell(0.0, 1318.5, 0.42, 1.0, 0.0, 1.0)),
    style(n_("Notification"), 1.3, 18.0, -18.0, |s| {
        s.bell(0.0, 1174.7, 0.2, 0.9, -0.15, 0.6);
        s.bell(0.13, 1760.0, 0.32, 1.0, 0.15, 0.6);
    }),
    style(n_("Success"), 1.5, 20.0, -17.0, |s| {
        for (i, f) in [1046.5, 1318.5, 1568.0, 2093.0].into_iter().enumerate() {
            s.bell(i as f32 * 0.085, f, if i == 3 { 0.4 } else { 0.16 }, 0.8, i as f32 * 0.2 - 0.3, 0.5);
        }
    }),
    style(n_("Error"), 0.5, 0.0, -17.0, |s| {
        for (at, len) in [(0.0, 0.11), (0.17, 0.22)] {
            s.tone(at, len, 0.7, 0.0, Wave::Square, |_| 155.0, |t| (t / 0.004).min(1.0) * ((len - t) / 0.01).clamp(0.0, 1.0));
            s.tone(at, len, 0.5, 0.0, Wave::Saw, |_| 233.0, |t| (t / 0.004).min(1.0) * ((len - t) / 0.01).clamp(0.0, 1.0));
        }
        s.filter(Pass::Low, 0.8, |_| 2600.0);
    }),
    style(n_("Swipe"), 0.28, 0.0, -20.0, |s| {
        s.sweep(Sweep { gain: 1.0, pass: Pass::Band, low: 1100.0, high: 5200.0, q: 0.9, peak: 0.45, rise: 1.6, fall: 1.8, pan: (-0.6, 0.6), width: 0.2 });
    }),
    style(n_("Sparkle"), 1.6, 40.0, -19.0, |s| {
        let notes = [2093.0, 2349.3, 2637.0, 3136.0, 3520.0, 4186.0, 4698.6, 5274.0, 6271.9];
        let n = 16;
        for i in 0..n {
            let x = i as f32 / n as f32;
            let f = notes[((x * notes.len() as f32) as usize + (s.random(0.0, 2.99) as usize)).min(notes.len() - 1)];
            let (jitter, g, p) = (s.random(0.0, 0.03), s.random(0.4, 1.0), s.random(-0.9, 0.9));
            s.bell(x * s.body * 0.55 + jitter, f, 0.13, g, p, 0.35);
        }
    }),
];

// ---- Cartoon and game --------------------------------------------------------------------------

/// Notes one after another: (frequency, start, length).
fn melody(s: &mut Take, wave: Wave, gain: f32, notes: &[(f32, f32, f32)]) {
    for (f, at, len) in notes.iter().copied() {
        s.tone(at, len, gain, 0.0, wave, move |_| f, move |t| (t / 0.003).min(1.0) * ((len - t) / 0.012).clamp(0.0, 1.0) * (0.55 + 0.45 * (-t / 0.08).exp()));
    }
}

static CARTOONS: [Style; 11] = [
    style(n_("Boing"), 0.9, 6.0, -15.0, |s| {
        let len = s.body;
        let freq = move |t: f32| 165.0 * (1.0 + 0.55 * (-t / 0.28).exp() * (TAU * (15.0 * t - 5.0 * t * t)).sin());
        s.tone(0.0, len, 0.9, 0.0, Wave::Saw, freq, |t| hit(t, 0.002, 0.26));
        s.filter(Pass::Band, 2.2, |t| 900.0 + 500.0 * (TAU * 15.0 * t).sin() * (-t / 0.3).exp());
        s.tone(0.0, len, 0.35, 0.0, Wave::Sine, freq, |t| hit(t, 0.002, 0.2));
    }),
    style(n_("Slide whistle up"), 0.9, 10.0, -17.0, |s| whistle(s, 480.0, 1900.0)),
    style(n_("Slide whistle down"), 1.1, 10.0, -17.0, |s| whistle(s, 1900.0, 420.0)),
    style(n_("Jump"), 0.3, 0.0, -17.0, |s| {
        let len = s.body;
        s.tone(0.0, len, 0.8, 0.0, Wave::Square, |t| glide(260.0, 980.0, (t / len).powf(0.7)), |t| (t / 0.003).min(1.0) * (1.0 - t / len).powf(0.6));
    }),
    style(n_("Coin"), 0.8, 0.0, -18.0, |s| {
        melody(s, Wave::Square, 0.7, &[(987.8, 0.0, 0.075)]);
        s.tone(0.075, 0.7, 0.7, 0.0, Wave::Square, |_| 1318.5, |t| hit(t, 0.002, 0.2));
    }),
    style(n_("Power-up"), 0.9, 0.0, -17.0, |s| {
        let notes: Vec<_> = [392.0, 523.3, 659.3, 784.0, 1046.5, 1318.5, 1568.0].iter().enumerate().map(|(i, f)| (*f, i as f32 * 0.06, if i == 6 { 0.4 } else { 0.06 })).collect();
        melody(s, Wave::Square, 0.7, &notes);
    }),
    style(n_("Laser"), 0.4, 8.0, -15.0, |s| {
        let len = s.body;
        for (d, p) in [(1.0, -0.2), (1.01, 0.2)] {
            s.tone(0.0, len, 0.7, p, Wave::Saw, move |t| d * glide(3400.0, 130.0, (t / len * 1.5).powf(0.6)), |t| hit(t, 0.001, 0.09));
        }
        s.hiss(0.0, 0.05, 0.5, 0.2, Pass::High, 0.7, |_| 4000.0, |t| hit(t, 0.0005, 0.008));
    }),
    style(n_("Electric zap"), 0.7, 8.0, -14.0, |s| {
        let mut at = 0.0;
        while at < s.body - 0.03 {
            let (len, f, g, p) = (s.random(0.008, 0.05), s.random(70.0, 190.0), s.random(0.3, 1.0), s.random(-0.5, 0.5));
            s.tone(at, len, g, p, Wave::Saw, move |_| f, |_| 1.0);
            s.hiss(at, len, g * 1.4, 0.4, Pass::High, 0.8, |_| 2500.0, |t| hit(t, 0.0004, 0.01));
            at += len * s.random(0.6, 1.5);
        }
        s.filter(Pass::High, 0.7, |_| 180.0);
        s.drive(2.5);
        let body = s.body;
        s.shape(move |t| (1.0 - (t / body).min(1.0)).powf(0.6));
    }),
    style(n_("Game over"), 1.8, 8.0, -17.0, |s| {
        melody(s, Wave::Triangle, 1.0, &[(523.3, 0.0, 0.18), (392.0, 0.22, 0.18), (329.6, 0.44, 0.18), (440.0, 0.66, 0.12), (493.9, 0.80, 0.12), (440.0, 0.94, 0.12), (415.3, 1.08, 0.12), (392.0, 1.22, 0.5)]);
    }),
    style(n_("Sad trombone"), 3.0, 15.0, -15.0, |s| {
        let total = s.body;
        let short = total * 0.17;
        for (i, f) in [293.7f32, 277.2, 261.6, 246.9].into_iter().enumerate() {
            let (at, len) = (i as f32 * total * 0.2, if i == 3 { total * 0.38 } else { short });
            let wah = if i == 3 { 5.5 } else { 0.0 };
            s.tone(at, len, 0.8, 0.0, Wave::Saw, move |t| f * (1.0 - 0.05 * (-t / 0.03).exp()) * (1.0 + 0.022 * (TAU * wah * t).sin() * (t / 0.3).min(1.0)) * if i == 3 { 1.0 - 0.06 * (t / len).powi(3) } else { 1.0 }, move |t| (t / 0.035).min(1.0) * ((len - t) / 0.06).clamp(0.0, 1.0) * (0.8 + 0.2 * (TAU * wah * t).cos()));
        }
        s.filter(Pass::Low, 1.6, |_| 1150.0);
        s.drive(1.4);
    }),
    style(n_("Squeaky toy"), 0.35, 0.0, -17.0, |s| {
        let len = s.body;
        for (h, g) in [(1.0, 1.0), (2.0, 0.5), (3.0, 0.25)] {
            s.tone(0.0, len, g, 0.0, Wave::Sine, move |t| h * 1050.0 * (1.0 + 0.45 * (PI * t / len).sin()), |t| (t / 0.01).min(1.0) * ((len - t) / 0.03).clamp(0.0, 1.0));
        }
        s.hiss(0.0, len, 0.25, 0.2, Pass::Band, 1.5, |_| 2600.0, |t| (PI * t / len).sin());
        s.drive(1.6);
    }),
];

fn whistle(s: &mut Take, from: f32, to: f32) {
    let len = s.body;
    let freq = move |t: f32| glide(from, to, t / len) * (1.0 + 0.012 * (TAU * 6.5 * t).sin());
    let env = move |t: f32| (t / 0.04).min(1.0) * ((len - t) / 0.08).clamp(0.0, 1.0);
    s.tone(0.0, len, 1.0, 0.0, Wave::Sine, freq, env);
    s.tone(0.0, len, 0.12, 0.0, Wave::Sine, move |t| 3.0 * freq(t), env);
    s.hiss(0.0, len, 0.5, 0.2, Pass::Band, 6.0, freq, env);
}

// ---- Objects -----------------------------------------------------------------------------------

/// A small mechanical noise: a burst and a few short resonances around `freq`.
fn clack(s: &mut Take, at: f32, gain: f32, pan: f32, freq: f32) {
    s.hiss(at, 0.06, gain * 1.6, 0.2, Pass::Band, 1.1, |_| freq * 1.4, |t| hit(t, 0.0003, 0.004));
    s.ring(at, gain * 0.7, pan, &[(freq, 0.008, 1.0), (freq * 1.63, 0.005, 0.7), (freq * 2.71, 0.003, 0.5), (freq * 0.41, 0.014, 0.6)]);
}

static OBJECTS: [Style; 12] = [
    style(n_("Camera shutter"), 0.35, 6.0, -17.0, |s| {
        for (at, g, f) in [(0.0, 0.7, 2100.0), (0.018, 0.5, 3100.0), (0.045, 1.0, 1500.0), (0.105, 0.9, 1900.0), (0.122, 0.45, 3300.0)] {
            clack(s, at, g, 0.0, f);
        }
        s.hiss(0.02, 0.09, 0.25, 0.4, Pass::Band, 1.0, |_| 4200.0, |t| (PI * (t / 0.09).min(1.0)).sin());
    }),
    style(n_("Keyboard typing"), 3.0, 5.0, -21.0, |s| {
        let mut at = 0.02;
        while at < s.body - 0.12 {
            let (g, p, f) = (s.random(0.5, 1.0), s.random(-0.35, 0.35), s.random(900.0, 1500.0));
            clack(s, at, g, p, f);
            let up = s.random(0.05, 0.09);
            clack(s, at + up, g * 0.35, p, f * 1.5);
            // Words, then a breath.
            at += if s.random(0.0, 1.0) < 0.12 { s.random(0.25, 0.45) } else { s.random(0.07, 0.17) };
        }
    }),
    style(n_("Typewriter"), 2.5, 12.0, -18.0, |s| {
        let mut at = 0.0;
        while at < s.body - 0.1 {
            let (g, f) = (s.random(0.75, 1.0), s.random(1500.0, 1900.0));
            clack(s, at, g, 0.0, f);
            s.ring(at + 0.004, g * 0.35, 0.0, &[(3300.0, 0.02, 1.0), (4700.0, 0.014, 0.7), (190.0, 0.02, 0.9)]);
            at += s.random(0.1, 0.21);
        }
    }),
    style(n_("Ticking clock"), 4.0, 12.0, -23.0, |s| {
        let mut n = 0;
        while (n as f32) * 0.5 < s.body - 0.05 {
            clack(s, n as f32 * 0.5, 1.0, 0.0, if n % 2 == 0 { 2300.0 } else { 1750.0 });
            n += 1;
        }
    }),
    style(n_("Heartbeat"), 3.5, 10.0, -15.0, |s| {
        let mut at = 0.0;
        while at < s.body - 0.4 {
            for (dt, g, f) in [(0.0, 1.0, 62.0), (0.29, 0.75, 74.0)] {
                s.tone(at + dt, 0.3, g, 0.0, Wave::Sine, move |t| f * (0.75 + 0.7 * (-t / 0.02).exp()), |t| hit(t, 0.008, 0.055));
                s.hiss(at + dt, 0.1, g * 0.6, 0.1, Pass::Low, 0.8, |_| 190.0, |t| hit(t, 0.004, 0.03));
            }
            at += 0.92;
        }
        s.drive(1.5);
    }),
    style(n_("Old phone"), 4.0, 22.0, -17.0, |s| {
        let mut ring = 0.0;
        while ring < s.body {
            for i in 0..36 {
                let at = ring + i as f32 / 20.0;
                if at < s.body {
                    let (f, p) = if i % 2 == 0 { (1070.0, -0.2) } else { (1290.0, 0.2) };
                    s.ring(at, 0.55, p, &[(f, 0.16, 1.0), (f * 2.74, 0.08, 0.6), (f * 5.2, 0.04, 0.4)]);
                }
            }
            ring += 3.0;
        }
    }),
    style(n_("Alarm clock"), 3.0, 4.0, -18.0, |s| {
        let mut at = 0.0;
        while at < s.body {
            for k in 0..4 {
                s.tone(at + k as f32 * 0.125, 0.07, 0.8, 0.0, Wave::Square, |_| 2048.0, |t| (t / 0.002).min(1.0) * ((0.07 - t) / 0.003).clamp(0.0, 1.0));
            }
            at += 1.0;
        }
        s.filter(Pass::Low, 0.7, |_| 7000.0);
    }),
    style(n_("Siren"), 6.0, 25.0, -16.0, |s| {
        let len = s.body;
        let wail = |t: f32| glide(620.0, 1420.0, 0.5 - 0.5 * (TAU * t / 3.0).cos());
        s.tone(0.0, len, 0.8, -0.2, Wave::Saw, wail, |_| 1.0);
        s.tone(0.0, len, 0.5, 0.2, Wave::Square, move |t| wail(t - 0.012), |_| 1.0);
        s.filter(Pass::Low, 0.8, |_| 2600.0);
        s.shape(move |t| (t / 0.12).min(1.0) * ((len - t) / 0.4).clamp(0.0, 1.0));
    }),
    style(n_("Cash register"), 1.3, 14.0, -16.0, |s| {
        clack(s, 0.0, 1.0, 0.0, 700.0);
        clack(s, 0.06, 0.7, 0.1, 1100.0);
        for (i, f) in [2217.0, 2960.0].into_iter().enumerate() {
            s.bell(0.13 + i as f32 * 0.012, f, 0.28, 0.8, 0.0, 0.9);
        }
        for _ in 0..14 {
            let (at, f, g, p) = (s.random(0.16, 0.5), s.random(3800.0, 8200.0), s.random(0.1, 0.35), s.random(-0.5, 0.5));
            s.ring(at, g, p, &[(f, 0.03, 1.0), (f * 1.41, 0.02, 0.7)]);
        }
    }),
    style(n_("Knock on a door"), 1.0, 22.0, -15.0, |s| {
        for (at, g) in [(0.0, 0.9), (0.19, 1.0), (0.38, 0.95)] {
            let f = s.random(0.97, 1.03);
            s.ring(at, g, 0.0, &[(172.0 * f, 0.035, 1.0), (291.0 * f, 0.028, 0.8), (467.0 * f, 0.018, 0.6), (810.0 * f, 0.01, 0.4)]);
            s.hiss(at, 0.05, g * 0.9, 0.1, Pass::Band, 0.9, |_| 1300.0, |t| hit(t, 0.0004, 0.004));
        }
    }),
    style(n_("Bell"), 4.0, 35.0, -17.0, |s| {
        // The partials of a church bell: hum, prime, tierce, quint, nominal…
        let f = 392.0;
        let partials = [(0.5, 1.6, 0.6), (1.0, 1.2, 0.8), (1.19, 0.9, 0.9), (1.5, 0.7, 0.45), (2.0, 0.8, 1.0), (2.51, 0.4, 0.4), (3.01, 0.35, 0.45), (4.17, 0.2, 0.3), (5.43, 0.12, 0.25)];
        let modes = |d: f32| partials.map(|(r, t, g)| (f * r * d, t, g));
        s.ring(0.0, 0.5, -0.2, &modes(0.9993));
        s.ring(0.0, 0.5, 0.2, &modes(1.0007));
        s.hiss(0.0, 0.05, 0.5, 0.2, Pass::Band, 1.0, |_| 2500.0, |t| hit(t, 0.0005, 0.006));
    }),
    style(n_("Vinyl scratch"), 0.7, 0.0, -14.0, |s| {
        // The hand's speed: to, fro, to again.
        let len = s.body;
        let hand = move |t: f32| ((TAU * 1.5 * t / len).sin() * (1.0 + 0.4 * (TAU * 4.0 * t / len).sin())).abs();
        s.tone(0.0, len, 0.6, 0.0, Wave::Saw, move |t| 30.0 + 620.0 * hand(t), move |t| hand(t).powf(0.7));
        s.hiss(0.0, len, 1.2, 0.1, Pass::Band, 2.4, move |t| 250.0 + 2600.0 * hand(t), hand);
        s.drive(1.8);
        s.shape(move |t| (t / 0.004).min(1.0) * ((len - t) / 0.01).clamp(0.0, 1.0));
    }),
];

// ---- Glitches ----------------------------------------------------------------------------------

static GLITCHES: [Style; 9] = [
    style(n_("Digital glitch"), 0.6, 0.0, -14.0, |s| {
        let mut at = 0.0;
        while at < s.body - 0.01 {
            let len = s.random(0.008, 0.07).min(s.body - at);
            let (kind, g, p) = (s.random(0.0, 5.0) as u32, s.random(0.5, 1.0), s.random(-0.8, 0.8));
            let f = glide(90.0, 5200.0, s.random(0.0, 1.0));
            match kind {
                0 => s.tone(at, len, g * 0.8, p, Wave::Square, move |_| f, |_| 1.0),
                1 => s.hiss(at, len, g, 0.8, Pass::High, 0.7, move |_| f, |_| 1.0),
                // A stutter: the same grain again and again.
                2 => s.tone(at, len, g, p, Wave::Saw, move |t| f * (1.0 + 2.0 * (t * 90.0).fract()), |_| 1.0),
                3 => s.tone(at, len, g * 0.8, p, Wave::Square, move |t| glide(f, f * 0.2, t / len), |_| 1.0),
                _ => {}
            }
            at += len;
        }
        s.drive(1.6);
    }),
    style(n_("Bad signal"), 1.2, 0.0, -17.0, |s| {
        let len = s.body;
        let cuts: Vec<(f32, f32)> = (0..12).map(|_| (s.random(0.0, len), s.random(0.01, 0.09))).collect();
        s.hiss(0.0, len, 1.0, 0.8, Pass::Band, 0.6, |_| 3000.0, |_| 1.0);
        s.tone(0.0, len, 0.35, 0.0, Wave::Saw, |_| 60.0, |_| 1.0);
        s.shape(move |t| if cuts.iter().any(|(at, w)| (*at..at + w).contains(&t)) { 0.05 } else { 1.0 });
    }),
    style(n_("Radio tuning"), 2.2, 0.0, -17.0, |s| {
        let len = s.body;
        s.hiss(0.0, len, 0.6, 0.3, Pass::Band, 0.7, |t| 1700.0 + 700.0 * (TAU * 0.7 * t).sin(), |t| 0.6 + 0.4 * (TAU * 1.3 * t).sin());
        // Stations go by: a whistle falls to nothing, then rises again.
        for k in 0..4 {
            let (at, w, p) = ((k as f32 + s.random(0.2, 0.8)) / 4.0 * len, s.random(0.18, 0.4), s.random(-0.3, 0.3));
            s.tone(0.0, len, 0.5, p, Wave::Sine, move |t| 40.0 + 9000.0 * (t - at).abs(), move |t| (-((t - at) / w).powi(2)).exp());
        }
        s.filter(Pass::Band, 0.6, |_| 1600.0);
        s.drive(1.8);
    }),
    style(n_("Tape stop"), 1.1, 0.0, -15.0, |s| {
        let len = s.body;
        for (f, p) in [(220.0, 0.0), (277.2, -0.5), (329.6, 0.5), (110.0, 0.0), (440.0, 0.2)] {
            s.tone(0.0, len, 0.4, p, Wave::Saw, move |t| f * (1.0 - t / len).max(0.0).powf(1.3), |t| (1.0 - t / len).max(0.0).powf(0.25));
        }
        s.filter(Pass::Low, 0.8, move |t| 120.0 + 5000.0 * (1.0 - t / len).max(0.0).powf(1.5));
    }),
    style(n_("Power down"), 1.8, 20.0, -15.0, |s| {
        let len = s.body;
        for (d, p) in [(0.995, -0.5), (1.005, 0.5), (0.5, 0.0)] {
            s.tone(0.0, len, 0.5, p, Wave::Saw, move |t| d * glide(520.0, 26.0, (t / len).powf(0.85)), |t| (1.0 - t / len).max(0.0).powf(0.5));
        }
        s.filter(Pass::Low, 2.0, move |t| glide(5200.0, 90.0, t / len));
    }),
    style(n_("Power on"), 1.5, 20.0, -15.0, |s| {
        let len = s.body;
        for (d, p) in [(0.995, -0.5), (1.005, 0.5), (2.0, 0.0)] {
            s.tone(0.0, len, 0.45, p, Wave::Saw, move |t| d * glide(45.0, 420.0, (t / len * 1.4).min(1.0).powf(0.7)), move |t| (t / 0.05).min(1.0) * (1.0 - t / len).max(0.0).powf(0.4));
        }
        s.filter(Pass::Low, 1.6, move |t| glide(150.0, 5000.0, t / len * 1.3));
    }),
    style(n_("Old TV off"), 0.8, 0.0, -16.0, |s| {
        clack(s, 0.0, 1.2, 0.0, 900.0);
        s.tone(0.004, 0.5, 0.5, 0.0, Wave::Sine, |t| glide(9500.0, 420.0, (t / 0.3).powf(0.5)), |t| hit(t, 0.002, 0.09));
        s.hiss(0.004, 0.6, 0.8, 0.5, Pass::High, 0.7, |_| 4200.0, |t| hit(t, 0.002, 0.07));
        s.tone(0.0, 0.3, 0.7, 0.0, Wave::Sine, |t| glide(120.0, 45.0, t / 0.1), |t| hit(t, 0.002, 0.06));
    }),
    style(n_("Computing"), 1.5, 5.0, -19.0, |s| {
        let mut at = 0.0;
        while at < s.body - 0.03 {
            let f = [880.0, 1174.7, 1318.5, 1760.0, 2349.3, 2637.0][s.random(0.0, 5.99) as usize];
            let p = s.random(-0.5, 0.5);
            s.tone(at, 0.035, 0.8, p, Wave::Square, move |_| f, |t| (t / 0.002).min(1.0) * ((0.035 - t) / 0.004).clamp(0.0, 1.0));
            at += if s.random(0.0, 1.0) < 0.2 { 0.1 } else { 0.05 };
        }
        s.filter(Pass::Low, 0.7, |_| 6000.0);
    }),
    style(n_("Censor beep"), 0.8, 0.0, -18.0, |s| {
        let len = s.body;
        s.tone(0.0, len, 1.0, 0.0, Wave::Sine, |_| 1000.0, |t| (t / 0.003).min(1.0) * ((len - t) / 0.003).clamp(0.0, 1.0));
    }),
];

// ---- Drums -------------------------------------------------------------------------------------

/// A cymbal that rings for `decay` seconds: many inharmonic partials under a bright noise.
fn crash(s: &mut Take, gain: f32, decay: f32) {
    for _ in 0..34 {
        let (f, d, p, g) = (glide(420.0, 9500.0, s.random(0.0, 1.0)), s.random(0.35, 1.0), s.random(-0.8, 0.8), s.random(0.3, 1.0));
        s.ring(0.0, gain * 0.14 * g, p, &[(f, d * decay, 1.0)]);
    }
    let len = s.body;
    s.hiss(0.0, len, gain * 0.8, 0.8, Pass::High, 0.7, |_| 3800.0, |t| hit(t, 0.001, decay * 0.55));
    s.hiss(0.0, len, gain * 0.5, 0.7, Pass::Band, 0.8, |_| 1700.0, |t| hit(t, 0.001, decay * 0.18));
}

static DRUMS: [Style; 10] = [
    style(n_("Kick"), 0.5, 0.0, -11.0, |s| {
        s.tone(0.0, 0.5, 1.0, 0.0, Wave::Sine, |t| 48.0 + 160.0 * (-t / 0.028).exp(), |t| hit(t, 0.001, 0.13));
        s.hiss(0.0, 0.02, 0.6, 0.0, Pass::Band, 0.8, |_| 3200.0, |t| hit(t, 0.0002, 0.003));
        s.drive(1.8);
    }),
    style(n_("808 bass"), 1.6, 0.0, -11.0, |s| {
        let len = s.body;
        s.tone(0.0, len, 1.0, 0.0, Wave::Sine, |t| 46.0 + 110.0 * (-t / 0.02).exp(), move |t| hit(t, 0.002, len * 0.42));
        s.drive(2.6);
    }),
    style(n_("Snare"), 0.4, 6.0, -12.0, |s| {
        s.ring(0.0, 0.9, 0.0, &[(188.0, 0.045, 1.0), (331.0, 0.03, 0.7)]);
        s.hiss(0.0, 0.35, 1.3, 0.5, Pass::High, 0.7, |_| 1500.0, |t| hit(t, 0.0006, 0.065));
        s.drive(1.7);
    }),
    style(n_("Clap"), 0.45, 14.0, -13.0, |s| {
        for (at, tau) in [(0.0, 0.005), (0.011, 0.005), (0.021, 0.005), (0.031, 0.06)] {
            s.hiss(at, 0.35, 1.5, 0.5, Pass::Band, 1.1, |_| 1450.0, |t| hit(t, 0.0005, tau));
        }
        s.drive(1.5);
    }),
    style(n_("Closed hi-hat"), 0.12, 0.0, -19.0, |s| {
        s.hiss(0.0, 0.12, 1.0, 0.3, Pass::High, 0.9, |_| 7500.0, |t| hit(t, 0.0003, 0.018));
        s.ring(0.0, 0.12, 0.0, &[(5400.0, 0.015, 1.0), (7900.0, 0.012, 1.0), (10_400.0, 0.01, 0.8)]);
    }),
    style(n_("Open hi-hat"), 0.6, 0.0, -18.0, |s| {
        s.hiss(0.0, 0.6, 1.0, 0.4, Pass::High, 0.9, |_| 7000.0, |t| hit(t, 0.0005, 0.14));
        s.ring(0.0, 0.1, 0.0, &[(5400.0, 0.14, 1.0), (7900.0, 0.12, 1.0), (10_400.0, 0.1, 0.8)]);
    }),
    style(n_("Crash cymbal"), 2.6, 10.0, -15.0, |s| crash(s, 1.0, s.body * 0.28)),
    style(n_("Tom"), 0.7, 10.0, -13.0, |s| {
        s.tone(0.0, 0.7, 1.0, 0.0, Wave::Sine, |t| 105.0 + 70.0 * (-t / 0.05).exp(), |t| hit(t, 0.0015, 0.15));
        s.hiss(0.0, 0.05, 0.6, 0.2, Pass::Band, 0.9, |_| 1100.0, |t| hit(t, 0.0004, 0.008));
    }),
    style(n_("Drum roll"), 3.0, 12.0, -14.0, |s| {
        // It swells until its last stroke.
        let end = s.body - 0.35;
        let mut at = 0.0;
        while at < end {
            let g = (0.25 + 0.75 * at / end) * s.random(0.8, 1.0) * 0.6;
            s.ring(at, g * 0.5, 0.0, &[(188.0, 0.03, 1.0), (331.0, 0.02, 0.7)]);
            s.hiss(at, 0.12, g, 0.4, Pass::High, 0.7, |_| 1600.0, |t| hit(t, 0.0008, 0.024));
            at += s.random(0.031, 0.037);
        }
        s.ring(end, 1.2, 0.0, &[(188.0, 0.05, 1.0), (331.0, 0.03, 0.7), (82.0, 0.09, 1.2)]);
        s.hiss(end, 0.35, 1.8, 0.5, Pass::High, 0.7, |_| 1400.0, |t| hit(t, 0.0006, 0.07));
    }),
    style(n_("Timpani"), 2.0, 30.0, -13.0, |s| {
        s.ring(0.0, 0.8, 0.0, &[(98.0, 0.5, 1.0), (147.0, 0.38, 0.7), (196.0, 0.28, 0.45), (245.0, 0.2, 0.3), (294.0, 0.14, 0.2)]);
        s.hiss(0.0, 0.1, 0.8, 0.2, Pass::Low, 0.8, |_| 700.0, |t| hit(t, 0.0015, 0.018));
        s.drive(1.3);
    }),
];

// ---- Ambiences ---------------------------------------------------------------------------------

/// A slow random curve between 0 and 1: `rate` new targets per second.
fn wander(s: &mut Take, rate: f32) -> impl Fn(f32) -> f32 + use<> {
    let n = (PERIOD * rate) as usize + 3;
    let points: Vec<f32> = (0..n).map(|_| s.random(0.0, 1.0)).collect();
    move |t: f32| {
        let x = (t * rate).max(0.0);
        let (i, f) = ((x as usize).min(n - 2), x.fract());
        let f = f * f * (3.0 - 2.0 * f);
        points[i] + (points[i + 1] - points[i]) * f
    }
}

/// Drops on the ground: `rate` per second.
fn drops(s: &mut Take, rate: f32, gain: f32, low: f32, high: f32) {
    let mut at = 0.0;
    while at < s.body {
        let (f, g, p, d) = (glide(low, high, s.random(0.0, 1.0)), s.random(0.0, 1.0), s.random(-0.95, 0.95), s.random(0.0012, 0.006));
        s.ring(at, gain * g * g * g, p, &[(f, d, 1.0)]);
        at += s.wait(rate);
    }
}

fn steady(_: f32) -> f32 {
    1.0
}

static AMBIENCES: [Style; 11] = [
    style(n_("Rain"), 20.0, 0.0, -27.0, |s| {
        let len = s.body;
        s.hiss(0.0, len, 0.35, 0.95, Pass::Band, 0.5, |_| 3600.0, steady);
        s.hiss(0.0, len, 0.25, 0.9, Pass::Low, 0.7, |_| 700.0, steady);
        drops(s, 260.0, 0.6, 1500.0, 9000.0);
    }),
    style(n_("Heavy rain"), 20.0, 0.0, -23.0, |s| {
        let len = s.body;
        s.hiss(0.0, len, 0.8, 0.95, Pass::Band, 0.45, |_| 2600.0, steady);
        s.hiss(0.0, len, 0.7, 0.9, Pass::Low, 0.7, |_| 450.0, steady);
        drops(s, 520.0, 0.6, 700.0, 7000.0);
    }),
    style(n_("Wind"), 20.0, 0.0, -24.0, |s| {
        let len = s.body;
        let (gust, tone, side) = (wander(s, 0.45), wander(s, 0.7), wander(s, 0.3));
        s.moving_hiss(0.0, len, 1.0, 0.5, Pass::Band, 1.6, |t| 170.0 + 520.0 * tone(t), |t| 0.2 + gust(t).powi(2), |t| side(t) - 0.5);
        s.moving_hiss(0.0, len, 0.35, 0.5, Pass::Band, 7.0, |t| 420.0 + 620.0 * tone(t), |t| gust(t).powi(3), |t| 0.5 - side(t));
        s.hiss(0.0, len, 0.5, 0.6, Pass::Low, 0.7, |_| 150.0, |t| 0.4 + 0.6 * gust(t));
    }),
    style(n_("Storm"), 20.0, 0.0, -21.0, |s| {
        let len = s.body;
        s.hiss(0.0, len, 0.5, 0.95, Pass::Band, 0.45, |_| 2400.0, steady);
        drops(s, 380.0, 0.4, 700.0, 7000.0);
        let gust = wander(s, 0.4);
        s.hiss(0.0, len, 0.7, 0.5, Pass::Band, 1.3, |t| 160.0 + 350.0 * gust(t), |t| 0.2 + gust(t).powi(2));
        for (at, far) in [(3.0, 0.9), (11.5, 1.4)] {
            let bumps: Vec<(f32, f32, f32)> = (0..7).map(|_| (s.random(0.0, 2.8), s.random(0.15, 0.6), s.random(0.4, 1.0))).collect();
            s.hiss(at, 5.0, 2.4 / far, 0.8, Pass::Low, 0.8, |t| glide(380.0, 70.0, t / 3.0), move |t| bumps.iter().map(|(b, w, g)| g * (-((t - b) / w).powi(2)).exp()).sum::<f32>() * (-t / 2.2).exp());
        }
    }),
    style(n_("Fire"), 20.0, 0.0, -25.0, |s| {
        let len = s.body;
        let flame = wander(s, 3.0);
        s.hiss(0.0, len, 0.8, 0.6, Pass::Low, 0.8, |t| 160.0 + 160.0 * flame(t), |t| 0.45 + 0.55 * flame(t));
        s.hiss(0.0, len, 0.1, 0.8, Pass::Band, 0.6, |_| 2800.0, |t| 0.4 + 0.6 * flame(t));
        // It crackles, by bursts.
        let mut at = 0.0;
        while at < len {
            let burst = if s.random(0.0, 1.0) < 0.12 { 8 } else { 1 };
            for _ in 0..burst {
                let (f, d, g, p) = (s.random(900.0, 5200.0), s.random(0.0008, 0.005), s.random(0.1, 1.0), s.random(-0.6, 0.6));
                s.hiss(at, 0.03, g * g * 1.6, 0.3, Pass::Band, 1.8, move |_| f, move |t| hit(t, 0.0003, d));
                s.ring(at, g * g * 0.4, p, &[(f * 0.5, d * 1.5, 1.0)]);
                at += s.random(0.004, 0.03);
            }
            at += s.wait(9.0);
        }
    }),
    style(n_("Ocean waves"), 20.0, 0.0, -22.0, |s| {
        let len = s.body;
        // Two waves per loop, each with its rush then its foam.
        for (at, wave, side) in [(0.0, 9.5, -0.3), (8.6, 10.4, 0.3)] {
            s.moving_hiss(at, wave, 1.0, 0.8, Pass::Low, 0.7, move |t| glide(260.0, 2600.0, swell(t / wave, 0.42, 1.6, 1.0)), move |t| swell(t / wave, 0.42, 2.0, 1.7), move |_| side);
            s.moving_hiss(at, wave, 0.4, 1.0, Pass::High, 0.7, |_| 2600.0, move |t| swell(t / wave, 0.5, 4.0, 2.2), move |_| -side);
        }
        s.hiss(0.0, len, 0.25, 0.8, Pass::Low, 0.7, |_| 260.0, steady);
    }),
    style(n_("Stream"), 20.0, 0.0, -25.0, |s| {
        let len = s.body;
        s.hiss(0.0, len, 0.25, 0.9, Pass::Band, 0.6, |_| 1500.0, steady);
        let mut at = 0.0;
        while at < len {
            let (f, g, p, d) = (glide(320.0, 2100.0, s.random(0.0, 1.0)), s.random(0.1, 0.8), s.random(-0.9, 0.9), s.random(0.008, 0.035));
            s.tone(at, d * 5.0, g * g, p, Wave::Sine, move |t| f * (1.0 + 7.0 * t), move |t| hit(t, 0.002, d));
            at += s.wait(75.0);
        }
    }),
    style(n_("Summer night"), 20.0, 8.0, -28.0, |s| {
        let len = s.body;
        s.hiss(0.0, len, 0.06, 0.9, Pass::Low, 0.7, |_| 500.0, steady);
        for (f, pan, period, offset, g) in [(4250.0, -0.6, 0.62, 0.0, 1.0), (4480.0, 0.5, 0.71, 0.3, 0.8), (3950.0, 0.1, 0.93, 0.5, 0.45), (4700.0, -0.15, 1.3, 0.2, 0.3)] {
            let mut at = offset;
            while at < len {
                for k in 0..3 {
                    s.tone(at + k as f32 * 0.036, 0.026, g * 0.4, pan, Wave::Sine, move |t| f * (1.0 - 1.5 * t), |t| (PI * (t / 0.026).min(1.0)).sin());
                }
                at += period * s.random(0.94, 1.06);
            }
        }
    }),
    style(n_("Birds"), 20.0, 18.0, -25.0, |s| {
        let len = s.body;
        s.hiss(0.0, len, 0.05, 0.9, Pass::Low, 0.7, |_| 700.0, steady);
        let mut at = 0.3;
        while at < len - 1.2 {
            // A phrase: the same note, slid the same way, a few times.
            let (f, slide, n, d, pan, g) = (s.random(2400.0, 5200.0), s.random(-0.45, 0.6), s.random(2.0, 7.0) as usize, s.random(0.05, 0.13), s.random(-0.9, 0.9), s.random(0.25, 1.0));
            let trill = s.random(0.0, 60.0);
            for k in 0..n {
                s.tone(at + k as f32 * d * 1.6, d, g * 0.5, pan, Wave::Sine, move |t| f * (1.0 + slide * t / d + 0.03 * (TAU * trill * t).sin()), move |t| (PI * (t / d).min(1.0)).sin().powf(0.7));
            }
            at += n as f32 * d * 1.6 * 0.6 + s.wait(2.2);
        }
    }),
    style(n_("Dark drone"), 20.0, 0.0, -22.0, |s| {
        let len = s.body;
        let (slow, other) = (wander(s, 0.3), wander(s, 0.25));
        // Whole numbers of cycles would beat with the loop: the seam blends them.
        for (f, p, g) in [(55.0, 0.0, 1.0), (55.35, -0.7, 0.7), (82.6, 0.7, 0.6), (110.4, -0.3, 0.4), (164.5, 0.4, 0.25)] {
            s.tone(0.0, len, g * 0.5, p, Wave::Saw, move |_| f, |_| 1.0);
        }
        s.filter(Pass::Low, 1.2, |t| 130.0 + 420.0 * slow(t));
        s.moving_hiss(0.0, len, 0.4, 0.8, Pass::Band, 2.5, |t| 300.0 + 700.0 * other(t), |t| 0.2 + 0.5 * slow(t), |t| other(t) - 0.5);
    }),
    style(n_("Vinyl crackle"), 20.0, 0.0, -30.0, |s| {
        let len = s.body;
        s.hiss(0.0, len, 0.06, 0.8, Pass::Band, 0.5, |_| 3000.0, steady);
        s.hiss(0.0, len, 0.25, 0.2, Pass::Low, 0.8, |_| 60.0, |t| 0.7 + 0.3 * (TAU * 0.555 * t).sin());
        let mut at = 0.0;
        while at < len {
            let (g, p, f) = (s.random(0.05, 1.0), s.random(-0.8, 0.8), s.random(1200.0, 6000.0));
            s.ring(at, g.powi(4) * 1.4, p, &[(f, 0.0006, 1.0), (f * 0.4, 0.0012, 0.6)]);
            at += s.wait(26.0);
        }
    }),
];

// ---- The library -------------------------------------------------------------------------------

/// A sound ready to be placed.
#[derive(Clone, Debug)]
pub struct Sound {
    /// Stable identifier (favorites).
    pub id: String,
    /// Name and category, to be translated.
    pub name: &'static str,
    pub category: &'static str,
    pub generator: PluginRef,
}

/// Category of each family, in the library's order.
const CATEGORIES: [&str; 9] = [
    n_("Whooshes"),
    n_("Impacts"),
    n_("Risers and falls"),
    n_("Interface"),
    n_("Cartoon and games"),
    n_("Objects"),
    n_("Glitches and machines"),
    n_("Drums"),
    n_("Ambiences"),
];

/// Every sound, by category.
pub fn library() -> Vec<Sound> {
    let mut out = Vec::new();
    for (family, category) in FAMILIES.iter().zip(CATEGORIES) {
        let first = usize::from(family.classic.is_some());
        for (i, style) in family.styles.iter().enumerate() {
            let mut generator = PluginRef::with_defaults(family.info);
            let number = |x: f32| ParamValue::Float(Envelope::constant(x));
            generator.params.insert("style".into(), ParamValue::Choice((i + first) as u32));
            generator.params.insert("length".into(), number(style.length));
            generator.params.insert("space".into(), number(style.space));
            // Named after the English name, which does not change.
            let slug: String = style.name.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' }).collect();
            out.push(Sound { id: format!("sfx.{slug}"), name: style.name, category, generator });
        }
    }
    out
}

// ---- Where a sound strikes ---------------------------------------------------------------------

/// Sounds longer than this are not struck on a cut (music, ambiences): seconds.
pub const STRIKES_WITHIN: f64 = 15.0;

/// The moment (s from its start) that one wants on the cut: the attack of an impact, the middle
/// of a whoosh, the end of a riser. 0 for a long sound, or when nothing stands out.
pub fn moment(src: &dyn AudioSource) -> f64 {
    let Some(length) = src.duration().map(|d| d.seconds()).filter(|d| *d > 0.0 && *d <= STRIKES_WITHIN) else { return 0.0 };
    let sr = src.sample_rate() as f64;
    let total = (length * sr) as usize;
    // Energy every 2 ms, high frequencies counting more (as for the ear).
    let hop = (sr * 0.002) as usize;
    let mut buf = AudioBuffer::new(src.channels().max(1), total);
    src.read(0, &mut buf);
    let mut energy = vec![0.0f32; total / hop + 1];
    for ch in 0..buf.channels() {
        let (mut low, a) = (0.0f32, 1.0 - (-TAU * 120.0 / sr as f32).exp());
        for (i, s) in buf.channel(ch).iter().enumerate() {
            low += (s - low) * a;
            let heard = s - 0.75 * low;
            energy[i / hop] += heard * heard;
        }
    }
    // Loudness smoothed over 30 ms.
    let half = 7usize;
    let loud: Vec<f32> = (0..energy.len()).map(|i| (energy[i.saturating_sub(half)..(i + half + 1).min(energy.len())].iter().sum::<f32>() / (2 * half + 1) as f32).sqrt()).collect();
    let (top, max) = loud.iter().copied().enumerate().fold((0, 0.0f32), |m, (i, v)| if v > m.1 { (i, v) } else { m });
    if max <= 1e-5 {
        return 0.0;
    }
    let at = |i: usize| i as f64 * hop as f64 / sr;
    // How it comes: quickly from silence, an attack; slowly, a swell.
    let before = |level: f32| loud[..top].iter().rposition(|v| *v < level * max).map_or(0, |i| i + 1);
    let after = |level: f32| loud[top..].iter().position(|v| *v < level * max).map_or(loud.len() - 1, |i| top + i);
    let (rise, fall) = (at(before(0.7)) - at(before(0.25)), at(after(0.25)) - at(after(0.7)));
    let first = at(loud.iter().position(|v| *v >= 0.5 * max).unwrap_or(0));
    let moment = if at(before(0.25)) <= 0.03 || first <= f64::max(0.05, 0.04 * length) {
        // Loud from its first instants, even if a later stroke is a little louder.
        0.0
    } else if first < length / 3.0 && strokes(&loud, max) >= 3 {
        // Several strokes, or words: no moment stands out.
        0.0
    } else if rise < 0.045 {
        // The attack itself, before the smoothing: the first strong rise.
        let (from, peak) = (before(0.25).saturating_sub(2 * half), energy[before(0.25).saturating_sub(half)..=top].iter().fold(0.0f32, |m, v| m.max(*v)));
        at(from + energy[from..].iter().position(|v| *v > 0.2 * peak).unwrap_or(0))
    } else if fall < rise * 0.35 {
        // It grows, then stops: the end of the growth.
        at(after(0.7))
    } else {
        // It passes: the middle of its strongest part.
        (at(before(0.75)) + at(after(0.75))) / 2.0
    };
    // At the very start, or lost in the last instants of a decay: from its start.
    if moment < 0.03 { 0.0 } else { moment.min(length) }
}

/// How many times the sound rises above half of its loudest, after falling under a quarter of it.
fn strokes(loud: &[f32], max: f32) -> usize {
    let (mut n, mut armed) = (0, true);
    for v in loud {
        if armed && *v >= 0.5 * max {
            (n, armed) = (n + 1, false);
        } else if *v < 0.25 * max {
            armed = true;
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 48_000;

    fn make(sound: &Sound) -> Arc<dyn AudioSource> {
        let g = generators().into_iter().find(|g| g.info().id == sound.generator.plugin).expect("generator");
        g.create(&Params::new(g.info().params, &sound.generator.params), SR)
    }

    fn whole(src: &dyn AudioSource) -> AudioBuffer {
        let n = (src.duration().unwrap().seconds() * SR as f64) as usize;
        let mut buf = AudioBuffer::new(2, n);
        src.read(0, &mut buf);
        buf
    }

    fn named(name: &str) -> Sound {
        library().into_iter().find(|s| s.name == name).unwrap_or_else(|| panic!("{name}"))
    }

    #[test]
    fn every_sound_is_heard_clean_and_ends_quietly() {
        let all = library();
        assert!(all.len() >= 80, "{}", all.len());
        let mut ids: Vec<&str> = all.iter().map(|s| s.id.as_str()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), all.len(), "identifiers are unique");
        std::thread::scope(|scope| {
            for part in all.chunks(all.len().div_ceil(8)) {
                scope.spawn(move || {
                    for sound in part {
                        let src = make(sound);
                        let buf = whole(src.as_ref());
                        let name = sound.name;
                        assert!(buf.interleaved().iter().all(|s| s.is_finite()), "{name}");
                        let (peak, rms) = (buf.peak(), 20.0 * buf.rms().log10());
                        assert!((0.03..=0.9).contains(&peak), "{name}: peak {peak}");
                        assert!((-50.0..-8.0).contains(&rms), "{name}: {rms} dB");
                        // No offset, and no click at the end.
                        let mean = buf.channel(0).iter().sum::<f32>() / buf.frames() as f32;
                        assert!(mean.abs() < 0.01, "{name}: offset {mean}");
                        if sound.category != CATEGORIES[8] {
                            let end = &buf.channel(0)[buf.frames() - 24..];
                            assert!(end.iter().all(|s| s.abs() < 0.01), "{name}: clicks at its end");
                        }
                    }
                });
            }
        });
    }

    #[test]
    fn older_projects_keep_their_whoosh_and_impact() {
        for (id, old) in [("rveg.gen.whoosh", sfx::whoosh(SR, 0.9, 7)), ("rveg.gen.impact", sfx::impact(SR, 1.4, 11))] {
            let g = generators().into_iter().find(|g| g.info().id == id).unwrap();
            let v = rveg_core::params::values([("length", (old.data.frames() as f32 / SR as f32).into())]);
            let new = whole(g.create(&Params::new(g.info().params, &v), SR).as_ref());
            assert_eq!(new.channel(0)[..40_000], old.data.channel(0)[..40_000], "{id}");
        }
    }

    #[test]
    fn a_variation_changes_the_sound_and_the_same_settings_do_not() {
        let mut s = named("Fast whoosh");
        let (a, b) = (whole(make(&s).as_ref()), whole(make(&s).as_ref()));
        assert_eq!(a, b);
        s.generator.params.insert("seed".into(), ParamValue::Float(Envelope::constant(2.0)));
        assert_ne!(whole(make(&s).as_ref()), a);
    }

    #[test]
    fn sounds_strike_where_one_expects() {
        let at = |name: &str| moment(make(&named(name)).as_ref());
        // Whatever strikes at once starts on the cut.
        for name in ["Cinematic impact", "Punch", "Metal hit", "Explosion", "Click", "Ding", "Kick", "Snare", "Coin", "Falling noise", "Old TV off", "Keyboard typing", "Heartbeat", "Knock on a door", "Error", "Siren"] {
            assert_eq!(at(name), 0.0, "{name}");
        }
        // Whooshes: when they pass.
        for (name, length) in [("Soft whoosh", 0.9), ("Fast whoosh", 0.45), ("Deep whoosh", 1.4), ("Airy whoosh", 1.2)] {
            let x = at(name) / length;
            assert!((0.28..0.62).contains(&x), "{name}: {x}");
        }
        // The crack of a whip.
        let whip = at("Whip");
        assert!((0.17..0.33).contains(&whip), "{whip}");
        // Risers: when they stop, before their echo.
        for (name, length) in [("Noise riser", 3.0), ("Synth riser", 4.0), ("Reversed cymbal", 2.2), ("Reversed impact", 1.8), ("Endless riser", 6.0), ("Inhale", 0.8), ("Drum roll", 3.0)] {
            let x = at(name) / length;
            assert!((0.74..=1.0).contains(&x), "{name}: {x}");
        }
        // Long ones play from their start.
        assert_eq!(at("Rain"), 0.0);
    }

    #[test]
    fn an_attack_is_found_to_the_millisecond() {
        for start in [0.25f32, 0.8] {
            let mut t = Take::new(SR, 2.0, 2.0, 0.0, 5);
            t.hiss(0.0, 2.0, 0.004, 0.5, Pass::Low, 0.7, |_| 2000.0, |_| 1.0);
            t.ring(start, 0.8, 0.0, &[(900.0, 0.2, 1.0), (1700.0, 0.1, 0.5)]);
            let found = moment(&t.into_clip());
            assert!((found - start as f64).abs() < 0.004, "{found} for {start}");
        }
    }

    #[test]
    fn settings_do_what_they_say() {
        let with = |name: &str, key: &str, v: ParamValue| {
            let mut s = named(name);
            s.generator.params.insert(key.into(), v);
            whole(make(&s).as_ref())
        };
        let number = |x: f32| ParamValue::Float(Envelope::constant(x));
        // Reversed: the attack comes at the end.
        let turned = with("Tom", "reverse", ParamValue::Toggle(true));
        let n = turned.frames();
        let energy = |b: &AudioBuffer, a: usize, z: usize| b.channel(0)[a..z].iter().map(|s| s * s).sum::<f32>();
        assert!(energy(&turned, n / 2, n) > 5.0 * energy(&turned, 0, n / 4));
        // Length: as asked. Space: it rings longer.
        assert_eq!(with("Rain", "length", number(45.0)).frames(), 45 * SR as usize);
        let (dry, wet) = (with("Knock on a door", "space", number(0.0)), with("Knock on a door", "space", number(70.0)));
        let tail = |b: &AudioBuffer| energy(b, 28_000, 40_000) / energy(b, 0, 28_000);
        assert!(tail(&wet) > 20.0 * tail(&dry).max(1e-9));
        // Pitch: twice as high, twice as many zero crossings.
        let crossings = |b: &AudioBuffer| b.channel(0)[..9600].windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count() as f32;
        let (low, high) = (crossings(&with("Censor beep", "pitch", number(0.0))), crossings(&with("Censor beep", "pitch", number(12.0))));
        assert!((high / low - 2.0).abs() < 0.05, "{low} {high}");
    }
}
