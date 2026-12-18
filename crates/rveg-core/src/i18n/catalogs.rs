//! Keeping the catalogs in step with the code.
//!
//! - `catalogs_cover_every_string` checks that every catalog translates every string of the code,
//!   with the same `{fields}`;
//! - `update_catalogs` (run on demand) writes `translations/rustyveg.pot`, the list of all the
//!   strings, and merges it into each `.po`: new strings arrive untranslated, strings the code no
//!   longer has are dropped, existing translations are kept.
//!
//! ```text
//! cargo test -p rveg-core --lib update_catalogs -- --ignored
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::{Lang, PoEntry, parse_po, quote};

/// A string of the code: its context, singular, plural, and the files it appears in.
#[derive(Debug, Default)]
struct Message {
    plural: Option<String>,
    files: BTreeSet<String>,
}

type Key = (Option<String>, String);

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Every translatable string of the crates, in a stable order.
fn extract() -> BTreeMap<Key, Message> {
    let mut found = BTreeMap::new();
    let crates = root().join("crates");
    let mut files = Vec::new();
    collect_rs(&crates, &mut files);
    files.sort();
    // The translation machinery itself only has examples.
    for path in files.into_iter().filter(|p| !p.ends_with("rveg-core/src/i18n.rs") && !p.ends_with("i18n/catalogs.rs")) {
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        let rel = path.strip_prefix(root()).unwrap_or(&path).to_string_lossy().replace('\\', "/");
        let rel = rel.trim_start_matches("./").to_owned();
        for (ctx, id, plural) in scan(&text) {
            let m: &mut Message = found.entry((ctx, id)).or_default();
            if plural.is_some() {
                m.plural = plural;
            }
            m.files.insert(rel.clone());
        }
    }
    found
}

fn collect_rs(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            if p.file_name().is_some_and(|n| n != "target") {
                collect_rs(&p, out);
            }
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

/// Calls `tr!("…")`, `tr("…")`, `trn!("…", "…", n)`, `trc("ctx", "…")` and `n_("…")` of a source
/// file, whose first arguments are string literals. Test modules count too: harmless.
fn scan(text: &str) -> Vec<(Option<String>, String, Option<String>)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let rest = &text[i..];
        // Comments (documentation included) only mention the functions.
        if rest.starts_with("//") {
            i += rest.find('\n').unwrap_or(rest.len());
            continue;
        }
        let marker = ["trn!(", "tr!(", "trc(", "tr(", "n_("].into_iter().find(|m| rest.starts_with(m));
        let ident_before = i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        let Some(marker) = marker.filter(|_| !ident_before) else {
            i += rest.chars().next().map_or(1, char::len_utf8);
            continue;
        };
        let mut j = i + marker.len();
        let first = literal(text, &mut j);
        match (marker, first) {
            ("trn!(", Some(one)) => {
                if let Some(other) = comma(text, &mut j).then(|| literal(text, &mut j)).flatten() {
                    out.push((None, one, Some(other)));
                }
            }
            ("trc(", Some(ctx)) => {
                if let Some(id) = comma(text, &mut j).then(|| literal(text, &mut j)).flatten() {
                    out.push((Some(ctx), id, None));
                }
            }
            (_, Some(id)) => out.push((None, id, None)),
            _ => {}
        }
        i += marker.len();
    }
    out
}

fn skip_ws(text: &str, j: &mut usize) {
    while text[*j..].starts_with(|c: char| c.is_whitespace()) {
        *j += text[*j..].chars().next().map_or(1, char::len_utf8);
    }
}

fn comma(text: &str, j: &mut usize) -> bool {
    skip_ws(text, j);
    if text[*j..].starts_with(',') {
        *j += 1;
        true
    } else {
        false
    }
}

