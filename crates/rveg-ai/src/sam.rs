//! SAM 2.1 (Meta, Apache 2.0), the smallest one, as this editor runs it: its four graphs, changed so that
//! what goes from one to the next stays on the graphics card, in one file ([`crate::packed`]).
//!
//! They come from a public export whose memory of the pictures before is left to whoever runs them:
//! that part is [`crate::cutout`].

use crate::onnx::{Graph, Node, Setting};
use crate::packed::{pack, whole};
use crate::tensor::{Kind, Tensor};

/// Side of the pictures it looks at, whatever their shape, and of its masks.
pub(crate) const PICTURE: usize = 1024;
pub(crate) const MASK: usize = 256;
/// Side of the grid it remembers pictures by, and how many numbers it keeps for each of its places.
const GRID: usize = 64;
pub(crate) const PLACES: usize = GRID * GRID;
pub(crate) const DEEP: usize = 64;
/// Pictures remembered with all their places.
pub(crate) const FINES: usize = 2;
/// Side of the grid by which it remembers the others: four places in one.
const SMALL: usize = GRID / 2;
pub(crate) const SMALL_PLACES: usize = SMALL * SMALL;
/// Pictures remembered in small, and pieces of what the object looked like (four for each time).
pub(crate) const SMALLS: usize = 1;
pub(crate) const PIECES: usize = 64;
/// All there is to ask when an object is followed.
pub(crate) const REMEMBERED: usize = FINES * PLACES + SMALLS * SMALL_PLACES + PIECES;
/// Numbers of a place of a picture, and of what an object looks like.
pub(crate) const WIDE: usize = 256;

/// Small tables of the model that are in none of its graphs (halves, one after the other).
pub(crate) struct Tables {
    /// How old each picture remembered is: from the one before to six before, then those clicked on.
    pub ages: Vec<[f32; DEEP]>,
    /// Added to a picture looked at without remembering anything.
    pub start: Vec<f32>,
    /// What an object that is not there looks like.
    pub nothing: Vec<f32>,
    /// From the age of a look, as waves, to numbers: a table, and what is added.
    waves: Vec<f32>,
    more: Vec<f32>,
}

impl Tables {
    pub fn read() -> Tables {
        let all: Vec<f32> = include_bytes!("sam-tables.bin").chunks_exact(2).map(|b| whole(u16::from_le_bytes([b[0], b[1]]))).collect();
        let mut rest = &all[..];
        let mut take = |n: usize| {
            let (part, after) = rest.split_at(n);
            rest = after;
            part.to_vec()
        };
        let ages = take(7 * DEEP).chunks_exact(DEEP).map(|row| std::array::from_fn(|i| row[i])).collect();
        Tables { ages, start: take(WIDE), nothing: take(WIDE), waves: take(DEEP * WIDE), more: take(DEEP) }
    }

    /// The numbers that tell how long ago an object looked as it did, in pictures.
    pub fn when(&self, ago: f32) -> [f32; DEEP] {
        // Fifteen: the oldest look that is remembered.
        let waves: Vec<f32> = (0..WIDE).map(|i| {
            let k = i % (WIDE / 2);
            let turn = ago / 15.0 / 10_000f32.powf((2 * (k / 2)) as f32 / (WIDE / 2) as f32);
            if i < WIDE / 2 { turn.sin() } else { turn.cos() }
        }).collect();
        std::array::from_fn(|i| self.more[i] + self.waves[i * WIDE..][..WIDE].iter().zip(&waves).map(|(a, b)| a * b).sum::<f32>())
    }
}

/// The names of what is given several times.
pub(crate) fn names(of: &str, times: usize) -> Vec<String> {
    (0..times).map(|k| format!("{of} {k}")).collect()
}

/// Where each place of the grid is, as waves: `[PLACES, wide]`.
fn places(wide: usize) -> Vec<f32> {
    let half = wide / 2;
    let wave = |at: usize, k: usize| {
        let p = (at + 1) as f64 / (GRID as f64 + 1e-6) * std::f64::consts::TAU / 10_000f64.powf((2 * (k / 2)) as f64 / half as f64);
        (if k & 1 == 0 { p.sin() } else { p.cos() }) as f32
    };
    (0..PLACES).flat_map(|i| (0..wide).map(move |k| if k < half { wave(i / GRID, k) } else { wave(i % GRID, k - half) })).collect()
}

