//! What the editor and its AI engine tell each other, through the two ends of a pipe: a few words in
//! JSON, then the numbers as they are.

use std::io::{self, Read, Write};
use std::path::PathBuf;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::tensor::{Kind, Memory};

/// The first bytes of every message: anything else in the pipe is not one.
const MAGIC: u32 = u32::from_le_bytes(*b"RVai");
/// The most a message may hold: a wrong length must not take all the memory of the computer.
const MOST: u64 = 4 << 30;
const MOST_WORDS: u32 = 64 << 20;
const MOST_PARTS: u32 = 4096;

/// An input or an output of a model. A side is `None` when it is not known beforehand.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Port {
    pub name: String,
    /// `None`: numbers this engine does not handle.
    pub kind: Option<Kind>,
    pub shape: Vec<Option<usize>>,
}

/// Where the work is done.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct About {
    /// The graphics card; `None`: the processor.
    pub card: Option<String>,
    /// Its own memory (bytes).
    pub memory: u64,
    /// The version of ONNX Runtime.
    pub version: String,
}

/// What a model is given: numbers of the message, or some that the engine kept.
#[derive(Debug, Serialize, Deserialize)]
pub enum Given {
    Sent(Kind, Vec<usize>),
    Kept(u64),
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Ask {
    /// Work begins: the engine stays until [`Ask::Close`].
    Open,
    Close,
    /// A model, or that of this name in a file that has several ([`crate::packed`]).
    Load { path: PathBuf, part: Option<String> },
    Run {
        model: usize,
        inputs: Vec<(String, Given)>,
        /// Their names, and whether they stay in the engine.
        outputs: Vec<(String, bool)>,
        /// What was kept and is no longer needed.
        forget: Vec<u64>,
    },
}

/// A request and its number, word that an earlier one is no longer wanted, or whether the graphics card
/// is needed elsewhere.
#[derive(Debug, Serialize, Deserialize)]
pub enum Letter {
    Ask(u64, Ask),
    Stop(u64),
    GiveWay(bool),
}

/// What a model gave: numbers of the message, or some that stay in the engine.
#[derive(Debug, Serialize, Deserialize)]
pub enum Gave {
    Sent(Kind, Vec<usize>),
    Kept(u64, Kind, Vec<usize>),
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Answer {
    /// The first word of the engine, before any request.
    Ready(About),
    Done,
    Loaded { model: usize, inputs: Vec<Port>, outputs: Vec<Port> },
    Ran(Vec<Gave>),
    Stopped,
    /// `lost`: the engine can do nothing more.
    Failed { why: String, lost: bool },
}

/// Writes a message.
pub fn send(w: &mut impl Write, head: &impl Serialize, parts: &[&[u8]]) -> io::Result<()> {
    let words = serde_json::to_vec(head)?;
    let mut start = Vec::with_capacity(12 + 8 * parts.len() + words.len());
    start.extend(MAGIC.to_le_bytes());
    start.extend((words.len() as u32).to_le_bytes());
    start.extend((parts.len() as u32).to_le_bytes());
    parts.iter().for_each(|p| start.extend((p.len() as u64).to_le_bytes()));
    start.extend(words);
    w.write_all(&start)?;
    parts.iter().try_for_each(|p| w.write_all(p))?;
    w.flush()
}

/// Reads a message, waiting for it.
pub fn receive<T: DeserializeOwned>(r: &mut impl Read) -> io::Result<(T, Vec<Memory>)> {
    let wrong = |why: &str| io::Error::new(io::ErrorKind::InvalidData, why);
    let mut start = [0u8; 12];
    r.read_exact(&mut start)?;
    let word = |i: usize| u32::from_le_bytes([start[i], start[i + 1], start[i + 2], start[i + 3]]);
    let (magic, words, parts) = (word(0), word(4), word(8));
    if magic != MAGIC || words > MOST_WORDS || parts > MOST_PARTS {
        return Err(wrong("not a message of the AI engine"));
    }
    let mut lengths = vec![0u8; 8 * parts as usize];
    r.read_exact(&mut lengths)?;
    let lengths: Vec<u64> = lengths.chunks_exact(8).map(|b| b.iter().rev().fold(0, |n, &x| n << 8 | u64::from(x))).collect();
    if lengths.iter().try_fold(0u64, |n, &x| n.checked_add(x)).is_none_or(|n| n > MOST) {
        return Err(wrong("a message too long"));
    }
    let mut head = vec![0u8; words as usize];
    r.read_exact(&mut head)?;
    let head = serde_json::from_slice(&head)?;
    let mut all = Vec::with_capacity(lengths.len());
    for n in lengths {
        let mut m = Memory::zeros(n as usize);
        r.read_exact(m.bytes_mut())?;
        all.push(m);
    }
    Ok((head, all))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_comes_back_as_it_was_sent() {
        let ask = Letter::Ask(7, Ask::Run { model: 2, inputs: vec![("x".into(), Given::Sent(Kind::F32, vec![1, 2])), ("m".into(), Given::Kept(9))], outputs: vec![("y".into(), true)], forget: vec![3] });
        let mut pipe = Vec::new();
        send(&mut pipe, &ask, &[&[1, 2, 3, 4, 5, 6, 7, 8], &[], &[9]]).unwrap();
        send(&mut pipe, &Letter::Stop(7), &[]).unwrap();
        let mut from = &pipe[..];
        let (back, parts) = receive::<Letter>(&mut from).unwrap();
        assert_eq!(format!("{back:?}"), format!("{ask:?}"));
        assert_eq!(parts.iter().map(|p| p.bytes().to_vec()).collect::<Vec<_>>(), [vec![1, 2, 3, 4, 5, 6, 7, 8], vec![], vec![9]]);
        assert!(matches!(receive::<Letter>(&mut from), Ok((Letter::Stop(7), p)) if p.is_empty()));
        assert!(receive::<Letter>(&mut from).is_err_and(|e| e.kind() == io::ErrorKind::UnexpectedEof));
    }

    #[test]
    fn anything_else_is_refused_without_taking_memory() {
        let refused = |bytes: &[u8]| receive::<Letter>(&mut &bytes[..]).is_err();
        assert!(refused(b"a line that a driver printed\n and another"));
        let mut huge = MAGIC.to_le_bytes().to_vec();
        huge.extend(2u32.to_le_bytes());
        huge.extend(1u32.to_le_bytes());
        huge.extend(u64::MAX.to_le_bytes());
        huge.extend(b"{}");
        assert!(refused(&huge));
        let mut pipe = Vec::new();
        send(&mut pipe, &Letter::Stop(1), &[&[0; 100]]).unwrap();
        assert!((0..pipe.len()).all(|n| refused(&pipe[..n])), "a message cut short");
    }
}
