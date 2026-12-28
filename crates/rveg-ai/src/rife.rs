//! RIFE 4.25 (hzwer, MIT), as this editor runs it: where each point of the picture between two others
//! comes from in both of them, and which one to believe there. Nothing here draws a picture: the
//! editor moves the points of the two, with all the depth and the transparency they have.
//!
//! The graph is written from the published description of the network, and its weights are read from
//! the file its author publishes, one for a processor, one for a graphics card in halves (16 bits):
//! there, positions stay in 32 bits, since half as many would miss by a pixel.

use crate::onnx::{Graph, Node, Setting, port};
use crate::packed::pack_with;
use crate::tensor::{Kind, Tensor};

/// The pictures given are a multiple of this wide and high: the network looks at them from sixteen
/// times smaller, then by four.
pub(crate) const STEP: usize = 64;

/// Side of the places it answers for, in points.
pub(crate) const CELL: i64 = 2;

/// Each look at the pictures: how many times smaller, and how many numbers it keeps for each place.
const LOOKS: [(i64, usize); 5] = [(16, 192), (8, 128), (4, 96), (2, 64), (1, 32)];

/// What a `.pkl` file of PyTorch holds: numbers in 32 bits, by their names.
struct Weights<'a> {
    file: &'a [u8],
    /// The name of each table, and that of the file its numbers are in.
    names: Vec<(String, String)>,
}

impl Weights<'_> {
    /// Such a file is an archive whose files are not compressed: one says what the others are. Nothing in it
    /// is run: only the names are looked for.
    fn read(file: &[u8]) -> Result<Weights<'_>, String> {
        let says = stored(file, "data.pkl").ok_or("not a file of weights")?;
        let mut names: Vec<(String, String)> = Vec::new();
        let mut last = None;
        for word in words(says)? {
            if word.ends_with(".weight") || word.ends_with(".bias") || word.ends_with(".beta") {
                last = Some(word.trim_start_matches("module.").to_owned());
            } else if !word.is_empty() && word.bytes().all(|b| b.is_ascii_digit()) {
                names.extend(last.take().map(|name| (name, word.to_owned())));
            }
        }
        Ok(Weights { file, names })
    }

    fn get(&self, name: &str, shape: &[usize]) -> Result<Tensor, String> {
        let (_, place) = self.names.iter().find(|n| n.0 == name).ok_or_else(|| format!("no weights {name}"))?;
        let bytes = stored(self.file, &format!("data/{place}")).ok_or_else(|| format!("{name}: its numbers are missing"))?;
        let mut t = Tensor::zeros(Kind::F32, shape);
        if bytes.len() != t.bytes().len() {
            return Err(format!("{name}: {} bytes for {shape:?}", bytes.len()));
        }
        t.bytes_mut().copy_from_slice(bytes);
        Ok(t)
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

/// The graph being written.
struct Draft<'a> {
    g: Graph,
    weights: &'a Weights<'a>,
    /// For a graphics card: in halves, but for positions.
    halves: bool,
    made: usize,
}

