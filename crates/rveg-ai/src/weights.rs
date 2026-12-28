//! The weights of a network, read from the files its authors publish.

use std::collections::HashMap;

use crate::tensor::{Kind, Tensor};

/// What such a file holds: numbers in 32 bits, by their names.
pub(crate) struct Weights<'a> {
    tables: HashMap<String, &'a [u8]>,
}

impl Weights<'_> {
    /// A file of PyTorch (`.pkl`, `.th`): an archive whose files are not compressed, where one says what the
    /// others are. Nothing in it is run: only the names are looked for.
    pub fn torch(file: &[u8]) -> Result<Weights<'_>, String> {
        let says = stored(file, "data.pkl").ok_or("not a file of weights")?;
        let mut tables = HashMap::new();
        let mut last = None;
        for word in words(says)? {
            if word.contains('.') {
                last = Some(word.trim_start_matches("module.").to_owned());
            } else if !word.is_empty() && word.bytes().all(|b| b.is_ascii_digit()) {
                if let Some(name) = last.take() {
                    let numbers = stored(file, &format!("data/{word}")).ok_or_else(|| format!("{name}: its numbers are missing"))?;
                    tables.insert(name, numbers);
                }
            }
        }
        Ok(Weights { tables })
    }

    /// A "safetensors" file: the length of a table, the table itself (JSON), then the numbers.
    pub fn safe(file: &[u8]) -> Result<Weights<'_>, String> {
        #[derive(serde::Deserialize)]
        struct Table {
            #[serde(default)]
            dtype: String,
            #[serde(default)]
            data_offsets: [usize; 2],
        }
        let broken = || "not a file of weights".to_owned();
        let (len, rest) = file.split_first_chunk::<8>().ok_or_else(broken)?;
        let (table, numbers) = usize::try_from(u64::from_le_bytes(*len)).ok().and_then(|n| rest.split_at_checked(n)).ok_or_else(broken)?;
        let table: HashMap<String, Table> = serde_json::from_slice(table).map_err(|e| e.to_string())?;
        let tables = table.into_iter().filter(|(_, t)| t.dtype == "F32").map(|(name, t)| {
            let bytes = numbers.get(t.data_offsets[0]..t.data_offsets[1]).ok_or_else(|| format!("{name}: its numbers are missing"))?;
            Ok((name, bytes))
        }).collect::<Result<_, String>>()?;
        Ok(Weights { tables })
    }

    pub fn get(&self, name: &str, shape: &[usize]) -> Result<Tensor, String> {
        let bytes = self.tables.get(name).ok_or_else(|| format!("no weights {name}"))?;
        let mut t = Tensor::zeros(Kind::F32, shape);
        if bytes.len() != t.bytes().len() {
            return Err(format!("{name}: {} bytes for {shape:?}", bytes.len()));
        }
        t.bytes_mut().copy_from_slice(bytes);
        Ok(t)
    }

    /// A number alone.
    pub fn one(&self, name: &str) -> Result<f32, String> {
        Ok(self.get(name, &[1])?.as_f32().map_or(0.0, |v| v[0]))
    }
}

/// A file of an archive (zip) where it is kept as it is, by the end of its name.
fn stored<'a>(archive: &'a [u8], end: &str) -> Option<&'a [u8]> {
    let int = |at: usize, n: usize| Some(archive.get(at..at + n)?.iter().rev().fold(0usize, |v, b| v << 8 | usize::from(*b)));
    // The list of its files is at the end, after which comes where it starts.
    let tail = archive.len().checked_sub(22)?;
    let last = (0..=tail).rev().take(1 << 16).find(|at| archive[*at..].starts_with(b"PK\x05\x06"))?;
    let (count, mut at) = (int(last + 10, 2)?, int(last + 16, 4)?);
    for _ in 0..count {
        if !archive.get(at..)?.starts_with(b"PK\x01\x02") {
            return None;
        }
        let (packed, size, start) = (int(at + 10, 2)?, int(at + 24, 4)?, int(at + 42, 4)?);
        let name = archive.get(at + 46..at + 46 + int(at + 28, 2)?)?;
        if name.strip_suffix(end.as_bytes()).is_some_and(|before| before.is_empty() || before.ends_with(b"/")) {
            let data = start + 30 + int(start + 26, 2)? + int(start + 28, 2)?;
            return archive.get(data..data + size).filter(|_| packed == 0);
        }
        at += 46 + int(at + 28, 2)? + int(at + 30, 2)? + int(at + 32, 2)?;
    }
    None
}

/// The texts of a Python "pickle", in order.
fn words(b: &[u8]) -> Result<Vec<&str>, String> {
    let (mut at, mut words) = (0, Vec::new());
    let broken = || "the list of the weights is damaged".to_owned();
    let int = |at: usize, n: usize| Some(b.get(at..at + n)?.iter().rev().fold(0usize, |v, b| v << 8 | usize::from(*b)));
    let line = |at: usize| b.get(at..)?.iter().position(|c| *c == b'\n').map(|n| n + 1);
    while let Some(op) = b.get(at) {
        at += 1;
        let size = match op {
            b'.' => return Ok(words),
            b'X' => {
                let n = int(at, 4).ok_or_else(broken)?;
                words.push(b.get(at + 4..at + 4 + n).and_then(|t| std::str::from_utf8(t).ok()).ok_or_else(broken)?);
                4 + n
            }
            // A name of Python: its module, then itself.
            b'c' => {
                let first = line(at).ok_or_else(broken)?;
                first + line(at + first).ok_or_else(broken)?
            }
            // Whole numbers, and what was already said, by its place.
            b'K' | b'h' | b'q' | 0x80 => 1,
            b'M' => 2,
            b'J' | b'j' | b'r' => 4,
            b'G' => 8,
            // Groups and what is made of them.
            b'(' | b')' | b'}' | b']' | b't' | b'Q' | b'R' | b'u' | b's' | b'b' | b'a' | b'e' | b'N' | b'0' | b'1' | b'2' | 0x85..=0x89 => 0,
            other => return Err(format!("{}: {other:#x}", broken())),
        };
        at += size;
    }
    Err(broken())
}
