//! Dependency-free PNG encoder (home-made deflate, fixed codes): contact sheets, UI screenshots,
//! test images, the covers of templates. And the decoder that reads those back.

use crate::{Frame, Rgba};

/// Encodes a frame as an 8-bit RGB PNG (on a black background).
pub fn png(frame: &Frame) -> Vec<u8> {
    let (w, h) = frame.size();
    encode_rgb8(w, h, &frame.to_rgb8(Rgba::BLACK))
}

/// Encodes interleaved 8-bit RGB pixels as a PNG.
pub fn encode_rgb8(w: u32, h: u32, rgb: &[u8]) -> Vec<u8> {
    assert_eq!(rgb.len(), w as usize * h as usize * 3, "pixel buffer size");
    let stride = w as usize * 3;
    let mut raw = Vec::with_capacity((stride + 1) * h as usize);
    let mut prev = vec![0u8; stride];
    let mut candidate = vec![0u8; stride];
    let mut best = vec![0u8; stride];
    for row in rgb.chunks(stride) {
        // Per-row filter choice: the one that minimizes the sum of the |residuals|.
        let mut best_score = u64::MAX;
        let mut best_filter = 0u8;
        for filter in 0..5u8 {
            for i in 0..stride {
                let a = if i >= 3 { row[i - 3] } else { 0 };
                let (b, c) = (prev[i], if i >= 3 { prev[i - 3] } else { 0 });
                let predicted = match filter {
                    0 => 0,
                    1 => a,
                    2 => b,
                    3 => ((a as u16 + b as u16) / 2) as u8,
                    _ => paeth(a, b, c),
                };
                candidate[i] = row[i].wrapping_sub(predicted);
            }
            let score: u64 = candidate.iter().map(|&v| (v as i8).unsigned_abs() as u64).sum();
            if score < best_score {
                best_score = score;
                best_filter = filter;
                best.copy_from_slice(&candidate);
            }
        }
        raw.push(best_filter);
        raw.extend_from_slice(&best);
        prev.copy_from_slice(row);
    }

    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]); // 8 bits, RGB, deflate, standard filters, no interlacing
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &zlib(&raw));
    chunk(&mut out, b"IEND", &[]);
    out
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let p = a as i16 + b as i16 - c as i16;
    let (pa, pb, pc) = ((p - a as i16).abs(), (p - b as i16).abs(), (p - c as i16).abs());
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc = Crc::of(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

const CRC: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut n = 0;
    while n < 256 {
        let mut c = n as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 == 1 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        table[n] = c;
        n += 1;
    }
    table
};

/// The CRC-32 of PNG and ZIP files, as the data comes.
#[derive(Clone, Copy, Debug)]
pub struct Crc(u32);

impl Default for Crc {
    fn default() -> Crc {
        Crc(!0)
    }
}

impl Crc {
    pub fn of(data: &[u8]) -> u32 {
        let mut crc = Crc::default();
        crc.add(data);
        crc.value()
    }

    pub fn add(&mut self, data: &[u8]) {
        self.0 = data.iter().fold(self.0, |c, &b| CRC[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8));
    }

    pub fn value(self) -> u32 {
        !self.0
    }
}

