//! Audio presets: ready-made chains of effects (telephone, cathedral, robot voice…), and a
//! sentence on what each effect does, for the library.

use rveg_core::i18n::n_;
use rveg_core::{Envelope, ParamValue, PluginRef};

use crate::fx::builtin;

/// One value of a preset.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Set {
    F(f32),
    On(bool),
    Pick(u32),
}

use Set::{F, On, Pick};

/// A preset: one or more effects with ready-made settings.
#[derive(Debug)]
pub struct AudioPreset {
    /// Stable identifier.
    pub id: &'static str,
    pub name: &'static str,
    pub category: &'static str,
    /// The effects in order, each with the values that differ from its defaults.
    pub chain: &'static [(&'static str, &'static [(&'static str, Set)])],
}

impl AudioPreset {
    /// The effects of the preset, ready to be added to a chain.
    pub fn plugins(&self) -> Vec<PluginRef> {
        let all = builtin();
        self.chain
            .iter()
            .filter_map(|(id, set)| {
                let info = all.iter().find(|fx| fx.info().id == *id)?.info();
                let mut r = PluginRef::with_defaults(info);
                for (k, v) in set.iter() {
                    let value = match *v {
                        F(x) => ParamValue::Float(Envelope::constant(x)),
                        On(b) => ParamValue::Toggle(b),
                        Pick(i) => ParamValue::Choice(i),
                    };
                    r.params.insert((*k).to_owned(), value);
                }
                Some(r)
            })
            .collect()
    }
}

const VOICE: &str = n_("Voice changer");
const RADIO: &str = n_("Radio & phone");
const ROOMS: &str = n_("Rooms & echoes");
const DIALOGUE: &str = n_("Dialogue");
const MUSIC: &str = n_("Music");

/// The preset categories, in the library's order.
pub const PRESET_CATEGORIES: [&str; 5] = [DIALOGUE, VOICE, RADIO, ROOMS, MUSIC];

