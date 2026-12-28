//! DBS-TIGER (B. Zhang, K. Li and X. Hu; code and weights under the Apache 2.0 license), as this editor runs it:
//! the voice, the music and the sound effects of a video.
//!
//! It hears six seconds at once, one side at a time, as the strengths of 1025 frequencies. It first says where
//! to cut them into 128 bands, narrow where much happens ([`split`]); each band is then one thing, whose life the
//! network follows in time and among the others ([`graph`]). What depends on the cuts is made by the editor, in
//! [`crate::apart`]: both graphs always have the same shape.
//!
//! They are written from the published network, and their weights are read from the file its authors publish.

use crate::draft::Draft;
use crate::onnx::{Graph, Node, Setting};
use crate::tensor::Kind;
use crate::weights::Weights;

/// Instants it hears at once.
pub(crate) const FRAMES: usize = 517;
/// Frequencies of an instant.
pub(crate) const TONES: usize = 1025;
/// Where each region of them starts; each has [`EACH`] bands.
pub(crate) const REGIONS: [usize; 5] = [0, 40, 80, 352, TONES];
pub(crate) const EACH: usize = 32;
/// What it tells apart, in the order it gives them.
pub(crate) const PARTS: [&str; 3] = ["music", "effects", "voice"];

const BANDS: usize = EACH * (REGIONS.len() - 1);
/// Numbers for each band and instant, and inside what follows them.
const WIDE: usize = 132;
const DEEP: usize = 256;
/// How many times they are gone through, how many scales are looked at, and how many ways to look at the others.
const TURNS: usize = 8;
const SCALES: usize = 5;
const HEADS: usize = 4;
const LEAST: f32 = 1e-8;

fn sizes() -> [i64; 4] {
    std::array::from_fn(|r| (REGIONS[r + 1] - REGIONS[r]) as i64)
}

