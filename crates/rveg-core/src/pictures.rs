//! The small pictures that settings hold ([`crate::ParamKind::Picture`]): the user's own image as an
//! element of a flare. A setting only holds a **name made from the content** (`picture:` and sixteen
//! digits); the content is here, once, for the whole program. So the history, the copies of a clip
//! and fifty clips with the same flare cost nothing, and a picture never goes missing: a file takes
//! along those that its text names ([`used`]), and gives them back when read ([`bring`]).

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, PoisonError};

/// How the names start.
pub const MARK: &str = "picture:";
const DIGITS: usize = 16;

/// Largest content taken from a file.
const MOST: usize = 8 << 20;

static KEPT: Mutex<Option<HashMap<String, Arc<[u8]>>>> = Mutex::new(None);

fn name_of(content: &[u8]) -> String {
    // FNV-1a.
    let hash = content.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3));
    format!("{MARK}{hash:016x}")
}

/// Keeps `content` (a PNG file) and names it.
pub fn keep(content: Vec<u8>) -> String {
    let name = name_of(&content);
    KEPT.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert_default().entry(name.clone()).or_insert_with(|| content.into());
    name
}

/// The content that `name` names.
pub fn get(name: &str) -> Option<Arc<[u8]>> {
    KEPT.lock().unwrap_or_else(PoisonError::into_inner).as_ref()?.get(name).cloned()
}

/// The pictures that `text` (that of a file) names, for it to take along.
pub fn used(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    if KEPT.lock().unwrap_or_else(PoisonError::into_inner).is_none() {
        return out;
    }
    for (at, _) in text.match_indices(MARK) {
        let Some(name) = text.get(at..at + MARK.len() + DIGITS) else { continue };
        if !out.contains_key(name)
            && let Some(content) = get(name)
        {
            out.insert(name.to_owned(), to_base64(&content));
        }
    }
    out
}

/// Keeps the pictures that came with a file. What is damaged is left out.
pub fn bring(all: &BTreeMap<String, String>) {
    for (name, text) in all {
        if get(name).is_none()
            && text.len() <= MOST * 4 / 3
            && let Some(content) = from_base64(text)
            && name_of(&content) == *name
        {
            keep(content);
        }
    }
}

const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Bytes as text.
pub fn to_base64(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for three in data.chunks(3) {
        let v = three.iter().enumerate().fold(0u32, |v, (i, b)| v | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= three.len() { LETTERS[(v >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

/// What [`to_base64`] wrote. `None`: it is something else.
pub fn from_base64(text: &str) -> Option<Vec<u8>> {
    let text = text.trim_end_matches('=');
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0);
    for b in text.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        acc = acc << 6 | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_travel_with_the_text_that_names_them() {
        for n in 0..70usize {
            let data: Vec<u8> = (0..n).map(|i| (i * 37 + n) as u8).collect();
            assert_eq!(from_base64(&to_base64(&data)).as_deref(), Some(&data[..]));
        }
        assert_eq!(to_base64(b"Man"), "TWFu");
        assert_eq!(to_base64(b"Ma"), "TWE=");
        let (a, b) = (keep(b"one picture".to_vec()), keep(b"another".to_vec()));
        assert!(a != b && a == keep(b"one picture".to_vec()));
        let text = format!(r#"{{"file": "{a}", "again": "{a}", "gone": "{MARK}0123456789abcdef", "cut": "{MARK}01"#);
        let all = used(&text);
        assert_eq!(all.keys().collect::<Vec<_>>(), [&a]);
        // Read elsewhere: only what is what its name says.
        let mut other = all.clone();
        other.insert(format!("{MARK}0000000000000000"), to_base64(b"not that"));
        other.insert(format!("{MARK}0000000000000001"), "*".into());
        bring(&other);
        assert_eq!(get(&a).as_deref(), Some(&b"one picture"[..]));
        assert!(get(&format!("{MARK}0000000000000000")).is_none() && get("nothing").is_none());
    }
}
