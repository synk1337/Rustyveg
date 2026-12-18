//! User interface translations.
//!
//! English is the source language: every string shown to the user is written in English in the
//! code and goes through [`tr`] (or the [`tr!`](crate::tr) / [`trn!`](crate::trn) macros).
//! Strings that must live in a `static` (plug-in names, choice labels…) are marked with [`n_`]
//! and translated where they are displayed, with [`tr`].
//!
//! Translations are gettext catalogs, `translations/<code>.po` at the root of the repository,
//! built into the program. A string a catalog lacks (or marks `fuzzy`) is shown in English.
//! `translations/README.md` explains how to correct or complete a language.

use std::collections::HashMap;
use std::fmt::{Display, Write as _};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

#[cfg(test)]
mod catalogs;

/// A language of the interface.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Default)]
pub enum Lang {
    #[default]
    En,
    Fr,
    Es,
    PtBr,
    De,
    It,
    Pl,
    Tr,
    Ru,
    Ja,
    Ko,
    ZhCn,
}

impl Lang {
    /// Every language, English first, as offered in the language menu.
    pub const ALL: [Lang; 12] = [Lang::En, Lang::Fr, Lang::Es, Lang::PtBr, Lang::De, Lang::It, Lang::Pl, Lang::Tr, Lang::Ru, Lang::Ja, Lang::Ko, Lang::ZhCn];

    /// BCP 47 code, also the name of the catalog (`translations/<code>.po`).
    pub fn code(self) -> &'static str {
        match self {
            Lang::En => "en",
            Lang::Fr => "fr",
            Lang::Es => "es",
            Lang::PtBr => "pt-BR",
            Lang::De => "de",
            Lang::It => "it",
            Lang::Pl => "pl",
            Lang::Tr => "tr",
            Lang::Ru => "ru",
            Lang::Ja => "ja",
            Lang::Ko => "ko",
            Lang::ZhCn => "zh-CN",
        }
    }

    /// Name of the language in that language (never translated).
    pub fn native_name(self) -> &'static str {
        match self {
            Lang::En => "English",
            Lang::Fr => "Français",
            Lang::Es => "Español",
            Lang::PtBr => "Português (Brasil)",
            Lang::De => "Deutsch",
            Lang::It => "Italiano",
            Lang::Pl => "Polski",
            Lang::Tr => "Türkçe",
            Lang::Ru => "Русский",
            Lang::Ja => "日本語",
            Lang::Ko => "한국어",
            Lang::ZhCn => "简体中文",
        }
    }

    /// Language of a locale name such as `fr-FR`, `pt_BR`, `zh-Hans-CN` or `de`
    /// (`None` if Rustyveg is not translated into it).
    pub fn from_code(code: &str) -> Option<Lang> {
        let lower = code.trim().to_ascii_lowercase().replace('_', "-");
        let primary = lower.split('-').next().unwrap_or("");
        Some(match primary {
            "en" => Lang::En,
            "fr" => Lang::Fr,
            "es" => Lang::Es,
            // Brazilian Portuguese is the only Portuguese we have: better than English for Portugal.
            "pt" => Lang::PtBr,
            "de" => Lang::De,
            "it" => Lang::It,
            "pl" => Lang::Pl,
            "tr" => Lang::Tr,
            "ru" => Lang::Ru,
            "ja" => Lang::Ja,
            "ko" => Lang::Ko,
            "zh" => Lang::ZhCn,
            _ => return None,
        })
    }

    /// Decimal comma ("37,5") rather than decimal point ("37.5").
    pub fn decimal_comma(self) -> bool {
        matches!(self, Lang::Fr | Lang::Es | Lang::PtBr | Lang::De | Lang::It | Lang::Pl | Lang::Tr | Lang::Ru)
    }

    /// Number of plural forms of the language, as its catalog lists them (`msgstr[0]`…).
    pub fn plural_forms(self) -> usize {
        match self {
            Lang::Ja | Lang::Ko | Lang::ZhCn => 1,
            Lang::Pl | Lang::Ru => 3,
            _ => 2,
        }
    }

    /// Which plural form (`msgstr[i]`) goes with the count `n` (CLDR rules for integers).
    pub fn plural_index(self, n: u64) -> usize {
        let (m10, m100) = (n % 10, n % 100);
        match self {
            Lang::Ja | Lang::Ko | Lang::ZhCn => 0,
            // 0 and 1 are singular.
            Lang::Fr | Lang::PtBr => usize::from(n > 1),
            Lang::Ru => {
                if m10 == 1 && m100 != 11 {
                    0
                } else if (2..=4).contains(&m10) && !(12..=14).contains(&m100) {
                    1
                } else {
                    2
                }
            }
            Lang::Pl => {
                if n == 1 {
                    0
                } else if (2..=4).contains(&m10) && !(12..=14).contains(&m100) {
                    1
                } else {
                    2
                }
            }
            _ => usize::from(n != 1),
        }
    }

    /// The `Plural-Forms` header of the language's catalog.
    pub fn plural_header(self) -> &'static str {
        match self {
            Lang::Ja | Lang::Ko | Lang::ZhCn => "nplurals=1; plural=0;",
            Lang::Fr | Lang::PtBr => "nplurals=2; plural=(n > 1);",
            Lang::Ru => "nplurals=3; plural=(n%10==1 && n%100!=11 ? 0 : n%10>=2 && n%10<=4 && (n%100<12 || n%100>14) ? 1 : 2);",
            Lang::Pl => "nplurals=3; plural=(n==1 ? 0 : n%10>=2 && n%10<=4 && (n%100<12 || n%100>14) ? 1 : 2);",
            _ => "nplurals=2; plural=(n != 1);",
        }
    }

    /// The catalog built into the program (empty for English, the source language).
    fn source(self) -> &'static str {
        macro_rules! po {
            ($code:literal) => {
                include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../translations/", $code, ".po"))
            };
        }
        match self {
            Lang::En => "",
            Lang::Fr => po!("fr"),
            Lang::Es => po!("es"),
            Lang::PtBr => po!("pt-BR"),
            Lang::De => po!("de"),
            Lang::It => po!("it"),
            Lang::Pl => po!("pl"),
            Lang::Tr => po!("tr"),
            Lang::Ru => po!("ru"),
            Lang::Ja => po!("ja"),
            Lang::Ko => po!("ko"),
            Lang::ZhCn => po!("zh-CN"),
        }
    }

    fn index(self) -> usize {
        Lang::ALL.iter().position(|l| *l == self).unwrap_or(0)
    }
}

