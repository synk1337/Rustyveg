//! Several files in one: a ZIP file whose contents are stored as they are (pictures, sounds and
//! videos are already compact). Written without leaving a half-made file behind, and read without
//! trusting it: it may come from anyone.

use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

use rveg_core::tr;
use rveg_video::png::{Crc, inflate};

/// What a file of the archive is made from.
pub enum Content<'a> {
    Bytes(&'a [u8]),
    File(&'a Path),
}

/// A file cannot be larger, nor the archive: beyond, the format needs its 64-bit version.
pub const LARGEST: u64 = 2_000_000_000;

fn u16s(out: &mut Vec<u8>, all: &[u16]) {
    all.iter().for_each(|n| out.extend_from_slice(&n.to_le_bytes()));
}

fn u32s(out: &mut Vec<u8>, all: &[u32]) {
    all.iter().for_each(|n| out.extend_from_slice(&n.to_le_bytes()));
}

/// Writes the archive at `path`, in the place of what was there once it is whole.
pub fn write(path: &Path, files: &[(String, Content)]) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    let made = write_in(&tmp, files).and_then(|()| std::fs::rename(&tmp, path).map_err(|e| e.to_string()));
    if made.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    made
}

/// Goes through a content; returns its length.
fn each_block(content: &Content, to: &mut dyn FnMut(&[u8]) -> std::io::Result<()>) -> Result<u64, String> {
    let mut all = || -> std::io::Result<u64> {
        let mut from = match content {
            Content::Bytes(b) => return to(b).map(|()| b.len() as u64),
            Content::File(f) => File::open(f)?,
        };
        let (mut block, mut read) = (vec![0u8; 1 << 20], 0);
        loop {
            match from.read(&mut block)? {
                0 => return Ok(read),
                n => to(&block[..n])?,
            }
            read = from.stream_position()?;
        }
    };
    all().map_err(|e| e.to_string())
}

fn write_in(path: &Path, files: &[(String, Content)]) -> Result<(), String> {
    let text = |e: std::io::Error| e.to_string();
    let mut out = BufWriter::new(File::create(path).map_err(text)?);
    let mut directory: Vec<u8> = Vec::new();
    let mut at = 0u64;
    for (name, content) in files {
        let size = match content {
            Content::Bytes(b) => b.len() as u64,
            Content::File(f) => std::fs::metadata(f).map_err(text)?.len(),
        };
        if at + size > LARGEST {
            return Err(tr!("more than 2 GB in one file").into());
        }
        // Read twice rather than held whole: its sum comes before it.
        let mut crc = Crc::default();
        let read = each_block(content, &mut |block| {
            crc.add(block);
            Ok(())
        })?;
        if read != size {
            return Err(tr!("a file changed while it was read").into());
        }
        // Names in UTF-8, contents stored, the first day a date can be.
        let mut common = Vec::new();
        u16s(&mut common, &[20, 0x0800, 0, 0, 0x21]);
        u32s(&mut common, &[crc.value(), size as u32, size as u32]);
        u16s(&mut common, &[name.len() as u16, 0]);
        let mut header = b"PK\x03\x04".to_vec();
        header.extend_from_slice(&common);
        header.extend_from_slice(name.as_bytes());
        out.write_all(&header).map_err(text)?;
        if each_block(content, &mut |block| out.write_all(block))? != size {
            return Err(tr!("a file changed while it was read").into());
        }
        directory.extend_from_slice(b"PK\x01\x02");
        u16s(&mut directory, &[20]);
        directory.extend_from_slice(&common);
        u16s(&mut directory, &[0, 0, 0]);
        u32s(&mut directory, &[0, at as u32]);
        directory.extend_from_slice(name.as_bytes());
        at += header.len() as u64 + size;
    }
    let mut end = b"PK\x05\x06".to_vec();
    let n = files.len() as u16;
    u16s(&mut end, &[0, 0, n, n]);
    u32s(&mut end, &[directory.len() as u32, at as u32]);
    u16s(&mut end, &[0]);
    out.write_all(&directory).and_then(|()| out.write_all(&end)).map_err(text)?;
    out.into_inner().map_err(|e| e.to_string())?.sync_all().map_err(text)
}

/// A file of an archive.
#[derive(Clone, Debug)]
pub struct Entry {
    pub name: String,
    pub size: u64,
    pub crc: u32,
    packed: u64,
    stored: bool,
    at: u64,
}

/// An archive being read.
pub struct Archive {
    file: BufReader<File>,
    length: u64,
    pub entries: Vec<Entry>,
}

fn number(b: &[u8], at: usize, bytes: usize) -> Option<u64> {
    Some(b.get(at..at + bytes)?.iter().rev().fold(0, |n, b| n << 8 | u64::from(*b)))
}

