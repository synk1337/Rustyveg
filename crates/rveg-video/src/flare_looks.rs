//! The ready-made flares of Open Flare ([`LOOKS`]), drawn for Rustyveg.
//!
//! Each is a list of elements with the settings that are not at their default: what is seen in the
//! library is what the panel then shows element by element, nothing is hidden.

use rveg_core::i18n::n_;

use crate::flare::{Family, Kind, Look};
use crate::transition::PresetValue;

/// A color written `0xRRGGBB`.
const fn hex(v: u32) -> PresetValue {
    PresetValue::Color([((v >> 16) & 255) as f32 / 255.0, ((v >> 8) & 255) as f32 / 255.0, (v & 255) as f32 / 255.0, 1.0])
}

macro_rules! value {
    (color, $v:expr) => { hex($v) };
    (color_2, $v:expr) => { hex($v) };
    (tint, $v:expr) => { hex($v) };
    (toward, $v:expr) => { PresetValue::Toggle($v) };
    (on_lens, $v:expr) => { PresetValue::Choice($v) };
    (flicker_style, $v:expr) => { PresetValue::Choice($v) };
    ($k:ident, $v:expr) => { PresetValue::Float($v as f32) };
}

macro_rules! look {
    ($family:ident $id:literal $name:expr, { $($g:ident: $gv:expr),* } [ $($kind:ident { $($k:ident: $v:expr),* $(,)? }),* $(,)? ]) => {
        Look {
            id: concat!("flare.", $id),
            name: $name,
            family: Family::$family,
            settings: &[$((stringify!($g), value!($g, $gv))),*],
            stack: &[$((Kind::$kind, &[$((stringify!($k), value!($k, $v))),*])),*],
        }
    };
}

/// The marks on the lens.
const DUST: u32 = 0;
const SCRATCHES: u32 = 1;
const DROPS: u32 = 2;
const SMUDGES: u32 = 3;
const FROST: u32 = 4;
const NERVOUS: u32 = 1;
const FAILING: u32 = 2;

