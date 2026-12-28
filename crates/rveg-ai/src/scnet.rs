//! SCNet (W. Tong and others; code and weights under the MIT license), as this editor runs it: the voice,
//! the drums, the bass and the rest of a song.
//!
//! The graph is written from the published network, and its weights are read from the file its author
//! publishes. It hears eleven seconds at once, as the strengths of 2049 frequencies on both sides, and answers
//! those of each part. What goes from the sound to these frequencies and back is in [`crate::apart`].

use crate::draft::Draft;
use crate::onnx::{Graph, Node, Setting};
use crate::tensor::Kind;
use crate::weights::Weights;

/// Instants it hears at once.
pub(crate) const FRAMES: usize = 476;
/// Frequencies of an instant.
pub(crate) const TONES: usize = 2049;
/// What it tells apart, in the order it gives them.
pub(crate) const PARTS: [&str; 4] = ["drums", "bass", "others", "voice"];

/// Numbers for each place, at each depth: at first both sides of the sound, real and imaginary.
const WIDE: [usize; 4] = [4, 32, 64, 128];
/// The low, middle and high frequencies: how many are heard together, by how many.
const BANDS: [(usize, usize); 3] = [(1, 3), (4, 4), (16, 16)];
const LEAST: f32 = 1e-5;

/// A band at some depth: where it starts, how many frequencies it has, what is added around them, and how
/// many are left once they are heard together.
struct Band {
    size: usize,
    around: [usize; 2],
    left: usize,
}

fn bands(tones: usize) -> [Band; 3] {
    let up_to = |share: f64| (tones as f64 * share).ceil() as usize;
    let ends = [0, up_to(0.175), up_to(0.175 + 0.392), tones];
    std::array::from_fn(|k| {
        let (size, (by, kernel)) = (ends[k + 1] - ends[k], BANDS[k]);
        let more = if by == 1 { kernel - 1 } else { (by - size % by) % by };
        Band { size, around: [more / 2, more - more / 2], left: (size + more - kernel) / by + 1 }
    })
}

