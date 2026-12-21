//! Particles and light over the picture: snow, rain, sparkles, confetti, dust, bokeh and
//! fireflies, and light leaks (warm, golden, rose, cool, rainbow, film burn) — the favorites of
//! CapCut and of the overlay packs sold for Premiere Pro, computed instead of filmed: any length,
//! any size, the same at every render.
//!
//! Both are framed effects that cover the whole frame ([`VideoFx::overlay`]): they draw over the
//! output frame, after Pan/Crop, so a slow zoom does not grow the snowflakes; on an adjustment
//! clip they fall over every track beneath it. The processor works out where each particle is
//! at the clip's local time (wrapping around a margin of the frame, so they never run out, far
//! ones first); the graphics card (`fx_particles`) and the processor ([`draw`]) then lay the same
//! list in the same order. A light leak is a few colored lights drifting along a side of the
//! frame, screened over the picture (`fx_light_leak`, [`leak_light`]).

use std::f64::consts::TAU;

use rveg_core::i18n::n_;
use rveg_core::{ParamSpec, Params, PluginInfo};

use crate::fx::{FxContext, VideoFx, plugin, value_noise};
use crate::gpu::FxKernel;
use crate::stylize::{hash3, unit};
use crate::transition::{par_frame, value_noise_2d};
use crate::{Frame, Rgba};

const PARTICLES: &str = n_("Particles");
/// The category of the bloom, the light rays and the lens flare.
const LIGHT: &str = n_("Light");

plugin!(Particles, "rveg.particles", n_("Particles"), PARTICLES, [
    ParamSpec::choice("kind", n_("Kind"), &[n_("Snow"), n_("Rain"), n_("Sparkles"), n_("Confetti"), n_("Dust"), n_("Bokeh"), n_("Fireflies")], 0),
    ParamSpec::float("amount", n_("Density"), "%", 0.0, 100.0, 50.0),
    ParamSpec::float("size", n_("Size"), "%", 10.0, 400.0, 100.0),
    ParamSpec::float("speed", n_("Speed"), "%", 0.0, 400.0, 100.0),
    ParamSpec::float("wind", n_("Wind"), "°", -60.0, 60.0, 0.0),
    ParamSpec::color("color", n_("Color"), [1.0, 1.0, 1.0, 1.0]),
    ParamSpec::float("variety", n_("Color variety"), "%", 0.0, 100.0, 0.0),
    ParamSpec::float("depth", n_("Depth"), "%", 0.0, 100.0, 60.0),
    ParamSpec::float("opacity", n_("Opacity"), "%", 0.0, 100.0, 90.0),
    ParamSpec::count("seed", n_("Seed"), 0.0, 999.0, 1.0),
]);

/// What falls or floats.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Snow,
    Rain,
    Sparkles,
    Confetti,
    Dust,
    Bokeh,
    Fireflies,
}

/// How a kind looks: how many at most, their size (frame heights), their speed (heights per
/// second), color and opacity, and whether they are light (screened) or matter (laid over).
struct Look {
    max: u32,
    size: f32,
    speed: f32,
    color: [f32; 3],
    alpha: f32,
    glow: bool,
}

impl Kind {
    const ALL: [Kind; 7] = [Kind::Snow, Kind::Rain, Kind::Sparkles, Kind::Confetti, Kind::Dust, Kind::Bokeh, Kind::Fireflies];

    fn look(self) -> Look {
        let look = |max, size, speed, color, alpha, glow| Look { max, size, speed, color, alpha, glow };
        match self {
            Kind::Snow => look(450, 0.0045, 0.12, [1.0, 1.0, 1.0], 0.9, false),
            Kind::Rain => look(500, 0.0011, 1.6, [0.78, 0.83, 0.92], 0.4, false),
            Kind::Sparkles => look(90, 0.0028, 1.0, [1.0, 0.95, 0.85], 1.0, true),
            Kind::Confetti => look(260, 0.0065, 0.22, [1.0, 1.0, 1.0], 1.0, false),
            Kind::Dust => look(260, 0.0016, 0.012, [1.0, 0.95, 0.85], 0.55, true),
            Kind::Bokeh => look(36, 0.05, 0.02, [1.0, 1.0, 1.0], 0.3, true),
            Kind::Fireflies => look(70, 0.0025, 0.035, [1.0, 0.85, 0.35], 1.0, true),
        }
    }
}

