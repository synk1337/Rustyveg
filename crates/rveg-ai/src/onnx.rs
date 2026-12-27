//! Writes small models in the ONNX format, for the check of the engine and for its tests: a graph of
//! operations in Protocol Buffers.

use crate::tensor::{Kind, Tensor};

/// An operation: its name in ONNX, what it reads and writes, and its whole-number settings.
pub struct Node<'a> {
    pub op: &'a str,
    pub inputs: &'a [&'a str],
    pub outputs: &'a [&'a str],
    pub ints: &'a [(&'a str, &'a [i64])],
}

/// Fields of a Protocol Buffers message.
#[derive(Default)]
struct Fields(Vec<u8>);

impl Fields {
    fn varint(&mut self, mut n: u64) {
        while n >= 0x80 {
            self.0.push(n as u8 | 0x80);
            n >>= 7;
        }
        self.0.push(n as u8);
    }

    fn int(mut self, field: u64, n: i64) -> Fields {
        self.varint(field << 3);
        self.varint(n as u64);
        self
    }

    fn bytes(mut self, field: u64, bytes: &[u8]) -> Fields {
        self.varint(field << 3 | 2);
        self.varint(bytes.len() as u64);
        self.0.extend(bytes);
        self
    }

    fn text(self, field: u64, text: &str) -> Fields {
        self.bytes(field, text.as_bytes())
    }

    fn inner(self, field: u64, inner: Fields) -> Fields {
        self.bytes(field, &inner.0)
    }

    fn each<T>(self, all: impl IntoIterator<Item = T>, add: impl Fn(Fields, T) -> Fields) -> Fields {
        all.into_iter().fold(self, add)
    }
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
fn port(name: &str, kind: Kind, shape: &[i64]) -> Fields {
    let sides = Fields::default().each(shape, |f, &side| f.inner(1, if side > 0 { Fields::default().int(1, side) } else { Fields::default().text(2, "any") }));
    let tensor = Fields::default().int(1, element(kind)).inner(2, sides);
    Fields::default().text(1, name).inner(2, Fields::default().inner(1, tensor))
}

/// The bytes of a model.
pub fn model(inputs: &[(&str, Kind, &[i64])], outputs: &[(&str, Kind, &[i64])], weights: &[(&str, &Tensor)], nodes: &[Node]) -> Vec<u8> {
    const INTS: i64 = 7;
    let graph = Fields::default()
        .each(nodes, |f, n| {
            let node = Fields::default().each(n.inputs, |f, i| f.text(1, i)).each(n.outputs, |f, o| f.text(2, o)).text(3, n.outputs[0]).text(4, n.op);
            f.inner(1, node.each(n.ints, |f, (name, values)| f.inner(5, Fields::default().text(1, name).each(*values, |f, &v| f.int(8, v)).int(20, INTS))))
        })
        .text(2, "rustyveg")
        .each(weights, |f, (name, t)| f.inner(5, Fields::default().each(t.shape(), |f, &side| f.int(1, side as i64)).int(2, element(t.kind())).text(8, name).bytes(9, t.bytes())))
        .each(inputs, |f, (name, kind, shape)| f.inner(11, port(name, *kind, shape)))
        .each(outputs, |f, (name, kind, shape)| f.inner(12, port(name, *kind, shape)));
    Fields::default().int(1, 8).text(2, "rustyveg").inner(7, graph).inner(8, Fields::default().text(1, "").int(2, 17)).0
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
