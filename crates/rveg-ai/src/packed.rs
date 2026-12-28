//! Several models in one file, made small: their weights are rounded to eight bits, a scale for each
//! number they give. The engine makes whole models of them again when it reads the file, in halves (16
//! bits) for a graphics card, in 32 bits for a processor.
//!
//! The file: [`MARK`], the length of its table and the table itself (JSON), then what the table tells
//! the places of.

use serde::{Deserialize, Serialize};

use crate::onnx::{Fields, Graph, Value, fields, kind_of, tensor, weight, with_weights};
use crate::tensor::{Kind, Tensor};

const MARK: &[u8; 8] = b"RVMODEL1";

/// Fewer numbers than this are kept as halves: there is little to gain, and they matter more.
const FEW: usize = 4096;

#[derive(Serialize, Deserialize)]
struct Part {
    name: String,
    /// Where its operations are.
    graph: (usize, usize),
    /// The one for halves, when it says itself what stays in 32 bits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    halves: Option<(usize, usize)>,
    weights: Vec<Weight>,
}

#[derive(Serialize, Deserialize)]
struct Weight {
    name: String,
    shape: Vec<usize>,
    stored: Stored,
    at: usize,
    len: usize,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Stored {
    Halves,
    /// The scale of each number given (32 bits), then the weights, along their first side (`true`) or
    /// their last one.
    Eighths(bool),
    /// The same with a scale for each line: all their sides but the last.
    Rows,
    Same(Kind),
}

pub(crate) fn half(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = (bits >> 16 & 0x8000) as u16;
    let v = v.abs();
    if v.is_nan() {
        return 0x7e00;
    }
    // Further than halves go: as far as they do.
    if v >= 65504.0 {
        return sign | if v.is_infinite() { 0x7c00 } else { 0x7bff };
    }
    if v < 6.103_515_6e-5 {
        return sign | (v * 16_777_216.0).round_ties_even() as u16;
    }
    let bits = v.to_bits();
    let (kept, rest) = (bits >> 13, bits & 0x1fff);
    let up = rest > 0x1000 || rest == 0x1000 && kept & 1 == 1;
    sign | (kept - (112 << 10) + u32::from(up)) as u16
}

pub(crate) fn whole(h: u16) -> f32 {
    let (sign, exponent, rest) = (u32::from(h & 0x8000) << 16, u32::from(h >> 10 & 31), u32::from(h & 0x3ff));
    let v = match exponent {
        0 => rest as f32 / 16_777_216.0,
        31 => f32::from_bits(0x7f80_0000 | rest << 13),
        e => f32::from_bits((e + 112) << 23 | rest << 13),
    };
    f32::from_bits(v.to_bits() | sign)
}

/// Numbers in halves.
pub(crate) fn halved(t: &Tensor) -> Tensor {
    match t.as_f32() {
        Some(v) => Tensor::f16(t.shape(), &v.iter().map(|v| half(*v)).collect::<Vec<_>>()),
        None => t.clone(),
    }
}

/// How they are to be rounded: a scale for each number the weights give. `None`: they stay.
fn along(t: &Tensor) -> Option<Stored> {
    let n = t.shape().iter().product::<usize>();
    match t.shape() {
        // Of a product of tables, the columns; of a convolution, its filters.
        [_, _] if n >= FEW => Some(Stored::Eighths(false)),
        // Of what remembers, the lines.
        [_, _, wide] if n >= FEW && *wide >= 64 => Some(Stored::Rows),
        [filters, ..] if t.shape().len() == 4 && n >= FEW && n / filters >= 64 => Some(Stored::Eighths(true)),
        _ => None,
    }
}

/// For each number of a table of weights, which scale it has.
fn scale_of(shape: &[usize], stored: Stored) -> (usize, impl Fn(usize) -> usize) {
    let n = shape.iter().product::<usize>();
    let last = shape.last().map_or(1, |n| (*n).max(1));
    let (scales, by_line) = match stored {
        Stored::Eighths(true) => (shape[0], true),
        Stored::Rows => (n / last, true),
        _ => (last, false),
    };
    let each = (n / scales.max(1)).max(1);
    (scales, move |i| if by_line { i / each } else { i % scales })
}

/// `fine`: not to eight bits.
fn rounded(t: &Tensor, fine: bool) -> (Stored, Vec<u8>) {
    let Some(v) = t.as_f32() else { return (Stored::Same(t.kind()), t.bytes().to_vec()) };
    let Some(stored) = along(t).filter(|_| !fine) else { return (Stored::Halves, halved(t).bytes().to_vec()) };
    let (scales, of) = scale_of(t.shape(), stored);
    let mut most = vec![0f32; scales];
    for (i, v) in v.iter().enumerate() {
        most[of(i)] = most[of(i)].max(v.abs());
    }
    let scale: Vec<f32> = most.iter().map(|m| if *m > 0.0 { m / 127.0 } else { 1.0 }).collect();
    let mut out: Vec<u8> = scale.iter().flat_map(|s| s.to_le_bytes()).collect();
    out.extend(v.iter().enumerate().map(|(i, v)| (v / scale[of(i)]).round() as i8 as u8));
    (stored, out)
}

/// Models in one file, each with its name.
pub(crate) fn pack<'a>(models: impl IntoIterator<Item = (&'a str, Graph)>) -> Result<Vec<u8>, String> {
    pack_with(&models.into_iter().map(|(name, g)| (name, g, None)).collect::<Vec<_>>())
}