/// Shapes of [`Dot`] (`particle_cover` in WGSL).
const DISC: u32 = 0;
const BOKEH: u32 = 1;
const STREAK: u32 = 2;
const GLOW: u32 = 3;
const STAR: u32 = 4;
const RECT: u32 = 5;

/// Values per particle in the table of `fx_particles`, in the order of [`Dot`]'s fields.
pub const STRIDE: usize = 13;

/// One particle as drawn: its center (pixels); `a`, the sizes of its shape (disc: radius; streak:
/// the vector to its tail and its half width; glow: core and halo radii; star: core radius, ray
/// length and the cosine and sine of its turn; rectangle: half sides and turn); its color,
/// opacity and shape; the width of its soft edge, and how far it reaches from its center.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Dot {
    pub x: f32,
    pub y: f32,
    pub a: [f32; 4],
    pub color: [f32; 3],
    pub alpha: f32,
    pub shape: u32,
    pub soft: f32,
    pub reach: f32,
}

impl Dot {
    fn table(&self) -> [f32; STRIDE] {
        let [a1, a2, a3, a4] = self.a;
        let [r, g, b] = self.color;
        [self.x, self.y, a1, a2, a3, a4, r, g, b, self.alpha, self.shape as f32, self.soft, self.reach]
    }
}