static CURRENT: AtomicU8 = AtomicU8::new(0);

/// Language of the interface.
pub fn language() -> Lang {
    Lang::ALL[CURRENT.load(Ordering::Relaxed) as usize % Lang::ALL.len()]
}

/// Changes the language of the interface (takes effect at the next frame).
pub fn set_language(lang: Lang) {
    CURRENT.store(lang.index() as u8, Ordering::Relaxed);
}

/// Marks a string for translation without translating it, for `static` items: the translation
/// happens where it is displayed, with [`tr`].
pub const fn n_(s: &'static str) -> &'static str {
    s
}

/// Translation of `s` in the current language (`s` itself if there is none).
pub fn tr(s: &str) -> &str {
    match catalog(language()).get(s) {
        Some(forms) => forms[0],
        None => s,
    }
}

/// Translation of `s` in the sense given by `context` (`msgctxt`), for an English word that
/// two languages would translate differently in two places.
pub fn trc<'a>(context: &str, s: &'a str) -> &'a str {
    match catalog(language()).get(&format!("{context}\u{4}{s}")) {
        Some(forms) => forms[0],
        None => s,
    }
}

/// Singular (`one`) or plural (`other`) form for the count `n`, translated.
pub fn trn<'a>(one: &'a str, other: &'a str, n: u64) -> &'a str {
    let lang = language();
    match catalog(lang).get(one) {
        Some(forms) => forms.get(lang.plural_index(n)).or(forms.last()).copied().unwrap_or(other),
        None if n == 1 => one,
        None => other,
    }
}