impl Draft<'_> {
    /// A number of the graph for each frequency, from one for each region.
    fn by_region(&mut self, name: &str, of: impl Fn(&Weights, usize) -> Result<f32, String>) -> Result<String, String> {
        let mut all = Vec::with_capacity(TONES);
        for r in 0..4 {
            all.resize(REGIONS[r + 1], of(self.weights, r)?);
        }
        self.numbers(name, &[TONES], &all);
        Ok(name.to_owned())
    }

    /// Lengths 1.
    fn unit(&mut self, x: &str) -> String {
        self.op("LpNormalization", &[x], &[("axis", Setting::Int(-1)), ("p", Setting::Int(2))])
    }

    fn slope(&mut self, x: &str, name: &str) -> Result<String, String> {
        let slope = self.learned(&format!("{name}.weight"), &[1])?;
        Ok(self.both("PRelu", x, &slope))
    }

    /// Of `x` (others, numbers, places): a convolution by places, for each number on its own when it is `alone`, then a
    /// levelling.
    fn seen(&mut self, x: &str, name: &str, [from, to]: [usize; 2], [kernel, stride]: [i64; 2], shape: [usize; 2], moved: bool) -> Result<String, String> {
        let alone = from == to && from == DEEP && !name.contains("fc");
        let sides = [shape[0] as i64, to as i64, shape[1] as i64];
        let x = if alone && kernel == 1 {
            // For each number, a scale.
            let w = self.learned(&format!("{name}.conv.weight"), &[1, to, 1])?;
            self.both("Mul", x, &w)
        } else {
            let w = self.learned(&format!("{name}.conv.weight"), &[to, if alone { 1 } else { from }, kernel as usize])?;
            let b = if moved { self.learned(&format!("{name}.conv.bias"), &[to])? } else { String::new() };
            self.convolved(x, [&w, &b], &[kernel], &[stride], &[kernel / 2, kernel / 2], if alone { to as i64 } else { 1 })
        };
        self.level(&x, &format!("{name}.norm"), &sides, LEAST)
    }

    /// `near` let through as `far` says, with what `far` adds. `sides`: how many others, places near and far.
    fn told(&mut self, near: &str, far: &str, name: &str, kernel: i64, [others, long, short]: [usize; 3]) -> Result<String, String> {
        let same = [DEEP, DEEP];
        let gate = self.seen(far, &format!("{name}.global_act"), same, [kernel, 1], [others, short], false)?;
        let gate = self.op("Sigmoid", &[&gate], &[]);
        let more = self.seen(far, &format!("{name}.global_embedding"), same, [kernel, 1], [others, short], false)?;
        let near = self.seen(near, &format!("{name}.local_embedding"), same, [kernel, 1], [others, long], false)?;
        let [gate, more] = [gate, more].map(|x| {
            if long == short {
                return x;
            }
            // The nearest one, as PyTorch finds it, in 32 bits.
            let by = short as f32 / long as f32;
            let places: Vec<i64> = (0..long).map(|i| ((i as f32 * by).floor() as i64).min(short as i64 - 1)).collect();
            self.picked(&x, 2, &places)
        });
        let near = self.both("Mul", &near, &gate);
        Ok(self.both("Add", &near, &more))
    }

    /// `x` (others, numbers, places) looked at by places, near and far.
    fn scales(&mut self, x: &str, name: &str, others: usize, places: usize) -> Result<String, String> {
        let long: Vec<usize> = std::iter::successors(Some(places), |n| Some((n - 1) / 2 + 1)).take(SCALES).collect();
        let short = long[SCALES - 1];
        let y = self.seen(x, &format!("{name}.proj_1x1"), [WIDE, DEEP], [1, 1], [others, places], true)?;
        let mut y = self.slope(&y, &format!("{name}.proj_1x1.act"))?;
        let mut at = Vec::new();
        for (k, long) in long.iter().enumerate() {
            y = self.seen(&y, &format!("{name}.spp_dw.{k}"), [DEEP, DEEP], [5, if k == 0 { 1 } else { 2 }], [others, *long], true)?;
            at.push(y.clone());
        }
        // Each one as if from far, together.
        let mut far = at[SCALES - 1].clone();
        for (x, long) in at.iter().zip(&long).take(SCALES - 1) {
            let mut means = vec![0.0; long * short];
            for i in 0..short {
                let (from, to) = (i * long / short, ((i + 1) * long).div_ceil(short));
                (from..to).for_each(|k| means[k * short + i] = 1.0 / (to - from) as f32);
            }
            let table = format!("means {long} {short}");
            self.table(&table, &[*long, short], &means);
            let x = self.both("MatMul", x, &table);
            far = self.both("Add", &far, &x);
        }
        let mlp = format!("{name}.globalatt");
        let y = self.seen(&far, &format!("{mlp}.fc1"), [DEEP, DEEP], [1, 1], [others, short], false)?;
        let (w, b) = (self.learned(&format!("{mlp}.dwconv.weight"), &[DEEP, 1, 5])?, self.learned(&format!("{mlp}.dwconv.bias"), &[DEEP])?);
        let y = self.convolved(&y, [&w, &b], &[5], &[1], &[2, 2], DEEP as i64);
        let y = self.op("Relu", &[&y], &[]);
        let far = self.seen(&y, &format!("{mlp}.fc2"), [DEEP, DEEP], [1, 1], [others, short], false)?;
        for (k, x) in at.iter_mut().enumerate() {
            *x = self.told(x, &far, &format!("{name}.loc_glo_fus.{k}"), 1, [others, long[k], short])?;
        }
        let k = SCALES - 2;
        // The first time, from the scale below: so were the weights learned.
        let mut y = self.told(&at[k], &at[k - 1], &format!("{name}.last_layer.{k}"), 5, [others, long[k], long[k - 1]])?;
        for k in (0..k).rev() {
            y = self.told(&at[k], &y, &format!("{name}.last_layer.{k}"), 5, [others, long[k], long[k + 1]])?;
        }
        let (w, b) = (self.learned(&format!("{name}.res_conv.weight"), &[WIDE, DEEP, 1])?, self.learned(&format!("{name}.res_conv.bias"), &[WIDE])?);
        let y = self.convolved(&y, [&w, &b], &[1], &[1], &[0, 0], 1);
        Ok(self.both("Add", &y, x))
    }

    /// Each place of `x` (1, numbers, bands, instants) levelled over its numbers.
    fn placed(&mut self, x: &str, name: &str) -> Result<String, String> {
        let (w, b) = (self.learned(&format!("{name}.gamma"), &[WIDE])?, self.learned(&format!("{name}.beta"), &[WIDE])?);
        let x = self.turned(x, &[0, 2, 3, 1]);
        let x = self.op("LayerNormalization", &[&x, &w, &b], &[("axis", Setting::Int(-1)), ("epsilon", Setting::Real(1e-5))]);
        Ok(self.turned(&x, &[0, 3, 1, 2]))
    }

    /// Each place looks at all the others along a side: the bands, or the instants.
    fn attentive(&mut self, x: &str, name: &str, in_time: bool, frames: usize) -> Result<String, String> {
        let (along, others) = if in_time { (frames, BANDS) } else { (BANDS, frames) };
        let mut parts = Vec::new();
        for (what, each) in [("Queries", 4), ("Keys", 4), ("Values", WIDE / HEADS)] {
            let all = HEADS * each;
            let of = |rest: &str| (0..HEADS).map(|h| format!("{name}.{what}.{h}.{rest}")).collect::<Vec<_>>();
            let table = |rest: &str| format!("{name} {what} {rest}");
            let w = self.stacked(&table("weight"), &of("conv.weight"), &[all, WIDE, 1, 1])?;
            let b = self.stacked(&table("bias"), &of("conv.bias"), &[all])?;
            let y = self.convolved(x, [&w, &b], &[1, 1], &[1, 1], &[0, 0, 0, 0], 1);
            // Head by head: (heads, places, others, numbers).
            let y = self.shaped(&y, &[HEADS as i64, each as i64, BANDS as i64, frames as i64]);
            let slope = self.stacked(&table("slope"), &of("act.weight"), &[HEADS, 1, 1, 1])?;
            let y = self.both("PRelu", &y, &slope);
            let y = self.turned(&y, if in_time { &[0, 3, 2, 1] } else { &[0, 2, 3, 1] });
            let (one, nothing) = (format!("ones {each}"), format!("nothings {each}"));
            self.numbers(&one, &[each], &vec![1.0; each]);
            self.numbers(&nothing, &[each], &vec![0.0; each]);
            let y = self.op("LayerNormalization", &[&y, &one, &nothing], &[("axis", Setting::Int(-1)), ("epsilon", Setting::Real(1e-5))]);
            let w = self.stacked(&table("gamma"), &of("norm.gamma"), &[HEADS, 1, 1, each])?;
            let b = self.stacked(&table("beta"), &of("norm.beta"), &[HEADS, 1, 1, each])?;
            let y = self.both("Mul", &y, &w);
            let y = self.both("Add", &y, &b);
            parts.push(self.shaped(&y, &[HEADS as i64, along as i64, (others * each) as i64]));
        }
        // Before they are multiplied: halves do not go far enough for the sum.
        let asked = self.times(&parts[0], 1.0 / ((others * 4) as f32).sqrt());
        let keys = self.turned(&parts[1], &[0, 2, 1]);
        let y = self.both("MatMul", &asked, &keys);
        let y = self.op("Softmax", &[&y], &[("axis", Setting::Int(-1))]);
        let y = self.both("MatMul", &y, &parts[2]);
        let y = self.shaped(&y, &[HEADS as i64, along as i64, others as i64, (WIDE / HEADS) as i64]);
        let y = self.turned(&y, if in_time { &[0, 3, 2, 1] } else { &[0, 3, 1, 2] });
        let y = self.shaped(&y, &[1, WIDE as i64, BANDS as i64, frames as i64]);
        let name = format!("{name}.attn_concat_proj");
        let (w, b) = (self.learned(&format!("{name}.conv.weight"), &[WIDE, WIDE, 1, 1])?, self.learned(&format!("{name}.conv.bias"), &[WIDE])?);
        let y = self.convolved(&y, [&w, &b], &[1, 1], &[1, 1], &[0, 0, 0, 0], 1);
        let y = self.slope(&y, &format!("{name}.act"))?;
        let y = self.placed(&y, &format!("{name}.norm"))?;
        Ok(self.both("Add", &y, x))
    }

    /// Among the bands of each instant, or among the instants of each band.
    fn path(&mut self, x: &str, in_time: bool, frames: usize) -> Result<String, String> {
        let (name, order, others, places, back) = if in_time {
            ("separator.frame_path", [2, 1, 3, 0], BANDS, frames, [3, 1, 0, 2])
        } else {
            ("separator.freq_path", [3, 1, 2, 0], frames, BANDS, [3, 1, 2, 0])
        };
        let sides = [others as i64, WIDE as i64, places as i64];
        let y = self.turned(x, &order);
        let y = self.shaped(&y, &sides);
        let y = self.scales(&y, &format!("{name}.0"), others, places)?;
        let y = self.shaped(&y, &[sides[0], sides[1], sides[2], 1]);
        let y = self.turned(&y, &back);
        let y = self.attentive(&y, &format!("{name}.1"), in_time, frames)?;
        let y = self.placed(&y, &format!("{name}.2"))?;
        Ok(self.both("Add", &y, x))
    }

    /// What to keep of each frequency of a region, for each part, from the bands that hold them.
    fn kept_of(&mut self, x: &str, r: usize, frames: usize) -> Result<String, String> {
        let size = sizes()[r];
        let shape = [1, WIDE as i64, size, frames as i64];
        let x = self.both("MatMul", &format!("out {r}"), x);
        let name = format!("dechunkers.{r}.freq_refine_blocks.0");
        let w = self.learned(&format!("{name}.dw.weight"), &[WIDE, 1, 3, 1])?;
        let y = self.convolved(&x, [&w, ""], &[3, 1], &[1, 1], &[1, 0, 1, 0], WIDE as i64);
        let y = self.slope(&y, &format!("{name}.act"))?;
        let (w, b) = (self.learned(&format!("{name}.pw.weight"), &[WIDE, WIDE, 1, 1])?, self.learned(&format!("{name}.pw.bias"), &[WIDE])?);
        let y = self.convolved(&y, [&w, &b], &[1, 1], &[1, 1], &[0, 0, 0, 0], 1);
        let y = self.both("Add", &x, &y);
        let y = self.level(&y, &format!("{name}.norm"), &shape, LEAST)?;
        let name = format!("dechunkers.{r}.mask_net");
        let y = self.slope(&y, &format!("{name}.0"))?;
        let (w, b) = (self.learned(&format!("{name}.1.weight"), &[2 * WIDE, WIDE, 1, 1])?, self.learned(&format!("{name}.1.bias"), &[2 * WIDE])?);
        let y = self.convolved(&y, [&w, &b], &[1, 1], &[1, 1], &[0, 0, 0, 0], 1);
        let y = self.slope(&y, &format!("{name}.2"))?;
        let parts = PARTS.len();
        let (w, b) = (self.learned(&format!("{name}.3.weight"), &[4 * parts, 2 * WIDE / parts, 1, 1])?, self.learned(&format!("{name}.3.bias"), &[4 * parts])?);
        let y = self.convolved(&y, [&w, &b], &[1, 1], &[1, 1], &[0, 0, 0, 0], parts as i64);
        // For each part, real then imaginary: a number, and how much of it goes through.
        let y = self.shaped(&y, &[2 * parts as i64, 2, size, frames as i64]);
        Ok(self.gated(&y, 1, 1))
    }
}

