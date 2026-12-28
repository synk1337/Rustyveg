//! A graph being written, operation by operation, with the weights a network was published with.

use crate::onnx::{Graph, Node, Setting, port};
use crate::tensor::{Kind, Tensor};
use crate::weights::Weights;

pub(crate) struct Draft<'a> {
    pub g: Graph,
    pub weights: &'a Weights<'a>,
    /// For a graphics card: in halves, but for positions.
    pub halves: bool,
    made: usize,
}

impl<'a> Draft<'a> {
    /// What it is given (0: a side not known beforehand), and what it gives.
    pub fn new(weights: &'a Weights<'a>, halves: bool, given: &[(&str, Kind, &[i64])], gives: &[&str]) -> Draft<'a> {
        let inputs = given.iter().map(|(name, kind, shape)| ((*name).to_owned(), port(name, *kind, shape).0)).collect();
        let outputs = gives.iter().map(|n| (*n).to_owned()).collect();
        Draft { g: Graph { nodes: Vec::new(), weights: Vec::new(), inputs, outputs, fine: Vec::new() }, weights, halves, made: 0 }
    }

    /// An operation that gives one thing: its name.
    pub fn op(&mut self, op: &str, inputs: &[&str], settings: &[(&str, Setting)]) -> String {
        self.made += 1;
        let name = format!("n{}", self.made);
        self.g.add(Node { op, inputs, outputs: &[&name], settings });
        name
    }

    /// Small numbers of the graph itself.
    pub fn numbers(&mut self, name: &str, shape: &[usize], values: &[f32]) {
        if !self.g.weights.iter().any(|w| w.0 == name) {
            self.g.weights.push((name.to_owned(), Tensor::f32(shape, values)));
        }
    }

    /// A table of the graph itself: it is not rounded as what is learned.
    pub fn table(&mut self, name: &str, shape: &[usize], values: &[f32]) {
        self.numbers(name, shape, values);
        self.g.fine.push(name.to_owned());
    }

    pub fn learned(&mut self, name: &str, shape: &[usize]) -> Result<String, String> {
        if !self.g.weights.iter().any(|w| w.0 == name) {
            self.g.weights.push((name.to_owned(), self.weights.get(name, shape)?));
        }
        Ok(name.to_owned())
    }

    /// The numbers of what goes from one operation to the next.
    pub fn light(&mut self, x: &str) -> String {
        self.op("Cast", &[x], &[("to", Setting::Int(if self.halves { 10 } else { 1 }))])
    }

    /// Positions, in 32 bits.
    pub fn exact(&mut self, x: &str) -> String {
        if self.halves { self.op("Cast", &[x], &[("to", Setting::Int(1))]) } else { x.to_owned() }
    }

    pub fn times(&mut self, x: &str, by: f32) -> String {
        let name = format!("by {by}");
        self.numbers(&name, &[1], &[by]);
        self.op("Mul", &[x, &name], &[])
    }

    /// Whole numbers of the graph itself: their name.
    fn sides(&mut self, all: &[i64]) -> String {
        let name = format!("cut {all:?}");
        if !self.g.weights.iter().any(|w| w.0 == name) {
            self.g.weights.push((name.clone(), Tensor::i64(&[all.len()], all)));
        }
        name
    }

    pub fn cut(&mut self, x: &str, along: i64, sizes: &[i64]) -> Vec<String> {
        let name = self.sides(sizes);
        self.made += 1;
        let out: Vec<String> = (0..sizes.len()).map(|k| format!("n{} {k}", self.made)).collect();
        let outputs: Vec<&str> = out.iter().map(String::as_str).collect();
        self.g.add(Node { op: "Split", inputs: &[x, &name], outputs: &outputs, settings: &[("axis", Setting::Int(along))] });
        out
    }

    pub fn joined(&mut self, along: i64, all: &[&str]) -> String {
        self.op("Concat", all, &[("axis", Setting::Int(along))])
    }

    /// The same numbers under other sides (0: this one stays, -1: what is left).
    pub fn shaped(&mut self, x: &str, sides: &[i64]) -> String {
        let sides = self.sides(sides);
        self.op("Reshape", &[x, &sides], &[])
    }

    /// Its sides in another order.
    pub fn turned(&mut self, x: &str, order: &[i64]) -> String {
        self.op("Transpose", &[x], &[("perm", Setting::Ints(order))])
    }

    /// Those of `x` at these places along a side.
    pub fn picked(&mut self, x: &str, along: i64, places: &[i64]) -> String {
        let places = self.sides(places);
        self.op("Gather", &[x, &places], &[("axis", Setting::Int(along))])
    }

    pub fn both(&mut self, op: &str, a: &str, b: &str) -> String {
        self.op(op, &[a, b], &[])
    }

    /// Several tables of weights one after the other, as one of `shape`.
    pub fn stacked(&mut self, name: &str, all: &[String], shape: &[usize]) -> Result<String, String> {
        let each = shape.iter().product::<usize>() / all.len();
        let mut values = Vec::new();
        for table in all {
            values.extend(self.weights.get(table, &[each])?.floats());
        }
        self.numbers(name, shape, &values);
        Ok(name.to_owned())
    }

    /// A convolution without anything around it: `kernel` and `strides` for each side, `pads` before then after.
    pub fn convolved(&mut self, x: &str, weights: [&str; 2], kernel: &[i64], strides: &[i64], pads: &[i64], groups: i64) -> String {
        let [w, b] = weights;
        let inputs = if b.is_empty() { &[x, w][..] } else { &[x, w, b][..] };
        let settings = [("kernel_shape", Setting::Ints(kernel)), ("strides", Setting::Ints(strides)), ("pads", Setting::Ints(pads)), ("group", Setting::Int(groups))];
        self.op("Conv", inputs, &settings)
    }

    /// `x`, of sides `shape`, brought to a mean of 0 and a deviation of 1 as a whole for each of the first side, then
    /// scaled and moved by what `name` learned for each of the second one.
    pub fn level(&mut self, x: &str, name: &str, shape: &[i64], least: f32) -> Result<String, String> {
        self.numbers("one", &[1], &[1.0]);
        self.numbers("nothing", &[1], &[0.0]);
        let flat = self.shaped(x, &[shape[0], 1, -1]);
        let flat = self.op("InstanceNormalization", &[&flat, "one", "nothing"], &[("epsilon", Setting::Real(least))]);
        let x = self.shaped(&flat, shape);
        self.toned(&x, name, shape)
    }

    /// `x` scaled and moved by what `name` learned for each of its second side.
    pub fn toned(&mut self, x: &str, name: &str, shape: &[i64]) -> Result<String, String> {
        let mut sides = vec![1; shape.len()];
        sides[1] = shape[1] as usize;
        let (w, b) = (self.learned(&format!("{name}.weight"), &sides)?, self.learned(&format!("{name}.bias"), &sides)?);
        let x = self.both("Mul", x, &w);
        Ok(self.both("Add", &x, &b))
    }

    /// Half of `x` lets the other half through, along a side.
    pub fn gated(&mut self, x: &str, along: i64, half: i64) -> String {
        // The gate is opened before the cut: ONNX Runtime 1.24 takes `a · σ(b)`, both from the same cut, for `a · σ(a)`
        // (a "QuickGelu") on a graphics card.
        let gate = self.op("Sigmoid", &[x], &[]);
        let gate = self.cut(&gate, along, &[half, half]).swap_remove(1);
        let x = self.cut(x, along, &[half, half]).swap_remove(0);
        self.both("Mul", &x, &gate)
    }

    /// `x` (instants, one by one, numbers) as an LSTM of PyTorch hears it both ways, with a memory of `mind` numbers each
    /// way: (instants, one by one, both memories), or, for the `last` instant alone, (one by one, both).
    pub fn remembered(&mut self, x: &str, name: &str, from: usize, mind: usize, last: bool) -> Result<String, String> {
        // Its doors: in, forget, new, out. Those of ONNX: in, out, forget, new.
        let table = |kind: &str, wide: usize| -> Result<Vec<f32>, String> {
            let mut all = Vec::new();
            for way in ["", "_reverse"] {
                let t = self.weights.get(&format!("{name}.{kind}_l0{way}"), &[4, mind * wide])?.floats();
                for door in [0, 3, 1, 2] {
                    all.extend_from_slice(&t[door * mind * wide..][..mind * wide]);
                }
            }
            Ok(all)
        };
        let (heard, kept) = (table("weight_ih", from)?, table("weight_hh", mind)?);
        let bias = [table("bias_ih", 1)?, table("bias_hh", 1)?];
        // For each way, that of what is heard, then that of what is kept.
        let half = 4 * mind;
        let bias = [&bias[0][..half], &bias[1][..half], &bias[0][half..], &bias[1][half..]].concat();
        let names = ["heard", "kept", "bias"].map(|k| format!("{name} {k}"));
        self.numbers(&names[0], &[2, half, from], &heard);
        self.numbers(&names[1], &[2, half, mind], &kept);
        self.numbers(&names[2], &[2, 2 * half], &bias);
        let settings = [("hidden_size", Setting::Int(mind as i64)), ("direction", Setting::Text("bidirectional"))];
        self.made += 1;
        let out = format!("n{}", self.made);
        let outputs = if last { &["", &out][..] } else { &[&out[..]][..] };
        self.g.add(Node { op: "LSTM", inputs: &[x, &names[0], &names[1], &names[2]], outputs, settings: &settings });
        Ok(if last {
            let out = self.turned(&out, &[1, 0, 2]);
            self.shaped(&out, &[0, 2 * mind as i64])
        } else {
            let out = self.turned(&out, &[0, 2, 1, 3]);
            self.shaped(&out, &[0, 0, 2 * mind as i64])
        })
    }

    /// `x` through a table of weights, its last side `from` numbers, then `to`.
    pub fn crossed(&mut self, x: &str, name: &str, from: usize, to: usize, moved: bool) -> Result<String, String> {
        let t = self.weights.get(&format!("{name}.weight"), &[to, from])?.floats();
        let turned: Vec<f32> = (0..from * to).map(|i| t[i % to * from + i / to]).collect();
        let table = format!("{name} across");
        self.numbers(&table, &[from, to], &turned);
        let x = self.both("MatMul", x, &table);
        if !moved {
            return Ok(x);
        }
        let b = self.learned(&format!("{name}.bias"), &[to])?;
        Ok(self.both("Add", &x, &b))
    }
}