/// The same with, for some of them, a graph written for halves: it has the same weights.
pub(crate) fn pack_with(models: &[(&str, Graph, Option<Graph>)]) -> Result<Vec<u8>, String> {
    let mut data: Vec<u8> = Vec::new();
    // What several of them have is there once.
    let mut there = std::collections::HashMap::new();
    let mut put = |bytes: &[u8]| {
        *there.entry(bytes.to_vec()).or_insert_with(|| {
            data.extend_from_slice(bytes);
            (data.len() - bytes.len(), bytes.len())
        })
    };
    let parts: Vec<Part> = models.iter().map(|(name, g, halves)| {
        let graph = put(&g.without_weights());
        let halves = halves.as_ref().map(|g| put(&g.without_weights()));
        let weights = g.weights.iter().map(|(name, t)| {
            let (stored, bytes) = rounded(t, g.fine.contains(name));
            let (at, len) = put(&bytes);
            Weight { name: name.clone(), shape: t.shape().to_vec(), stored, at, len }
        }).collect();
        Part { name: (*name).to_owned(), graph, halves, weights }
    }).collect();
    let table = serde_json::to_vec(&parts).map_err(|e| e.to_string())?;
    let mut out = MARK.to_vec();
    out.extend((table.len() as u32).to_le_bytes());
    out.extend(table);
    out.extend(data);
    Ok(out)
}

/// The model `name` of such a file, whole; in `halves`, or in 32 bits.
pub(crate) fn unpack(file: &[u8], name: &str, halves: bool) -> Result<Vec<u8>, String> {
    let broken = || "the file of the models is damaged".to_owned();
    let rest = file.strip_prefix(MARK).ok_or_else(broken)?;
    let (len, rest) = rest.split_first_chunk::<4>().ok_or_else(broken)?;
    let (table, data) = rest.split_at_checked(u32::from_le_bytes(*len) as usize).ok_or_else(broken)?;
    let parts: Vec<Part> = serde_json::from_slice(table).map_err(|_| broken())?;
    let part = parts.into_iter().find(|p| p.name == name).ok_or_else(|| format!("no model {name}"))?;
    let piece = |at: usize, len: usize| data.get(at..at.checked_add(len)?);
    let ready = part.halves.filter(|_| halves);
    let (at, len) = ready.unwrap_or(part.graph);
    let graph = piece(at, len).ok_or_else(broken)?;
    let scales = scales_of(graph);
    let weights = each(&part.weights, |w| {
        let t = read(&w.shape, w.stored, piece(w.at, w.len)?, halves && !scales.contains(&w.name))?;
        Some(weight(&w.name, &t).0)
    });
    let weights = weights.into_iter().collect::<Option<Vec<_>>>().ok_or_else(broken)?;
    let graph = if halves && ready.is_none() { in_halves(graph, &scales).0 } else { graph.to_vec() };
    Ok(with_weights(graph, &weights))
}

/// What `f` gives for each of `all`, in order, on several processors: there are tens of millions of
/// weights, and someone waits.
fn each<T: Sync, R: Send>(all: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let some = || {
        let mine = std::iter::repeat_with(|| next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)).map_while(|i| Some((i, f(all.get(i)?))));
        mine.collect::<Vec<_>>()
    };
    let mut done = std::thread::scope(|s| {
        let others: Vec<_> = (1..std::thread::available_parallelism().map_or(1, |n| n.get().min(8))).map(|_| s.spawn(some)).collect();
        let mut done = some();
        for other in others {
            done.extend(other.join().unwrap_or_else(|e| std::panic::resume_unwind(e)));
        }
        done
    });
    done.sort_unstable_by_key(|d| d.0);
    done.into_iter().map(|d| d.1).collect()
}