/// What makes `to` numbers of `from` along a cubic curve through them, as pictures are enlarged:
/// `[to, from]`.
fn curves(from: usize, to: usize) -> Vec<f32> {
    let mut out = vec![0.0; from * to];
    for (i, row) in out.chunks_mut(from).enumerate() {
        const A: f64 = -0.75;
        let x = (i as f64 + 0.5) * from as f64 / to as f64 - 0.5;
        for k in -1..=2 {
            let d = (x - x.floor() - f64::from(k)).abs();
            let w = if d <= 1.0 { ((A + 2.0) * d - (A + 3.0)) * d * d + 1.0 } else { ((d - 5.0) * d + 8.0) * d * A - 4.0 * A };
            row[(x.floor() as i64 + i64::from(k)).clamp(0, from as i64 - 1) as usize] += w as f32;
        }
    }
    out
}

/// How each place of a grid turns what is asked of the memory and what is there, by which places close to
/// each other find each other: the cosines and the sines, `[places, WIDE]`. A grid of fewer places than
/// `GRID` a side is made of the middles of its places.
fn turns(side: usize) -> [Tensor; 2] {
    let step = (GRID / side) as f64;
    let of = |f: fn(f64) -> f64| {
        let all: Vec<f32> = (0..side * side * WIDE).map(|i| {
            let (at, k) = (i / WIDE, i % WIDE);
            let along = if k < WIDE / 2 { at % side } else { at / side } as f64 * step + (step - 1.0) / 2.0;
            f(along / 10_000f64.powf((k % (WIDE / 2) / 2) as f64 / (WIDE / 4) as f64)) as f32
        }).collect();
        Tensor::f32(&[side * side, WIDE], &all)
    };
    [of(f64::cos), of(f64::sin)]
}

/// The weights of a table that gives numbers by pairs, for the same pairs a quarter of a turn further.
fn quarter(t: &Tensor) -> Tensor {
    let v = t.floats();
    Tensor::f32(t.shape(), &(0..v.len()).map(|i| if i % 2 == 0 { -v[i + 1] } else { v[i - 1] }).collect::<Vec<_>>())
}

/// Which operation makes `name`.
fn makes(g: &Graph, name: &str) -> Result<usize, String> {
    g.nodes.iter().position(|n| n.outputs.iter().any(|o| o == name)).ok_or_else(|| format!("nothing makes {name}"))
}

fn weight(g: &Graph, name: &str) -> Result<Tensor, String> {
    g.weights.iter().find(|w| w.0 == name).map(|w| w.1.clone()).ok_or_else(|| format!("no weights {name}"))
}

/// An operation that gives one thing: its name, what it reads, what it gives, its settings.
type Step<'a> = (&'a str, &'a [&'a str], &'a str, &'a [(&'a str, Setting<'a>)]);

fn steps(g: &mut Graph, all: &[Step]) {
    for (op, inputs, out, settings) in all {
        g.add(Node { op, inputs, outputs: &[out], settings });
    }
}

const TURN: &[(&str, Setting)] = &[("perm", Setting::Ints(&[1, 0]))];
const FIRST: &[(&str, Setting)] = &[("axis", Setting::Int(0))];
const SECOND: &[(&str, Setting)] = &[("axis", Setting::Int(1))];
const THIRD: &[(&str, Setting)] = &[("axis", Setting::Int(2))];
/// Four places in one: their mean.
const HALVE: &[(&str, Setting)] = &[("kernel_shape", Setting::Ints(&[2, 2])), ("strides", Setting::Ints(&[2, 2]))];