impl Archive {
    /// `None`: not an archive, or a damaged one.
    pub fn open(path: &Path) -> Option<Archive> {
        let mut file = File::open(path).ok()?;
        let length = file.metadata().ok()?.len();
        // The end of the directory is within the last bytes, before a comment.
        let tail = length.min(22 + 65_535);
        file.seek(SeekFrom::Start(length - tail)).ok()?;
        let mut end = vec![0; tail as usize];
        file.read_exact(&mut end).ok()?;
        let at = (0..end.len().saturating_sub(21)).rev().find(|i| end[*i..].starts_with(b"PK\x05\x06"))?;
        let (count, size, from) = (number(&end, at + 10, 2)?, number(&end, at + 12, 4)?, number(&end, at + 16, 4)?);
        if from + size > length {
            return None;
        }
        file.seek(SeekFrom::Start(from)).ok()?;
        let mut directory = vec![0; size as usize];
        file.read_exact(&mut directory).ok()?;
        let (mut entries, mut at) = (Vec::new(), 0);
        for _ in 0..count {
            let head = directory.get(at..at + 46)?;
            let get = |i: usize, bytes: usize| number(head, i, bytes);
            if !head.starts_with(b"PK\x01\x02") {
                return None;
            }
            let (name, extra, comment) = (get(28, 2)? as usize, get(30, 2)? as usize, get(32, 2)? as usize);
            let (method, packed, size) = (get(10, 2)?, get(20, 4)?, get(24, 4)?);
            let text = String::from_utf8_lossy(directory.get(at + 46..at + 46 + name)?).into_owned();
            let stored = method == 0;
            if (stored || method == 8) && !(stored && packed != size) && packed <= length {
                entries.push(Entry { name: text, size, crc: get(16, 4)? as u32, packed, stored, at: get(42, 4)? });
            }
            at += 46 + name + extra + comment;
        }
        Some(Archive { file: BufReader::new(file), length, entries })
    }

    pub fn entry(&self, name: &str) -> Option<Entry> {
        self.entries.iter().find(|e| e.name == name).cloned()
    }

    /// Goes to the contents of `e`.
    fn seek(&mut self, e: &Entry) -> Option<()> {
        self.file.seek(SeekFrom::Start(e.at)).ok()?;
        let mut head = [0; 30];
        self.file.read_exact(&mut head).ok()?;
        if !head.starts_with(b"PK\x03\x04") {
            return None;
        }
        let from = e.at + 30 + number(&head, 26, 2)? + number(&head, 28, 2)?;
        if from + e.packed > self.length {
            return None;
        }
        self.file.seek(SeekFrom::Start(from)).ok().map(|_| ())
    }

    /// The contents of `e`, of at most `most` bytes. `None`: larger, or damaged.
    pub fn read(&mut self, e: &Entry, most: u64) -> Option<Vec<u8>> {
        if e.size > most || e.packed > most {
            return None;
        }
        self.seek(e)?;
        let mut data = vec![0; e.packed as usize];
        self.file.read_exact(&mut data).ok()?;
        if !e.stored {
            data = inflate(&data, e.size as usize)?;
        }
        (data.len() as u64 == e.size && Crc::of(&data) == e.crc).then_some(data)
    }

    /// Writes the contents of `e` in the file `to`, unless it is damaged.
    pub fn extract(&mut self, e: &Entry, to: &Path) -> Result<(), String> {
        let damaged = || tr!("damaged file").to_owned();
        let text = |e: std::io::Error| e.to_string();
        let tmp = to.with_extension("tmp");
        let mut copy = || -> Result<(), String> {
            let mut out = File::create(&tmp).map_err(text)?;
            if !e.stored {
                let data = self.read(e, 256 << 20).ok_or_else(damaged)?;
                return out.write_all(&data).map_err(text);
            }
            self.seek(e).ok_or_else(damaged)?;
            let (mut crc, mut left) = (Crc::default(), e.size);
            let mut block = vec![0u8; 1 << 20];
            while left > 0 {
                let n = left.min(block.len() as u64) as usize;
                self.file.read_exact(&mut block[..n]).map_err(text)?;
                crc.add(&block[..n]);
                out.write_all(&block[..n]).map_err(text)?;
                left -= n as u64;
            }
            if crc.value() == e.crc { Ok(()) } else { Err(damaged()) }
        };
        let made = copy().and_then(|()| std::fs::rename(&tmp, to).map_err(text));
        if made.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        made
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A folder of its own for a test, empty.
    pub fn folder(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("rustyveg-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn what_goes_in_comes_out() {
        let dir = folder("archive");
        let big: Vec<u8> = (0..3_000_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
        std::fs::write(dir.join("big.bin"), &big).unwrap();
        let path = dir.join("a.zip");
        write(&path, &[("hello.txt".into(), Content::Bytes(b"hello")), ("files/été.bin".into(), Content::File(&dir.join("big.bin"))), ("empty".into(), Content::Bytes(b""))]).unwrap();
        let mut a = Archive::open(&path).unwrap();
        assert_eq!(a.entries.iter().map(|e| (e.name.as_str(), e.size)).collect::<Vec<_>>(), [("hello.txt", 5), ("files/été.bin", 3_000_000), ("empty", 0)]);
        let (hello, large) = (a.entry("hello.txt").unwrap(), a.entry("files/été.bin").unwrap());
        assert_eq!((a.read(&hello, 100).unwrap(), a.read(&large, 100)), (b"hello".to_vec(), None));
        a.extract(&large, &dir.join("out.bin")).unwrap();
        assert!(std::fs::read(dir.join("out.bin")).unwrap() == big);
        // Damaged: refused, and nothing is left behind.
        let mut bytes = std::fs::read(&path).unwrap();
        let n = bytes.len();
        bytes[n / 2] ^= 1;
        std::fs::write(&path, &bytes).unwrap();
        let mut a = Archive::open(&path).unwrap();
        assert!(a.extract(&large, &dir.join("bad.bin")).is_err());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3);
        // Cut short, or not one at all: no archive, never a crash.
        for len in [0, 3, 21, 22, 100, n / 2, n - 1] {
            std::fs::write(&path, &bytes[..len]).unwrap();
            assert!(Archive::open(&path).is_none(), "{len}");
        }
        for i in n - 260..n {
            let mut b = bytes.clone();
            b[i] ^= 0xFF;
            std::fs::write(&path, &b).unwrap();
            if let Some(mut a) = Archive::open(&path) {
                for e in a.entries.clone() {
                    let _ = a.read(&e, 1000);
                }
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