/// Weights as they are given to the engine: in `halves`, or in 32 bits.
fn read(shape: &[usize], stored: Stored, bytes: &[u8], halves: bool) -> Option<Tensor> {
    let n = shape.iter().try_fold(1usize, |n, side| n.checked_mul(*side))?;
    let halves_of = |b: &[u8]| b.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect::<Vec<u16>>();
    match stored {
        Stored::Halves => {
            let v = halves_of(bytes);
            (v.len() == n).then(|| if halves { Tensor::f16(shape, &v) } else { Tensor::f32(shape, &v.iter().map(|h| whole(*h)).collect::<Vec<_>>()) })
        }
        Stored::Eighths(_) | Stored::Rows => {
            if shape.is_empty() || n == 0 {
                return None;
            }
            let (scales, of) = scale_of(shape, stored);
            let (scale, v) = bytes.split_at_checked(scales * 4)?;
            let scale: Vec<f32> = scale.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
            let all = v.iter().enumerate().map(|(i, v)| f32::from(*v as i8) * scale[of(i)]);
            (v.len() == n).then(|| if halves { Tensor::f16(shape, &all.map(half).collect::<Vec<_>>()) } else { Tensor::f32(shape, &all.collect::<Vec<_>>()) })
        }
        Stored::Same(kind) => {
            let mut t = Tensor::zeros(kind, shape);
            (bytes.len() == t.bytes().len()).then(|| t.bytes_mut().copy_from_slice(bytes))?;
            Some(t)
        }
    }
}

const FLOATS: i64 = 1;
const HALVES: i64 = 10;

/// The numbers that stay in 32 bits whatever the others are: the scales of a resizing.
fn scales_of(model: &[u8]) -> std::collections::HashSet<String> {
    let graphs = fields(model).filter(|f| f.0 == 7);
    let nodes = graphs.flat_map(|(_, g)| fields(g.bytes())).filter(|f| f.0 == 1);
    let scales = nodes.filter(|(_, n)| fields(n.bytes()).any(|f| f.0 == 4 && f.1.bytes() == b"Resize"));
    scales.filter_map(|(_, n)| fields(n.bytes()).filter(|f| f.0 == 1).nth(2)).map(|(_, v)| v.text()).filter(|n| !n.is_empty()).collect()
}

/// A message with some of its fields changed.
fn changed(message: &[u8], mut change: impl FnMut(u64, Value) -> Option<Fields>) -> Fields {
    fields(message).fold(Fields::default(), |f, (field, v)| match change(field, v) {
        Some(inner) => f.bytes(field, &inner.0),
        None => f.same(field, v),
    })
}

/// A model with halves everywhere it had numbers in 32 bits.
fn in_halves(model: &[u8], scales: &std::collections::HashSet<String>) -> Fields {
    changed(model, |field, v| (field == 7).then(|| graph_in_halves(v.bytes(), scales)))
}

fn graph_in_halves(graph: &[u8], scales: &std::collections::HashSet<String>) -> Fields {
    changed(graph, |field, v| match field {
        1 => Some(op_in_halves(v.bytes(), scales)),
        5 => Some(tensor_in_halves(v.bytes())),
        // Its inputs, its outputs and what goes between: their type, then that of their numbers.
        11..=13 => Some(changed(v.bytes(), |field, v| (field == 2).then(|| changed(v.bytes(), |field, v| (field == 1).then(|| typed(v.bytes(), 1)))))),
        _ => None,
    })
}

/// A message whose field `at` tells a kind of numbers.
fn typed(message: &[u8], at: u64) -> Fields {
    fields(message).fold(Fields::default(), |f, (field, v)| if field == at && v == Value::Int(FLOATS as u64) { f.int(field, HALVES) } else { f.same(field, v) })
}

fn tensor_in_halves(message: &[u8]) -> Fields {
    let floats = fields(message).any(|(field, v)| field == 2 && kind_of(v.int()) == Some(Kind::F32));
    match tensor(message) {
        Ok((name, t)) if floats => weight(&name, &halved(&t)),
        _ => changed(message, |_, _| None),
    }
}