/// A Rust string literal at `j` (after spaces), escapes decoded.
fn literal(text: &str, j: &mut usize) -> Option<String> {
    skip_ws(text, j);
    let rest = &text[*j..];
    let body = rest.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = body.char_indices();
    while let Some((k, c)) = chars.next() {
        match c {
            '"' => {
                *j += 1 + k + 1;
                return Some(out);
            }
            '\\' => match chars.next().map(|(_, c)| c) {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('0') => out.push('\0'),
                Some('u') => {
                    let hex: String = chars.by_ref().map(|(_, c)| c).skip(1).take_while(|c| *c != '}').collect();
                    out.extend(u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32));
                }
                // A line break after `\` is skipped with the next line's indentation.
                Some('\n' | '\r') => {
                    while let Some((_, c)) = chars.clone().next() {
                        if c.is_whitespace() {
                            chars.next();
                        } else {
                            break;
                        }
                    }
                }
                Some(c) => out.push(c),
                None => return None,
            },
            c => out.push(c),
        }
    }
    None
}

/// The `{fields}` of a string, which a translation must keep.
fn fields(s: &str) -> BTreeSet<String> {
    let mut set = BTreeSet::new();
    let mut rest = s;
    while let Some(i) = rest.find('{') {
        rest = &rest[i + 1..];
        if let Some(stripped) = rest.strip_prefix('{') {
            rest = stripped;
            continue;
        }
        if let Some(end) = rest.find('}') {
            set.insert(rest[..end].to_owned());
            rest = &rest[end + 1..];
        }
    }
    set
}

fn catalog_path(lang: Lang) -> PathBuf {
    root().join("translations").join(format!("{}.po", lang.code()))
}

fn write_entry(out: &mut String, key: &Key, m: &Message, msgstr: &[String], comments: &[String], forms: usize) {
    out.push('\n');
    for c in comments.iter().filter(|c| c.starts_with("# ") || *c == "#" || c.starts_with("#.")) {
        out.push_str(c);
        out.push('\n');
    }
    if !m.files.is_empty() {
        out.push_str(&format!("#: {}\n", m.files.iter().cloned().collect::<Vec<_>>().join(" ")));
    }
    if let Some(ctx) = &key.0 {
        out.push_str(&format!("msgctxt {}\n", quote(ctx)));
    }
    out.push_str(&format!("msgid {}\n", quote(&key.1)));
    match &m.plural {
        Some(p) => {
            out.push_str(&format!("msgid_plural {}\n", quote(p)));
            for i in 0..forms {
                out.push_str(&format!("msgstr[{i}] {}\n", quote(msgstr.get(i).map_or("", String::as_str))));
            }
        }
        None => out.push_str(&format!("msgstr {}\n", quote(msgstr.first().map_or("", String::as_str)))),
    }
}

/// Header of a catalog: everything up to the first real entry, as it is in the file.
fn header(text: &str) -> String {
    let mut out = String::new();
    let mut in_header = false;
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with("msgid \"\"") && !in_header {
            in_header = true;
        } else if in_header && (t.is_empty() || t.starts_with('#') || t.starts_with("msgctxt") || (t.starts_with("msgid ") && !t.starts_with("msgid \"\""))) {
            break;
        }
        out.push_str(line);
        out.push('\n');
    }
    out.trim_end().to_owned() + "\n"
}