pub const AUDIO_PRESETS: &[AudioPreset] = &[
    // Dialogue.
    AudioPreset { id: "apreset.clean_dialogue", name: n_("Clean up dialogue"), category: DIALOGUE, chain: &[("rveg.voice_cleanup", &[]), ("rveg.deesser", &[])] },
    AudioPreset {
        id: "apreset.podcast",
        name: n_("Podcast voice"),
        category: DIALOGUE,
        chain: &[
            ("rveg.eq", &[("hp_on", On(true)), ("hp_freq", F(80.0)), ("low_freq", F(150.0)), ("low_gain", F(2.0)), ("mid2_freq", F(3000.0)), ("mid2_gain", F(2.5)), ("mid2_q", F(0.8))]),
            ("rveg.compressor", &[("threshold", F(-22.0)), ("ratio", F(3.5)), ("makeup", F(6.0))]),
            ("rveg.deesser", &[]),
            ("rveg.limiter", &[]),
        ],
    },
    AudioPreset {
        id: "apreset.clarity",
        name: n_("Voice clarity"),
        category: DIALOGUE,
        chain: &[
            ("rveg.eq", &[("hp_on", On(true)), ("hp_freq", F(100.0)), ("mid1_freq", F(300.0)), ("mid1_gain", F(-3.0)), ("mid2_freq", F(3500.0)), ("mid2_gain", F(4.0)), ("mid2_q", F(0.9))]),
            ("rveg.deesser", &[]),
        ],
    },
    AudioPreset { id: "apreset.broadcast", name: n_("Broadcast loudness"), category: DIALOGUE, chain: &[("rveg.compressor", &[("threshold", F(-18.0)), ("ratio", F(4.0)), ("makeup", F(6.0))]), ("rveg.limiter", &[("input", F(4.0))])] },
    AudioPreset { id: "apreset.gate_breaths", name: n_("Quiet between phrases"), category: DIALOGUE, chain: &[("rveg.noise_gate", &[("threshold", F(-45.0)), ("release", F(150.0))])] },
    // Voice changer.
    AudioPreset { id: "apreset.robot", name: n_("Robot voice"), category: VOICE, chain: &[("rveg.ring_mod", &[("freq", F(50.0)), ("mix", F(0.7))]), ("rveg.flanger", &[("rate", F(0.1)), ("depth", F(0.3)), ("delay", F(0.6)), ("feedback", F(0.7)), ("mix", F(0.4))])] },
    AudioPreset {
        id: "apreset.monster",
        name: n_("Monster voice"),
        category: VOICE,
        chain: &[("rveg.pitch_shift", &[("semitones", F(-7.0)), ("window", F(70.0))]), ("rveg.distortion", &[("drive", F(8.0)), ("tone", F(4000.0)), ("output", F(-4.0)), ("mix", F(0.5))]), ("rveg.reverb", &[("room_size", F(0.4)), ("wet", F(0.15))])],
    },
    AudioPreset { id: "apreset.chipmunk", name: n_("Chipmunk voice"), category: VOICE, chain: &[("rveg.pitch_shift", &[("semitones", F(9.0)), ("window", F(35.0))])] },
    AudioPreset { id: "apreset.deep", name: n_("Deep voice"), category: VOICE, chain: &[("rveg.pitch_shift", &[("semitones", F(-4.0)), ("window", F(60.0))]), ("rveg.eq", &[("low_gain", F(3.0))])] },
    AudioPreset {
        id: "apreset.alien",
        name: n_("Alien"),
        category: VOICE,
        chain: &[("rveg.pitch_shift", &[("semitones", F(3.0))]), ("rveg.ring_mod", &[("freq", F(400.0)), ("mix", F(0.5))]), ("rveg.phaser", &[("rate", F(1.2)), ("depth", F(1.0)), ("feedback", F(0.6)), ("mix", F(0.6))])],
    },
    AudioPreset {
        id: "apreset.ghost",
        name: n_("Ghost"),
        category: VOICE,
        chain: &[("rveg.pitch_shift", &[("semitones", F(5.0)), ("mix", F(0.4))]), ("rveg.chorus", &[]), ("rveg.reverb", &[("room_size", F(0.9)), ("wet", F(0.5)), ("dry", F(0.6))])],
    },
    // Radio & phone.
    AudioPreset {
        id: "apreset.telephone",
        name: n_("Telephone"),
        category: RADIO,
        chain: &[
            ("rveg.eq", &[("hp_on", On(true)), ("hp_freq", F(400.0)), ("lp_on", On(true)), ("lp_freq", F(3200.0)), ("mid1_freq", F(1500.0)), ("mid1_gain", F(6.0)), ("mid1_q", F(0.8))]),
            ("rveg.distortion", &[("drive", F(6.0)), ("tone", F(3500.0)), ("output", F(-3.0)), ("mix", F(0.3))]),
        ],
    },
    AudioPreset {
        id: "apreset.walkie",
        name: n_("Walkie-talkie"),
        category: RADIO,
        chain: &[
            ("rveg.filter", &[("kind", Pick(2)), ("freq", F(1600.0)), ("q", F(1.2))]),
            ("rveg.distortion", &[("kind", Pick(1)), ("drive", F(14.0)), ("tone", F(3000.0)), ("output", F(-8.0))]),
            ("rveg.compressor", &[("threshold", F(-25.0)), ("ratio", F(6.0)), ("makeup", F(4.0))]),
        ],
    },
    AudioPreset {
        id: "apreset.old_radio",
        name: n_("Old radio"),
        category: RADIO,
        chain: &[
            ("rveg.eq", &[("hp_on", On(true)), ("hp_freq", F(300.0)), ("lp_on", On(true)), ("lp_freq", F(4500.0)), ("mid1_freq", F(1000.0)), ("mid1_gain", F(4.0))]),
            ("rveg.bitcrusher", &[("bits", F(10.0)), ("downsample", F(2.0)), ("mix", F(0.6))]),
            ("rveg.distortion", &[("drive", F(4.0)), ("mix", F(0.4))]),
        ],
    },
    AudioPreset {
        id: "apreset.megaphone",
        name: n_("Megaphone"),
        category: RADIO,
        chain: &[("rveg.filter", &[("kind", Pick(2)), ("freq", F(1200.0)), ("q", F(0.9))]), ("rveg.distortion", &[("drive", F(20.0)), ("tone", F(4500.0)), ("output", F(-10.0))])],
    },
    // Rooms & echoes.
    AudioPreset { id: "apreset.small_room", name: n_("Small room"), category: ROOMS, chain: &[("rveg.reverb", &[("room_size", F(0.35)), ("damping", F(0.6)), ("wet", F(0.18))])] },
    AudioPreset { id: "apreset.hall", name: n_("Concert hall"), category: ROOMS, chain: &[("rveg.reverb", &[("room_size", F(0.8)), ("damping", F(0.4)), ("wet", F(0.3))])] },
    AudioPreset { id: "apreset.cathedral", name: n_("Cathedral"), category: ROOMS, chain: &[("rveg.reverb", &[("room_size", F(0.97)), ("damping", F(0.2)), ("wet", F(0.45)), ("dry", F(0.8))])] },
    AudioPreset {
        id: "apreset.next_room",
        name: n_("Next room (muffled)"),
        category: ROOMS,
        chain: &[("rveg.filter", &[("freq", F(500.0)), ("steep", On(true))]), ("rveg.reverb", &[("room_size", F(0.3)), ("wet", F(0.15))]), ("rveg.gain", &[("gain", F(-6.0))])],
    },
    AudioPreset {
        id: "apreset.underwater",
        name: n_("Underwater"),
        category: ROOMS,
        chain: &[("rveg.filter", &[("freq", F(350.0)), ("q", F(1.5)), ("steep", On(true))]), ("rveg.chorus", &[("rate", F(0.3)), ("depth", F(6.0)), ("mix", F(0.6))])],
    },
    AudioPreset { id: "apreset.canyon", name: n_("Canyon echo"), category: ROOMS, chain: &[("rveg.delay", &[("time", F(450.0)), ("feedback", F(0.5)), ("mix", F(0.35))]), ("rveg.reverb", &[("room_size", F(0.6)), ("wet", F(0.2))])] },
    AudioPreset { id: "apreset.slapback", name: n_("Slapback echo"), category: ROOMS, chain: &[("rveg.delay", &[("time", F(90.0)), ("feedback", F(0.1)), ("mix", F(0.3))])] },
    AudioPreset {
        id: "apreset.stadium",
        name: n_("Stadium"),
        category: ROOMS,
        chain: &[("rveg.ping_pong", &[("time", F(250.0)), ("feedback", F(0.35)), ("mix", F(0.25))]), ("rveg.reverb", &[("room_size", F(0.9)), ("damping", F(0.5)), ("wet", F(0.35))])],
    },
    // Music.
    AudioPreset {
        id: "apreset.lofi",
        name: n_("Lo-fi"),
        category: MUSIC,
        chain: &[("rveg.bitcrusher", &[("bits", F(9.0)), ("downsample", F(3.0)), ("mix", F(0.7))]), ("rveg.filter", &[("freq", F(5000.0))]), ("rveg.chorus", &[("rate", F(0.2)), ("depth", F(1.5)), ("mix", F(0.25))])],
    },
    AudioPreset { id: "apreset.bass_boost", name: n_("Bass boost"), category: MUSIC, chain: &[("rveg.eq", &[("low_freq", F(100.0)), ("low_gain", F(8.0))]), ("rveg.limiter", &[])] },
    AudioPreset { id: "apreset.bright", name: n_("Bright"), category: MUSIC, chain: &[("rveg.eq", &[("high_freq", F(6000.0)), ("high_gain", F(5.0))])] },
    AudioPreset { id: "apreset.wide", name: n_("Wide stereo"), category: MUSIC, chain: &[("rveg.stereo", &[("width", F(1.6))]), ("rveg.chorus", &[("mix", F(0.15))])] },
    AudioPreset { id: "apreset.mono", name: n_("Mono"), category: MUSIC, chain: &[("rveg.stereo", &[("width", F(0.0))])] },
    AudioPreset {
        id: "apreset.dreamy",
        name: n_("Dreamy"),
        category: MUSIC,
        chain: &[("rveg.chorus", &[]), ("rveg.reverb", &[("room_size", F(0.85)), ("wet", F(0.4))]), ("rveg.filter", &[("freq", F(7000.0))])],
    },
    AudioPreset { id: "apreset.master_limiter", name: n_("Loud and safe (master)"), category: MUSIC, chain: &[("rveg.compressor", &[("threshold", F(-12.0)), ("ratio", F(2.0)), ("makeup", F(3.0))]), ("rveg.limiter", &[("input", F(3.0))])] },
];