/// Where the places of a picture ask something, written anew (`at`): of the picture itself, or of what is
/// `remembered`. How each place turns is a sum of two products; the rest is an operation that graphics
/// cards do in one go, without writing down what each place thinks of each other one.
fn ask(g: &mut Graph, at: &str, remembered: bool) -> Result<(), String> {
    let name = |what: &str| format!("{at} {what}");
    let [kc, ks] = if remembered { ["in all cos", "in all sin"] } else { ["in cos", "in sin"] };
    for (which, cos, sin) in [("q", "in cos", "in sin"), ("k", kc, ks)] {
        let made = &g.nodes[makes(g, &format!("{at}/{which}_proj/MatMul_output_0"))?];
        let (from, table) = (made.inputs[0].clone(), made.inputs[1].clone());
        let bias = format!("{}.{which}_proj.bias", at[1..].replace('/', "."));
        let [w, b, by_w, further, x, y, turned, flat] = ["w", "b", "by w", "further", "x", "y", "turned", ""].map(|what| name(&format!("{which} {what}")));
        let more = vec![(&w[..], quarter(&weight(g, &table)?)), (&b[..], quarter(&weight(g, &bias)?))];
        set(g, more);
        steps(g, &[
            ("MatMul", &[&from, &w], &by_w, &[]),
            ("Add", &[&by_w, &b], &further, &[]),
            ("Mul", &[&format!("{at}/{which}_proj/Add_output_0"), cos], &x, &[]),
            ("Mul", &[&further, sin], &y, &[]),
            ("Add", &[&x, &y], &turned, &[]),
            ("Reshape", &[&turned, "in column"], &flat, &[]),
        ]);
    }
    let [mut q, mut k, v, found, weighing, weighed] = ["q ", "k ", "v ", "found", "weighing", "weighed"].map(name);
    g.add(Node { op: "Reshape", inputs: &[&format!("{at}/v_proj/Add_output_0"), "in column"], outputs: &[&v], settings: &[] });
    if remembered {
        // One number more on each side, whose product is added to what they think of each other.
        steps(g, &[("Concat", &[&q, "in one"], &weighing, THIRD), ("Concat", &[&k, "in weights", "in nothing"], &weighed, THIRD)]);
        (q, k) = (weighing, weighed);
    }
    let end = makes(g, &format!("{at}/o_proj/MatMul_output_0"))?;
    let into = g.nodes[end].inputs[0].clone();
    g.nodes.retain(|n| !n.outputs.contains(&into));
    steps(g, &[
        ("com.microsoft:MultiHeadAttention", &[&q, &k, &v], &found, &[("num_heads", Setting::Int(1)), ("scale", Setting::Real(1.0 / SHARP))]),
        ("Reshape", &[&found, "in one picture"], &into, &[]),
    ]);
    Ok(())
}

/// What the numbers of two places are divided by, once multiplied and added up: the square root of how
/// many there are.
const SHARP: f32 = 16.0;

/// Of the pictures remembered, only some have all their places, as in the graph as it was published
/// (`fine`): the others (`small`) have a quarter of them. What costs the most by far is that each place of
/// the picture looked at asks each place remembered.
fn remember_in_small(g: &mut Graph) -> Result<(), String> {
    const ALL: &str = "/memory_attention/Unsqueeze_output_0";
    const WHERE: &str = "/memory_attention/Unsqueeze_1_output_0";
    /// Graphics cards are at ease with multiples of eight.
    const MORE: usize = 8;
    let (deep, wide) = (DEEP as i64, WIDE as i64);
    g.nodes.retain(|n| !n.outputs.iter().any(|o| o == ALL || o == WHERE));
    let fine = places(DEEP);
    let few: Vec<f32> = (0..SMALL_PLACES * DEEP).map(|i| {
        let at = (i / DEEP / SMALL * GRID + i / DEEP % SMALL) * 2;
        [0, 1, GRID, GRID + 1].iter().map(|next| fine[(at + next) * DEEP + i % DEEP]).sum::<f32>() / 4.0
    }).collect();
    let ([cos, sin], [few_cos, few_sin]) = (turns(GRID), turns(SMALL));
    let still = |v: f32| Tensor::f32(&[PIECES, WIDE], &[v; PIECES * WIDE]);
    set(g, vec![
        ("in places", Tensor::f32(&[1, PLACES, DEEP], &fine)), ("in few places", Tensor::f32(&[1, SMALL_PLACES, DEEP], &few)),
        ("in cos", cos), ("in sin", sin), ("in few cos", few_cos), ("in few sin", few_sin), ("in still cos", still(1.0)), ("in still sin", still(0.0)),
        ("in line", ints(&[1, -1, deep])), ("in column", ints(&[1, -1, wide])), ("in one picture", ints(&[1, 1, -1, wide])),
        ("in 0", ints(&[0])), ("in fines", ints(&[FINES as i64])), ("in end", ints(&[(FINES + SMALLS) as i64])), ("in sharp", Tensor::f32(&[], &[SHARP])),
        ("in one", Tensor::f32(&[1, PLACES, MORE], &(0..PLACES * MORE).map(|i| f32::from(i % MORE == 0)).collect::<Vec<_>>())),
        ("in nothing", Tensor::f32(&[1, REMEMBERED, MORE - 1], &vec![0.0; REMEMBERED * (MORE - 1)])),
    ]);
    let (fines, smalls) = (names("fine", FINES), names("small", SMALLS));
    let given: Vec<&str> = fines.iter().chain(&smalls).map(String::as_str).chain(["looks"]).collect();
    let turned = |fine, small, still| -> Vec<&str> { std::iter::repeat_n(fine, FINES).chain(std::iter::repeat_n(small, SMALLS)).chain([still]).collect() };
    steps(g, &[
        // What is remembered, one place after the other; where and when it was.
        ("Concat", &given, "in all", FIRST),
        ("Reshape", &["in all", "in line"], ALL, &[]),
        ("Slice", &["ages", "in 0", "in fines"], "in fine ages", &[]),
        ("Add", &["in fine ages", "in places"], "in fine wheres", &[]),
        ("Reshape", &["in fine wheres", "in line"], "in where", &[]),
        ("Slice", &["ages", "in fines", "in end"], "in small ages", &[]),
        ("Add", &["in small ages", "in few places"], "in small wheres", &[]),
        ("Reshape", &["in small wheres", "in line"], "in small where", &[]),
        ("Reshape", &["when", "in line"], "in when", &[]),
        ("Concat", &["in where", "in small where", "in when"], WHERE, SECOND),
        // How each of them turns: what the object looked like is nowhere, it does not.
        ("Concat", &turned("in cos", "in few cos", "in still cos"), "in all cos", FIRST),
        ("Concat", &turned("in sin", "in few sin", "in still sin"), "in all sin", FIRST),
        ("Mul", &["weights", "in sharp"], "in weights", &[]),
    ]);
    for layer in 0..4 {
        ask(g, &format!("/memory_attention/layers.{layer}/self_attn"), false)?;
        ask(g, &format!("/memory_attention/layers.{layer}/cross_attn_image"), true)?;
    }
    Ok(())
}