/// Reads an 8-bit RGB or RGBA PNG that is not interlaced, of at most `most` pixels: its size and
/// its RGB pixels. `None`: another kind of file, or a damaged one.
pub fn decode_rgb8(data: &[u8], most: usize) -> Option<(u32, u32, Vec<u8>)> {
    let mut rest = data.strip_prefix(b"\x89PNG\r\n\x1a\n")?;
    let (mut header, mut packed) = (None, Vec::new());
    while rest.len() >= 12 {
        let len = u32::from_be_bytes(rest[..4].try_into().ok()?) as usize;
        let body = rest.get(8..8usize.checked_add(len)?)?;
        match &rest[4..8] {
            b"IHDR" => header = Some(body),
            b"IDAT" => packed.extend_from_slice(body),
            b"IEND" => break,
            _ => {}
        }
        rest = rest.get(12 + len..)?;
    }
    let header = header.filter(|h| h.len() == 13)?;
    let size = |i: usize| Some(u32::from_be_bytes(header[i..i + 4].try_into().ok()?));
    let (w, h) = (size(0)?, size(4)?);
    let channels = match header[8..13] {
        [8, 2, 0, 0, 0] => 3,
        [8, 6, 0, 0, 0] => 4,
        _ => return None,
    };
    if w == 0 || h == 0 || (w as usize).checked_mul(h as usize)? > most {
        return None;
    }
    let stride = w as usize * channels;
    let raw = inflate(packed.get(2..)?, (stride + 1) * h as usize)?;
    if raw.len() != (stride + 1) * h as usize {
        return None;
    }
    let mut out = Vec::with_capacity(w as usize * h as usize * 3);
    let mut prev = vec![0u8; stride];
    let mut row = vec![0u8; stride];
    for line in raw.chunks_exact(stride + 1) {
        for i in 0..stride {
            let a = if i >= channels { row[i - channels] } else { 0 };
            let (b, c) = (prev[i], if i >= channels { prev[i - channels] } else { 0 });
            let predicted = match line[0] {
                0 => 0,
                1 => a,
                2 => b,
                3 => ((a as u16 + b as u16) / 2) as u8,
                4 => paeth(a, b, c),
                _ => return None,
            };
            row[i] = line[i + 1].wrapping_add(predicted);
        }
        out.extend(row.chunks_exact(channels).flat_map(|p| &p[..3]));
        std::mem::swap(&mut prev, &mut row);
    }
    Some((w, h, out))
}

/// The bits of a deflate stream, the least significant first.
struct BitReader<'a> {
    data: &'a [u8],
    at: usize,
    acc: u64,
    bits: u32,
}

impl BitReader<'_> {
    fn take(&mut self, n: u32) -> Option<u32> {
        while self.bits < n {
            self.acc |= u64::from(*self.data.get(self.at)?) << self.bits;
            self.at += 1;
            self.bits += 8;
        }
        let v = (self.acc & ((1 << n) - 1)) as u32;
        self.acc >>= n;
        self.bits -= n;
        Some(v)
    }
}