/// It has a million weights: too few to gain by rounding them.
fn finished(mut d: Draft) -> Result<Graph, String> {
    d.g.tidy()?;
    d.g.fine = d.g.weights.iter().map(|w| w.0.clone()).collect();
    Ok(d.g)
}

/// Where to cut. Given: `sound` (real, imaginary) and what the editor measured in it for each frequency: how it
/// moves apart from the one before (`apart`, `turns`), how it stands out (`peak`), how strong it is (`strength`), how
/// that changes (`change`), and its mean (`mean`). For each frequency, `chance` is that of a band starting there, `first` and
/// `next` how much it counts in its band if it is its first one, or not (logarithms).
pub(crate) fn split(weights: &Weights, frames: usize) -> Result<Graph, String> {
    let tones = TONES as i64;
    let given: [(&str, Kind, &[i64]); 7] = [
        ("sound", Kind::F32, &[1, 2, tones, frames as i64]),
        ("apart", Kind::F32, &[tones]),
        ("turns", Kind::F32, &[tones]),
        ("peak", Kind::F32, &[tones]),
        ("strength", Kind::F32, &[tones, 3]),
        ("change", Kind::F32, &[tones]),
        ("mean", Kind::F32, &[tones, 2]),
    ];
    let mut d = Draft::new(weights, false, &given, &["chance", "first", "next"]);
    let router = "shared_router_backbone";
    // Each region on its own.
    let mut seen = Vec::new();
    for x in d.cut("sound", 2, &sizes()) {
        let mut x = x;
        for (k, (from, to)) in [(0, (2, 32)), (3, (32, 64))] {
            let name = format!("{router}.cnn_extractor.{k}");
            let (w, b) = (d.learned(&format!("{name}.weight"), &[to, from, 3, 3])?, d.learned(&format!("{name}.bias"), &[to])?);
            x = d.convolved(&x, [&w, &b], &[3, 3], &[1, 2], &[1, 1, 1, 1], 1);
            // Its levelling, learned once for all.
            let name = format!("{router}.cnn_extractor.{}", k + 1);
            let of = |what: &str| weights.get(&format!("{name}.{what}"), &[to]).map(|t| t.floats());
            let (scale, moved, mean, spread) = (of("weight")?, of("bias")?, of("running_mean")?, of("running_var")?);
            let by: Vec<f32> = scale.iter().zip(&spread).map(|(s, v)| s / (v + 1e-5).sqrt()).collect();
            let and: Vec<f32> = moved.iter().zip(&mean).zip(&by).map(|((b, m), by)| b - m * by).collect();
            let [scale, moved] = ["scale", "moved"].map(|n| format!("{name} {n}"));
            d.numbers(&scale, &[1, to, 1, 1], &by);
            d.numbers(&moved, &[1, to, 1, 1], &and);
            x = d.both("Mul", &x, &scale);
            x = d.both("Add", &x, &moved);
            x = d.op("Relu", &[&x], &[]);
        }
        let name = format!("{router}.cnn_extractor.6");
        let (w, b) = (d.learned(&format!("{name}.weight"), &[WIDE, 64, 1, 1])?, d.learned(&format!("{name}.bias"), &[WIDE])?);
        seen.push(d.convolved(&x, [&w, &b], &[1, 1], &[1, 1], &[0, 0, 0, 0], 1));
    }
    let x = d.joined(2, &[&seen[0], &seen[1], &seen[2], &seen[3]]);
    // Instant by instant, with how strong it is, where that counts.
    let few = std::iter::successors(Some(frames), |n| Some((n - 1) / 2 + 1)).nth(2).unwrap_or(1);
    let x = d.turned(&x, &[3, 2, 1, 0]);
    let x = d.shaped(&x, &[few as i64, tones, WIDE as i64]);
    let strong = d.crossed("strength", &format!("{router}.energy_proj.0"), 3, WIDE / 4, true)?;
    let strong = d.op("Relu", &[&strong], &[]);
    let low: Vec<f32> = (0..TONES).map(|t| if t < REGIONS[2] { 1.0 } else { 0.0 }).collect();
    d.numbers("low", &[TONES, 1], &low);
    let strong = d.both("Mul", &strong, "low");
    let strong = d.shaped(&strong, &[1, tones, (WIDE / 4) as i64]);
    let strong = d.picked(&strong, 0, &vec![0; few]);
    let x = d.joined(2, &[&x, &strong]);
    let x = d.remembered(&x, &format!("{router}.lstm"), WIDE + WIDE / 4, WIDE / 2, true)?;
    // How unlike the one before it is.
    let alike = "shared_similarity_projection";
    let region = weights.get(&format!("{alike}.band_embedding.weight"), &[4, WIDE])?.floats();
    let region: Vec<f32> = (0..4).flat_map(|r| region[r * WIDE..][..WIDE].repeat(REGIONS[r + 1] - REGIONS[r])).collect();
    d.numbers("region", &[TONES, WIDE], &region);
    let x = d.both("Add", &x, "region");
    let [asked, keys] = ["W_q", "W_k"].map(|n| d.crossed(&x, &format!("{alike}.{n}"), WIDE, WIDE, false).map(|x| d.unit(&x)));
    let before: Vec<i64> = (0..tones).map(|t| (t - 1).max(0)).collect();
    let keys = d.picked(&keys?, 0, &before);
    let same = d.both("Mul", &asked?, &keys);
    let same = d.op("ReduceSum", &[&same, "last side"], &[("keepdims", Setting::Int(0))]);
    d.g.weights.push(("last side".to_owned(), crate::Tensor::i64(&[1], &[-1])));
    d.numbers("one", &[1], &[1.0]);
    let unlike = d.both("Sub", "one", &same);
    let unlike = d.times(&unlike, 0.5);
    let sigmoid = |v: f32| 1.0 / (1.0 + (-v).exp());
    let more = d.times("change", sigmoid(weights.one(&format!("{alike}.energy_strength"))?));
    let more = d.both("Add", &more, "one");
    let unlike = d.both("Mul", &unlike, &more);
    let unlike = d.both("Min", &unlike, "one");
    // With what was measured.
    let mut sum: Option<String> = None;
    for (x, name) in [("apart", "alpha"), ("turns", "beta"), ("peak", "gamma"), (&unlike[..], "residual_scale")] {
        let by = d.by_region(name, |w, r| w.one(&format!("chunkers.{r}.{name}")))?;
        let x = d.both("Mul", x, &by);
        sum = Some(match sum {
            Some(s) => d.both("Add", &s, &x),
            None => x,
        });
    }
    let bias = d.stacked_by_region("starts", |r| format!("chunkers.{r}.bias"))?;
    let x = d.both("Add", &sum.unwrap_or_default(), &bias);
    let x = d.op("Sigmoid", &[&x], &[]);
    // A region always starts with a band.
    let (mut keep, mut set) = (vec![1.0; TONES], vec![0.0; TONES]);
    for r in &REGIONS[..4] {
        (keep[*r], set[*r]) = (0.0, sigmoid(10.0));
    }
    d.numbers("not first", &[TONES], &keep);
    d.numbers("sure", &[TONES], &set);
    let x = d.both("Mul", &x, "not first");
    let chance = d.both("Add", &x, "sure");
    // How much each one counts, from its mean in what the network takes of it.
    let mut counts = Vec::new();
    for (r, x) in d.cut("mean", 0, &sizes()).iter().enumerate() {
        let name = format!("chunkers.{r}");
        let x = d.toned(x, &format!("{name}.encoder_proj.0"), &[sizes()[r], 2])?;
        let x = d.crossed(&x, &format!("{name}.encoder_proj.1"), 2, WIDE, true)?;
        let x = d.crossed(&x, &format!("{name}.chunk_attn.0"), WIDE, WIDE / 2, true)?;
        let x = d.op("Tanh", &[&x], &[]);
        counts.push(d.crossed(&x, &format!("{name}.chunk_attn.2"), WIDE / 2, 1, true)?);
    }
    let counts = d.joined(0, &[&counts[0], &counts[1], &counts[2], &counts[3]]);
    let counts = d.shaped(&counts, &[tones]);
    for (out, gain) in [("first", "boundary_pool_gain"), ("next", "interior_pool_gain")] {
        let by = d.by_region(gain, |w, r| Ok(sigmoid(w.one(&format!("chunkers.{r}.{gain}"))?)))?;
        let x = d.both("Mul", &chance, &by);
        let x = d.both("Add", &x, "one");
        let x = d.op("Log", &[&x], &[]);
        d.g.add(Node { op: "Add", inputs: &[&x, &counts], outputs: &[out], settings: &[] });
    }
    d.g.add(Node { op: "Identity", inputs: &[&chance], outputs: &["chance"], settings: &[] });
    finished(d)
}