fn ints(v: &[i64]) -> Tensor {
    Tensor::i64(&[v.len()], v)
}

fn set(g: &mut Graph, all: Vec<(&str, Tensor)>) {
    g.weights.extend(all.into_iter().map(|(n, t)| (n.to_owned(), t)));
}

/// What a graph gives in the end, under other names.
fn last(g: &mut Graph, all: &[(&str, &str)]) {
    for (from, to) in all {
        g.add(Node { op: "Identity", inputs: &[from], outputs: &[to], settings: &[] });
    }
    g.outputs = all.iter().map(|(_, to)| (*to).to_owned()).collect();
}

/// The file of the models, from the graphs as they are published (`read` gives them by their names).
pub fn pack_sam(read: impl Fn(&str) -> Result<Vec<u8>, String>) -> Result<Vec<u8>, String> {
    let open = |name: &str| Graph::read(&read(name)?).map_err(|e| format!("{name}: {e}"));
    let follow = follow(find(open("mask_decoder")?, true)?, recall(open("memory_attention")?)?, keep(open("memory_encoder")?))?;
    let mut all = [("look", look(open("vision_encoder")?)?), ("find", find(open("mask_decoder")?, false)?), ("keep", keep(open("memory_encoder")?)), ("follow", follow)];
    for (name, g) in &mut all {
        g.tidy().map_err(|e| format!("{name}: {e}"))?;
    }
    pack(&all)
}

