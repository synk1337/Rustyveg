//! OpenEXR: which of the layers of a render is its picture.
//!
//! A renderer may write its passes in one file (the picture, the depth, the shadows…), each with a
//! name. FFmpeg reads the one without a name, and nothing when they all have one.

use std::io::Read;
use std::path::Path;

/// The longest header looked at: names, and a few words on the camera.
const HEADER: u64 = 1 << 20;

/// What FFmpeg must be told to read the picture of `path`: nothing for most files.
pub fn options(path: &Path) -> Vec<String> {
    if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("exr")) {
        return Vec::new();
    }
    let mut head = Vec::new();
    let read = std::fs::File::open(path).and_then(|f| f.take(HEADER).read_to_end(&mut head));
    match read.ok().and_then(|_| channels(&head)).and_then(|names| layer(&names)) {
        Some(name) => vec!["-layer".into(), name],
        None => Vec::new(),
    }
}

/// The names of its channels.
fn channels(head: &[u8]) -> Option<Vec<String>> {
    let rest = head.strip_prefix(&[0x76, 0x2f, 0x31, 0x01])?.get(4..)?;
    let text = |b: &[u8]| -> Option<(String, usize)> {
        let end = b.iter().take(256).position(|c| *c == 0)?;
        Some((String::from_utf8_lossy(&b[..end]).into_owned(), end + 1))
    };
    let mut rest = rest;
    loop {
        let (name, n) = text(rest)?;
        // The end of the header.
        if name.is_empty() {
            return None;
        }
        rest = &rest[n..];
        let (_, n) = text(rest)?;
        rest = &rest[n..];
        let size = u32::from_le_bytes(rest.get(..4)?.try_into().ok()?) as usize;
        let data = rest.get(4..size.checked_add(4)?)?;
        rest = &rest[4 + size..];
        if name != "channels" {
            continue;
        }
        let (mut names, mut data) = (Vec::new(), data);
        while let Some((name, n)) = text(data).filter(|t| !t.0.is_empty()) {
            names.push(name);
            // Its kind of numbers, then how often it is written.
            data = data.get(n + 16..)?;
        }
        return Some(names);
    }
}

/// The layer to read, when none is without a name: the final picture, otherwise the first with colors.
fn layer(names: &[String]) -> Option<String> {
    let bare = |n: &str| ["R", "G", "B", "Y"].iter().any(|c| n.eq_ignore_ascii_case(c));
    if names.iter().any(|n| bare(n)) {
        return None;
    }
    let of = |n: &String| n.rsplit_once('.').filter(|(_, c)| c.eq_ignore_ascii_case("R") || c.eq_ignore_ascii_case("Y")).map(|(l, _)| l.to_owned());
    let colored: Vec<String> = names.iter().filter_map(of).collect();
    let is = |word: &str| colored.iter().find(|l| l.rsplit('.').next().is_some_and(|w| w.eq_ignore_ascii_case(word)));
    // The names of Blender, V-Ray and Arnold, Redshift.
    ["Combined", "RGBA", "Beauty", "RGB_color"].iter().find_map(|w| is(w)).or(colored.first()).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn head(names: &[&str]) -> Vec<u8> {
        let mut list: Vec<u8> = names.iter().flat_map(|n| [n.as_bytes(), &[0], &2i32.to_le_bytes(), &[0; 4], &1i32.to_le_bytes(), &1i32.to_le_bytes()].concat()).collect();
        list.push(0);
        let attribute = |name: &str, kind: &str, data: &[u8]| [name.as_bytes(), &[0], kind.as_bytes(), &[0], &(data.len() as u32).to_le_bytes(), data].concat();
        [&[0x76, 0x2f, 0x31, 0x01, 2, 0, 0, 0][..], &attribute("camera", "string", b"no channels here"), &attribute("channels", "chlist", &list), &[0]].concat()
    }

    #[test]
    fn the_picture_of_a_render_is_found_among_its_passes() {
        let of = |names: &[&str]| layer(&channels(&head(names)).unwrap());
        assert_eq!(of(&["A", "B", "G", "R"]), None);
        assert_eq!(of(&["Y"]), None);
        assert_eq!(of(&["B", "G", "R", "ViewLayer.Combined.R"]), None);
        assert_eq!(of(&["ViewLayer.Depth.Z", "ViewLayer.DiffCol.B", "ViewLayer.DiffCol.G", "ViewLayer.DiffCol.R", "ViewLayer.Combined.A", "ViewLayer.Combined.R"]).as_deref(), Some("ViewLayer.Combined"));
        assert_eq!(of(&["shadow.B", "shadow.G", "shadow.R", "z.Z"]).as_deref(), Some("shadow"));
        assert_eq!(of(&["Depth.Z"]), None);
    }

    #[test]
    fn a_damaged_header_says_nothing() {
        let whole = head(&["a.R", "a.G", "a.B"]);
        for n in 0..whole.len() - 1 {
            let _ = channels(&whole[..n]);
        }
        let mut huge = whole.clone();
        let at = huge.windows(6).position(|w| w == b"chlist").unwrap() + 7;
        huge[at..at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(channels(&huge), None);
        assert_eq!(options(Path::new("nowhere.exr")), Vec::<String>::new());
    }
}