/// Replaces the named fields `{name}` of `template` with their values (`{{` and `}}` give braces).
/// An unknown field is left as it is, so that a mistake in a catalog shows instead of vanishing.
pub fn format(template: &str, args: &[(&str, &dyn Display)]) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let mut rest = template;
    while let Some(i) = rest.find(['{', '}']) {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        if tail.starts_with("{{") || tail.starts_with("}}") {
            out.push_str(&tail[..1]);
            rest = &tail[2..];
            continue;
        }
        if let (true, Some(end)) = (tail.starts_with('{'), tail.find('}')) {
            let name = &tail[1..end];
            match args.iter().find(|(n, _)| *n == name) {
                Some((_, value)) => {
                    let _ = write!(out, "{value}");
                }
                None => out.push_str(&tail[..=end]),
            }
            rest = &tail[end + 1..];
        } else {
            out.push_str(&tail[..1]);
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    out
}

/// `v` with `decimals` decimals and the decimal separator of the current language.
pub fn decimal(v: f64, decimals: usize) -> String {
    let s = format!("{v:.decimals$}");
    if language().decimal_comma() { s.replace('.', ",") } else { s }
}

/// Reads a number typed by the user: decimal comma or point, typographic minus sign.
pub fn parse_decimal(text: &str) -> Option<f64> {
    text.trim().replace(',', ".").replace('\u{2212}', "-").parse::<f64>().ok().filter(|v| v.is_finite())
}

/// Translated string (with named fields) of the current language.
///
/// `tr!("Delete")` gives a `&str`; `tr!("“{name}” added", name = media.name)` a `String`.
#[macro_export]
macro_rules! tr {
    ($s:literal) => {
        $crate::i18n::tr($s)
    };
    ($s:literal, $($name:ident = $value:expr),+ $(,)?) => {
        $crate::i18n::format($crate::i18n::tr($s), &[$((stringify!($name), &$value as &dyn ::std::fmt::Display)),+])
    };
}

/// Translated singular or plural, chosen by `n`, which also fills the field `{n}`.
///
/// `trn!("{n} event", "{n} events", count)`, other fields as for [`tr!`].
#[macro_export]
macro_rules! trn {
    ($one:literal, $other:literal, $n:expr $(, $name:ident = $value:expr)* $(,)?) => {{
        let n = $n;
        $crate::i18n::format($crate::i18n::trn($one, $other, n as u64), &[("n", &n as &dyn ::std::fmt::Display) $(, (stringify!($name), &$value as &dyn ::std::fmt::Display))*])
    }};
}

type Catalog = HashMap<String, Vec<&'static str>>;

fn catalog(lang: Lang) -> &'static Catalog {
    static CATALOGS: [OnceLock<Catalog>; 12] = [const { OnceLock::new() }; 12];
    CATALOGS[lang.index()].get_or_init(|| {
        let mut map = Catalog::new();
        for e in parse_po(lang.source()) {
            if e.fuzzy || e.msgid.is_empty() || e.msgstr.iter().any(|s| s.is_empty()) || e.msgstr.is_empty() {
                continue;
            }
            let key = match &e.msgctxt {
                Some(c) => format!("{c}\u{4}{}", e.msgid),
                None => e.msgid,
            };
            // The catalog lives as long as the program: its strings can be lent as `'static`.
            map.insert(key, e.msgstr.into_iter().map(|s| &*Box::leak(s.into_boxed_str())).collect());
        }
        map
    })
}

/// One entry of a gettext catalog.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct PoEntry {
    pub msgctxt: Option<String>,
    pub msgid: String,
    pub msgid_plural: Option<String>,
    /// `msgstr`, or `msgstr[0]`, `msgstr[1]`… for a plural.
    pub msgstr: Vec<String>,
    pub fuzzy: bool,
    /// Translator and extraction comments (`#` lines), kept as they are.
    pub comments: Vec<String>,
}

/// Reads a gettext catalog (`.po`), header included (the entry whose `msgid` is empty).
pub fn parse_po(text: &str) -> Vec<PoEntry> {
    #[derive(PartialEq)]
    enum Field {
        None,
        Ctxt,
        Id,
        Plural,
        Str(usize),
    }
    let mut entries = Vec::new();
    let mut e = PoEntry::default();
    let mut field = Field::None;
    let mut started = false;
    let mut flush = |e: &mut PoEntry, started: &mut bool| {
        if *started {
            entries.push(std::mem::take(e));
        }
        *started = false;
    };
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(comment) = line.strip_prefix('#') {
            // `#~`: obsolete entry, kept by tools but no longer used.
            if comment.starts_with('~') {
                continue;
            }
            if started && field != Field::None && !matches!(field, Field::Ctxt) {
                flush(&mut e, &mut started);
                field = Field::None;
            }
            if let Some(flags) = comment.strip_prefix(',') {
                e.fuzzy |= flags.split(',').any(|f| f.trim() == "fuzzy");
            }
            e.comments.push(line.to_owned());
            continue;
        }
        let (keyword, rest) = match line.find(' ') {
            Some(i) if !line.starts_with('"') => (&line[..i], line[i..].trim()),
            _ => ("", line),
        };
        let value = unquote(rest);
        match keyword {
            "msgctxt" => {
                if started && field != Field::None {
                    flush(&mut e, &mut started);
                }
                started = true;
                e.msgctxt = Some(value);
                field = Field::Ctxt;
            }
            "msgid" => {
                if started && !matches!(field, Field::Ctxt | Field::None) {
                    flush(&mut e, &mut started);
                }
                started = true;
                e.msgid = value;
                field = Field::Id;
            }
            "msgid_plural" => {
                e.msgid_plural = Some(value);
                field = Field::Plural;
            }
            "" => match field {
                Field::Ctxt => e.msgctxt.get_or_insert_with(String::new).push_str(&value),
                Field::Id => e.msgid.push_str(&value),
                Field::Plural => e.msgid_plural.get_or_insert_with(String::new).push_str(&value),
                Field::Str(i) => e.msgstr[i].push_str(&value),
                Field::None => {}
            },
            k if k.starts_with("msgstr") => {
                let i = k.strip_prefix("msgstr[").and_then(|r| r.strip_suffix(']')).and_then(|n| n.parse().ok()).unwrap_or(0);
                if e.msgstr.len() <= i {
                    e.msgstr.resize(i + 1, String::new());
                }
                e.msgstr[i] = value;
                field = Field::Str(i);
            }
            _ => {}
        }
    }
    flush(&mut e, &mut started);
    entries
}