/// Looks at a picture.
fn look(mut look: Graph) -> Result<Graph, String> {
    const TO_32: &[(&str, Setting)] = &[("to", Setting::Int(1))];
    let side = PICTURE as i64;
    // A picture as it is: red, green and blue, 0 to 255, pixel after pixel.
    look.gives("pixel_values", &[("picture", Kind::U8, &[1, side, side, 3])]);
    let (mean, spread) = ([0.485f32, 0.456, 0.406], [0.229f32, 0.224, 0.225]);
    set(&mut look, vec![
        ("in scale", Tensor::f32(&[3], &spread.map(|s| 1.0 / (255.0 * s)))),
        ("in middle", Tensor::f32(&[3], &[0, 1, 2].map(|k| mean[k] / spread[k]))),
        ("in start", Tensor::f32(&[1, WIDE, 1, 1], &Tables::read().start)),
    ]);
    look.add(Node { op: "Cast", inputs: &["picture"], outputs: &["in numbers"], settings: TO_32 });
    look.add(Node { op: "Mul", inputs: &["in numbers", "in scale"], outputs: &["in scaled"], settings: &[] });
    look.add(Node { op: "Sub", inputs: &["in scaled", "in middle"], outputs: &["in level"], settings: &[] });
    look.add(Node { op: "Transpose", inputs: &["in level"], outputs: &["pixel_values"], settings: &[("perm", Setting::Ints(&[0, 3, 1, 2]))] });
    look.add(Node { op: "Add", inputs: &["feats2", "in start"], outputs: &["start"], settings: &[] });
    // Where each place of the picture is, as the model learned it over seven by seven places, spread over
    // the picture by cubic curves: the same as products of tables, which any graphics card does.
    const LEARNED: &str = "model.vision_encoder.backbone.pos_embed";
    let sum = "/vision_encoder/backbone/Add_output_0";
    let repeated = "/vision_encoder/backbone/Tile_output_0";
    look.nodes.retain(|n| !n.outputs.iter().any(|o| o == sum || o == repeated));
    let fine = PICTURE / 4;
    let spread = curves(7, fine);
    let turned: Vec<f32> = (0..7 * fine).map(|i| spread[i % fine * 7 + i / fine]).collect();
    set(&mut look, vec![("in spread", Tensor::f32(&[fine, 7], &spread)), ("in turned", Tensor::f32(&[7, fine], &turned)), ("in times", ints(&[1, 1, fine as i64 / 8, fine as i64 / 8]))]);
    look.add(Node { op: "MatMul", inputs: &["in spread", LEARNED], outputs: &["in tall"], settings: &[] });
    look.add(Node { op: "MatMul", inputs: &["in tall", "in turned"], outputs: &["in large"], settings: &[] });
    look.add(Node { op: "Tile", inputs: &["model.vision_encoder.backbone.pos_embed_window", "in times"], outputs: &[repeated], settings: &[] });
    look.add(Node { op: "Add", inputs: &["in large", repeated], outputs: &[sum], settings: &[] });
    // Two of its results go through a table and then another: one table does as much, with a tenth of
    // the work.
    for (first, then) in [("/vision_encoder/neck/convs.3/Conv_output_0", "/conv_s0/Conv_output_0"), ("/vision_encoder/neck/convs.2/Conv_output_0", "/conv_s1/Conv_output_0")] {
        let (first, then) = (makes(&look, first)?, makes(&look, then)?);
        let read = |of: usize, k: usize| weight(&look, look.nodes[of].inputs.get(k).ok_or("vision_encoder: not the expected graph")?);
        let one = in_one([&read(first, 1)?, &read(first, 2)?], [&read(then, 1)?, &read(then, 2)?]);
        let from = look.nodes[first].inputs[0].clone();
        look.nodes[then].inputs[0] = from;
        for (k, table) in one.into_iter().enumerate() {
            let name = format!("in one {then} {k}");
            set(&mut look, vec![(&name, table)]);
            look.nodes[then].inputs[k + 1] = name;
        }
    }
    look.nodes.retain(|n| !n.outputs.iter().any(|o| o.starts_with("feats")));
    last(&mut look, &[("/conv_s0/Conv_output_0", "feats0"), ("/conv_s1/Conv_output_0", "feats1"), ("/vision_encoder/neck/Add_output_0", "feats2")]);
    look.outputs.push("start".to_owned());
    Ok(look)
}

/// Two tables applied one after the other to each place of a picture, each with what it adds, as one.
fn in_one([a, more_a]: [&Tensor; 2], [b, more_b]: [&Tensor; 2]) -> [Tensor; 2] {
    let (from, between, to) = (a.shape()[1], b.shape()[1], b.shape()[0]);
    let (a, more_a, b, more_b) = (a.floats(), more_a.floats(), b.floats(), more_b.floats());
    let through = |k: usize, v: &dyn Fn(usize) -> f32| (0..between).map(|m| b[k * between + m] * v(m)).sum::<f32>();
    let table: Vec<f32> = (0..to * from).map(|i| through(i / from, &|m| a[m * from + i % from])).collect();
    let more: Vec<f32> = (0..to).map(|k| more_b[k] + through(k, &|m| more_a[m])).collect();
    [Tensor::f32(&[to, from, 1, 1], &table), Tensor::f32(&[to], &more)]
}