impl Draft<'_> {
    fn pair(&mut self, name: &str, shape: &[usize], to: usize) -> Result<[String; 2], String> {
        Ok([self.learned(&format!("{name}.weight"), shape)?, self.learned(&format!("{name}.bias"), &[to])?])
    }

    /// x · Φ(x)
    fn eased(&mut self, x: &str) -> String {
        let y = self.times(x, std::f32::consts::FRAC_1_SQRT_2);
        let y = self.op("Erf", &[&y], &[]);
        self.numbers("one", &[1], &[1.0]);
        let y = self.both("Add", &y, "one");
        let y = self.both("Mul", x, &y);
        self.times(&y, 0.5)
    }

    /// What happens in time at each frequency, on its own: (frequencies, numbers, instants).
    fn in_time(&mut self, x: &str, name: &str, tones: usize, wide: usize, depth: usize) -> Result<String, String> {
        let few = wide / 4;
        let (shape, small) = ([tones as i64, wide as i64, FRAMES as i64], [tones as i64, few as i64, FRAMES as i64]);
        let mut x = x.to_owned();
        for n in 0..depth {
            let name = format!("{name}.layers.{n}");
            let y = self.level(&x, &format!("{name}.0"), &shape, LEAST)?;
            let [w, b] = self.pair(&format!("{name}.1"), &[2 * few, wide, 3], 2 * few)?;
            let y = self.convolved(&y, [&w, &b], &[3], &[1], &[1, 1], 1);
            let y = self.gated(&y, 1, few as i64);
            let [w, b] = self.pair(&format!("{name}.3"), &[few, 1, 3], few)?;
            let y = self.convolved(&y, [&w, &b], &[3], &[1], &[1, 1], few as i64);
            let y = self.level(&y, &format!("{name}.4"), &small, LEAST)?;
            let gate = self.op("Sigmoid", &[&y], &[]);
            let y = self.both("Mul", &y, &gate);
            let [w, b] = self.pair(&format!("{name}.6"), &[wide, few, 1], wide)?;
            let y = self.convolved(&y, [&w, &b], &[1], &[1], &[0, 0], 1);
            x = self.both("Add", &x, &y);
        }
        Ok(x)
    }

    /// Fewer frequencies, more numbers for each: what goes on, and what is kept for the way back.
    fn deeper(&mut self, x: &str, k: usize, tones: usize) -> Result<[String; 2], String> {
        let (from, to) = (WIDE[k], WIDE[k + 1]);
        let bands = bands(tones);
        let parts = self.cut(x, 2, &bands.each_ref().map(|b| b.size as i64));
        let mut heard = Vec::new();
        for (n, (band, part)) in bands.iter().zip(&parts).enumerate() {
            let (by, kernel) = BANDS[n];
            let [w, b] = self.pair(&format!("encoder.{k}.SDlayer.convs.{n}"), &[to, from, kernel, 1], to)?;
            let [before, after] = band.around.map(|n| n as i64);
            let y = self.convolved(part, [&w, &b], &[kernel as i64, 1], &[by as i64, 1], &[before, 0, after, 0], 1);
            let y = self.turned(&y, &[2, 1, 3, 0]);
            let y = self.shaped(&y, &[band.left as i64, to as i64, FRAMES as i64]);
            let y = self.in_time(&y, &format!("encoder.{k}.conv_modules.{n}"), band.left, to, 3 - n)?;
            let y = self.eased(&y);
            let y = self.shaped(&y, &[band.left as i64, to as i64, FRAMES as i64, 1]);
            heard.push(self.turned(&y, &[3, 1, 0, 2]));
        }
        let all = self.joined(2, &[&heard[0], &heard[1], &heard[2]]);
        let [w, b] = self.pair(&format!("encoder.{k}.globalconv"), &[to, to, 3, 3], to)?;
        let next = self.convolved(&all, [&w, &b], &[3, 3], &[1, 1], &[1, 1, 1, 1], 1);
        Ok([next, all])
    }

    /// The way back: `x` with what was kept at this depth, over all the frequencies it had.
    fn shallower(&mut self, x: &str, kept: &str, k: usize, tones: usize) -> Result<String, String> {
        let (from, to) = (WIDE[k + 1], if k == 0 { WIDE[0] * PARTS.len() } else { WIDE[k] });
        let name = format!("decoder.{}", 2 - k);
        let x = self.both("Add", x, kept);
        // The network hears this twice, side by side: once through the sum of both tables.
        let twice = self.weights.get(&format!("{name}.0.conv.weight"), &[2 * from, 2, from * 9])?.floats();
        let once: Vec<f32> = twice.chunks_exact(2 * from * 9).flat_map(|t| (0..from * 9).map(|i| t[i] + t[i + from * 9])).collect();
        let (w, b) = (format!("{name} once"), self.learned(&format!("{name}.0.conv.bias"), &[2 * from])?);
        self.numbers(&w, &[2 * from, from, 3, 3], &once);
        let x = self.convolved(&x, [&w, &b], &[3, 3], &[1, 1], &[1, 1, 1, 1], 1);
        let x = self.gated(&x, 1, from as i64);
        let bands = bands(tones);
        let parts = self.cut(&x, 2, &bands.each_ref().map(|b| b.left as i64));
        let mut all = Vec::new();
        for (n, (band, part)) in bands.iter().zip(&parts).enumerate() {
            let (by, kernel) = BANDS[n];
            let [w, b] = self.pair(&format!("{name}.1.convtrs.{n}"), &[from, to, kernel, 1], to)?;
            let y = self.op("ConvTranspose", &[part, &w, &b], &[("kernel_shape", Setting::Ints(&[kernel as i64, 1])), ("strides", Setting::Ints(&[by as i64, 1]))]);
            // What was added around them is taken away.
            let wide = (band.left - 1) * by + kernel;
            let before = (wide - band.size) / 2;
            let sizes = [before, band.size, wide - band.size - before].map(|n| n as i64);
            all.push(if wide == band.size { y } else { self.within(&y, sizes) });
        }
        Ok(self.joined(2, &[&all[0], &all[1], &all[2]]))
    }

    /// The middle of `x`, along the frequencies.
    fn within(&mut self, x: &str, [before, size, _]: [i64; 3]) -> String {
        let [from, to, along] = [("from", before), ("to", before + size), ("along", 2)].map(|(what, n)| {
            let name = format!("{what} {n}");
            if !self.g.weights.iter().any(|w| w.0 == name) {
                self.g.weights.push((name.clone(), crate::Tensor::i64(&[1], &[n])));
            }
            name
        });
        self.op("Slice", &[x, &from, &to, &along], &[])
    }

    /// Across the frequencies of each instant, then across the instants of each frequency, both ways.
    fn across(&mut self, x: &str, name: &str, wide: usize, tones: usize, frames: usize) -> Result<String, String> {
        let shape = [1, wide as i64, tones as i64, frames as i64];
        let mut x = x.to_owned();
        for (n, (order, long, others, back)) in [([2, 3, 1, 0], tones, frames, [3, 2, 0, 1]), ([3, 2, 1, 0], frames, tones, [3, 2, 1, 0])].into_iter().enumerate() {
            let y = self.level(&x, &format!("{name}.norm_layers.{n}"), &shape, LEAST)?;
            let y = self.turned(&y, &order);
            let y = self.shaped(&y, &[long as i64, others as i64, wide as i64]);
            let y = self.remembered(&y, &format!("{name}.lstm_layers.{n}"), wide, wide, false)?;
            let y = self.crossed(&y, &format!("{name}.linear_layers.{n}"), 2 * wide, wide, true)?;
            let y = self.shaped(&y, &[long as i64, others as i64, wide as i64, 1]);
            let y = self.turned(&y, &back);
            x = self.both("Add", &x, &y);
        }
        Ok(x)
    }
}

