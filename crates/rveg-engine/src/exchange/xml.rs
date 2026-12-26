//! Reading XML: elements, their attributes and their text, enough for the files of other editors
//! (no namespaces, no external entities).

use rveg_core::tr;

/// Elements one inside another, at most: a real file has about thirty.
const DEEPEST: usize = 400;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Node {
    pub name: String,
    pub attrs: Vec<(String, String)>,
    /// Its own text, without that of the elements inside it.
    pub text: String,
    pub children: Vec<Node>,
}

impl Node {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    /// The first element `name` inside it.
    pub fn child(&self, name: &str) -> Option<&Node> {
        self.children.iter().find(|c| c.name == name)
    }

    pub fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Node> {
        self.children.iter().filter(move |c| c.name == name)
    }

    /// The element at the end of `path` ("media/video/format").
    pub fn at(&self, path: &str) -> Option<&Node> {
        path.split('/').try_fold(self, |n, name| n.child(name))
    }

    /// The text at the end of `path`, without the spaces around it; `None`: empty, or no such element.
    pub fn text_at(&self, path: &str) -> Option<&str> {
        self.at(path).map(|n| n.text.trim()).filter(|t| !t.is_empty())
    }

    pub fn number_at(&self, path: &str) -> Option<f64> {
        self.text_at(path).and_then(number)
    }

    /// Itself, then all that is inside it, in the order of the file.
    pub fn everything(&self) -> impl Iterator<Item = &Node> {
        let mut todo = vec![self];
        std::iter::from_fn(move || {
            let n = todo.pop()?;
            todo.extend(n.children.iter().rev());
            Some(n)
        })
    }
}

/// A number as programs write it, with a point or a comma.
pub fn number(text: &str) -> Option<f64> {
    text.trim().replace(',', ".").parse().ok().filter(|x: &f64| x.is_finite())
}

/// The text of a file: UTF-8, UTF-16 with its mark, or the Western code page.
pub fn decode(bytes: &[u8]) -> String {
    crate::subtitles::decode(bytes)
}

/// The outermost element of `text`.
pub fn parse(text: &str) -> Result<Node, String> {
    let mut open: Vec<Node> = Vec::new();
    let mut rest = text;
    let line = |rest: &str| text[..text.len() - rest.len()].matches('\n').count() + 1;
    let damaged = |rest: &str| tr!("damaged file, line {n}", n = line(rest));
    loop {
        let Some(at) = rest.find('<') else { return Err(damaged("")) };
        if let Some(n) = open.last_mut() {
            n.text += &unescaped(&rest[..at]);
        }
        rest = &rest[at..];
        // What says nothing of the edit.
        let skipped = [("<!--", "-->"), ("<?", "?>")].into_iter().find(|(from, _)| rest.starts_with(from));
        if let Some((from, to)) = skipped {
            let end = rest[from.len()..].find(to).ok_or_else(|| damaged(rest))?;
            rest = &rest[from.len() + end + to.len()..];
            continue;
        }
        if let Some(raw) = rest.strip_prefix("<![CDATA[") {
            let end = raw.find("]]>").ok_or_else(|| damaged(rest))?;
            if let Some(n) = open.last_mut() {
                n.text += &raw[..end];
            }
            rest = &raw[end + 3..];
            continue;
        }
        if rest.starts_with("<!") {
            rest = after_doctype(rest).ok_or_else(|| damaged(rest))?;
            continue;
        }
        if let Some(closing) = rest.strip_prefix("</") {
            let end = closing.find('>').ok_or_else(|| damaged(rest))?;
            let node = open.pop().filter(|n| n.name == closing[..end].trim()).ok_or_else(|| damaged(rest))?;
            rest = &closing[end + 1..];
            match open.last_mut() {
                Some(parent) => parent.children.push(node),
                None => return Ok(node),
            }
            continue;
        }
        let (node, closed, after) = tag(rest).ok_or_else(|| damaged(rest))?;
        if open.len() >= DEEPEST {
            return Err(damaged(rest));
        }
        rest = after;
        match (closed, open.last_mut()) {
            (false, _) => open.push(node),
            (true, Some(parent)) => parent.children.push(node),
            (true, None) => return Ok(node),
        }
    }
}