/// Finds an object: all the masks it hesitates between, with what the object looks like for each. When it
/// is only `followed`, nothing is told of it.
fn find(mut find: Graph, followed: bool) -> Result<Graph, String> {
    let project = find.nodes.iter_mut().find(|n| n.outputs.iter().any(|o| o == "/object_pointer_proj/proj_in/MatMul_output_0")).ok_or("mask_decoder: not the expected graph")?;
    if !followed {
        project.inputs[0] = "/mask_decoder/Slice_6_output_0".to_owned();
        last(&mut find, &[
            ("/mask_decoder/Reshape_14_output_0", "masks"),
            ("/mask_decoder/iou_prediction_head/Sigmoid_output_0", "scores"),
            ("/object_pointer_proj/proj_out/Add_output_0", "looks"),
            ("object_score_logits", "there"),
        ]);
        return Ok(find);
    }
    // The best of all but the first mask, which is for what is told precisely.
    project.inputs[0] = "in look".to_owned();
    find.gives("input_points", &[]);
    find.gives("input_labels", &[]);
    let mask = MASK as i64;
    set(&mut find, vec![
        ("input_points", Tensor::f32(&[1, 1, 1, 2], &[0.0; 2])), ("input_labels", Tensor::i32(&[1, 1, 1], &[-1])),
        ("in masks", ints(&[4, mask * mask])), ("in looks", ints(&[4, WIDE as i64])), ("in scores", ints(&[4])),
        ("in 1", ints(&[1])), ("in 4", ints(&[4])), ("in 0", ints(&[0])), ("in mask", ints(&[1, 1, mask, mask])),
    ]);
    steps(&mut find, &[
        ("Reshape", &["/mask_decoder/iou_prediction_head/Sigmoid_output_0", "in scores"], "in all scores", &[]),
        ("Slice", &["in all scores", "in 1", "in 4", "in 0"], "in three scores", &[]),
        ("ArgMax", &["in three scores"], "in best", FIRST),
        ("Add", &["in best", "in 1"], "in which", &[]),
        ("Reshape", &["/mask_decoder/Reshape_14_output_0", "in masks"], "in all masks", &[]),
        ("Gather", &["in all masks", "in which"], "in one mask", FIRST),
        ("Reshape", &["in one mask", "in mask"], "in the mask", &[]),
        ("Reshape", &["/mask_decoder/Slice_6_output_0", "in looks"], "in all looks", &[]),
        ("Gather", &["in all looks", "in which"], "in look", FIRST),
        ("Gather", &["in all scores", "in which"], "in score", FIRST),
    ]);
    last(&mut find, &[("in the mask", "mask"), ("in score", "score"), ("/object_pointer_proj/proj_out/Add_output_0", "look"), ("object_score_logits", "there")]);
    Ok(find)
}

/// What is remembered of a picture and of the mask found in it: for each place, and in small.
fn keep(mut keep: Graph) -> Graph {
    let (side, mask, grid) = (PICTURE as i64, MASK as i64, GRID as i64);
    keep.gives("pred_masks_high_res", &[("mask", Kind::F32, &[1, 1, mask, mask])]);
    set(&mut keep, vec![
        ("in sides", ints(&[1, 1, side, side])),
        ("in channels", ints(&[1, DEEP as i64, grid, grid])),
        ("in small rows", ints(&[DEEP as i64, SMALL_PLACES as i64])),
        ("in one by one", ints(&[SMALL_PLACES as i64, 1, DEEP as i64])),
    ]);
    steps(&mut keep, &[
        ("Resize", &["mask", "", "", "in sides"], "pred_masks_high_res", &[("mode", Setting::Text("linear")), ("coordinate_transformation_mode", Setting::Text("half_pixel"))]),
        ("Transpose", &["memory_tokens"], "in by number", &[("perm", Setting::Ints(&[1, 2, 0]))]),
        ("Reshape", &["in by number", "in channels"], "in grid", &[]),
        ("AveragePool", &["in grid"], "in small", HALVE),
        ("Reshape", &["in small", "in small rows"], "in small numbers", &[]),
        ("Transpose", &["in small numbers"], "in small turned", TURN),
        ("Reshape", &["in small turned", "in one by one"], "in small places", &[]),
    ]);
    last(&mut keep, &[("memory_tokens", "kept"), ("in small places", "small")]);
    keep
}