/// The transform of [`FRAMES`] instants into waves, real then imaginary, and the way back.
fn waves() -> [Vec<f32>; 2] {
    let (n, half) = (FRAMES, FRAMES / 2 + 1);
    let scale = 1.0 / (n as f64).sqrt();
    let wave = |t: usize, k: usize| (std::f64::consts::TAU * (t * k % n) as f64 / n as f64).sin_cos();
    let mut there = vec![0.0; n * 2 * half];
    let mut back = there.clone();
    for t in 0..n {
        for k in 0..half {
            let (s, c) = wave(t, k);
            // Those in between stand for two each.
            let twice = if k == 0 || k == n / 2 { 1.0 } else { 2.0 };
            there[t * 2 * half + k] = (c * scale) as f32;
            there[t * 2 * half + half + k] = (-s * scale) as f32;
            back[k * n + t] = (c * scale * twice) as f32;
            back[(half + k) * n + t] = if twice == 1.0 { 0.0 } else { (-s * scale * twice) as f32 };
        }
    }
    [there, back]
}

/// The graph. Given: `sound`, both sides of it, real then imaginary for each, brought to a mean of 0 and a deviation
/// of 1. It gives each of [`PARTS`] in the same way.
pub(crate) fn graph(weights: &Weights) -> Result<Graph, String> {
    let given = [("sound", Kind::F32, &[1, WIDE[0] as i64, TONES as i64, FRAMES as i64][..])];
    let mut d = Draft::new(weights, false, &given, &PARTS);
    let mut tones = vec![TONES];
    let mut kept = Vec::new();
    let mut x = "sound".to_owned();
    for k in 0..3 {
        let [next, all] = d.deeper(&x, k, tones[k])?;
        x = next;
        kept.push(all);
        tones.push(bands(tones[k]).iter().map(|b| b.left).sum());
    }
    let (few, wide) = (tones[3], WIDE[3]);
    let half = FRAMES / 2 + 1;
    let [there, back] = waves();
    d.table("waves", &[FRAMES, 2 * half], &there);
    d.table("instants", &[2 * half, FRAMES], &back);
    for n in 0..6 {
        let name = format!("separation_net.dp_modules.{n}");
        if n % 2 == 0 {
            x = d.across(&x, &name, wide, few, FRAMES)?;
            x = d.both("MatMul", &x, "waves");
            let parts = d.cut(&x, 3, &[half as i64; 2]);
            x = d.joined(1, &[&parts[0], &parts[1]]);
        } else {
            x = d.across(&x, &name, 2 * wide, few, half)?;
            let parts = d.cut(&x, 1, &[wide as i64; 2]);
            x = d.joined(3, &[&parts[0], &parts[1]]);
            x = d.both("MatMul", &x, "instants");
        }
    }
    for k in (0..3).rev() {
        x = d.shallower(&x, &kept[k], k, tones[k])?;
    }
    let parts = d.cut(&x, 1, &[WIDE[0] as i64; PARTS.len()]);
    for (name, part) in PARTS.iter().zip(&parts) {
        d.g.add(Node { op: "Cast", inputs: &[part], outputs: &[name], settings: &[("to", Setting::Int(10))] });
    }
    d.g.tidy()?;
    Ok(d.g)
}
