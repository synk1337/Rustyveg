//! Encodeur PNG sans dépendance (deflate maison, codes fixes) : planches de contact, captures
//! d'écran de l'interface, images de test.

use crate::{Frame, Rgba};

/// Encode une image en PNG RVB 8 bits (sur fond noir).
pub fn png(frame: &Frame) -> Vec<u8> {
    let (w, h) = frame.size();
    encode_rgb8(w, h, &frame.to_rgb8(Rgba::BLACK))
}

/// Encode des pixels RVB 8 bits entrelacés en PNG.
pub fn encode_rgb8(w: u32, h: u32, rgb: &[u8]) -> Vec<u8> {
    assert_eq!(rgb.len(), w as usize * h as usize * 3, "taille des pixels");
    let stride = w as usize * 3;
    let mut raw = Vec::with_capacity((stride + 1) * h as usize);
    let mut prev = vec![0u8; stride];
    let mut candidate = vec![0u8; stride];
    let mut best = vec![0u8; stride];
    for row in rgb.chunks(stride) {
        // Choix du filtre par ligne : celui qui minimise la somme des |résidus|.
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
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]); // 8 bits, RVB, deflate, filtres standard, pas d'entrelacement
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
    let crc = crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (n, entry) in table.iter_mut().enumerate() {
        let mut c = n as u32;
        for _ in 0..8 {
            c = if c & 1 == 1 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
        *entry = c;
    }
    !data.iter().fold(!0u32, |c, &b| table[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8))
}

/// Flux zlib : en-tête, deflate à codes de Huffman fixes + LZ77, Adler-32.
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

    /// Les codes de Huffman s'écrivent bit de poids fort en premier.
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
    bw.put(1, 1); // dernier bloc
    bw.put(1, 2); // Huffman fixe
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

    /// Décodeur inflate minimal (codes fixes uniquement) pour vérifier l'encodeur.
    fn inflate_fixed(data: &[u8]) -> Vec<u8> {
        let mut pos = 0usize;
        let mut bit = |n: u32| {
            let mut v = 0u32;
            for k in 0..n {
                let b = (data[pos / 8] >> (pos % 8)) & 1;
                v |= (b as u32) << k;
                pos += 1;
            }
            v
        };
        assert_eq!(bit(1), 1);
        assert_eq!(bit(2), 1);
        let mut out: Vec<u8> = Vec::new();
        loop {
            // Lecture d'un code fixe bit à bit (MSB en premier).
            let mut code = 0u32;
            let mut len = 0;
            let sym = loop {
                code = (code << 1) | bit(1);
                len += 1;
                match (len, code) {
                    (7, 0..=0x17) => break code + 256,
                    (8, 0x30..=0xBF) => break code - 0x30,
                    (8, 0xC0..=0xC7) => break code - 0xC0 + 280,
                    (9, 0x190..=0x1FF) => break code - 0x190 + 144,
                    _ => {}
                }
            };
            match sym {
                0..=255 => out.push(sym as u8),
                256 => break,
                _ => {
                    let li = (sym - 257) as usize;
                    let length = LEN_BASE[li] + bit(LEN_EXTRA[li]);
                    let mut d = 0;
                    for _ in 0..5 {
                        d = (d << 1) | bit(1);
                    }
                    let dist = DIST_BASE[d as usize] + bit(DIST_EXTRA[d as usize]);
                    for _ in 0..length {
                        out.push(out[out.len() - dist as usize]);
                    }
                }
            }
        }
        out
    }

    #[test]
    fn deflate_round_trips() {
        let mut data = b"RUSTYVEG RUSTYVEG RUSTYVEG - velocite, pan/crop, transitions".to_vec();
        data.extend(std::iter::repeat_n(0u8, 5000));
        data.extend((0..3000u32).map(|i| (i * 7 % 251) as u8));
        let packed = deflate_fixed(&data);
        assert!(packed.len() < data.len() / 2);
        assert_eq!(inflate_fixed(&packed), data);
    }

    #[test]
    fn crc_matches_reference() {
        assert_eq!(crc32(b"IEND"), 0xAE42_6082);
    }
}