impl Draft<'_> {
    fn op(&mut self, op: &str, inputs: &[&str], settings: &[(&str, Setting)]) -> String {
        self.made += 1;
        let name = format!("n{}", self.made);
        self.g.add(Node { op, inputs, outputs: &[&name], settings });
        name
    }

    /// Small numbers of the graph itself.
    fn numbers(&mut self, name: &str, shape: &[usize], values: &[f32]) {
        if !self.g.weights.iter().any(|w| w.0 == name) {
            self.g.weights.push((name.to_owned(), Tensor::f32(shape, values)));
        }
    }

    fn learned(&mut self, name: &str, shape: &[usize]) -> Result<String, String> {
        if !self.g.weights.iter().any(|w| w.0 == name) {
            self.g.weights.push((name.to_owned(), self.weights.get(name, shape)?));
        }
        Ok(name.to_owned())
    }

    /// The numbers of what goes from one operation to the next.
    fn light(&mut self, x: &str) -> String {
        self.op("Cast", &[x], &[("to", Setting::Int(if self.halves { 10 } else { 1 }))])
    }

    /// Positions, in 32 bits.
    fn exact(&mut self, x: &str) -> String {
        if self.halves { self.op("Cast", &[x], &[("to", Setting::Int(1))]) } else { x.to_owned() }
    }

    fn times(&mut self, x: &str, by: f32) -> String {
        let name = format!("by {by}");
        self.numbers(&name, &[1], &[by]);
        self.op("Mul", &[x, &name], &[])
    }

    fn cut(&mut self, x: &str, sizes: &[i64]) -> Vec<String> {
        let name = format!("cut {sizes:?}");
        if !self.g.weights.iter().any(|w| w.0 == name) {
            self.g.weights.push((name.clone(), Tensor::i64(&[sizes.len()], sizes)));
        }
        self.made += 1;
        let out: Vec<String> = (0..sizes.len()).map(|k| format!("n{} {k}", self.made)).collect();
        let outputs: Vec<&str> = out.iter().map(String::as_str).collect();
        self.g.add(Node { op: "Split", inputs: &[x, &name], outputs: &outputs, settings: &[("axis", Setting::Int(1))] });
        out
    }

    fn joined(&mut self, all: &[&str]) -> String {
        self.op("Concat", all, &[("axis", Setting::Int(1))])
    }

    fn conv(&mut self, x: &str, name: &str, from: usize, to: usize, stride: i64) -> Result<String, String> {
        let (w, b) = (self.learned(&format!("{name}.weight"), &[to, from, 3, 3])?, self.learned(&format!("{name}.bias"), &[to])?);
        Ok(self.op("Conv", &[x, &w, &b], &[("kernel_shape", Setting::Ints(&[3, 3])), ("pads", Setting::Ints(&[1, 1, 1, 1])), ("strides", Setting::Ints(&[stride, stride]))]))
    }

    /// Twice as large.
    fn grown(&mut self, x: &str, name: &str, from: usize, to: usize) -> Result<String, String> {
        let (w, b) = (self.learned(&format!("{name}.weight"), &[from, to, 4, 4])?, self.learned(&format!("{name}.bias"), &[to])?);
        Ok(self.op("ConvTranspose", &[x, &w, &b], &[("kernel_shape", Setting::Ints(&[4, 4])), ("pads", Setting::Ints(&[1, 1, 1, 1])), ("strides", Setting::Ints(&[2, 2]))]))
    }

    fn leaky(&mut self, x: &str) -> String {
        self.op("LeakyRelu", &[x], &[("alpha", Setting::Real(0.2))])
    }

    fn resized(&mut self, x: &str, by: f32) -> String {
        if by == 1.0 {
            return x.to_owned();
        }
        let name = format!("size {by}");
        self.numbers(&name, &[4], &[1.0, 1.0, by, by]);
        self.op("Resize", &[x, "", &name], &[("coordinate_transformation_mode", Setting::Text("half_pixel")), ("mode", Setting::Text("linear"))])
    }

    /// `x`, each of its points read where `way` says (two numbers for each: how far across, and down).
    fn moved(&mut self, x: &str, way: &str) -> String {
        // From the first pixel (-1) to the last one (1).
        let across = self.cut(way, &[1, 1]);
        let far = self.op("Mul", &[&across[0], "across pixel"], &[]);
        let far = self.op("Add", &[&far, "across"], &[]);
        let low = self.op("Mul", &[&across[1], "down pixel"], &[]);
        let low = self.op("Add", &[&low, "down"], &[]);
        let places = self.joined(&[&far, &low]);
        let places = self.op("Transpose", &[&places], &[("perm", Setting::Ints(&[0, 2, 3, 1]))]);
        // DirectML 1.15 gives numbers that are none when the picture is in halves and the places are not.
        let x = self.exact(x);
        let x = self.op("GridSample", &[&x, &places], &[("align_corners", Setting::Int(1)), ("mode", Setting::Text("bilinear")), ("padding_mode", Setting::Text("border"))]);
        if self.halves { self.light(&x) } else { x }
    }

    /// A picture as it is given, then as the network takes it, with what it sees in it.
    fn picture(&mut self, name: &str) -> Result<(String, String), String> {
        let x = self.op("Transpose", &[name], &[("perm", Setting::Ints(&[0, 3, 1, 2]))]);
        let x = self.light(&x);
        let x = self.times(&x, 1.0 / 255.0);
        let mut y = x.clone();
        for (k, (from, stride)) in [(3, 2), (16, 1), (16, 1)].into_iter().enumerate() {
            y = self.conv(&y, &format!("encode.cnn{k}"), from, 16, stride)?;
            y = self.leaky(&y);
        }
        let y = self.grown(&y, "encode.cnn3", 16, 4)?;
        Ok((x, y))
    }

    /// One look: how to change the ways, which picture to believe, and what it says to the next one.
    fn look(&mut self, k: usize, seen: &[&str], ways: Option<&str>) -> Result<[String; 3], String> {
        let (smaller, wide) = LOOKS[k];
        let by = 1.0 / smaller as f32;
        let x = self.joined(seen);
        let mut x = self.resized(&x, by);
        if let Some(ways) = ways {
            let ways = self.light(ways);
            let ways = self.resized(&ways, by);
            let ways = if smaller == 1 { ways } else { self.times(&ways, by) };
            x = self.joined(&[&x, &ways]);
        }
        let name = format!("block{k}");
        x = self.conv(&x, &format!("{name}.conv0.0.0"), if k == 0 { 15 } else { 28 }, wide / 2, 2)?;
        x = self.leaky(&x);
        x = self.conv(&x, &format!("{name}.conv0.1.0"), wide / 2, wide, 2)?;
        x = self.leaky(&x);
        for n in 0..8 {
            let name = format!("{name}.convblock.{n}");
            let y = self.conv(&x, &format!("{name}.conv"), wide, wide, 1)?;
            let beta = self.learned(&format!("{name}.beta"), &[1, wide, 1, 1])?;
            let y = self.op("Mul", &[&y, &beta], &[]);
            let y = self.op("Add", &[&y, &x], &[]);
            x = self.leaky(&y);
        }
        let x = self.grown(&x, &format!("{name}.lastconv.0"), wide, 4 * 13)?;
        let x = self.op("DepthToSpace", &[&x], &[("blocksize", Setting::Int(2)), ("mode", Setting::Text("CRD"))]);
        let x = self.resized(&x, smaller as f32);
        let [ways, which, says] = <[String; 3]>::try_from(self.cut(&x, &[4, 1, 8])).map_err(|_| "not three parts")?;
        let ways = self.exact(&ways);
        Ok([if smaller == 1 { ways } else { self.times_exact(&ways, smaller as f32) }, which, says])
    }

    /// [`times`](Self::times) for positions.
    fn times_exact(&mut self, x: &str, by: f32) -> String {
        // A number of the graph is in halves with the others: this one is exact in halves too.
        let name = format!("by {by}");
        self.numbers(&name, &[1], &[by]);
        let by = self.exact(&name);
        self.op("Mul", &[x, &by], &[])
    }
}