fn smooth01(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

/// A disc of radius `r` at distance `d`, its edge `soft` pixels wide (`soft_disc`).
fn soft_disc(d: f32, r: f32, soft: f32) -> f32 {
    1.0 - smooth01(((d - r) / soft + 0.5).clamp(0.0, 1.0))
}

/// How much of the pixel centered at (`x`, `y`) the particle covers (`particle_cover`).
pub fn cover(p: &Dot, x: f32, y: f32) -> f32 {
    let (dx, dy) = (x - p.x, y - p.y);
    let [a1, a2, a3, a4] = p.a;
    let soft = p.soft;
    let d = (dx * dx + dy * dy).sqrt();
    if p.shape == DISC {
        soft_disc(d, a1, soft)
    } else if p.shape == BOKEH {
        // Brighter toward its rim, as an out-of-focus light through a lens.
        soft_disc(d, a1, soft) * (0.55 + 0.45 * smooth01(((d / a1 - 0.6) / 0.4).clamp(0.0, 1.0)))
    } else if p.shape == STREAK {
        let vv = (a1 * a1 + a2 * a2).max(1e-6);
        let s = ((dx * a1 + dy * a2) / vv).clamp(0.0, 1.0);
        let (ex, ey) = (dx - a1 * s, dy - a2 * s);
        soft_disc((ex * ex + ey * ey).sqrt(), a3, soft) * (0.35 + 0.65 * (1.0 - s))
    } else if p.shape == GLOW {
        let g = (1.0 - d / a2).clamp(0.0, 1.0);
        soft_disc(d, a1, soft).max(g * g * 0.6)
    } else if p.shape == STAR {
        let (lx, ly) = (dx * a3 + dy * a4, -dx * a4 + dy * a3);
        let g = (1.0 - d / (a2 * 0.35)).clamp(0.0, 1.0);
        let mut k = soft_disc(d, a1, soft).max(g * g * 0.5);
        let (r1, r2) = ((1.0 - lx.abs() / a2).clamp(0.0, 1.0), (1.0 - ly.abs() / a2).clamp(0.0, 1.0));
        k = k.max(r1 * r1 * soft_disc(ly.abs(), a1 * 0.3, soft));
        k.max(r2 * r2 * soft_disc(lx.abs(), a1 * 0.3, soft))
    } else {
        let (lx, ly) = (dx * a3 + dy * a4, -dx * a4 + dy * a3);
        let q = (lx.abs() - a1).max(ly.abs() - a2);
        1.0 - smooth01((q / soft + 0.5).clamp(0.0, 1.0))
    }
}

/// A saturated color of hue `h` (0..1).
fn hue(h: f32) -> [f32; 3] {
    let f = |n: f32| {
        let k = (n + h * 6.0) % 6.0;
        1.0 - 0.6 * (k.min(4.0 - k).clamp(0.0, 1.0))
    };
    [f(5.0), f(3.0), f(1.0)]
}

const CONFETTI: [[f32; 3]; 6] = [[1.0, 0.25, 0.3], [1.0, 0.8, 0.15], [0.2, 0.55, 1.0], [0.25, 0.85, 0.45], [1.0, 0.45, 0.75], [1.0, 0.55, 0.15]];

/// The particles of the effect at the clip's local time, in a `w × h` frame, far ones first; and
/// whether they are light.
pub fn layout(p: &Params, ctx: &FxContext, w: u32, h: u32) -> (Vec<Dot>, bool) {
    let t = ctx.time;
    let kind = Kind::ALL[p.choice("kind").min(6) as usize];
    let look = kind.look();
    let amount = (p.float("amount", t) / 100.0).clamp(0.0, 1.0);
    let size = p.float("size", t).max(1.0) / 100.0;
    let speed = (p.float("speed", t) / 100.0).max(0.0) as f64;
    let wind = (p.float("wind", t) as f64).to_radians();
    let tint = p.color("color");
    let variety = (p.float("variety", t) / 100.0).clamp(0.0, 1.0);
    let depth = (p.float("depth", t) / 100.0).clamp(0.0, 1.0);
    let opacity = (p.float("opacity", t) / 100.0).clamp(0.0, 1.0) * tint[3].clamp(0.0, 1.0);
    let seed = p.float("seed", t).max(0.0) as u32;
    let secs = t.seconds();
    let hf = h as f32;
    // The particles live on a field a little larger than the frame, which they wrap around.
    let margin = ((look.size * size) as f64 * 2.0 + 0.08).min(0.6);
    let (area_w, area_h) = (w as f64 / h.max(1) as f64 + 2.0 * margin, 1.0 + 2.0 * margin);
    let (sin_w, cos_w) = wind.sin_cos();
    let mut dots = Vec::new();
    for i in 0..look.max {
        let rnd = |salt: u32| unit(hash3(i, seed, salt + 16 * kind as u32));
        if rnd(0) >= amount {
            continue;
        }
        // Far (small, slow, faint) to near, by depth.
        let z = (i as f32 + 0.5) / look.max as f32;
        let near = 1.0 + depth * (0.3 + 0.7 * z - 1.0);
        let r = look.size * size * near * hf;
        let mut alpha = look.alpha * opacity * (1.0 + depth * (0.45 + 0.55 * z - 1.0));
        let base = [look.color[0] * tint[0], look.color[1] * tint[1], look.color[2] * tint[2]];
        let mut color = if variety > 0.0 {
            let c = hue(rnd(9));
            [base[0] + (c[0] * tint[0] - base[0]) * variety, base[1] + (c[1] * tint[1] - base[1]) * variety, base[2] + (c[2] * tint[2] - base[2]) * variety]
        } else {
            base
        };
        let (sx, sy) = (rnd(1) as f64 * area_w, rnd(2) as f64 * area_h);
        let v = look.speed as f64 * speed * near as f64;
        let at = |x: f64, y: f64| (((x.rem_euclid(area_w) - margin) * h as f64) as f32, ((y.rem_euclid(area_h) - margin) * h as f64) as f32);
        let soft = 0.75f32;
        let dot = match kind {
            Kind::Snow | Kind::Rain | Kind::Confetti => {
                let travel = v * secs;
                let sway = match kind {
                    Kind::Snow => 0.012 * (TAU * (secs * (0.25 + 0.3 * rnd(3) as f64) + rnd(4) as f64)).sin(),
                    Kind::Confetti => 0.025 * (TAU * (secs * (0.5 + 0.4 * rnd(3) as f64) + rnd(4) as f64)).sin(),
                    _ => 0.0,
                } * near as f64;
                let (x, y) = at(sx + travel * sin_w + sway, sy + travel * cos_w);
                match kind {
                    Kind::Snow => {
                        let soft = (r * 0.8).max(soft);
                        Dot { x, y, a: [r, 0.0, 0.0, 0.0], color, alpha, shape: DISC, soft, reach: r + soft }
                    }
                    Kind::Rain => {
                        let len = 0.045 * size * near * hf;
                        let (tx, ty) = (-(sin_w as f32) * len, -(cos_w as f32) * len);
                        let half = r.max(0.5);
                        Dot { x, y, a: [tx, ty, half, 0.0], color, alpha, shape: STREAK, soft, reach: tx.abs().max(ty.abs()) + half + soft }
                    }
                    _ => {
                        let spin = TAU * (rnd(5) as f64 + secs * (0.3 + 0.5 * rnd(6) as f64) * if rnd(10) < 0.5 { 1.0 } else { -1.0 });
                        let flip = (TAU * (secs * (0.8 + rnd(7) as f64) + rnd(8) as f64)).cos() as f32;
                        let (a, b) = (r, r * 0.6 * flip.abs().max(0.15));
                        let c = CONFETTI[(rnd(9) * 6.0).min(5.0) as usize];
                        color = [c[0] * tint[0], c[1] * tint[1], c[2] * tint[2]];
                        let (s, c) = (spin.sin() as f32, spin.cos() as f32);
                        Dot { x, y, a: [a, b, c, s], color, alpha, shape: RECT, soft, reach: (a * a + b * b).sqrt() + soft }
                    }
                }
            }
            Kind::Dust | Kind::Bokeh | Kind::Fireflies => {
                // A slow drift in a direction of its own (turned by the wind), wandering a little.
                let angle = TAU * rnd(3) as f64 + wind;
                let wander = 0.03 * near as f64;
                let k = i as f32 * 3.1 + seed as f32;
                let wx = wander * value_noise((secs * 0.25) as f32 + k, 11) as f64;
                let wy = wander * value_noise((secs * 0.25) as f32 + k, 23) as f64;
                let (x, y) = at(sx + v * angle.cos() * secs + wx, sy + v * angle.sin() * secs + wy);
                match kind {
                    Kind::Dust => {
                        alpha *= 0.65 + 0.35 * value_noise((secs * 2.0) as f32 + k, 37);
                        let soft = r.max(soft);
                        Dot { x, y, a: [r, 0.0, 0.0, 0.0], color, alpha, shape: DISC, soft, reach: r + soft }
                    }
                    Kind::Bokeh => {
                        let soft = (r * 0.08).max(1.0);
                        Dot { x, y, a: [r, 0.0, 0.0, 0.0], color, alpha, shape: BOKEH, soft, reach: r + soft }
                    }
                    _ => {
                        let blink = 0.5 + 0.5 * (TAU * (secs * (0.3 + 0.4 * rnd(5) as f64) + rnd(6) as f64)).sin() as f32;
                        alpha *= blink * blink;
                        let halo = r * 7.0;
                        Dot { x, y, a: [r, halo, 0.0, 0.0], color, alpha, shape: GLOW, soft, reach: (r + soft).max(halo) }
                    }
                }
            }
            Kind::Sparkles => {
                // Each one twinkles once per cycle, somewhere new every time.
                let f = (0.6 + 0.8 * rnd(3) as f64) * speed;
                let phase = secs * f + rnd(4) as f64;
                let cycle = phase.floor();
                let (n, frac) = (cycle as i64 as u32, (phase - cycle) as f32);
                let spot = |salt: u32| unit(hash3(i, seed ^ n.wrapping_mul(0x9E37_79B9), salt)) as f64;
                let (x, y) = at(spot(31) * area_w, spot(32) * area_h);
                let k = (std::f32::consts::PI * frac).sin().powi(3);
                alpha *= k;
                let turn = spot(33) as f32 * std::f32::consts::FRAC_PI_4;
                let ray = r * 9.0 * (0.6 + 0.4 * k);
                Dot { x, y, a: [r, ray, turn.cos(), turn.sin()], color, alpha, shape: STAR, soft, reach: ray.max(r + soft) }
            }
        };
        if dot.alpha > 1e-3 {
            dots.push(dot);
        }
    }
    (dots, look.glow)
}

/// The layer `l` (premultiplied) over or screened onto the picture `s` (`fx_particles`).
fn combine(s: Rgba, l: [f32; 4], glow: bool) -> Rgba {
    let l = Rgba { r: l[0], g: l[1], b: l[2], a: l[3] };
    if glow {
        Rgba { r: s.r + l.r - s.r * l.r, g: s.g + l.g - s.g * l.g, b: s.b + l.b - s.b * l.b, a: s.a + l.a - s.a * l.a }
    } else {
        l + s.scale(1.0 - l.a)
    }
}

/// The particles laid, one after the other, into a layer over `src` (or screened onto it).
pub fn draw(src: &Frame, dots: &[Dot], glow: bool) -> Frame {
    let (w, h) = src.size();
    let mut layer = vec![[0f32; 4]; w as usize * h as usize];
    for d in dots {
        let span = |c: f32, n: u32| (((c - d.reach - 0.5).ceil().max(0.0)) as i64, ((c + d.reach - 0.5).floor()).min(n as f32 - 1.0) as i64);
        let ((x0, x1), (y0, y1)) = (span(d.x, w), span(d.y, h));
        for y in y0.max(0)..=y1 {
            for x in x0.max(0)..=x1 {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                if (px - d.x).abs() > d.reach || (py - d.y).abs() > d.reach {
                    continue;
                }
                let k = cover(d, px, py) * d.alpha;
                if k <= 0.0 {
                    continue;
                }
                let l = &mut layer[y as usize * w as usize + x as usize];
                *l = [d.color[0] * k + l[0] * (1.0 - k), d.color[1] * k + l[1] * (1.0 - k), d.color[2] * k + l[2] * (1.0 - k), k + l[3] * (1.0 - k)];
            }
        }
    }
    par_frame(w, h, |x, y| combine(src.get(x, y), layer[y as usize * w as usize + x as usize], glow))
}

impl VideoFx for Particles {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn framed(&self) -> bool {
        true
    }
    fn overlay(&self) -> bool {
        true
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        let (dots, glow) = layout(p, ctx, frame.width(), frame.height());
        if !dots.is_empty() {
            *frame = draw(frame, &dots, glow);
        }
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<FxKernel> {
        let (dots, glow) = layout(p, ctx, w, h);
        if dots.is_empty() {
            return Some(FxKernel::Identity);
        }
        let table = dots.iter().flat_map(|d| d.table()).collect();
        Some(FxKernel::Map { entry: "fx_particles", params: vec![dots.len() as f32, if glow { 1.0 } else { 0.0 }], table })
    }
}

// ---------------------------------------------------------------------------------------------
// Light leaks

plugin!(LightLeak, "rveg.fx_light_leak", n_("Light leak"), LIGHT, [
    ParamSpec::choice("style", n_("Style"), &[n_("Warm"), n_("Golden"), n_("Rose"), n_("Cool"), n_("Rainbow"), n_("Film burn")], 0),
    ParamSpec::float("intensity", n_("Intensity"), "%", 0.0, 200.0, 70.0),
    ParamSpec::float("size", n_("Size"), "%", 20.0, 300.0, 100.0),
    ParamSpec::float("speed", n_("Speed"), "%", 0.0, 400.0, 100.0),
    ParamSpec::choice("side", n_("Side"), &[n_("Left"), n_("Right"), n_("Top"), n_("Bottom"), n_("All around")], 0),
    ParamSpec::count("seed", n_("Seed"), 0.0, 999.0, 1.0),
]);

/// Values of a light leak at an instant (`fx_light_leak` reads them as its K block): four lights
/// (center x, y and radius in pixels, color times strength), the side (0 left, 1 right, 2 top,
/// 3 bottom, 4 all around), the reach of the wash from it (pixels) and its color, then the film
/// burn: on (1), its drift, its salt and the noise's cells per pixel.
pub const LEAK_LEN: usize = 33;

const PALETTES: [[[f32; 3]; 3]; 6] = [
    [[1.0, 0.55, 0.2], [1.0, 0.3, 0.12], [1.0, 0.75, 0.4]],
    [[1.0, 0.78, 0.35], [1.0, 0.6, 0.18], [1.0, 0.9, 0.6]],
    [[1.0, 0.4, 0.55], [0.95, 0.3, 0.8], [1.0, 0.65, 0.5]],
    [[0.35, 0.6, 1.0], [0.55, 0.35, 1.0], [0.4, 0.9, 1.0]],
    [[1.0, 1.0, 1.0]; 3],
    [[1.0, 0.45, 0.1], [1.0, 0.2, 0.05], [1.0, 0.85, 0.5]],
];

/// The light leak's values at the clip's local time, in a `w × h` frame.
pub fn leak(p: &Params, ctx: &FxContext, w: u32, h: u32) -> [f32; LEAK_LEN] {
    let t = ctx.time;
    let style = p.choice("style").min(5) as usize;
    let side = p.choice("side").min(4);
    let intensity = p.float("intensity", t).max(0.0) / 100.0 * if style == 5 { 1.3 } else { 1.0 };
    let size = p.float("size", t).max(1.0) / 100.0;
    let tt = (ctx.time.seconds() * (p.float("speed", t).max(0.0) / 100.0) as f64) as f32;
    let seed = p.float("seed", t).max(0.0) as u32;
    let (wf, hf) = (w as f32, h as f32);
    let mut out = [0f32; LEAK_LEN];
    let noise = |x: f32, salt: u32| value_noise(x, seed.wrapping_mul(7).wrapping_add(salt));
    for k in 0..4u32 {
        let rnd = |salt: u32| unit(hash3(k, seed, salt + 300));
        let kf = k as f32;
        let along = rnd(1) + 0.18 * noise(tt * 0.11 + kf * 5.7, k);
        let inward = (0.08 + 0.18 * rnd(2) + 0.08 * noise(tt * 0.17 + kf * 3.3, k + 20)) * hf;
        let side = if side == 4 { k } else { side };
        let (cx, cy) = match side {
            0 => (inward, along * hf),
            1 => (wf - inward, along * hf),
            2 => (along * wf, inward),
            _ => (along * wf, hf - inward),
        };
        let radius = (0.22 + 0.2 * rnd(3)) * size * hf;
        let strength = intensity * (0.45 + 0.55 * (0.5 + 0.5 * noise(tt * 0.3 + kf * 9.1, k + 40)));
        let c = if style == 4 { hue((rnd(4) + tt * 0.05 + kf * 0.25).rem_euclid(1.0)) } else { PALETTES[style][k as usize % 3] };
        out[6 * k as usize..6 * k as usize + 6].copy_from_slice(&[cx, cy, radius, c[0] * strength, c[1] * strength, c[2] * strength]);
    }
    let wash = 0.35 * intensity * (0.7 + 0.3 * noise(tt * 0.2, 60));
    let c = if style == 4 { hue((tt * 0.05).rem_euclid(1.0)) } else { PALETTES[style][0] };
    out[24..29].copy_from_slice(&[side as f32, 0.25 * size * hf, c[0] * wash, c[1] * wash, c[2] * wash]);
    if style == 5 {
        out[29..33].copy_from_slice(&[1.0, tt * 0.6, (seed % 1000) as f32, 3.0 / hf.max(1.0)]);
    }
    out
}

/// The light of the leak `v` at the pixel center (`x`, `y`) of a `w × h` frame (`leak_light`).
pub fn leak_light(v: &[f32; LEAK_LEN], x: f32, y: f32, w: f32, h: f32) -> [f32; 3] {
    let mut l = [0f32; 3];
    for k in 0..4 {
        let o = 6 * k;
        let (dx, dy, r) = (x - v[o], y - v[o + 1], v[o + 2]);
        let g = (-(dx * dx + dy * dy) / (r * r)).exp();
        for c in 0..3 {
            l[c] += v[o + 3 + c] * g;
        }
    }
    let dist = match v[24] as u32 {
        0 => x,
        1 => w - x,
        2 => y,
        3 => h - y,
        _ => x.min(w - x).min(y.min(h - y)),
    };
    let wash = (-dist / v[25]).exp();
    for c in 0..3 {
        l[c] += v[26 + c] * wash;
    }
    if v[29] > 0.5 {
        let n = value_noise_2d(x * v[32] + v[30], y * v[32] + 3.0, v[31] as u32);
        let k = 0.3 + 1.4 * n * n;
        l = l.map(|c| c * k);
    }
    l.map(|c| c.clamp(0.0, 1.0))
}

/// The leak `v` screened onto the picture.
pub fn leak_over(src: &Frame, v: &[f32; LEAK_LEN]) -> Frame {
    let (w, h) = src.size();
    par_frame(w, h, |x, y| {
        let l = leak_light(v, x as f32 + 0.5, y as f32 + 0.5, w as f32, h as f32);
        combine(src.get(x, y), [l[0], l[1], l[2], l[0].max(l[1]).max(l[2])], true)
    })
}

impl VideoFx for LightLeak {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn framed(&self) -> bool {
        true
    }
    fn overlay(&self) -> bool {
        true
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        *frame = leak_over(frame, &leak(p, ctx, frame.width(), frame.height()));
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<FxKernel> {
        Some(FxKernel::Map { entry: "fx_light_leak", params: leak(p, ctx, w, h).to_vec(), table: vec![] })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_core::params::values;
    use rveg_core::{ParamValue, ParamValues, Time};

    fn params(fx: &dyn VideoFx, v: &ParamValues) -> Params<'static> {
        Params::new(fx.info().params, Box::leak(Box::new(v.clone())))
    }

    fn at(t: f64) -> FxContext {
        FxContext::at(Time::from_seconds(t))
    }

    fn brightness(f: &Frame) -> f32 {
        f.pixels().iter().map(|p| p.r + p.g + p.b).sum::<f32>() / f.pixels().len() as f32
    }

    /// Every kind draws something, the same at every render and different a moment later; none
    /// at zero amount; light never darkens the picture.
    #[test]
    fn every_kind_of_particle_draws_and_moves() {
        let gray = Frame::filled(160, 90, Rgba::rgb(0.3, 0.3, 0.3));
        for kind in 0..7u32 {
            let v = values([("kind", ParamValue::Choice(kind)), ("amount", 100.0.into())]);
            let p = params(&Particles, &v);
            let render = |t: f64| {
                let mut f = gray.clone();
                Particles.apply(&mut f, &p, &at(t));
                f
            };
            let (a, b) = (render(1.0), render(1.0));
            assert_eq!(a, b, "kind {kind}: the same at every render");
            assert_ne!(a, gray, "kind {kind} draws");
            assert_ne!(render(1.4), a, "kind {kind} moves");
            if layout(&p, &at(1.0), 160, 90).1 {
                assert!(a.pixels().iter().zip(gray.pixels()).all(|(x, y)| x.r >= y.r - 1e-6), "kind {kind}: light only adds");
            }
        }
        let none = values([("amount", 0.0.into())]);
        let mut f = gray.clone();
        Particles.apply(&mut f, &params(&Particles, &none), &at(1.0));
        assert_eq!(f, gray);
    }

    /// Snow falls, the wind blows it sideways, and the layout does not depend on the resolution.
    #[test]
    fn snow_falls_with_the_wind_and_keeps_its_place_at_any_size() {
        let still = values([("amount", 100.0.into()), ("depth", 0.0.into())]);
        let p = params(&Particles, &still);
        let (a, _) = layout(&p, &at(1.0), 320, 180);
        let (b, _) = layout(&p, &at(1.1), 320, 180);
        let fell = a.iter().zip(&b).filter(|(a, b)| b.y > a.y && b.y - a.y < 10.0).count();
        assert!(fell > a.len() * 9 / 10, "{fell} of {} fell", a.len());
        let (half, _) = layout(&p, &at(1.0), 160, 90);
        assert!(a.iter().zip(&half).all(|(a, h)| (a.x - 2.0 * h.x).abs() < 1e-3 && (a.y - 2.0 * h.y).abs() < 1e-3 && (a.a[0] - 2.0 * h.a[0]).abs() < 1e-3));
        let windy = values([("amount", 100.0.into()), ("depth", 0.0.into()), ("wind", 45.0.into()), ("speed", 300.0.into())]);
        let p = params(&Particles, &windy);
        let (a, _) = layout(&p, &at(1.0), 320, 180);
        let (b, _) = layout(&p, &at(1.05), 320, 180);
        let right = a.iter().zip(&b).filter(|(a, b)| b.x > a.x + 1.0 && b.x - a.x < 20.0).count();
        assert!(right > a.len() * 8 / 10, "{right} of {} blown to the right", a.len());
    }

    /// The leak lights its side of the frame, never darkens, and drifts with time.
    #[test]
    fn a_light_leak_lights_its_side_and_drifts() {
        let dark = Frame::filled(160, 90, Rgba::rgb(0.1, 0.1, 0.12));
        for (side, lit) in [(0u32, (5, 45)), (1, (155, 45)), (2, (80, 4)), (3, (80, 86))] {
            let v = values([("side", ParamValue::Choice(side))]);
            let mut f = dark.clone();
            LightLeak.apply(&mut f, &params(&LightLeak, &v), &at(2.0));
            let far = (160 - lit.0, 90 - lit.1);
            assert!(f.get(lit.0, lit.1).r > f.get(far.0, far.1).r + 0.1, "side {side}");
            assert!(f.pixels().iter().all(|p| p.r >= 0.1 - 1e-6 && (p.a - 1.0).abs() < 1e-6));
        }
        for style in 0..6u32 {
            let v = values([("style", ParamValue::Choice(style)), ("side", ParamValue::Choice(4))]);
            let p = params(&LightLeak, &v);
            let render = |t: f64| {
                let mut f = dark.clone();
                LightLeak.apply(&mut f, &p, &at(t));
                f
            };
            let a = render(1.0);
            assert!(brightness(&a) > brightness(&dark) + 0.05, "style {style}");
            assert_ne!(render(3.0), a, "style {style} drifts");
        }
    }
}