impl Draft<'_> {
    /// The weights of all regions, one after the other.
    fn stacked_by_region(&mut self, name: &str, of: impl Fn(usize) -> String) -> Result<String, String> {
        let mut all = Vec::with_capacity(TONES);
        for r in 0..4 {
            all.extend(self.weights.get(&of(r), &[REGIONS[r + 1] - REGIONS[r]])?.floats());
        }
        self.numbers(name, &[TONES], &all);
        Ok(name.to_owned())
    }
}

/// The network. Given: `sound` (real, imaginary), each region brought to a mean of 0 and a deviation of 1, and for each region
/// how its frequencies make its bands (`into`), and its bands its frequencies (`out`). `keeps`: for each of [`PARTS`], what to
/// multiply each frequency by, real then imaginary.
pub(crate) fn graph(weights: &Weights, frames: usize) -> Result<Graph, String> {
    let sizes = sizes();
    let named = |what: &str| std::array::from_fn::<String, 4, _>(|r| format!("{what} {r}"));
    let (into, out) = (named("into"), named("out"));
    let (narrow, wide) = (sizes.map(|n| [EACH as i64, n]), sizes.map(|n| [n, EACH as i64]));
    let sound = [1, 2, TONES as i64, frames as i64];
    let mut given: Vec<(&str, Kind, &[i64])> = vec![("sound", Kind::F32, &sound)];
    given.extend((0..4).map(|r| (&into[r][..], Kind::F32, &narrow[r][..])));
    given.extend((0..4).map(|r| (&out[r][..], Kind::F32, &wide[r][..])));
    let mut d = Draft::new(weights, false, &given, &["keeps"]);
    let mut bands = Vec::new();
    for (r, x) in d.cut("sound", 2, &sizes).iter().enumerate() {
        let name = format!("chunkers.{r}.encoder_proj");
        let x = d.toned(x, &format!("{name}.0"), &[1, 2, sizes[r], frames as i64])?;
        let (w, b) = (d.learned(&format!("{name}.1.weight"), &[WIDE, 2, 1, 1])?, d.learned(&format!("{name}.1.bias"), &[WIDE])?);
        let x = d.convolved(&x, [&w, &b], &[1, 1], &[1, 1], &[0, 0, 0, 0], 1);
        bands.push(d.both("MatMul", &into[r], &x));
    }
    let given = d.joined(2, &[&bands[0], &bands[1], &bands[2], &bands[3]]);
    let mut x = given.clone();
    for turn in 0..TURNS {
        if turn > 0 {
            x = d.both("Add", &x, &given);
            x = d.toned(&x, "separator.concat_block.0", &[1, WIDE as i64, BANDS as i64, frames as i64])?;
            x = d.slope(&x, "separator.concat_block.1")?;
        }
        x = d.path(&x, false, frames)?;
        x = d.path(&x, true, frames)?;
    }
    let mut keeps = Vec::new();
    for (r, x) in d.cut(&x, 2, &[EACH as i64; 4]).iter().enumerate() {
        keeps.push(d.kept_of(x, r, frames)?);
    }
    let x = d.joined(2, &[&keeps[0], &keeps[1], &keeps[2], &keeps[3]]);
    d.g.add(Node { op: "Cast", inputs: &[&x], outputs: &["keeps"], settings: &[("to", Setting::Int(10))] });
    finished(d)
}