#[test]
#[ignore = "rewrites translations/: cargo test -p rveg-core --lib update_catalogs -- --ignored"]
fn update_catalogs() {
    let messages = extract();
    // Template: every string, untranslated.
    let mut pot = String::from(
        "# Strings of Rustyveg to translate (generated: do not edit; see README.md).\nmsgid \"\"\nmsgstr \"\"\n\"Project-Id-Version: Rustyveg\\n\"\n\"MIME-Version: 1.0\\n\"\n\"Content-Type: text/plain; charset=UTF-8\\n\"\n\"Content-Transfer-Encoding: 8bit\\n\"\n",
    );
    for (key, m) in &messages {
        write_entry(&mut pot, key, m, &[], &[], 2);
    }
    std::fs::write(root().join("translations/rustyveg.pot"), pot).expect("rustyveg.pot");
    for lang in Lang::ALL.into_iter().filter(|l| *l != Lang::En) {
        let path = catalog_path(lang);
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let old: BTreeMap<Key, PoEntry> = parse_po(&text).into_iter().filter(|e| !e.msgid.is_empty()).map(|e| ((e.msgctxt.clone(), e.msgid.clone()), e)).collect();
        let mut out = header(&text);
        for (key, m) in &messages {
            let (msgstr, comments, fuzzy) = old.get(key).map_or((Vec::new(), Vec::new(), false), |e| (e.msgstr.clone(), e.comments.clone(), e.fuzzy));
            let mut comments = comments;
            if fuzzy {
                comments.push("#, fuzzy".into());
            }
            write_entry(&mut out, key, m, &msgstr, &comments, lang.plural_forms());
            if fuzzy {
                // `#, fuzzy` goes just before `msgid` (after `#:`): move it there.
                let entry_start = out.rfind("\n\n").map_or(0, |i| i + 2);
                let entry = out[entry_start..].replace("#, fuzzy\n", "");
                let entry = match entry.find("msgctxt").or_else(|| entry.find("msgid")) {
                    Some(i) => format!("{}#, fuzzy\n{}", &entry[..i], &entry[i..]),
                    None => entry,
                };
                out.truncate(entry_start);
                out.push_str(&entry);
            }
        }
        std::fs::write(&path, out).expect("write the catalog");
    }
}

#[test]
fn catalogs_cover_every_string() {
    let messages = extract();
    let mut problems = Vec::new();
    for lang in Lang::ALL.into_iter().filter(|l| *l != Lang::En) {
        let entries: BTreeMap<Key, PoEntry> = parse_po(lang.source()).into_iter().filter(|e| !e.msgid.is_empty()).map(|e| ((e.msgctxt.clone(), e.msgid.clone()), e)).collect();
        let mut missing = 0;
        for (key, m) in &messages {
            let Some(e) = entries.get(key) else {
                missing += 1;
                continue;
            };
            if e.fuzzy || e.msgstr.iter().any(String::is_empty) || e.msgstr.len() < if m.plural.is_some() { lang.plural_forms() } else { 1 } {
                missing += 1;
                continue;
            }
            let expected = fields(&key.1);
            for s in &e.msgstr {
                let got = fields(s);
                // A plural form may leave out `{n}` ("only one event").
                let mut want = expected.clone();
                if m.plural.is_some() {
                    want.remove("n");
                    let mut got = got.clone();
                    got.remove("n");
                    if got != want {
                        problems.push(format!("{}: “{}” → “{s}”: fields {got:?} instead of {want:?}", lang.code(), key.1));
                    }
                } else if got != want {
                    problems.push(format!("{}: “{}” → “{s}”: fields {got:?} instead of {want:?}", lang.code(), key.1));
                }
            }
        }
        if missing > 0 {
            problems.push(format!("{}: {missing} string(s) without a translation (run cargo test -p rveg-core --lib update_catalogs -- --ignored, then translate)", lang.code()));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn the_scanner_finds_every_kind_of_call() {
    let src = r#"
        let a = tr!("Delete point");
        let b = tr!("“{name}” added", name = x);
        let c = trn!("{n} event", "{n} events", k);
        let d = i18n::trc("menu", "Open");
        static E: &str = n_("Cross \"dissolve\"");
        let f = attr("not this");
        let g = tr(info.name);
        let h = tr("Two \
                    lines");
    "#;
    let found = scan(src);
    let ids: Vec<&str> = found.iter().map(|(_, id, _)| id.as_str()).collect();
    assert_eq!(ids, ["Delete point", "“{name}” added", "{n} event", "Open", "Cross \"dissolve\"", "Two lines"]);
    assert_eq!(found[2].2.as_deref(), Some("{n} events"));
    assert_eq!(found[3].0.as_deref(), Some("menu"));
    assert_eq!(fields("{a} {{b}} {c}"), BTreeSet::from(["a".to_owned(), "c".to_owned()]));
}
