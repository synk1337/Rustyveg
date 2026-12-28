//! Models in the ONNX format, a graph of operations in Protocol Buffers: written from nothing (for the
//! check of the engine, and its tests), or read to be changed ([`Graph`]).

use crate::tensor::{Kind, Tensor};

/// An operation: its name in ONNX, what it reads and writes, and its settings.
#[derive(Clone, Copy)]
pub struct Node<'a> {
    pub op: &'a str,
    pub inputs: &'a [&'a str],
    pub outputs: &'a [&'a str],
    pub settings: &'a [(&'a str, Setting<'a>)],
}

#[derive(Clone, Copy)]
pub enum Setting<'a> {
    Int(i64),
    Ints(&'a [i64]),
    Real(f32),
    Text(&'a str),
}

/// Fields of a Protocol Buffers message.
#[derive(Default)]
pub(crate) struct Fields(pub Vec<u8>);

impl Fields {
    fn varint(&mut self, mut n: u64) {
        while n >= 0x80 {
            self.0.push(n as u8 | 0x80);
            n >>= 7;
        }
        self.0.push(n as u8);
    }

    pub fn int(mut self, field: u64, n: i64) -> Fields {
        self.varint(field << 3);
        self.varint(n as u64);
        self
    }

    pub fn bytes(self, field: u64, bytes: &[u8]) -> Fields {
        let mut f = self.head(field, bytes.len());
        f.0.extend(bytes);
        f
    }

    /// What comes before the `size` bytes of a field.
    fn head(mut self, field: u64, size: usize) -> Fields {
        self.varint(field << 3 | 2);
        self.varint(size as u64);
        self
    }

    pub fn text(self, field: u64, text: &str) -> Fields {
        self.bytes(field, text.as_bytes())
    }

    fn inner(self, field: u64, inner: Fields) -> Fields {
        self.bytes(field, &inner.0)
    }

    fn followed(mut self, more: &Fields) -> Fields {
        self.0.extend(&more.0);
        self
    }

    pub fn each<T>(self, all: impl IntoIterator<Item = T>, add: impl Fn(Fields, T) -> Fields) -> Fields {
        all.into_iter().fold(self, add)
    }
}

/// A field of a message.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Value<'a> {
    Int(u64),
    /// Four or eight bytes.
    Word(&'a [u8]),
    Bytes(&'a [u8]),
}

impl<'a> Value<'a> {
    pub fn bytes(self) -> &'a [u8] {
        match self {
            Value::Int(_) => &[],
            Value::Word(b) | Value::Bytes(b) => b,
        }
    }

    pub fn text(self) -> String {
        String::from_utf8_lossy(self.bytes()).into_owned()
    }

    pub fn int(self) -> i64 {
        if let Value::Int(n) = self { n as i64 } else { 0 }
    }

    /// Whole numbers, one by one or packed together.
    pub fn ints(self) -> Vec<i64> {
        let Value::Bytes(mut b) = self else { return vec![self.int()] };
        std::iter::from_fn(|| varint(&mut b)).map(|n| n as i64).collect()
    }
}

fn varint(b: &mut &[u8]) -> Option<u64> {
    let mut n = 0;
    for shift in (0..64).step_by(7) {
        let (first, rest) = b.split_first()?;
        *b = rest;
        n |= u64::from(first & 127) << shift;
        if *first < 128 {
            return Some(n);
        }
    }
    None
}

/// The fields of a message; it stops where the message is damaged.
pub(crate) fn fields(mut b: &[u8]) -> impl Iterator<Item = (u64, Value<'_>)> {
    std::iter::from_fn(move || {
        let key = varint(&mut b)?;
        let size = match key & 7 {
            0 => return Some((key >> 3, Value::Int(varint(&mut b)?))),
            1 => 8,
            2 => usize::try_from(varint(&mut b)?).ok()?,
            5 => 4,
            _ => return None,
        };
        let (part, rest) = b.split_at_checked(size)?;
        b = rest;
        Some((key >> 3, if key & 7 == 2 { Value::Bytes(part) } else { Value::Word(part) }))
    })
}

impl Fields {
    /// A field as it was read.
    pub fn same(mut self, field: u64, value: Value) -> Fields {
        match value {
            Value::Int(n) => self.int(field, n as i64),
            Value::Bytes(b) => self.bytes(field, b),
            Value::Word(b) => {
                self.varint(field << 3 | if b.len() == 4 { 5 } else { 1 });
                self.0.extend(b);
                self
            }
        }
    }
}

pub(crate) fn kind_of(element: i64) -> Option<Kind> {
    [Kind::F32, Kind::U8, Kind::I32, Kind::I64, Kind::Bool, Kind::F16].into_iter().find(|k| self::element(*k) == element)
}

/// The numbers of a `TensorProto`, with their name.
pub(crate) fn tensor(message: &[u8]) -> Result<(String, Tensor), String> {
    let (mut name, mut shape, mut kind, mut raw, mut floats, mut ints) = (String::new(), Vec::new(), None, None, Vec::new(), Vec::new());
    for (field, v) in fields(message) {
        match field {
            1 => shape.extend(v.ints().into_iter().map(|n| n as usize)),
            2 => kind = kind_of(v.int()),
            4 => floats.extend_from_slice(v.bytes()),
            5 | 7 => ints.extend(v.ints()),
            8 => name = v.text(),
            9 => raw = Some(v.bytes()),
            _ => {}
        }
    }
    let kind = kind.ok_or_else(|| format!("{name}: numbers of an unknown kind"))?;
    let mut t = Tensor::zeros(kind, &shape);
    let narrow: Vec<u8> = match raw {
        Some(raw) => raw.to_vec(),
        None if kind == Kind::F32 => floats,
        None => ints.iter().flat_map(|n| n.to_le_bytes().into_iter().take(kind.bytes())).collect(),
    };
    if narrow.len() != t.bytes().len() {
        return Err(format!("{name}: {} bytes for {shape:?}", narrow.len()));
    }
    t.bytes_mut().copy_from_slice(&narrow);
    Ok((name, t))
}

/// Numbers as a `TensorProto`.
pub(crate) fn weight(name: &str, t: &Tensor) -> Fields {
    Fields::default().each(t.shape(), |f, &side| f.int(1, side as i64)).int(2, element(t.kind())).text(8, name).bytes(9, t.bytes())
}

/// A model read to be changed.
pub(crate) struct Graph {
    pub nodes: Vec<Op>,
    pub weights: Vec<(String, Tensor)>,
    /// Its inputs, as they were read, by their names.
    pub inputs: Vec<(String, Vec<u8>)>,
    pub outputs: Vec<String>,
    /// Weights that are never rounded to eight bits.
    pub fine: Vec<String>,
}

/// An operation of a [`Graph`].
pub(crate) struct Op {
    pub op: String,
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
    /// Its settings, and where it is from, as they were read.
    rest: Fields,
}

impl Op {
    fn read(message: &[u8]) -> Op {
        let mut op = Op { op: String::new(), inputs: Vec::new(), outputs: Vec::new(), rest: Fields::default() };
        for (field, v) in fields(message) {
            match field {
                1 => op.inputs.push(v.text()),
                2 => op.outputs.push(v.text()),
                4 => op.op = v.text(),
                5 | 7 => op.rest = op.rest.same(field, v),
                // Its name and its description.
                _ => {}
            }
        }
        op
    }

    /// The names it reads without saying so, in the graphs of its settings.
    fn hidden_inputs(&self) -> Vec<String> {
        const GRAPH: u64 = 6;
        let graphs = fields(&self.rest.0).filter(|f| f.0 == 5).flat_map(|(_, v)| fields(v.bytes())).filter(|f| f.0 == GRAPH);
        let of = |graph: &[u8]| {
            let (mut read, mut made) = (Vec::new(), Vec::new());
            for (field, v) in fields(graph) {
                match field {
                    1 => {
                        let n = Op::read(v.bytes());
                        read.extend(n.hidden_inputs());
                        read.extend(n.inputs);
                        made.extend(n.outputs);
                    }
                    5 => made.extend(fields(v.bytes()).filter(|f| f.0 == 8).map(|f| f.1.text())),
                    // What a branch gives may come from outside as it is.
                    12 => read.extend(fields(v.bytes()).filter(|f| f.0 == 1).map(|f| f.1.text())),
                    _ => {}
                }
            }
            read.retain(|n| !made.contains(n));
            read
        };
        graphs.flat_map(|(_, g)| of(g.bytes())).collect()
    }
}

impl Graph {
    pub fn read(model: &[u8]) -> Result<Graph, String> {
        let graphs: Vec<Value> = fields(model).filter(|f| f.0 == 7).map(|f| f.1).collect();
        if graphs.is_empty() {
            return Err("not a model".to_owned());
        }
        let mut g = Graph { nodes: Vec::new(), weights: Vec::new(), inputs: Vec::new(), outputs: Vec::new(), fine: Vec::new() };
        let name = |b: &[u8]| fields(b).find(|f| f.0 == 1).map(|(_, v)| v.text()).unwrap_or_default();
        for (field, v) in graphs.iter().flat_map(|g| fields(g.bytes())) {
            match field {
                1 => g.nodes.push(Op::read(v.bytes())),
                5 => g.weights.push(tensor(v.bytes())?),
                11 => g.inputs.push((name(v.bytes()), v.bytes().to_vec())),
                12 => g.outputs.push(name(v.bytes())),
                _ => {}
            }
        }
        Ok(g)
    }

    /// Takes in another graph, whose names get `prefix` before them, but for those of `same`: they are
    /// those of this one.
    pub fn take(&mut self, mut other: Graph, prefix: &str, same: &[(&str, &str)]) -> Result<(), String> {
        let named = |name: &mut String| {
            if let Some((_, here)) = same.iter().find(|s| s.0 == *name) {
                *name = (*here).to_owned();
            } else if !name.is_empty() {
                name.insert_str(0, prefix);
            }
        };
        for n in &mut other.nodes {
            if !n.hidden_inputs().is_empty() {
                return Err(format!("{}: reads names out of reach", n.op));
            }
            n.inputs.iter_mut().chain(&mut n.outputs).for_each(named);
        }
        other.weights.iter_mut().for_each(|w| named(&mut w.0));
        self.nodes.append(&mut other.nodes);
        self.weights.append(&mut other.weights);
        Ok(())
    }

    /// Adds an operation; [`tidy`](Self::tidy) puts it in its place.
    pub fn add(&mut self, n: Node) {
        self.nodes.push(Op::read(&node(&n).0));
    }

    /// The input `name` is no longer given: something makes it. Another one is, of this shape (0: not
    /// known beforehand).
    pub fn gives(&mut self, name: &str, instead: &[(&str, Kind, &[i64])]) {
        self.inputs.retain(|i| i.0 != name);
        self.inputs.extend(instead.iter().map(|(n, kind, shape)| ((*n).to_owned(), port(n, *kind, shape).0)));
    }

    /// Lets go of what no output needs, and puts the operations in an order where each comes after what
    /// it reads.
    pub fn tidy(&mut self) -> Result<(), String> {
        let mut makes = std::collections::HashMap::new();
        for (i, n) in self.nodes.iter().enumerate() {
            makes.extend(n.outputs.iter().map(|o| (o.clone(), i)));
        }
        let known: std::collections::HashSet<&str> = self.weights.iter().map(|w| w.0.as_str()).chain(self.inputs.iter().map(|i| i.0.as_str())).collect();
        // 0: not seen yet, 1: what it reads is being placed, 2: placed.
        let mut state = vec![0u8; self.nodes.len()];
        let mut order = Vec::new();
        let mut used = std::collections::HashSet::new();
        let mut todo: Vec<(String, bool)> = self.outputs.iter().rev().map(|o| (o.clone(), false)).collect();
        while let Some((name, placed)) = todo.pop() {
            let Some(&i) = makes.get(&name) else {
                if !name.is_empty() && !known.contains(name.as_str()) {
                    return Err(format!("nothing makes {name}"));
                }
                used.insert(name);
                continue;
            };
            if placed {
                if state[i] == 1 {
                    state[i] = 2;
                    order.push(i);
                }
            } else if state[i] == 0 {
                state[i] = 1;
                todo.push((name, true));
                let n = &self.nodes[i];
                todo.extend(n.inputs.iter().cloned().chain(n.hidden_inputs()).map(|n| (n, false)));
            }
        }
        let mut all: Vec<Option<Op>> = std::mem::take(&mut self.nodes).into_iter().map(Some).collect();
        self.nodes = order.into_iter().filter_map(|i| all[i].take()).collect();
        self.weights.retain(|w| used.contains(&w.0));
        Ok(())
    }

    /// The model without its weights: they come after it ([`with_weights`]).
    pub fn without_weights(&self) -> Vec<u8> {
        let graph = Fields::default()
            .each(&self.nodes, |f, n| f.inner(1, Fields::default().each(&n.inputs, |f, i| f.text(1, i)).each(&n.outputs, |f, o| f.text(2, o)).text(4, &n.op).followed(&n.rest)))
            .text(2, "rustyveg")
            .each(&self.inputs, |f, (_, port)| f.bytes(11, port))
            .each(&self.outputs, |f, o| f.inner(12, Fields::default().text(1, o)));
        whole(graph).0
    }
}

/// A model whose weights were taken out, and its weights ([`weight`]): two halves of a message are one.
pub(crate) fn with_weights(model: Vec<u8>, weights: &[Vec<u8>]) -> Vec<u8> {
    let heads: Vec<Fields> = weights.iter().map(|w| Fields::default().head(5, w.len())).collect();
    let size = weights.iter().zip(&heads).map(|(w, head)| w.len() + head.0.len()).sum();
    let mut out = Fields(model).head(7, size);
    out.0.reserve_exact(size);
    for (w, head) in weights.iter().zip(&heads) {
        out.0.extend(&head.0);
        out.0.extend(w);
    }
    out.0
}

fn whole(graph: Fields) -> Fields {
    Fields::default().int(1, 8).text(2, "rustyveg").inner(7, graph).inner(8, Fields::default().text(1, "").int(2, 17)).inner(8, Fields::default().text(1, "com.microsoft").int(2, 1))
}

fn element(kind: Kind) -> i64 {
    match kind {
        Kind::F32 => 1,
        Kind::U8 => 2,
        Kind::I32 => 6,
        Kind::I64 => 7,
        Kind::Bool => 9,
        Kind::F16 => 10,
    }
}

/// An input or an output; a side of 0 is not known beforehand.
pub(crate) fn port(name: &str, kind: Kind, shape: &[i64]) -> Fields {
    let sides = Fields::default().each(shape, |f, &side| f.inner(1, if side > 0 { Fields::default().int(1, side) } else { Fields::default().text(2, "any") }));
    let tensor = Fields::default().int(1, element(kind)).inner(2, sides);
    Fields::default().text(1, name).inner(2, Fields::default().inner(1, tensor))
}

fn node(n: &Node) -> Fields {
    let (domain, op) = n.op.split_once(':').unwrap_or(("", n.op));
    let node = Fields::default().each(n.inputs, |f, i| f.text(1, i)).each(n.outputs, |f, o| f.text(2, o)).text(3, n.outputs[0]).text(4, op);
    let node = if domain.is_empty() { node } else { node.text(7, domain) };
    node.each(n.settings, |f, (name, setting)| {
        let s = Fields::default().text(1, name);
        f.inner(5, match *setting {
            Setting::Int(v) => s.int(3, v).int(20, 2),
            Setting::Text(v) => s.text(4, v).int(20, 3),
            Setting::Real(v) => s.same(2, Value::Word(&v.to_le_bytes())).int(20, 1),
            Setting::Ints(all) => s.each(all, |f, &v| f.int(8, v)).int(20, 7),
        })
    })
}

/// The bytes of a model.
pub fn model(inputs: &[(&str, Kind, &[i64])], outputs: &[(&str, Kind, &[i64])], weights: &[(&str, &Tensor)], nodes: &[Node]) -> Vec<u8> {
    let graph = Fields::default()
        .each(nodes, |f, n| f.inner(1, node(n)))
        .text(2, "rustyveg")
        .each(weights, |f, (name, t)| f.inner(5, weight(name, t)))
        .each(inputs, |f, (name, kind, shape)| f.inner(11, port(name, *kind, shape)))
        .each(outputs, |f, (name, kind, shape)| f.inner(12, port(name, *kind, shape)));
    whole(graph).0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_take_seven_bits_a_byte() {
        assert_eq!(Fields::default().int(1, 300).0, [0x08, 0xac, 0x02]);
        assert_eq!(Fields::default().text(2, "ab").0, [0x12, 2, b'a', b'b']);
        assert_eq!(Fields::default().int(20, 7).0, [0xa0, 0x01, 7]);
        assert_eq!(Fields::default().int(1, -1).0.len(), 11, "a negative number takes ten bytes");
    }
}