/// What an effect does, in one sentence (the library's hover text).
pub fn about(id: &str) -> Option<&'static str> {
    Some(match id {
        "rveg.gain" => n_("Raises or lowers the level."),
        "rveg.eq" => n_("Shapes the tone in six bands: low cut, lows, two mids, highs, high cut."),
        "rveg.compressor" => n_("Evens out the level: loud passages come down, then everything comes up."),
        "rveg.noise_gate" => n_("Silences the sound between phrases, when it falls under a threshold."),
        "rveg.delay" => n_("Repeats the sound after a delay: an echo."),
        "rveg.reverb" => n_("Puts the sound in a room, from a small room to a cathedral."),
        "rveg.filter" => n_("Keeps only the lows, the highs or a band, or removes one frequency."),
        "rveg.voice_cleanup" => n_("Keeps the voice and takes away the rest: hiss, a fan, a keyboard, the street. Not for music, which would go too."),
        "rveg.audio_denoise" => n_("Lowers a steady hiss or background noise. It learns the noise by itself, between words."),
        "rveg.dehum" => n_("Removes the 50 or 60 Hz mains hum and its harmonics."),
        "rveg.deesser" => n_("Softens the harsh “s” and “sh” sounds of a voice."),
        "rveg.limiter" => n_("Keeps every peak under a ceiling, with no audible clipping."),
        "rveg.chorus" => n_("Doubles the sound with slightly detuned copies: thicker and wider."),
        "rveg.flanger" => n_("A sweeping, jet-plane whoosh."),
        "rveg.phaser" => n_("A swirling, sweeping tone."),
        "rveg.tremolo" => n_("The level goes up and down in rhythm."),
        "rveg.autopan" => n_("The sound moves from left to right and back."),
        "rveg.ring_mod" => n_("Multiplies the sound by a tone: metallic, robotic voices."),
        "rveg.distortion" => n_("Saturates the sound: warm, crunchy or fuzzy."),
        "rveg.bitcrusher" => n_("Fewer bits and a lower sample rate: old video game sound."),
        "rveg.pitch_shift" => n_("Makes a voice higher or lower without changing its length."),
        "rveg.ping_pong" => n_("Echoes that bounce from one side to the other."),
        "rveg.stereo" => n_("Stereo width (down to mono), swapped sides, inverted polarity."),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_core::{ParamKind, ParamSpec};

    #[test]
    fn every_preset_names_real_parameters_within_their_range() {
        let all = builtin();
        let mut ids = std::collections::HashSet::new();
        for preset in AUDIO_PRESETS {
            assert!(ids.insert(preset.id), "{} twice", preset.id);
            assert!(PRESET_CATEGORIES.contains(&preset.category));
            assert_eq!(preset.plugins().len(), preset.chain.len(), "{}: unknown effect", preset.id);
            for (fx, set) in preset.chain {
                let info = all.iter().find(|f| f.info().id == *fx).expect("effect").info();
                for (k, v) in set.iter() {
                    let spec: &ParamSpec = info.params.iter().find(|s| s.id == *k).unwrap_or_else(|| panic!("{}: {fx} has no “{k}”", preset.id));
                    match (&spec.kind, v) {
                        (ParamKind::Float { min, max, .. }, F(x)) => assert!((*min..=*max).contains(x), "{}: {k} = {x} out of {min}…{max}", preset.id),
                        (ParamKind::Toggle { .. }, On(_)) => {}
                        (ParamKind::Choice { options, .. }, Pick(i)) => assert!((*i as usize) < options.len()),
                        _ => panic!("{}: {k} has the wrong kind of value", preset.id),
                    }
                }
            }
        }
    }

    #[test]
    fn every_effect_says_what_it_does() {
        for fx in builtin() {
            assert!(about(fx.info().id).is_some(), "{}", fx.info().id);
        }
    }
}