/// The picture, as it is seen when those before are remembered: always as many of them, of the same
/// sizes, so that the engine prepares the whole of it once. What is not there weighs nothing (`weights`).
fn recall(mut recall: Graph) -> Result<Graph, String> {
    let (grid, deep, wide) = (GRID as i64, DEEP as i64, WIDE as i64);
    recall.gives("current_vision_features", &[("feats2", Kind::F32, &[1, wide, grid, grid])]);
    recall.gives("current_vision_position_embeddings", &[("weights", Kind::F32, &[1, REMEMBERED as i64, 1])]);
    let sides = |places: usize| [places as i64, 1, deep];
    let (fines, smalls, fine, small) = (names("fine", FINES), names("small", SMALLS), sides(PLACES), sides(SMALL_PLACES));
    let given = fines.iter().map(|n| (n, &fine)).chain(smalls.iter().map(|n| (n, &small)));
    recall.gives("spatial_memory", &given.map(|(n, sides)| (n.as_str(), Kind::F32, &sides[..])).collect::<Vec<_>>());
    recall.gives("spatial_memory_position_embeddings", &[("ages", Kind::F32, &[(FINES + SMALLS) as i64, 1, deep])]);
    recall.gives("pointer_memory", &[("looks", Kind::F32, &[PIECES as i64, 1, deep])]);
    recall.gives("pointer_memory_position_embeddings", &[("when", Kind::F32, &[PIECES as i64, 1, deep])]);
    set(&mut recall, vec![
        ("in flat", ints(&[wide, PLACES as i64])),
        ("in one by one", ints(&[PLACES as i64, 1, wide])),
        ("in picture", ints(&[1, wide, grid, grid])),
        ("in rows", ints(&[PLACES as i64, wide])),
        ("current_vision_position_embeddings", Tensor::f32(&[PLACES, 1, WIDE], &places(WIDE))),
    ]);
    remember_in_small(&mut recall)?;
    steps(&mut recall, &[
        ("Reshape", &["feats2", "in flat"], "in f", &[]),
        ("Transpose", &["in f"], "in t", TURN),
        ("Reshape", &["in t", "in one by one"], "current_vision_features", &[]),
        ("Reshape", &["conditioned_features", "in rows"], "in r", &[]),
        ("Transpose", &["in r"], "in b", TURN),
        ("Reshape", &["in b", "in picture"], "recalled", &[]),
    ]);
    recall.outputs = vec!["recalled".to_owned()];
    Ok(recall)
}

/// All that is done to follow an object to a picture (`whole`), in one graph: remember, find, and keep it
/// in mind.
fn follow(mut find: Graph, recall: Graph, keep: Graph) -> Result<Graph, String> {
    let given: Vec<_> = recall.inputs.iter().filter(|i| i.0 != "feats2").cloned().collect();
    let mut same: Vec<(&str, &str)> = given.iter().map(|i| (i.0.as_str(), i.0.as_str())).collect();
    same.extend([("feats2", "whole"), ("recalled", "feats2")]);
    find.gives("feats2", &[("whole", Kind::F32, &[1, WIDE as i64, GRID as i64, GRID as i64])]);
    find.take(recall, "recall ", &same)?;
    find.take(keep, "keep ", &[("vision_features", "whole"), ("mask", "mask"), ("object_score_logits", "there"), ("is_mask_from_pts", "in not told"), ("kept", "kept"), ("small", "small")])?;
    find.inputs.extend(given);
    set(&mut find, vec![("in not told", Tensor::bool(&[1], &[false]))]);
    find.outputs.extend(["kept", "small"].map(str::to_owned));
    Ok(find)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_small_tables_are_all_there() {
        let t = Tables::read();
        assert_eq!((t.ages.len(), t.start.len(), t.nothing.len(), t.waves.len(), t.more.len()), (7, 256, 256, 16384, 64));
        assert!((t.nothing[0] + 0.0962).abs() < 1e-3, "that of the graph of the masks: {}", t.nothing[0]);
        assert!(t.when(0.0) != t.when(1.0) && t.when(40.0).iter().all(|v| v.abs() < 20.0));
        let p = places(64);
        assert!((p[0] - (std::f32::consts::TAU / 64.0).sin()).abs() < 1e-5 && p.len() == 4096 * 64);
    }
}