pub const LOOKS: &[Look] = &[
    // -- Natural light -----------------------------------------------------------------------
    look!(Natural "golden_hour" n_("Golden hour"), { edge_boost: 40 } [
        Glow { size: 330, brightness: 34, softness: 38, color: 0xFFB45E, color_2: 0xFF5A1E },
        Glow { size: 90, brightness: 420, softness: 26, color: 0xFFF1D6, color_2: 0xFF9A3C },
        Starburst { size: 115, brightness: 80, blades: 7, split: 10, color: 0xFFE9C4, color_2: 0xFF8A36 },
        Rays { size: 80, brightness: 55, count: 110, color: 0xFFE2B0, color_2: 0xFF7A2A },
        Halo { size: 86, brightness: 5, thickness: 22, spectrum: 60 },
        Ghosts { size: 20, brightness: 14, count: 9, from: 40, to: 235, color: 0xFFA45A, color_2: 0x5FB08A, colors: 22, seed: 4 },
        Ghost { size: 46, brightness: 6, distance: 190, color: 0xFF8E4A, color_2: 0xC2457A, gradient: 80, rim: 45 },
        Ghost { size: 9, brightness: 34, distance: 62, color: 0xFFD9A0, color_2: 0xFF9A4A },
        Hoop { size: 150, brightness: 9, color: 0xFFC080, color_2: 0xFF6A3A, spectrum: 35 },
    ]),
    look!(Natural "midday_sun" n_("Midday sun"), { edge_boost: 30 } [
        Glow { size: 300, brightness: 22, softness: 34, color: 0xDCEBFF, color_2: 0x7FB2FF },
        Glow { size: 80, brightness: 600, softness: 24, color: 0xFFFFFF, color_2: 0xBFD9FF },
        Starburst { size: 125, brightness: 120, blades: 8, split: 4, thickness: 12, irregularity: 12, color: 0xFFFFFF, color_2: 0xA9CBFF },
        Shimmer { size: 96, brightness: 26, hollow: 8, color: 0xFFFFFF, color_2: 0x9CC4FF },
        Ghosts { size: 15, brightness: 14, count: 7, from: 60, to: 220, color: 0x9CD0FF, color_2: 0x7BE0B4, colors: 18, blades: 8, seed: 11 },
        Ghost { size: 34, brightness: 8, distance: 210, color: 0x7FB8FF, color_2: 0x4A62FF, blades: 8, rim: 60, fill: 25 },
        Caustic { size: 26, brightness: 26, distance: 165, color: 0xE8F4FF, color_2: 0x6FA8FF },
    ]),
    look!(Natural "sunset" n_("Sunset"), { edge_boost: 60 } [
        Glow { size: 480, brightness: 50, softness: 45, color: 0xFF6A2A, color_2: 0xB01E3C },
        Glow { size: 120, brightness: 500, softness: 30, color: 0xFFD79A, color_2: 0xFF4A1A },
        Streak { size: 230, brightness: 22, thickness: 9, halo: 80, color: 0xFFB070, color_2: 0xFF3A2A },
        Rays { size: 100, brightness: 30, count: 70, thickness: 60, color: 0xFFC890, color_2: 0xFF4A20 },
        Ghosts { size: 26, brightness: 12, count: 8, from: 55, to: 250, color: 0xFF5A30, color_2: 0xFF2A6A, colors: 12, blades: 0, gradient: 70, rim: 40, seed: 9 },
        Ghost { size: 60, brightness: 5, distance: 175, color: 0xFF6A3A, color_2: 0x8A2AAA, blades: 0, gradient: 90, rim: 60 },
        Orbs { size: 5, brightness: 9, count: 14, spread: 160, distance: 90, color: 0xFFB060, color_2: 0xFF5060, seed: 3 },
    ]),
    look!(Natural "morning_mist" n_("Morning mist"), {} [
        Glow { size: 700, brightness: 26, softness: 55, color: 0xFFF0D8, color_2: 0xC8D8E8 },
        Glow { size: 220, brightness: 160, softness: 34, color: 0xFFF6E4, color_2: 0xFFE0B8 },
        Rays { size: 210, brightness: 16, count: 26, thickness: 95, irregularity: 80, color: 0xFFF2DC, color_2: 0xE8DCC8, shimmer: 45, shimmer_speed: 25 },
        Halo { size: 170, brightness: 3, thickness: 60, color: 0xFFF4E0, color_2: 0xDCE8F4 },
    ]),
    look!(Natural "through_leaves" n_("Through the leaves"), { flicker: 22, flicker_speed: 1.6 } [
        Glow { size: 260, brightness: 30, softness: 40, color: 0xD8E86A, color_2: 0x3E8A3A },
        Glow { size: 60, brightness: 700, softness: 24, color: 0xFFFBE8, color_2: 0xFFE08A },
        Starburst { size: 120, brightness: 150, blades: 9, split: 14, irregularity: 45, color: 0xFFFBE4, color_2: 0xE8C85A },
        Orbs { size: 12, brightness: 16, count: 30, spread: 190, color: 0xF4E070, color_2: 0x6AC050, colors: 12, blades: 7, rim: 35, seed: 8 },
        Ghosts { size: 14, brightness: 14, count: 6, from: 60, to: 210, color: 0xE8E070, color_2: 0x5AC07A, seed: 5 },
        Hoop { size: 130, brightness: 8, color: 0xE0F090, color_2: 0x4A9A5A },
    ]),
    look!(Natural "full_moon" n_("Full moon"), {} [
        Glow { size: 420, brightness: 16, softness: 42, color: 0x9CB8E8, color_2: 0x2A4A9A },
        Glow { size: 90, brightness: 260, softness: 40, color: 0xF4F8FF, color_2: 0x9AB8F0 },
        Halo { size: 190, brightness: 5, thickness: 16, spectrum: 45, color: 0xDCE8FF, color_2: 0xA8C0F0 },
        Glint { size: 60, brightness: 22, count: 4, color: 0xFFFFFF, color_2: 0x90B0F0 },
        Ghosts { size: 12, brightness: 7, count: 5, from: 70, to: 200, color: 0x8AB0F0, color_2: 0x6A7AE0, blades: 0, seed: 2 },
    ]),
    look!(Natural "winter_sun" n_("Winter sun"), { edge_boost: 30 } [
        Glow { size: 380, brightness: 24, softness: 40, color: 0xE8F2FF, color_2: 0x9ABCE8 },
        Glow { size: 100, brightness: 520, softness: 26, color: 0xFFFDF4, color_2: 0xCFE0F8 },
        Halo { size: 175, brightness: 14, thickness: 10, spectrum: 75 },
        Glow { size: 34, brightness: 90, softness: 30, stretch: -40, offset_x: 88, color: 0xFFFFFF, color_2: 0xFFC090 },
        Glow { size: 34, brightness: 90, softness: 30, stretch: -40, offset_x: -88, color: 0xFFFFFF, color_2: 0xFFC090 },
        Streak { size: 300, brightness: 9, thickness: 4, halo: 80, color: 0xFFFFFF, color_2: 0xBCD4F4 },
        Glint { size: 90, brightness: 50, count: 6, thickness: 8, color: 0xFFFFFF, color_2: 0xBFD8FF, rotation: 90 },
    ]),
    look!(Natural "eclipse" n_("Eclipse"), {} [
        Halo { size: 48, brightness: 260, thickness: 9, color: 0xFFF6E8, color_2: 0xFFC890 },
        Rays { size: 190, brightness: 60, count: 120, thickness: 60, hollow: 26, irregularity: 75, color: 0xFFF0DC, color_2: 0xC8B0FF, shimmer: 25, shimmer_speed: 30 },
        Glow { size: 260, brightness: 16, softness: 50, color: 0xFFE8CC, color_2: 0x8A7AD0 },
        Glow { size: 34, brightness: 500, softness: 28, offset_x: 14, offset_y: -17, color: 0xFFFFFF, color_2: 0xFFD8B0 },
        Glint { size: 60, brightness: 130, count: 6, offset_x: 14, offset_y: -17, thickness: 7, rotation: 15, color: 0xFFFFFF, color_2: 0xFFD0A0 },
        Ghosts { size: 10, brightness: 9, count: 5, from: 80, to: 210, color: 0xFFD8B0, color_2: 0xB0A0FF, seed: 6 },
    ]),
    look!(Natural "on_the_water" n_("On the water"), {} [
        Glow { size: 340, brightness: 30, softness: 40, stretch: 55, color: 0xFFE8B8, color_2: 0xFF9A50 },
        Glow { size: 70, brightness: 420, softness: 26, color: 0xFFFBEE, color_2: 0xFFD080 },
        Sparkle { size: 200, brightness: 300, count: 150, length: 5, thickness: 14, hollow: 4, stretch: 85, shimmer: 95, shimmer_speed: 170, color: 0xFFFFFF, color_2: 0xFFC870 },
        Glint { size: 60, brightness: 90, count: 4, second: 40, color: 0xFFFFFF, color_2: 0xFFD890, shimmer: 60, shimmer_speed: 200 },
        Orbs { size: 4, brightness: 26, count: 40, spread: 170, stretch: 0, color: 0xFFF0C0, color_2: 0xFFB060, speed: 160, seed: 12 },
    ]),
    // -- Cinema ------------------------------------------------------------------------------
    look!(Cinema "blue_line" n_("Blue line"), { anamorphic: 40 } [
        Streak { size: 420, brightness: 150, thickness: 1.6, halo: 45, color: 0xBFD8FF, color_2: 0x1E50FF },
        Streak { size: 260, brightness: 26, thickness: 9, halo: 100, color: 0x5A8CFF, color_2: 0x1430C0 },
        Glow { size: 70, brightness: 420, softness: 26, color: 0xFFFFFF, color_2: 0x6A9CFF },
        Glow { size: 300, brightness: 12, softness: 40, color: 0x4A7CFF, color_2: 0x1A2A90 },
        Ghosts { size: 18, brightness: 13, count: 8, from: 40, to: 230, color: 0x5A94FF, color_2: 0x36D0E8, blades: 0, rim: 50, fill: 35, seed: 3 },
        Ghost { size: 40, brightness: 9, distance: 200, color: 0x3A6CFF, color_2: 0x7A3AFF, blades: 0, rim: 70, fill: 20, gradient: 80 },
    ]),
    look!(Cinema "amber_line" n_("Amber line"), { anamorphic: 40 } [
        Streak { size: 420, brightness: 140, thickness: 1.8, halo: 50, color: 0xFFE0A8, color_2: 0xFF6A10 },
        Streak { size: 240, brightness: 24, thickness: 10, halo: 100, color: 0xFFA040, color_2: 0xC03A00 },
        Glow { size: 76, brightness: 440, softness: 26, color: 0xFFFAEE, color_2: 0xFFA850 },
        Glow { size: 320, brightness: 12, softness: 40, color: 0xFF9A40, color_2: 0x8A2A10 },
        Ghosts { size: 18, brightness: 12, count: 8, from: 40, to: 230, color: 0xFFA850, color_2: 0xFF5A40, blades: 0, rim: 50, fill: 35, seed: 7 },
    ]),
    look!(Cinema "widescreen" n_("Widescreen"), { anamorphic: 70, edge_boost: 40 } [
        Glow { size: 90, brightness: 520, softness: 26, color: 0xFFFFFF, color_2: 0xFFC890 },
        Glow { size: 420, brightness: 16, softness: 40, color: 0xFFB070, color_2: 0x4060C0 },
        Streak { size: 380, brightness: 80, thickness: 2.4, halo: 50, color: 0xFFFFFF, color_2: 0x4A80FF },
        Halo { size: 150, brightness: 7, thickness: 20, spectrum: 45, texture: 30 },
        Ghosts { size: 30, brightness: 13, count: 11, from: 35, to: 260, variety: 90, color: 0xFFA860, color_2: 0x4A9AFF, colors: 20, blades: 0, rim: 45, gradient: 70, seed: 15 },
        Caustic { size: 40, brightness: 26, distance: 185, color: 0xFFD8A0, color_2: 0xFF7A3A },
        Orbs { size: 7, brightness: 9, count: 16, spread: 190, distance: 70, color: 0xFFC080, color_2: 0x80B0FF, blades: 0, seed: 21 },
    ]),
    look!(Cinema "space_opera" n_("Space opera"), { anamorphic: 30 } [
        Streak { size: 460, brightness: 170, thickness: 1.4, halo: 30, lines: 14, spread: 26, color: 0xDCE8FF, color_2: 0x3A6AFF, seed: 4 },
        Glow { size: 110, brightness: 520, softness: 26, color: 0xFFFFFF, color_2: 0x8AB4FF },
        Glint { size: 120, brightness: 70, count: 4, second: 100, thickness: 6, color: 0xFFFFFF, color_2: 0x80A8FF },
        Glow { size: 360, brightness: 14, softness: 42, color: 0x5A8AFF, color_2: 0x2030A0 },
        Ghosts { size: 16, brightness: 16, count: 14, from: 20, to: 260, color: 0x70A8FF, color_2: 0xFF8A5A, colors: 14, blades: 8, seed: 27 },
        Hoop { size: 170, brightness: 16, color: 0x8AB8FF, color_2: 0x3A50E0, arc: 120 },
    ]),
    look!(Cinema "interrogation" n_("Interrogation"), {} [
        Glow { size: 140, brightness: 900, softness: 34, color: 0xFFFFFF, color_2: 0xDCEAFF },
        Glow { size: 520, brightness: 40, softness: 46, color: 0xE8F0FF, color_2: 0x8AA0C8 },
        Streak { size: 340, brightness: 60, thickness: 5, halo: 70, color: 0xFFFFFF, color_2: 0xA0C0F0 },
        Starburst { size: 170, brightness: 100, blades: 6, thickness: 22, split: 8, color: 0xFFFFFF, color_2: 0xC0D8FF },
        Lens { on_lens: SMUDGES, brightness: 22, size: 260, amount: 55, color: 0xFFFFFF, color_2: 0xB0C8F0 },
        Lens { on_lens: DUST, brightness: 45, size: 220, amount: 60, color: 0xFFFFFF, color_2: 0xD0E0FF },
    ]),
    look!(Cinema "teal_thriller" n_("Teal thriller"), { anamorphic: 45 } [
        Streak { size: 360, brightness: 110, thickness: 2.2, halo: 60, color: 0xC8FFF4, color_2: 0x00A090 },
        Glow { size: 76, brightness: 380, softness: 28, color: 0xFFFFFF, color_2: 0x50E0D0 },
        Glow { size: 420, brightness: 18, softness: 44, color: 0x20B0A0, color_2: 0x0A4050 },
        Ghosts { size: 22, brightness: 12, count: 7, from: 55, to: 230, color: 0x30D0B8, color_2: 0xFF9A50, colors: 8, blades: 6, rim: 45, seed: 13 },
        Halo { size: 130, brightness: 5, thickness: 14, color: 0x80FFF0, color_2: 0x109080 },
    ]),
    look!(Cinema "night_city" n_("Night city"), { anamorphic: 35 } [
        Glow { size: 80, brightness: 360, softness: 28, color: 0xFFF4E0, color_2: 0xFFA050 },
        Streak { size: 300, brightness: 70, thickness: 2, halo: 45, color: 0xFFE4C0, color_2: 0xFF5A80 },
        Orbs { size: 15, brightness: 20, count: 46, spread: 260, distance: 60, color: 0xFF9A40, color_2: 0x4080FF, colors: 45, blades: 8, roundness: 30, rim: 30, gradient: 30, seed: 17 },
        Ghosts { size: 12, brightness: 12, count: 6, from: 60, to: 210, color: 0xFFA060, color_2: 0xC060FF, seed: 9 },
        Lens { on_lens: DROPS, brightness: 60, size: 300, amount: 45, color: 0xFFD8A0, color_2: 0x8090FF },
    ]),
    look!(Cinema "magenta_dream" n_("Magenta dream"), { anamorphic: 40 } [
        Streak { size: 400, brightness: 120, thickness: 2, halo: 60, color: 0xFFD0F4, color_2: 0xE0109A },
        Glow { size: 90, brightness: 400, softness: 28, color: 0xFFFFFF, color_2: 0xFF70D0 },
        Glow { size: 460, brightness: 20, softness: 44, color: 0xE03AB0, color_2: 0x401AA0 },
        Ghosts { size: 24, brightness: 13, count: 9, from: 40, to: 240, color: 0xFF50B8, color_2: 0x5A6AFF, colors: 10, blades: 0, rim: 55, fill: 40, seed: 6 },
        Halo { size: 110, brightness: 8, thickness: 10, color: 0xFFA0E8, color_2: 0x8040FF, spectrum: 30 },
    ]),
    look!(Cinema "concert" n_("Concert"), { edge_boost: 60 } [
        Glow { size: 110, brightness: 700, softness: 28, color: 0xFFFFFF, color_2: 0xC0A0FF },
        Rays { size: 300, brightness: 40, count: 18, thickness: 90, irregularity: 70, color: 0xD8C0FF, color_2: 0x6A30FF, shimmer: 55, shimmer_speed: 60, spin: 6 },
        Glint { size: 180, brightness: 90, count: 8, second: 55, thickness: 9, color: 0xFFFFFF, color_2: 0xA880FF },
        Glow { size: 460, brightness: 22, softness: 44, color: 0x8A50FF, color_2: 0x301080 },
        Ghosts { size: 20, brightness: 15, count: 9, from: 45, to: 240, color: 0xA070FF, color_2: 0xFF50A0, colors: 22, seed: 19 },
        Lens { on_lens: DUST, brightness: 50, size: 260, amount: 70, color: 0xE0D0FF, color_2: 0xA080FF },
    ]),
    // -- Gaming ------------------------------------------------------------------------------
    look!(Gaming "muzzle_flash" n_("Muzzle flash"), {} [
        Burst { size: 62, brightness: 330, count: 7, irregularity: 75, thickness: 46, changes: 24, color: 0xFFF8E0, color_2: 0xFF7A18 },
        Burst { size: 96, brightness: 90, count: 5, irregularity: 80, thickness: 24, changes: 24, seed: 5, color: 0xFFD890, color_2: 0xFF4A08 },
        Glow { size: 70, brightness: 520, softness: 30, color: 0xFFFFFF, color_2: 0xFFB040 },
        Glow { size: 300, brightness: 60, softness: 42, color: 0xFFA040, color_2: 0xC03000 },
        Sparkle { size: 130, brightness: 220, count: 60, length: 14, hollow: 18, shimmer: 100, shimmer_speed: 700, color: 0xFFF0C0, color_2: 0xFF8020 },
        Ghosts { size: 12, brightness: 12, count: 5, from: 60, to: 200, color: 0xFFA050, color_2: 0xFFD080, seed: 3 },
    ]),
    look!(Gaming "scope_glint" n_("Scope glint"), {} [
        Glint { size: 90, brightness: 260, count: 4, second: 100, thickness: 7, color: 0xFFFFFF, color_2: 0xA8D0FF, shimmer: 35, shimmer_speed: 160 },
        Glint { size: 44, brightness: 120, count: 4, rotation: 45, thickness: 7, color: 0xFFFFFF, color_2: 0xC0E0FF, shimmer: 50, shimmer_speed: 210 },
        Glow { size: 44, brightness: 700, softness: 28, color: 0xFFFFFF, color_2: 0xB8DCFF },
        Glow { size: 170, brightness: 26, softness: 40, color: 0xC8E4FF, color_2: 0x6090D0 },
        Streak { size: 240, brightness: 46, thickness: 1.4, halo: 30, color: 0xFFFFFF, color_2: 0x80B8FF },
        Halo { size: 34, brightness: 30, thickness: 8, color: 0xE8F4FF, color_2: 0x90C0FF, spectrum: 25 },
    ]),
    look!(Gaming "headshot" n_("Headshot"), {} [
        Burst { size: 120, brightness: 240, count: 13, irregularity: 70, thickness: 26, color: 0xFFFFFF, color_2: 0xFF1020 },
        Rays { size: 170, brightness: 90, count: 60, thickness: 40, hollow: 20, color: 0xFFC0B8, color_2: 0xFF0818 },
        Glow { size: 90, brightness: 700, softness: 28, color: 0xFFFFFF, color_2: 0xFF5040 },
        Glow { size: 380, brightness: 60, softness: 42, color: 0xFF2020, color_2: 0x700010 },
        Halo { size: 120, brightness: 40, thickness: 7, color: 0xFFB0A8, color_2: 0xFF1828 },
        Sparkle { size: 190, brightness: 240, count: 80, length: 9, hollow: 35, color: 0xFFFFFF, color_2: 0xFF3030 },
    ]),
    look!(Gaming "critical_hit" n_("Critical hit"), {} [
        Glint { size: 170, brightness: 240, count: 8, second: 45, thickness: 13, color: 0xFFFFFF, color_2: 0xFFC000 },
        Burst { size: 90, brightness: 220, count: 9, irregularity: 45, thickness: 30, color: 0xFFFBE0, color_2: 0xFFA000 },
        Glow { size: 80, brightness: 700, softness: 28, color: 0xFFFFFF, color_2: 0xFFD850 },
        Glow { size: 340, brightness: 40, softness: 42, color: 0xFFC020, color_2: 0xC05000 },
        Sparkle { size: 170, brightness: 200, count: 60, length: 10, hollow: 30, color: 0xFFFFE8, color_2: 0xFFB000 },
    ]),
    look!(Gaming "blade_slash" n_("Blade slash"), { rotation: -28 } [
        Streak { size: 330, brightness: 420, thickness: 2.4, halo: 40, color: 0xFFFFFF, color_2: 0x60D0FF },
        Streak { size: 210, brightness: 90, thickness: 9, halo: 100, color: 0xA0E8FF, color_2: 0x1060FF },
        Streak { size: 120, brightness: 120, thickness: 1.2, rotation: 62, color: 0xFFFFFF, color_2: 0x80D8FF },
        Glow { size: 60, brightness: 600, softness: 28, color: 0xFFFFFF, color_2: 0x90E0FF },
        Sparkle { size: 170, brightness: 260, count: 60, length: 12, hollow: 12, stretch: 70, color: 0xFFFFFF, color_2: 0x60C8FF },
    ]),
    look!(Gaming "explosion" n_("Explosion"), { flicker: 18, flicker_speed: 18, flicker_style: NERVOUS } [
        Glow { size: 170, brightness: 600, softness: 34, color: 0xFFF4D0, color_2: 0xFF7010 },
        Plasma { size: 200, brightness: 420, detail: 30, contrast: 55, speed: 260, color: 0xFFD070, color_2: 0xE02800 },
        Glow { size: 620, brightness: 46, softness: 42, color: 0xFF8020, color_2: 0x801000 },
        Rays { size: 260, brightness: 70, count: 70, thickness: 55, hollow: 25, irregularity: 85, color: 0xFFD890, color_2: 0xFF4A00 },
        Sparkle { size: 290, brightness: 320, count: 150, length: 6, hollow: 30, shimmer: 70, shimmer_speed: 300, color: 0xFFF0B0, color_2: 0xFF6A00 },
        Streak { size: 360, brightness: 50, thickness: 6, halo: 80, color: 0xFFE0A0, color_2: 0xFF5010 },
        Lens { on_lens: DUST, brightness: 90, size: 300, amount: 80, color: 0xFFC070, color_2: 0xFF7030 },
    ]),
    look!(Gaming "flashbang" n_("Flashbang"), {} [
        Glow { size: 300, brightness: 1000, softness: 46, color: 0xFFFFFF, color_2: 0xDCE8FF },
        Glow { size: 900, brightness: 60, softness: 52, color: 0xFFFFFF, color_2: 0xA8C4F0 },
        Glint { size: 420, brightness: 220, count: 8, second: 60, thickness: 12, color: 0xFFFFFF, color_2: 0xC0D8FF },
        Halo { size: 230, brightness: 26, thickness: 14, spectrum: 50 },
        Ghosts { size: 34, brightness: 30, count: 9, from: 40, to: 250, color: 0xC0DCFF, color_2: 0xFFD8B0, seed: 5 },
    ]),
    look!(Gaming "level_up" n_("Level up"), {} [
        Glow { size: 90, brightness: 500, softness: 28, color: 0xFFFFFF, color_2: 0xFFE070 },
        Glow { size: 360, brightness: 40, softness: 42, color: 0xFFD040, color_2: 0xC06A00 },
        Rays { size: 230, brightness: 90, count: 22, thickness: 60, irregularity: 30, color: 0xFFF0B0, color_2: 0xFFA800, spin: 14 },
        Halo { size: 100, brightness: 60, thickness: 5, color: 0xFFFBE0, color_2: 0xFFC020 },
        Halo { size: 128, brightness: 22, thickness: 3, color: 0xFFF0B0, color_2: 0xFFB000 },
        Sparkle { size: 200, brightness: 300, count: 90, length: 7, hollow: 25, shimmer: 90, shimmer_speed: 120, color: 0xFFFFFF, color_2: 0xFFD040 },
    ]),
    look!(Gaming "ultimate" n_("Ultimate"), {} [
        Plasma { size: 130, brightness: 420, detail: 32, contrast: 80, speed: 180, color: 0xF0C0FF, color_2: 0x7010FF },
        Glow { size: 90, brightness: 620, softness: 28, color: 0xFFFFFF, color_2: 0xC060FF },
        Glow { size: 420, brightness: 60, softness: 42, color: 0x9020FF, color_2: 0x200070 },
        Streak { size: 380, brightness: 130, thickness: 2, halo: 50, lines: 6, spread: 14, color: 0xF0D8FF, color_2: 0x8010FF },
        Halo { size: 150, brightness: 46, thickness: 9, texture: 60, color: 0xE0A0FF, color_2: 0x6000FF, spin: 30 },
        Rays { size: 220, brightness: 60, count: 80, thickness: 40, hollow: 22, color: 0xE8C0FF, color_2: 0x7000FF, shimmer: 60, shimmer_speed: 220 },
    ]),
    look!(Gaming "respawn" n_("Respawn"), {} [
        Halo { size: 90, brightness: 130, thickness: 6, color: 0xE0FFFF, color_2: 0x00C8FF },
        Halo { size: 130, brightness: 40, thickness: 12, texture: 90, count: 90, color: 0xA0F0FF, color_2: 0x0080FF, spin: 40 },
        Halo { size: 62, brightness: 40, thickness: 10, texture: 90, count: 60, color: 0xC0FFFF, color_2: 0x00A0FF, spin: -60 },
        Glow { size: 70, brightness: 420, softness: 30, color: 0xFFFFFF, color_2: 0x60E8FF },
        Glow { size: 340, brightness: 36, softness: 42, color: 0x10B0F0, color_2: 0x003080 },
        Sparkle { size: 170, brightness: 220, count: 80, length: 6, hollow: 40, shimmer: 90, shimmer_speed: 200, color: 0xFFFFFF, color_2: 0x40D8FF },
    ]),
    look!(Gaming "laser_sight" n_("Laser sight"), { flicker: 14, flicker_speed: 26 } [
        Glow { size: 26, brightness: 1000, softness: 34, color: 0xFFE0E0, color_2: 0xFF0010 },
        Glow { size: 130, brightness: 60, softness: 34, color: 0xFF1020, color_2: 0x900000 },
        Glint { size: 70, brightness: 60, count: 6, thickness: 6, color: 0xFF8080, color_2: 0xFF0010, shimmer: 60, shimmer_speed: 400 },
        Streak { size: 170, brightness: 50, thickness: 1, halo: 30, color: 0xFF6060, color_2: 0xFF0000 },
        Sparkle { size: 44, brightness: 90, count: 90, length: 10, thickness: 20, hollow: 8, shimmer: 100, shimmer_speed: 500, color: 0xFFA0A0, color_2: 0xFF0010 },
    ]),
    // -- Energy ------------------------------------------------------------------------------
    look!(Energy "plasma_core" n_("Plasma core"), {} [
        Plasma { size: 110, brightness: 500, detail: 40, contrast: 85, speed: 160, color: 0xC0F0FF, color_2: 0x0050FF },
        Glow { size: 70, brightness: 700, softness: 28, color: 0xFFFFFF, color_2: 0x40B0FF },
        Glow { size: 340, brightness: 50, softness: 42, color: 0x1070FF, color_2: 0x001470 },
        Halo { size: 116, brightness: 26, thickness: 5, color: 0xA0E0FF, color_2: 0x0060FF },
        Glint { size: 150, brightness: 60, count: 6, thickness: 6, color: 0xFFFFFF, color_2: 0x3090FF, shimmer: 70, shimmer_speed: 300 },
    ]),
    look!(Energy "electric" n_("Electric"), { flicker: 45, flicker_speed: 22, flicker_style: NERVOUS } [
        Burst { size: 170, brightness: 150, count: 15, irregularity: 90, thickness: 10, changes: 15, color: 0xFFFFFF, color_2: 0x50A0FF },
        Burst { size: 230, brightness: 60, count: 11, irregularity: 95, thickness: 7, changes: 20, seed: 8, color: 0xE0F0FF, color_2: 0x3060FF },
        Glow { size: 60, brightness: 900, softness: 28, color: 0xFFFFFF, color_2: 0x80C0FF },
        Glow { size: 340, brightness: 50, softness: 40, color: 0x3A80FF, color_2: 0x101A80 },
        Sparkle { size: 210, brightness: 260, count: 60, length: 10, hollow: 15, shimmer: 100, shimmer_speed: 800, color: 0xFFFFFF, color_2: 0x60B0FF },
    ]),
    look!(Energy "portal" n_("Portal"), {} [
        Halo { size: 120, brightness: 220, thickness: 16, texture: 70, count: 60, color: 0xFFE8A0, color_2: 0xFF5A00, spin: 90 },
        Halo { size: 132, brightness: 90, thickness: 28, texture: 100, count: 120, color: 0xFFB040, color_2: 0xE02A00, spin: -45 },
        Sparkle { size: 220, brightness: 330, count: 160, length: 9, hollow: 52, shimmer: 90, shimmer_speed: 300, color: 0xFFF4C0, color_2: 0xFF7000, spin: 60 },
        Glow { size: 300, brightness: 12, softness: 60, color: 0xFF7A10, color_2: 0x601000 },
    ]),
    look!(Energy "black_hole" n_("Black hole"), {} [
        Halo { size: 64, brightness: 300, thickness: 10, color: 0xFFF0D8, color_2: 0xFFA040 },
        Halo { size: 150, brightness: 160, thickness: 52, stretch: 100, texture: 55, count: 40, toward: false, color: 0xFFE0B0, color_2: 0xFF5A10 },
        Streak { size: 330, brightness: 120, thickness: 3, halo: 60, color: 0xFFF0D8, color_2: 0xFF7020 },
        Glow { size: 420, brightness: 14, softness: 60, color: 0xFF8A40, color_2: 0x401060 },
        Shimmer { size: 170, brightness: 26, hollow: 45, color: 0xFFD8A0, color_2: 0xFF6A20 },
    ]),
    look!(Energy "warp_drive" n_("Warp drive"), {} [
        Rays { size: 420, brightness: 130, count: 200, thickness: 45, hollow: 12, irregularity: 90, color: 0xFFFFFF, color_2: 0x3070FF, shimmer: 90, shimmer_speed: 420 },
        Glow { size: 90, brightness: 700, softness: 28, color: 0xFFFFFF, color_2: 0x80B8FF },
        Glow { size: 420, brightness: 36, softness: 42, color: 0x3A70FF, color_2: 0x10106A },
        Halo { size: 260, brightness: 14, thickness: 30, spectrum: 80, texture: 60 },
        Streak { size: 420, brightness: 90, thickness: 2, halo: 50, color: 0xE0F0FF, color_2: 0x2050FF },
    ]),
    look!(Energy "toxic" n_("Toxic"), { flicker: 20, flicker_speed: 3 } [
        Plasma { size: 150, brightness: 330, detail: 26, contrast: 70, speed: 70, color: 0xE0FF80, color_2: 0x10A000 },
        Glow { size: 90, brightness: 420, softness: 30, color: 0xF8FFE0, color_2: 0x80FF20 },
        Glow { size: 420, brightness: 46, softness: 44, color: 0x40D010, color_2: 0x043A10 },
        Orbs { size: 6, brightness: 50, count: 46, spread: 180, speed: 160, color: 0xC0FF50, color_2: 0x30E060, blades: 0, rim: 60, seed: 4 },
        Ghosts { size: 14, brightness: 12, count: 6, from: 60, to: 210, color: 0x90FF40, color_2: 0x20C080, blades: 0, seed: 8 },
    ]),
    look!(Energy "fire_soul" n_("Fire soul"), { flicker: 26, flicker_speed: 9 } [
        Plasma { size: 170, brightness: 420, detail: 28, contrast: 75, speed: 210, stretch: -30, color: 0xFFE080, color_2: 0xFF2A00 },
        Glow { size: 100, brightness: 520, softness: 30, color: 0xFFF8E0, color_2: 0xFF9020 },
        Glow { size: 440, brightness: 52, softness: 44, color: 0xFF5A10, color_2: 0x500800 },
        Sparkle { size: 230, brightness: 240, count: 90, length: 5, hollow: 20, shimmer: 95, shimmer_speed: 160, color: 0xFFE090, color_2: 0xFF5000 },
    ]),
    look!(Energy "ice_crystal" n_("Ice crystal"), {} [
        Glint { size: 170, brightness: 190, count: 6, thickness: 9, rotation: 90, color: 0xFFFFFF, color_2: 0x70D8FF },
        Glint { size: 90, brightness: 120, count: 6, thickness: 9, rotation: 60, color: 0xFFFFFF, color_2: 0x90E8FF },
        Glow { size: 80, brightness: 460, softness: 28, color: 0xFFFFFF, color_2: 0xA0E8FF },
        Glow { size: 360, brightness: 30, softness: 42, color: 0x50C0FF, color_2: 0x103A80 },
        Lens { on_lens: FROST, brightness: 120, size: 330, amount: 60, color: 0xE8FAFF, color_2: 0x60C0FF },
        Ghost { size: 30, brightness: 14, distance: 160, blades: 6, roundness: 0, color: 0xB0F0FF, color_2: 0x40A0FF, rim: 80, fill: 20 },
        Sparkle { size: 170, brightness: 160, count: 60, length: 6, hollow: 25, shimmer: 80, color: 0xFFFFFF, color_2: 0x90E0FF },
    ]),
    // -- Lamps -------------------------------------------------------------------------------
    look!(Lamps "headlights" n_("Headlights"), {} [
        Glow { size: 76, brightness: 1000, softness: 30, color: 0xFFFFFF, color_2: 0xCFE4FF },
        Glow { size: 340, brightness: 50, softness: 40, color: 0xDCEAFF, color_2: 0x6A8AC0 },
        Streak { size: 380, brightness: 110, thickness: 2.6, halo: 55, color: 0xFFFFFF, color_2: 0x90B8FF },
        Glint { size: 190, brightness: 60, count: 8, second: 60, thickness: 6, color: 0xFFFFFF, color_2: 0xB0D0FF, rotation: 12 },
        Ghosts { size: 14, brightness: 14, count: 6, from: 60, to: 210, color: 0xA0C8FF, color_2: 0xC0FFE0, seed: 14 },
    ]),
    look!(Lamps "street_lamp" n_("Street lamp"), {} [
        Glow { size: 70, brightness: 620, softness: 30, color: 0xFFF0D0, color_2: 0xFFA030 },
        Glow { size: 360, brightness: 40, softness: 42, color: 0xFF9A30, color_2: 0x8A3A00 },
        Glint { size: 130, brightness: 80, count: 6, thickness: 9, rotation: 15, color: 0xFFE8C0, color_2: 0xFF9020 },
        Halo { size: 130, brightness: 5, thickness: 40, spectrum: 35, color: 0xFFD8A0, color_2: 0xFFA050 },
    ]),
    look!(Lamps "neon" n_("Neon"), {} [
        Streak { size: 170, brightness: 520, thickness: 5, halo: 60, color: 0xFFE0F4, color_2: 0xFF10A0 },
        Glow { size: 300, brightness: 70, softness: 46, stretch: 45, color: 0xFF30B0, color_2: 0x5A00A0 },
        Glow { size: 560, brightness: 16, softness: 50, color: 0xFF40C0, color_2: 0x3010A0 },
        Ghosts { size: 20, brightness: 12, count: 5, from: 60, to: 210, color: 0xFF50C0, color_2: 0x40A0FF, blades: 0, seed: 10 },
    ]),
    look!(Lamps "flashlight" n_("Flashlight"), {} [
        Glow { size: 120, brightness: 900, softness: 32, color: 0xFFFFFF, color_2: 0xFFF0D0 },
        Glow { size: 460, brightness: 34, softness: 44, color: 0xFFF4DC, color_2: 0x8A8070 },
        Halo { size: 80, brightness: 12, thickness: 34, texture: 45, count: 220, color: 0xFFFFFF, color_2: 0xFFE8C0 },
        Halo { size: 150, brightness: 7, thickness: 14, spectrum: 40 },
        Starburst { size: 150, brightness: 70, blades: 12, split: 0, thickness: 14, irregularity: 50, color: 0xFFFFFF, color_2: 0xFFF0D0 },
        Ghosts { size: 26, brightness: 12, count: 6, from: 50, to: 220, color: 0xFFF0D0, color_2: 0xC0E0FF, blades: 0, rim: 60, seed: 12 },
        Lens { on_lens: DUST, brightness: 50, size: 240, amount: 60, color: 0xFFFFFF, color_2: 0xFFF0D8 },
    ]),
    look!(Lamps "police" n_("Police"), { flicker: 85, flicker_speed: 9, flicker_style: NERVOUS } [
        Glow { size: 90, brightness: 700, softness: 30, color: 0xF0F4FF, color_2: 0x1840FF, offset_x: -12 },
        Glow { size: 90, brightness: 700, softness: 30, color: 0xFFF0F0, color_2: 0xFF1020, offset_x: 12 },
        Streak { size: 360, brightness: 120, thickness: 2.4, halo: 60, color: 0xA0B8FF, color_2: 0x1030FF, offset_x: -12 },
        Streak { size: 360, brightness: 120, thickness: 2.4, halo: 60, color: 0xFFB0B0, color_2: 0xFF0818, offset_x: 12 },
        Glow { size: 480, brightness: 30, softness: 46, color: 0x4030FF, color_2: 0x900020 },
        Ghosts { size: 20, brightness: 14, count: 8, from: 45, to: 230, color: 0x3060FF, color_2: 0xFF2030, colors: 0, seed: 16 },
    ]),
    look!(Lamps "candle" n_("Candle"), { flicker: 24, flicker_speed: 5 } [
        Glow { size: 60, brightness: 520, softness: 32, stretch: -35, color: 0xFFF4D0, color_2: 0xFFA030 },
        Glow { size: 420, brightness: 46, softness: 44, color: 0xFFA040, color_2: 0x702000 },
        Halo { size: 120, brightness: 4, thickness: 50, color: 0xFFD080, color_2: 0xFF8030 },
        Rays { size: 110, brightness: 26, count: 40, thickness: 50, color: 0xFFE8B0, color_2: 0xFF9030, shimmer: 50, shimmer_speed: 90 },
    ]),
    look!(Lamps "failing_tube" n_("Failing tube"), { flicker: 95, flicker_speed: 12, flicker_style: FAILING } [
        Streak { size: 210, brightness: 500, thickness: 7, halo: 60, color: 0xF8FFFF, color_2: 0xA0E8E0 },
        Glow { size: 420, brightness: 50, softness: 46, stretch: 45, color: 0xC0F0E8, color_2: 0x205060 },
        Ghosts { size: 18, brightness: 12, count: 5, from: 60, to: 200, color: 0xA0F0E0, color_2: 0x80C0FF, seed: 22 },
    ]),
    look!(Lamps "stage_spot" n_("Stage spotlight"), { edge_boost: 50 } [
        Glow { size: 130, brightness: 900, softness: 30, color: 0xFFFFFF, color_2: 0xFFD890 },
        Starburst { size: 230, brightness: 140, blades: 9, thickness: 16, split: 8, irregularity: 40, color: 0xFFFFFF, color_2: 0xFFC060 },
        Glow { size: 520, brightness: 34, softness: 44, color: 0xFFC060, color_2: 0x803000 },
        Hoop { size: 190, brightness: 26, arc: 200, color: 0xFFE0A0, color_2: 0xFF8030, spectrum: 45 },
        Ghosts { size: 24, brightness: 16, count: 10, from: 40, to: 250, color: 0xFFC070, color_2: 0x70B0FF, colors: 26, seed: 30 },
        Lens { on_lens: DUST, brightness: 60, size: 260, amount: 60, color: 0xFFF0D0, color_2: 0xFFC080 },
    ]),
    // -- Vintage -----------------------------------------------------------------------------
    look!(Vintage "family_film" n_("Family film"), { flicker: 16, flicker_speed: 14, flicker_style: NERVOUS } [
        Glow { size: 520, brightness: 60, softness: 48, color: 0xFFA860, color_2: 0xC03A2A },
        Glow { size: 110, brightness: 460, softness: 32, color: 0xFFF4DC, color_2: 0xFFB060 },
        Ghosts { size: 34, brightness: 14, count: 5, from: 70, to: 220, color: 0xFF8A40, color_2: 0xFFC060, colors: 8, blades: 5, roundness: 40, softness: 45, fringe: 60, seed: 2 },
        Lens { on_lens: SCRATCHES, brightness: 50, size: 300, amount: 70, color: 0xFFE8C8, color_2: 0xFFB080 },
        Lens { on_lens: DUST, brightness: 60, size: 320, amount: 60, color: 0xFFE8C8, color_2: 0xFFC090 },
    ]),
    look!(Vintage "seventies" n_("Seventies"), {} [
        Glow { size: 420, brightness: 34, softness: 44, color: 0xFFC070, color_2: 0xB04A20 },
        Glow { size: 90, brightness: 520, softness: 28, color: 0xFFFBEE, color_2: 0xFFC060 },
        Ghosts { size: 24, brightness: 20, count: 13, from: 15, to: 270, variety: 60, color: 0xFFB040, color_2: 0x50B060, colors: 38, blades: 5, roundness: 0, softness: 8, rim: 45, fringe: 70, seed: 24 },
        Starburst { size: 110, brightness: 70, blades: 5, thickness: 16, color: 0xFFF0D0, color_2: 0xFF9A40 },
        Halo { size: 140, brightness: 10, thickness: 14, spectrum: 85 },
    ]),
    look!(Vintage "old_lens" n_("Old lens"), {} [
        Glow { size: 340, brightness: 34, softness: 42, color: 0xFFE0B0, color_2: 0xA06A40 },
        Glow { size: 90, brightness: 460, softness: 30, color: 0xFFFFFF, color_2: 0xFFD8A0 },
        Lens { on_lens: SMUDGES, brightness: 60, size: 330, amount: 60, color: 0xFFF0D8, color_2: 0xD0A070 },
        Lens { on_lens: SCRATCHES, brightness: 80, size: 330, amount: 90, color: 0xFFFFFF, color_2: 0xFFE0C0 },
        Lens { on_lens: DUST, brightness: 90, size: 330, amount: 100, color: 0xFFF4E0, color_2: 0xFFD0A0 },
        Ghosts { size: 22, brightness: 12, count: 6, from: 50, to: 220, color: 0xFFC080, color_2: 0x90B080, softness: 35, seed: 18 },
    ]),
    look!(Vintage "rainy_window" n_("Rainy window"), {} [
        Glow { size: 320, brightness: 30, softness: 42, color: 0xFFD8A8, color_2: 0x4060A0 },
        Glow { size: 90, brightness: 520, softness: 30, color: 0xFFFFFF, color_2: 0xFFC890 },
        Lens { on_lens: DROPS, brightness: 150, size: 360, amount: 100, grain: 130, color: 0xFFF0DC, color_2: 0x90B8FF },
        Streak { size: 220, brightness: 26, thickness: 7, halo: 80, rotation: 90, color: 0xFFF0D8, color_2: 0x90A8E0 },
        Ghosts { size: 18, brightness: 9, count: 5, from: 60, to: 210, color: 0xFFC890, color_2: 0x80A8FF, softness: 50, seed: 26 },
    ]),
    look!(Vintage "frosted_glass" n_("Frosted window"), {} [
        Glow { size: 420, brightness: 34, softness: 46, color: 0xE0F0FF, color_2: 0x5080C0 },
        Glow { size: 110, brightness: 420, softness: 34, color: 0xFFFFFF, color_2: 0xD0E8FF },
        Lens { on_lens: FROST, brightness: 170, size: 420, amount: 75, color: 0xFFFFFF, color_2: 0xA0D0FF },
        Halo { size: 150, brightness: 6, thickness: 30, spectrum: 55 },
    ]),
    look!(Vintage "double_glass" n_("Double glass"), {} [
        Glow { size: 90, brightness: 460, softness: 28, color: 0xFFFFFF, color_2: 0xFFE0B8 },
        Glow { size: 60, brightness: 60, softness: 34, distance: 200, color: 0xFFE8D0, color_2: 0xC08A60 },
        Glow { size: 300, brightness: 22, softness: 42, color: 0xFFE0C0, color_2: 0x806090 },
        Caustic { size: 60, brightness: 40, distance: 150, color: 0xFFF0D8, color_2: 0xFF9A60 },
        Caustic { size: 34, brightness: 50, distance: 118, color: 0xD8F0FF, color_2: 0x60A0FF, rotation: 180 },
        Ghost { size: 80, brightness: 7, distance: 178, blades: 0, rim: 80, fill: 15, color: 0xFFD8B0, color_2: 0xB080FF, fringe: 30 },
        Ghosts { size: 12, brightness: 18, count: 7, from: 40, to: 260, blades: 0, color: 0xFFE0B0, color_2: 0xA0D0FF, colors: 16, seed: 32 },
    ]),
    // -- Subtle ------------------------------------------------------------------------------
    look!(Subtle "just_a_glow" n_("Just a glow"), {} [
        Glow { size: 260, brightness: 26, softness: 42, color: 0xFFF0DC, color_2: 0xFFC890 },
        Glow { size: 50, brightness: 200, softness: 30, color: 0xFFFFFF, color_2: 0xFFE8C8 },
    ]),
    look!(Subtle "soft_line" n_("Soft line"), {} [
        Streak { size: 320, brightness: 40, thickness: 3, halo: 70, color: 0xE0ECFF, color_2: 0x5A8AE0 },
        Glow { size: 60, brightness: 180, softness: 30, color: 0xFFFFFF, color_2: 0xB0CCFF },
        Glow { size: 260, brightness: 8, softness: 42, color: 0xA0C0FF, color_2: 0x4060B0 },
    ]),
    look!(Subtle "discreet_sun" n_("Discreet sun"), { edge_boost: 40 } [
        Glow { size: 420, brightness: 18, softness: 42, color: 0xFFDCA8, color_2: 0xE08A50 },
        Glow { size: 60, brightness: 240, softness: 28, color: 0xFFFBF0, color_2: 0xFFD8A0 },
        Ghosts { size: 14, brightness: 6, count: 5, from: 70, to: 210, color: 0xFFC890, color_2: 0x90C8A0, softness: 30, seed: 7 },
        Hoop { size: 140, brightness: 5, color: 0xFFD8A8, color_2: 0xFFA070 },
    ]),
    look!(Subtle "light_veil" n_("Light veil"), {} [
        Glow { size: 900, brightness: 16, softness: 52, color: 0xFFE8CC, color_2: 0xFFA878 },
        Glow { size: 220, brightness: 30, softness: 40, color: 0xFFF6E8, color_2: 0xFFC8A0 },
        Hoop { size: 260, brightness: 5, thickness: 60, arc: 220, color: 0xFFE8D0, color_2: 0xFFB890 },
        Lens { on_lens: DUST, brightness: 26, size: 420, amount: 40, color: 0xFFF4E8, color_2: 0xFFD8B0 },
    ]),
    look!(Subtle "two_ghosts" n_("Two ghosts"), {} [
        Glow { size: 200, brightness: 14, softness: 40, color: 0xFFF0E0, color_2: 0xC0A080 },
        Glow { size: 40, brightness: 160, softness: 28, color: 0xFFFFFF, color_2: 0xFFF0D8 },
        Ghost { size: 26, brightness: 8, distance: 150, color: 0x90D0B0, color_2: 0x60A0E0, softness: 25 },
        Ghost { size: 12, brightness: 12, distance: 195, color: 0xFFC080, color_2: 0xE07080, softness: 25 },
    ]),
    // -- Titles and glints -------------------------------------------------------------------
    look!(Titles "logo_glint" n_("Logo glint"), {} [
        Streak { size: 220, brightness: 240, thickness: 1.8, halo: 45, color: 0xFFFFFF, color_2: 0x80B0FF },
        Glint { size: 80, brightness: 120, count: 4, thickness: 7, color: 0xFFFFFF, color_2: 0xB0D0FF },
        Glow { size: 44, brightness: 700, softness: 30, color: 0xFFFFFF, color_2: 0xC0DCFF },
        Glow { size: 180, brightness: 20, softness: 40, color: 0xA0C8FF, color_2: 0x4060C0 },
    ]),
    look!(Titles "four_points" n_("Four points"), {} [
        Glint { size: 150, brightness: 300, count: 4, thickness: 9, color: 0xFFFFFF, color_2: 0xE0ECFF },
        Glow { size: 40, brightness: 800, softness: 30, color: 0xFFFFFF, color_2: 0xF0F6FF },
        Glow { size: 140, brightness: 26, softness: 40, color: 0xE8F0FF, color_2: 0x90A8D0 },
    ]),
    look!(Titles "gold_letters" n_("Gold letters"), {} [
        Glint { size: 120, brightness: 260, count: 8, second: 40, thickness: 9, color: 0xFFFFFF, color_2: 0xFFC850 },
        Glow { size: 50, brightness: 700, softness: 30, color: 0xFFFFFF, color_2: 0xFFE090 },
        Glow { size: 260, brightness: 30, softness: 42, color: 0xFFC040, color_2: 0xA05000 },
        Sparkle { size: 130, brightness: 200, count: 40, length: 7, hollow: 25, shimmer: 90, color: 0xFFFFFF, color_2: 0xFFD060 },
        Streak { size: 260, brightness: 60, thickness: 1.6, halo: 40, color: 0xFFF4D8, color_2: 0xFFA020 },
    ]),
    look!(Titles "diamond" n_("Diamond sparkle"), {} [
        Glint { size: 130, brightness: 260, count: 6, thickness: 6, spectrum: 45, color: 0xFFFFFF, color_2: 0xFFFFFF, shimmer: 30, shimmer_speed: 120 },
        Glint { size: 70, brightness: 160, count: 6, rotation: 30, thickness: 6, spectrum: 70, color: 0xFFFFFF, color_2: 0xFFFFFF, shimmer: 50, shimmer_speed: 160 },
        Glow { size: 40, brightness: 900, softness: 28, color: 0xFFFFFF, color_2: 0xE8F4FF },
        Halo { size: 80, brightness: 12, thickness: 16, spectrum: 100, texture: 60 },
        Sparkle { size: 120, brightness: 220, count: 50, length: 8, hollow: 25, spectrum: 80, shimmer: 90, color: 0xFFFFFF, color_2: 0xFFFFFF },
    ]),
    look!(Titles "movie_title" n_("Movie title"), {} [
        Streak { size: 460, brightness: 200, thickness: 1.6, halo: 40, lines: 5, spread: 6, color: 0xFFFFFF, color_2: 0x3A78FF },
        Glow { size: 260, brightness: 60, softness: 40, stretch: 80, color: 0x90B8FF, color_2: 0x1A30A0 },
        Glow { size: 60, brightness: 700, softness: 28, color: 0xFFFFFF, color_2: 0xA0C8FF },
        Ghosts { size: 9, brightness: 16, count: 8, from: 30, to: 230, blades: 0, color: 0x80B0FF, color_2: 0x60E0FF, seed: 29 },
    ]),
];