/// Huffman codes: how many there are of each length, and their symbols in order.
struct Codes {
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl Codes {
    fn new(lengths: &[u8]) -> Codes {
        let mut counts = [0u16; 16];
        lengths.iter().for_each(|l| counts[*l as usize] += 1);
        counts[0] = 0;
        let mut symbols: Vec<u16> = (0..lengths.len() as u16).filter(|s| lengths[*s as usize] > 0).collect();
        symbols.sort_by_key(|s| lengths[*s as usize]);
        Codes { counts, symbols }
    }

    fn read(&self, from: &mut BitReader) -> Option<u16> {
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for count in &self.counts[1..] {
            code |= from.take(1)? as i32;
            let count = i32::from(*count);
            if code - count < first {
                return self.symbols.get((index + code - first) as usize).copied();
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        None
    }
}

/// Unpacks a deflate stream of at most `most` bytes (`None`: damaged, or longer).
pub fn inflate(data: &[u8], most: usize) -> Option<Vec<u8>> {
    let mut from = BitReader { data, at: 0, acc: 0, bits: 0 };
    let mut out: Vec<u8> = Vec::new();
    loop {
        let last = from.take(1)? == 1;
        let (literals, distances) = match from.take(2)? {
            0 => {
                // Stored: from the next whole byte.
                let whole = from.bits % 8;
                from.take(whole)?;
                let (len, check) = (from.take(16)?, from.take(16)?);
                if len != !check & 0xFFFF || out.len() + len as usize > most {
                    return None;
                }
                for _ in 0..len {
                    out.push(from.take(8)? as u8);
                }
                if last {
                    return Some(out);
                }
                continue;
            }
            1 => {
                let lengths: Vec<u8> = (0..288).map(|s| if s < 144 { 8 } else if s < 256 { 9 } else if s < 280 { 7 } else { 8 }).collect();
                (Codes::new(&lengths), Codes::new(&[5; 30]))
            }
            2 => {
                let (nl, nd, nc) = (from.take(5)? as usize + 257, from.take(5)? as usize + 1, from.take(4)? as usize + 4);
                let mut lengths = [0u8; 19];
                for place in [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15].into_iter().take(nc) {
                    lengths[place] = from.take(3)? as u8;
                }
                let codes = Codes::new(&lengths);
                let mut all: Vec<u8> = Vec::with_capacity(nl + nd);
                while all.len() < nl + nd {
                    let (value, times) = match codes.read(&mut from)? {
                        v @ 0..=15 => (v as u8, 1),
                        16 => (*all.last()?, from.take(2)? + 3),
                        17 => (0, from.take(3)? + 3),
                        _ => (0, from.take(7)? + 11),
                    };
                    all.extend(std::iter::repeat_n(value, times as usize));
                }
                (Codes::new(&all[..nl]), Codes::new(all.get(nl..nl + nd)?))
            }
            _ => return None,
        };
        loop {
            match literals.read(&mut from)? as usize {
                byte @ 0..=255 => {
                    if out.len() == most {
                        return None;
                    }
                    out.push(byte as u8);
                }
                256 => break,
                code => {
                    let i = code - 257;
                    let len = (*LEN_BASE.get(i)? + from.take(LEN_EXTRA[i])?) as usize;
                    let i = distances.read(&mut from)? as usize;
                    let back = (*DIST_BASE.get(i)? + from.take(DIST_EXTRA[i])?) as usize;
                    if back > out.len() || out.len() + len > most {
                        return None;
                    }
                    for _ in 0..len {
                        out.push(out[out.len() - back]);
                    }
                }
            }
        }
        if last {
            return Some(out);
        }
    }
}

/// zlib stream: header, deflate with fixed Huffman codes + LZ77, Adler-32.
fn zlib(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    out.extend_from_slice(&deflate_fixed(data));
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in data {
        a = (a + byte as u32) % 65_521;
        b = (b + a) % 65_521;
    }
    out.extend_from_slice(&((b << 16) | a).to_be_bytes());
    out
}

struct BitWriter {
    out: Vec<u8>,
    acc: u64,
    bits: u32,
}

impl BitWriter {
    fn put(&mut self, value: u32, n: u32) {
        self.acc |= (value as u64) << self.bits;
        self.bits += n;
        while self.bits >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.bits -= 8;
        }
    }

    /// Huffman codes are written most significant bit first.
    fn put_code(&mut self, code: u32, len: u32) {
        self.put(code.reverse_bits() >> (32 - len), len);
    }

    fn literal(&mut self, sym: u32) {
        match sym {
            0..=143 => self.put_code(0x30 + sym, 8),
            144..=255 => self.put_code(0x190 + sym - 144, 9),
            256..=279 => self.put_code(sym - 256, 7),
            _ => self.put_code(0xC0 + sym - 280, 8),
        }
    }
}

const LEN_BASE: [u32; 29] =
    [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];
const LEN_EXTRA: [u32; 29] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
const DIST_BASE: [u32; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097,
    6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u32; 30] =
    [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13];

fn deflate_fixed(data: &[u8]) -> Vec<u8> {
    const WINDOW: usize = 32_768;
    const HASH_BITS: u32 = 15;
    const NONE: usize = usize::MAX;
    let n = data.len();
    let hash = |i: usize| {
        let v = (data[i] as u32) << 16 | (data[i + 1] as u32) << 8 | data[i + 2] as u32;
        (v.wrapping_mul(2_654_435_761) >> (32 - HASH_BITS)) as usize
    };
    let mut head = vec![NONE; 1 << HASH_BITS];
    let mut chain = vec![NONE; WINDOW];
    let insert = |i: usize, head: &mut [usize], chain: &mut [usize]| {
        if i + 3 <= n {
            let h = hash(i);
            chain[i % WINDOW] = head[h];
            head[h] = i;
        }
    };
    let mut bw = BitWriter { out: Vec::with_capacity(n / 4), acc: 0, bits: 0 };
    bw.put(1, 1); // last block
    bw.put(1, 2); // fixed Huffman
    let mut i = 0;
    while i < n {
        let (mut best_len, mut best_dist) = (0, 0);
        if i + 3 <= n {
            let mut cand = head[hash(i)];
            let max = (n - i).min(258);
            for _ in 0..48 {
                if cand == NONE || i - cand > WINDOW {
                    break;
                }
                let mut l = 0;
                while l < max && data[cand + l] == data[i + l] {
                    l += 1;
                }
                if l > best_len {
                    (best_len, best_dist) = (l, i - cand);
                    if l == max {
                        break;
                    }
                }
                let next = chain[cand % WINDOW];
                if next == NONE || next >= cand {
                    break;
                }
                cand = next;
            }
        }
        if best_len >= 3 {
            let li = LEN_BASE.iter().rposition(|&b| b <= best_len as u32).unwrap();
            bw.literal(257 + li as u32);
            bw.put(best_len as u32 - LEN_BASE[li], LEN_EXTRA[li]);
            let di = DIST_BASE.iter().rposition(|&b| b <= best_dist as u32).unwrap();
            bw.put_code(di as u32, 5);
            bw.put(best_dist as u32 - DIST_BASE[di], DIST_EXTRA[di]);
            for k in i..i + best_len {
                insert(k, &mut head, &mut chain);
            }
            i += best_len;
        } else {
            bw.literal(data[i] as u32);
            insert(i, &mut head, &mut chain);
            i += 1;
        }
    }
    bw.literal(256);
    if bw.bits > 0 {
        bw.out.push(bw.acc as u8);
    }
    bw.out
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deflate_round_trips() {
        let mut data = b"RUSTYVEG RUSTYVEG RUSTYVEG - velocity, pan/crop, transitions".to_vec();
        data.extend(std::iter::repeat_n(0u8, 5000));
        data.extend((0..3000u32).map(|i| (i * 7 % 251) as u8));
        let packed = deflate_fixed(&data);
        assert!(packed.len() < data.len() / 2);
        assert_eq!(inflate(&packed, data.len()), Some(data.clone()));
        assert_eq!(inflate(&packed, data.len() - 1), None, "longer than announced");
        assert_eq!(inflate(&packed[..packed.len() / 2], data.len()), None);
    }

    /// Codes of its own, as other programs write them.
    #[test]
    fn a_stream_of_another_program_is_read() {
        let packed = [21, 142, 193, 1, 192, 48, 8, 2, 87, 97, 4, 81, 107, 116, 255, 197, 10, 47, 18, 5, 188, 0, 209, 56, 112, 144, 31, 106, 208, 135, 105, 44, 193, 8, 48, 165, 221, 218, 202, 113, 178, 200, 147, 159, 116, 15, 149, 45, 191, 210, 242, 117, 75, 183, 241, 229, 225, 123, 131, 145, 111, 164, 79, 255, 167, 249, 106, 127, 242, 221, 184, 87, 65, 134, 26, 72, 85, 209, 157, 76, 149, 179, 124, 165, 125, 238, 243, 221, 49, 192, 152, 228, 137, 136, 219, 102, 16, 97, 134, 41, 104, 226, 140, 67, 86, 52, 178, 131, 34, 83, 34, 199, 175, 231, 217, 122, 123, 242, 149, 19, 165, 126, 67, 139, 188, 212, 87, 189, 252, 1];
        let text = (0..60).map(|i| (i * i).to_string()).collect::<Vec<_>>().join(" ");
        assert_eq!(inflate(&packed, 1000), Some(text.into_bytes()));
    }

    #[test]
    fn a_picture_comes_back_as_it_was() {
        let (w, h) = (37, 21);
        let rgb: Vec<u8> = (0..w * h * 3).map(|i| ((i * i / 7) % 251) as u8).collect();
        let mut file = encode_rgb8(w, h, &rgb);
        assert_eq!(decode_rgb8(&file, 1000), Some((w, h, rgb)));
        assert_eq!(decode_rgb8(&file, 700), None, "too large");
        // Damaged anywhere: no picture or another one, never a crash.
        for i in 0..file.len() {
            file[i] ^= 0x5A;
            let _ = decode_rgb8(&file, 1000);
            file[i] ^= 0x5A;
        }
    }

    #[test]
    fn crc_matches_reference() {
        assert_eq!(Crc::of(b"IEND"), 0xAE42_6082);
    }
}