/// Content of a quoted `.po` string, escapes decoded.
fn unquote(s: &str) -> String {
    let inner = s.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(s);
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// `s` as a quoted `.po` string; a text of several lines is split after each line break, the
/// way gettext tools write it.
pub fn quote(s: &str) -> String {
    let escape = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"").replace('\t', "\\t").replace('\n', "\\n");
    if !s.contains('\n') || (s.ends_with('\n') && s.matches('\n').count() == 1) {
        return format!("\"{}\"", escape(s));
    }
    let mut out = String::from("\"\"");
    for part in s.split_inclusive('\n') {
        out.push_str(&format!("\n\"{}\"", escape(part)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plural_rules_follow_cldr() {
        let forms = |l: Lang| [0u64, 1, 2, 5, 11, 21, 22, 25, 112].map(|n| l.plural_index(n));
        assert_eq!(forms(Lang::En), [1, 0, 1, 1, 1, 1, 1, 1, 1]);
        assert_eq!(forms(Lang::Fr), [0, 0, 1, 1, 1, 1, 1, 1, 1]);
        assert_eq!(forms(Lang::Ru), [2, 0, 1, 2, 2, 0, 1, 2, 2]);
        assert_eq!(forms(Lang::Pl), [2, 0, 1, 2, 2, 2, 1, 2, 2]);
        assert_eq!(forms(Lang::Ja), [0; 9]);
        for l in Lang::ALL {
            assert!((0..200).all(|n| l.plural_index(n) < l.plural_forms()), "{l:?}");
        }
    }

    #[test]
    fn locale_names_find_their_language() {
        assert_eq!(Lang::from_code("fr-FR"), Some(Lang::Fr));
        assert_eq!(Lang::from_code("pt_PT"), Some(Lang::PtBr));
        assert_eq!(Lang::from_code("zh-Hans-CN"), Some(Lang::ZhCn));
        assert_eq!(Lang::from_code("EN-us"), Some(Lang::En));
        assert_eq!(Lang::from_code("ar-SA"), None);
        for l in Lang::ALL {
            assert_eq!(Lang::from_code(l.code()), Some(l));
        }
    }

    #[test]
    fn fields_are_filled_by_name_in_any_order() {
        let n = 3;
        assert_eq!(format("{b} then {a}", &[("a", &1), ("b", &"two")]), "two then 1");
        assert_eq!(format("{{literal}} {n} {missing}", &[("n", &n)]), "{literal} 3 {missing}");
        assert_eq!(format("50 % · “{x}”", &[("x", &"é")]), "50 % · “é”");
    }

    #[test]
    fn catalogs_are_read_like_gettext_does() {
        let po = r#"
# Header
msgid ""
msgstr ""
"Content-Type: text/plain; charset=UTF-8\n"

#: crates/app/src/x.rs
msgid "Delete point"
msgstr "Supprimer le point"

#, fuzzy
msgid "Speed"
msgstr "Vitesse ?"

msgctxt "menu"
msgid "Open"
msgstr "Ouvrir"

msgid "{n} event"
msgid_plural "{n} events"
msgstr[0] "{n} événement"
msgstr[1] "{n} événements"

msgid ""
"Two lines,\n"
"one entry"
msgstr "Deux \"lignes\""

#~ msgid "Gone"
#~ msgstr "Parti"
"#;
        let e = parse_po(po);
        assert_eq!(e.len(), 6, "{e:#?}");
        assert_eq!(e[0].msgid, "");
        assert_eq!((e[1].msgid.as_str(), e[1].msgstr[0].as_str()), ("Delete point", "Supprimer le point"));
        assert!(e[2].fuzzy);
        assert_eq!(e[3].msgctxt.as_deref(), Some("menu"));
        assert_eq!(e[4].msgid_plural.as_deref(), Some("{n} events"));
        assert_eq!(e[4].msgstr, ["{n} événement", "{n} événements"]);
        assert_eq!(e[5].msgid, "Two lines,\none entry");
        assert_eq!(e[5].msgstr[0], "Deux \"lignes\"");
        assert_eq!(parse_po(&format!("msgid {}\nmsgstr \"x\"", quote("a\nb \"c\"")))[0].msgid, "a\nb \"c\"");
    }

    #[test]
    fn numbers_take_the_separator_of_the_language() {
        assert_eq!(parse_decimal(" 37,5 "), Some(37.5));
        assert_eq!(parse_decimal("\u{2212}100"), Some(-100.0));
        assert_eq!(parse_decimal("abc"), None);
    }
}