/// What follows a `<!DOCTYPE …>`, whose own `[…]` may hold other `<…>`.
fn after_doctype(text: &str) -> Option<&str> {
    let mut depth = 0i32;
    for (i, c) in text.char_indices() {
        match c {
            '<' | '[' => depth += 1,
            '>' | ']' => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return Some(&text[i + 1..]);
        }
    }
    None
}

/// The element that `text` opens, whether it is closed at once, and what follows.
fn tag(text: &str) -> Option<(Node, bool, &str)> {
    let mut rest = text.strip_prefix('<')?;
    let end = rest.find(|c: char| c.is_whitespace() || c == '>' || c == '/')?;
    let mut node = Node { name: rest[..end].to_owned(), ..Node::default() };
    if node.name.is_empty() {
        return None;
    }
    rest = &rest[end..];
    loop {
        rest = rest.trim_start();
        if let Some(after) = rest.strip_prefix("/>") {
            return Some((node, true, after));
        }
        if let Some(after) = rest.strip_prefix('>') {
            return Some((node, false, after));
        }
        let (name, value) = rest.split_once('=')?;
        let value = value.trim_start();
        let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''))?;
        let end = value[1..].find(quote)?;
        node.attrs.push((name.trim().to_owned(), unescaped(&value[1..=end])));
        rest = &value[end + 2..];
    }
}

fn unescaped(text: &str) -> String {
    if !text.contains('&') {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out += &rest[..at];
        rest = &rest[at..];
        let entity = rest.find(';').filter(|end| *end <= 12).and_then(|end| Some((character(&rest[1..end])?, end)));
        match entity {
            Some((c, end)) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            // A lone "&", as some programs leave them in names.
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out + rest
}

fn character(entity: &str) -> Option<char> {
    Some(match entity {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        _ => {
            let code = entity.strip_prefix('#')?;
            let code = match code.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                None => code.parse().ok()?,
            };
            return char::from_u32(code);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elements_attributes_and_text_are_read() {
        let text = "\u{feff}<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n<!DOCTYPE xmeml [<!ELEMENT a (b)>]>\r\n<!-- a <comment> -->\r\n\
            <xmeml version = '4'><name>Tom &amp; J&#xe9;r&#244;me &lt;3 R&D</name><empty/><x a=\"1 > 0\" b='&quot;'><y>1,5</y>  <y> 2 </y></x><t><![CDATA[<b>&amp;</b>]]></t></xmeml>\n";
        let n = parse(text).unwrap();
        assert_eq!((n.name.as_str(), n.attr("version")), ("xmeml", Some("4")));
        assert_eq!(n.text_at("name"), Some("Tom & Jérôme <3 R&D"));
        assert_eq!((n.text_at("empty"), n.text_at("nothing/here")), (None, None));
        let x = n.child("x").unwrap();
        assert_eq!((x.attr("a"), x.attr("b"), x.attr("c")), (Some("1 > 0"), Some("\""), None));
        assert_eq!(x.all("y").filter_map(|y| number(&y.text)).collect::<Vec<_>>(), [1.5, 2.0]);
        assert_eq!(n.number_at("x/y"), Some(1.5));
        assert_eq!(n.text_at("t"), Some("<b>&amp;</b>"));
        assert_eq!(n.everything().map(|n| n.name.as_str()).collect::<Vec<_>>(), ["xmeml", "name", "empty", "x", "y", "y", "t"]);
    }

    #[test]
    fn a_damaged_file_says_where() {
        for bad in ["", "plain text", "<a>", "<a><b></a>", "<a b></a>", "<a b=1/>", "<a>\n<!-- never closed </a>", "<a", "< a/>", "<!DOCTYPE x", "</a>", "<a b=\"é"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        assert!(parse("<a>\n<b>\n</c></a>").unwrap_err().contains('3'));
        let deep = "<a>".repeat(100_000);
        assert!(parse(&deep).is_err());
    }
}
