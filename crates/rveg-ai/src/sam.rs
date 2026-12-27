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

/// The file of the models, from the graphs as they are published (`read` gives them by their names).
pub fn pack_sam(read: impl Fn(&str) -> Result<Vec<u8>, String>) -> Result<Vec<u8>, String> {
    let open = |name: &str| Graph::read(&read(name)?).map_err(|e| format!("{name}: {e}"));
    let tables = Tables::read();
    let ints = |v: &[i64]| Tensor::i64(&[v.len()], v);
    let set = |g: &mut Graph, all: Vec<(&str, Tensor)>| g.weights.extend(all.into_iter().map(|(n, t)| (n.to_owned(), t)));
    let last = |g: &mut Graph, all: &[(&str, &str)]| {
        for (from, to) in all {
            g.add(Node { op: "Identity", inputs: &[from], outputs: &[to], settings: &[] });
        }
        g.outputs = all.iter().map(|(_, to)| (*to).to_owned()).collect();
    };
    const TO_32: &[(&str, Setting)] = &[("to", Setting::Int(1))];
    let (side, grid) = (PICTURE as i64, GRID as i64);

    // A picture as it is: red, green and blue, 0 to 255, pixel after pixel.
    let mut look = open("vision_encoder")?;
    look.gives("pixel_values", &[("picture", Kind::U8, &[1, side, side, 3])]);
    let (mean, spread) = ([0.485f32, 0.456, 0.406], [0.229f32, 0.224, 0.225]);
    set(&mut look, vec![
        ("in scale", Tensor::f32(&[3], &spread.map(|s| 1.0 / (255.0 * s)))),
        ("in middle", Tensor::f32(&[3], &[0, 1, 2].map(|k| mean[k] / spread[k]))),
        ("in start", Tensor::f32(&[1, WIDE, 1, 1], &tables.start)),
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
    look.outputs = ["feats0", "feats1", "feats2", "start"].map(str::to_owned).to_vec();

    // All the masks it hesitates between, with what the object looks like for each.
    let mut find = open("mask_decoder")?;
    let look_of = "/mask_decoder/Slice_6_output_0";
    let project = find.nodes.iter_mut().find(|n| n.outputs.iter().any(|o| o == "/object_pointer_proj/proj_in/MatMul_output_0")).ok_or("mask_decoder: not the expected graph")?;
    project.inputs[0] = look_of.to_owned();
    last(&mut find, &[
        ("/mask_decoder/Reshape_14_output_0", "masks"),
        ("/mask_decoder/iou_prediction_head/Sigmoid_output_0", "scores"),
        ("/object_pointer_proj/proj_out/Add_output_0", "looks"),
        ("object_score_logits", "there"),
    ]);

    // The picture, as it is seen when those before are remembered.
    let mut recall = open("memory_attention")?;
    let any = 0;
    recall.gives("current_vision_features", &[("feats2", Kind::F32, &[1, WIDE as i64, grid, grid])]);
    recall.gives("current_vision_position_embeddings", &[]);
    recall.gives("spatial_memory", &[("memory", Kind::F32, &[any, 1, DEEP as i64])]);
    recall.gives("spatial_memory_position_embeddings", &[("ages", Kind::F32, &[any, 1, DEEP as i64])]);
    recall.gives("pointer_memory", &[("looks", Kind::F32, &[any, 1, DEEP as i64])]);
    recall.gives("pointer_memory_position_embeddings", &[("when", Kind::F32, &[any, 1, DEEP as i64])]);
    set(&mut recall, vec![
        ("in flat", ints(&[WIDE as i64, PLACES as i64])),
        ("in one by one", ints(&[PLACES as i64, 1, WIDE as i64])),
        ("in each", ints(&[-1, 1, DEEP as i64])),
        ("in picture", ints(&[1, WIDE as i64, grid, grid])),
        ("in rows", ints(&[PLACES as i64, WIDE as i64])),
        ("current_vision_position_embeddings", Tensor::f32(&[PLACES, 1, WIDE], &places(WIDE))),
        ("in places", Tensor::f32(&[1, PLACES, DEEP], &places(DEEP))),
    ]);
    const TURN: &[(&str, Setting)] = &[("perm", Setting::Ints(&[1, 0]))];
    for n in [
        Node { op: "Reshape", inputs: &["feats2", "in flat"], outputs: &["in f"], settings: &[] },
        Node { op: "Transpose", inputs: &["in f"], outputs: &["in t"], settings: TURN },
        Node { op: "Reshape", inputs: &["in t", "in one by one"], outputs: &["current_vision_features"], settings: &[] },
        Node { op: "Identity", inputs: &["memory"], outputs: &["spatial_memory"], settings: &[] },
        Node { op: "Add", inputs: &["ages", "in places"], outputs: &["in aged"], settings: &[] },
        Node { op: "Reshape", inputs: &["in aged", "in each"], outputs: &["spatial_memory_position_embeddings"], settings: &[] },
        Node { op: "Identity", inputs: &["looks"], outputs: &["pointer_memory"], settings: &[] },
        Node { op: "Identity", inputs: &["when"], outputs: &["pointer_memory_position_embeddings"], settings: &[] },
        Node { op: "Reshape", inputs: &["conditioned_features", "in rows"], outputs: &["in r"], settings: &[] },
        Node { op: "Transpose", inputs: &["in r"], outputs: &["in b"], settings: TURN },
        Node { op: "Reshape", inputs: &["in b", "in picture"], outputs: &["recalled"], settings: &[] },
    ] {
        recall.add(n);
    }
    recall.outputs = vec!["recalled".to_owned()];

    // What is remembered of a picture and of the mask found in it.
    let mut keep = open("memory_encoder")?;
    let mask = MASK as i64;
    keep.gives("pred_masks_high_res", &[("mask", Kind::F32, &[1, 1, mask, mask])]);
    set(&mut keep, vec![("in sides", ints(&[1, 1, side, side]))]);
    keep.add(Node { op: "Resize", inputs: &["mask", "", "", "in sides"], outputs: &["pred_masks_high_res"], settings: &[("mode", Setting::Text("linear")), ("coordinate_transformation_mode", Setting::Text("half_pixel"))] });
    last(&mut keep, &[("memory_tokens", "kept")]);

    // One memory after the other; and the oldest one gone, a new one at the end.
    let tokens: &[i64] = &[any, 1, DEEP as i64];
    let join = |outputs: &[(&str, Kind, &[i64])], weights: &[(&str, &Tensor)], nodes: &[Node]| Graph::read(&crate::onnx::model(&[("a", Kind::F32, tokens), ("b", Kind::F32, tokens)], outputs, weights, nodes));
    let axis: &[(&str, Setting)] = &[("axis", Setting::Int(0))];
    let both = join(&[("ab", Kind::F32, tokens)], &[], &[Node { op: "Concat", inputs: &["a", "b"], outputs: &["ab"], settings: axis }])?;
    let (from, to, zero) = (ints(&[PLACES as i64]), ints(&[i64::MAX]), ints(&[0]));
    let next = join(&[("ab", Kind::F32, tokens)], &[("from", &from), ("to", &to), ("zero", &zero)], &[
        Node { op: "Slice", inputs: &["a", "from", "to", "zero"], outputs: &["rest"], settings: &[] },
        Node { op: "Concat", inputs: &["rest", "b"], outputs: &["ab"], settings: axis },
    ])?;
    let mut all = [("look", look), ("find", find), ("recall", recall), ("keep", keep), ("both", both), ("next", next)];
    for (name, g) in &mut all {
        g.tidy().map_err(|e| format!("{name}: {e}"))?;
    }
    pack(&all)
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