fn op_in_halves(message: &[u8], scales: &std::collections::HashSet<String>) -> Fields {
    if fields(message).any(|(field, v)| field == 2 && scales.contains(&v.text())) {
        return changed(message, |_, _| None);
    }
    let cast = fields(message).any(|(field, v)| field == 4 && v.bytes() == b"Cast");
    changed(message, |field, v| {
        (field == 5).then(|| {
            let to = cast && fields(v.bytes()).any(|(field, v)| field == 1 && v.bytes() == b"to");
            let setting = changed(v.bytes(), |field, v| match field {
                5 => Some(tensor_in_halves(v.bytes())),
                6 => Some(graph_in_halves(v.bytes(), scales)),
                _ => None,
            });
            if to { typed(&setting.0, 3) } else { setting }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::onnx::{Node, Setting, model, port};

    #[test]
    fn halves_go_and_come_back() {
        for h in 0..=u16::MAX {
            let v = whole(h);
            assert!(v.is_nan() || half(v) == h, "{h:#x} is {v}");
        }
        assert_eq!([half(1.0), half(-2.0), half(1e9), half(1e-9), half(f32::INFINITY)], [0x3c00, 0xc000, 0x7bff, 0, 0x7c00]);
        // To the nearest one.
        assert_eq!([half(1.0 + 0.4 / 1024.0), half(1.0 + 0.6 / 1024.0), half(0.99999)], [0x3c00, 0x3c01, 0x3c00]);
    }

    fn table() -> Tensor {
        Tensor::f32(&[64, 80], &(0..64 * 80).map(|i| ((i * 37 % 101) as f32 - 50.0) * (1.0 + (i % 80) as f32)).collect::<Vec<_>>())
    }

    fn small() -> Vec<u8> {
        let (bias, sizes) = (Tensor::f32(&[80], &[0.5; 80]), Tensor::i64(&[2], &[-1, 80]));
        let nodes = [
            Node { op: "MatMul", inputs: &["x", "table"], outputs: &["a"], settings: &[] },
            Node { op: "Relu", inputs: &["a"], outputs: &["unused"], settings: &[] },
            Node { op: "Add", inputs: &["a", "bias"], outputs: &["b"], settings: &[] },
            Node { op: "Cast", inputs: &["b"], outputs: &["c"], settings: &[("to", Setting::Int(1))] },
            Node { op: "Reshape", inputs: &["c", "sizes"], outputs: &["y"], settings: &[] },
        ];
        model(&[("x", Kind::F32, &[1, 64])], &[("y", Kind::F32, &[1, 80]), ("unused", Kind::F32, &[1, 80])], &[("table", &table()), ("bias", &bias), ("sizes", &sizes)], &nodes)
    }

    #[test]
    fn a_model_is_packed_and_made_whole_again() {
        let mut g = Graph::read(&small()).unwrap();
        g.outputs.retain(|o| o != "unused");
        // Out of order, as after a change.
        g.nodes.reverse();
        g.tidy().unwrap();
        assert_eq!(g.nodes.iter().map(|n| n.op.as_str()).collect::<Vec<_>>(), ["MatMul", "Add", "Cast", "Reshape"]);
        let file = pack(vec![("other", Graph::read(&small()).unwrap()), ("small", g)]).unwrap();
        // Both have the same table: it is there once, on 8 bits.
        assert!((64 * 80..2 * 64 * 80).contains(&file.len()), "{}", file.len());
        for halves in [false, true] {
            let kind = if halves { Kind::F16 } else { Kind::F32 };
            let g = Graph::read(&unpack(&file, "small", halves).unwrap()).unwrap();
            assert_eq!((g.nodes.len(), &g.outputs[..]), (4, &["y".to_owned()][..]));
            assert_eq!(g.inputs, [("x".to_owned(), port("x", kind, &[1, 64]).0)]);
            let find = |name: &str| &g.weights.iter().find(|w| w.0 == name).unwrap().1;
            assert_eq!((find("table").kind(), find("bias").kind(), find("sizes").as_i64()), (kind, kind, Some(&[-1i64, 80][..])));
            let all: Vec<f32> = match find("table").as_f16() {
                Some(v) => v.iter().map(|h| whole(*h)).collect(),
                None => find("table").as_f32().unwrap().to_vec(),
            };
            for (i, (got, want)) in all.iter().zip(table().as_f32().unwrap()).enumerate() {
                let most = 50.0 * (1.0 + (i % 80) as f32);
                assert!((got - want).abs() <= most / 254.0 * 1.2, "{got} for {want}");
            }
        }
        assert!(unpack(&file, "missing", false).is_err());
        assert!(unpack(b"RVMODEL1\xff\xff\xff\xff", "small", false).is_err());
        assert!((0..file.len()).step_by(997).all(|n| unpack(&file[..n], "small", true).is_err()));
    }

    #[test]
    fn what_nothing_makes_is_told() {
        let mut g = Graph::read(&small()).unwrap();
        g.gives("x", &[("z", Kind::F32, &[1, 64])]);
        assert_eq!(g.tidy(), Err("nothing makes x".to_owned()));
        g.nodes.clear();
        g.gives("z", &[("x", Kind::F32, &[1, 64])]);
        g.add(Node { op: "Identity", inputs: &["x"], outputs: &["y"], settings: &[] });
        g.outputs.truncate(1);
        assert_eq!(g.tidy(), Ok(()));
        assert!(g.weights.is_empty());
    }
}