/// The graph. Given: the pictures `a` and `b` (bytes, red, green and blue of each point, in lines), the
/// instant `t` (0: that of `a`, 1: that of `b`), and where the points are ([`crate::between`]). `ways`: for each
/// place ([`CELL`]), how far across and down it is read in `a`, then in `b`, and how much of `a` there is in it.
fn graph(weights: &Weights, halves: bool) -> Result<Graph, String> {
    let given: [(&str, Kind, &[i64]); 7] = [
        ("a", Kind::U8, &[1, 0, 0, 3]),
        ("b", Kind::U8, &[1, 0, 0, 3]),
        ("t", Kind::F32, &[1, 1, 1, 1]),
        ("across", Kind::F32, &[1, 1, 1, 0]),
        ("down", Kind::F32, &[1, 1, 0, 1]),
        ("across pixel", Kind::F32, &[1, 1, 1, 1]),
        ("down pixel", Kind::F32, &[1, 1, 1, 1]),
    ];
    let inputs = given.iter().map(|(name, kind, shape)| ((*name).to_owned(), port(name, *kind, shape).0)).collect();
    let mut d = Draft { g: Graph { nodes: Vec::new(), weights: Vec::new(), inputs, outputs: vec!["ways".to_owned()] }, weights, halves, made: 0 };
    let ((a, seen_a), (b, seen_b)) = (d.picture("a")?, d.picture("b")?);
    // The instant, at each point.
    let nothing = d.op("Sub", &["across", "across"], &[]);
    let when = d.op("Add", &["t", &nothing], &[]);
    let nothing = d.op("Sub", &["down", "down"], &[]);
    let when = d.op("Add", &[&when, &nothing], &[]);
    let when = d.light(&when);

    let [mut ways, mut which, mut says] = d.look(0, &[&a, &b, &seen_a, &seen_b, &when], None)?;
    for k in 1..LOOKS.len() {
        let way = d.cut(&ways, &[2, 2]);
        let moved = [(&a, 0), (&b, 1), (&seen_a, 0), (&seen_b, 1)].map(|(x, n)| d.moved(x, &way[n]));
        let [more, next, said] = d.look(k, &[&moved[0], &moved[1], &moved[2], &moved[3], &when, &which, &says], Some(&ways))?;
        ways = d.op("Add", &[&ways, &more], &[]);
        (which, says) = (next, said);
    }
    let which = d.op("Sigmoid", &[&which], &[]);
    let which = d.exact(&which);
    let all = d.joined(&[&ways, &which]);
    // A place for four points: as good, since each look tells them by four, and four times less to send.
    let all = d.op("AveragePool", &[&all], &[("kernel_shape", Setting::Ints(&[CELL, CELL])), ("strides", Setting::Ints(&[CELL, CELL]))]);
    d.g.add(Node { op: "Cast", inputs: &[&all], outputs: &["ways"], settings: &[("to", Setting::Int(10))] });
    d.g.tidy()?;
    Ok(d.g)
}

/// The file of the model, from the weights its author publishes (`flownet.pkl`).
pub fn pack_rife(flownet: &[u8]) -> Result<Vec<u8>, String> {
    let weights = Weights::read(flownet)?;
    pack_with(&[(crate::between::MODEL, graph(&weights, false)?, Some(graph(&weights, true)?))])
}
