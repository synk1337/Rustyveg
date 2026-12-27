//! Tables of numbers, as models take and give them.

use serde::{Deserialize, Serialize};

/// The numbers of a table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    F32,
    /// Half as wide: twice as fast on most graphics cards.
    F16,
    I32,
    I64,
    U8,
    Bool,
}

impl Kind {
    pub fn bytes(self) -> usize {
        match self {
            Kind::I64 => 8,
            Kind::F32 | Kind::I32 => 4,
            Kind::F16 => 2,
            Kind::U8 | Kind::Bool => 1,
        }
    }
}

/// Memory where any number may be placed, read from a pipe as bytes.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Memory {
    words: Vec<u64>,
    len: usize,
}

impl Memory {
    pub fn zeros(len: usize) -> Memory {
        Memory { words: vec![0; len.div_ceil(8)], len }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn bytes(&self) -> &[u8] {
        // SAFETY: the words hold at least `len` bytes, and any byte of them can be read.
        unsafe { std::slice::from_raw_parts(self.words.as_ptr().cast(), self.len) }
    }

    pub fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: the same, and any bytes make valid words.
        unsafe { std::slice::from_raw_parts_mut(self.words.as_mut_ptr().cast(), self.len) }
    }
}

/// Numbers that are nothing but their bits, no wider than a word.
trait Plain: Copy {}
impl Plain for f32 {}
impl Plain for i32 {}
impl Plain for i64 {}
impl Plain for u16 {}

/// A table of numbers: its sides, the last one the fastest.
#[derive(Clone, Debug, PartialEq)]
pub struct Tensor {
    kind: Kind,
    shape: Vec<usize>,
    data: Memory,
}

impl Tensor {
    pub fn zeros(kind: Kind, shape: &[usize]) -> Tensor {
        Tensor { kind, shape: shape.to_vec(), data: Memory::zeros(kind.bytes() * shape.iter().product::<usize>()) }
    }

    /// `None` if there are not as many bytes as it takes.
    pub(crate) fn new(kind: Kind, shape: Vec<usize>, data: Memory) -> Option<Tensor> {
        let count = shape.iter().try_fold(kind.bytes(), |n, &side| n.checked_mul(side))?;
        (count == data.len()).then_some(Tensor { kind, shape, data })
    }

    fn of<T: Plain>(kind: Kind, shape: &[usize], values: &[T]) -> Tensor {
        let mut t = Tensor::zeros(kind, shape);
        t.view_mut::<T>().copy_from_slice(values);
        t
    }

    /// Panics if there are not as many values as `shape` holds, as those below.
    pub fn f32(shape: &[usize], values: &[f32]) -> Tensor {
        Tensor::of(Kind::F32, shape, values)
    }

    /// Halves, by their bits.
    pub fn f16(shape: &[usize], values: &[u16]) -> Tensor {
        Tensor::of(Kind::F16, shape, values)
    }

    pub fn i32(shape: &[usize], values: &[i32]) -> Tensor {
        Tensor::of(Kind::I32, shape, values)
    }

    pub fn i64(shape: &[usize], values: &[i64]) -> Tensor {
        Tensor::of(Kind::I64, shape, values)
    }

    pub fn bool(shape: &[usize], values: &[bool]) -> Tensor {
        let mut t = Tensor::zeros(Kind::Bool, shape);
        t.data.bytes_mut().iter_mut().zip(values).for_each(|(b, v)| *b = u8::from(*v));
        t
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    pub fn shape(&self) -> &[usize] {
        &self.shape
    }

    pub fn bytes(&self) -> &[u8] {
        self.data.bytes()
    }

    pub fn bytes_mut(&mut self) -> &mut [u8] {
        self.data.bytes_mut()
    }

    fn view<T: Plain>(&self) -> &[T] {
        let bytes = self.data.bytes();
        // SAFETY: words are aligned for any `Plain`, any bits make one, and they stay within the memory.
        unsafe { std::slice::from_raw_parts(bytes.as_ptr().cast(), bytes.len() / size_of::<T>()) }
    }

    fn view_mut<T: Plain>(&mut self) -> &mut [T] {
        let bytes = self.data.bytes_mut();
        // SAFETY: the same.
        unsafe { std::slice::from_raw_parts_mut(bytes.as_mut_ptr().cast(), bytes.len() / size_of::<T>()) }
    }

    /// Its values, if they are of that kind.
    pub fn as_f32(&self) -> Option<&[f32]> {
        (self.kind == Kind::F32).then(|| self.view())
    }

    pub fn as_f32_mut(&mut self) -> Option<&mut [f32]> {
        (self.kind == Kind::F32).then(|| self.view_mut())
    }

    pub fn as_f16(&self) -> Option<&[u16]> {
        (self.kind == Kind::F16).then(|| self.view())
    }

    pub fn as_f16_mut(&mut self) -> Option<&mut [u16]> {
        (self.kind == Kind::F16).then(|| self.view_mut())
    }

    /// Its values in 32 bits, whether they are in halves or not (none if they are of another kind).
    pub fn floats(&self) -> Vec<f32> {
        match self.kind {
            Kind::F32 => self.view().to_vec(),
            Kind::F16 => self.view::<u16>().iter().map(|h| crate::packed::whole(*h)).collect(),
            _ => Vec::new(),
        }
    }

    pub fn as_i64(&self) -> Option<&[i64]> {
        (self.kind == Kind::I64).then(|| self.view())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_come_back_as_they_were() {
        let mut t = Tensor::f32(&[2, 3], &[1.0, -2.5, 3.0, 0.0, f32::MAX, 6.0]);
        assert_eq!((t.kind(), t.shape(), t.bytes().len()), (Kind::F32, &[2, 3][..], 24));
        assert_eq!(t.as_f32().unwrap()[1], -2.5);
        t.as_f32_mut().unwrap()[5] = 7.0;
        assert_eq!(&t.bytes()[20..], 7.0f32.to_le_bytes());
        assert!(t.as_i64().is_none() && t.as_f16().is_none());
        assert_eq!(Tensor::i64(&[1], &[-1]).as_i64(), Some(&[-1i64][..]));
        assert_eq!(Tensor::bool(&[3], &[true, false, true]).bytes(), [1, 0, 1]);
        assert_eq!(Tensor::zeros(Kind::F32, &[4, 0]).as_f32(), Some(&[][..]));
    }

    #[test]
    fn a_table_has_the_bytes_its_sides_say() {
        assert!(Tensor::new(Kind::F16, vec![3, 3], Memory::zeros(18)).is_some());
        assert!(Tensor::new(Kind::F16, vec![3, 3], Memory::zeros(17)).is_none());
        assert!(Tensor::new(Kind::I64, vec![usize::MAX, 2], Memory::zeros(16)).is_none(), "sides that overflow");
    }
}
