//! RIFE 4.25 (hzwer, MIT), as this editor runs it: where each point of the picture between two others
//! comes from in both of them, and which one to believe there. Nothing here draws a picture: the
//! editor moves the points of the two, with all the depth and the transparency they have.
//!
//! The graph is written from the published description of the network, and its weights are read from
//! the file its author publishes, one for a processor, one for a graphics card in halves (16 bits):
//! there, positions stay in 32 bits, since half as many would miss by a pixel.

use crate::draft::Draft;
use crate::onnx::{Graph, Node, Setting};
use crate::packed::pack_with;
use crate::tensor::Kind;
use crate::weights::Weights;

/// The pictures given are a multiple of this wide and high: the network looks at them from sixteen
/// times smaller, then by four.
pub(crate) const STEP: usize = 64;

/// Side of the places it answers for, in points.
pub(crate) const CELL: i64 = 2;

/// Each look at the pictures: how many times smaller, and how many numbers it keeps for each place.
const LOOKS: [(i64, usize); 5] = [(16, 192), (8, 128), (4, 96), (2, 64), (1, 32)];

impl Draft<'_> {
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
        let across = self.cut(way, 1, &[1, 1]);
        let far = self.op("Mul", &[&across[0], "across pixel"], &[]);
        let far = self.op("Add", &[&far, "across"], &[]);
        let low = self.op("Mul", &[&across[1], "down pixel"], &[]);
        let low = self.op("Add", &[&low, "down"], &[]);
        let places = self.joined(1, &[&far, &low]);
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
        let x = self.joined(1, seen);
        let mut x = self.resized(&x, by);
        if let Some(ways) = ways {
            let ways = self.light(ways);
            let ways = self.resized(&ways, by);
            let ways = if smaller == 1 { ways } else { self.times(&ways, by) };
            x = self.joined(1, &[&x, &ways]);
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
        let [ways, which, says] = <[String; 3]>::try_from(self.cut(&x, 1, &[4, 1, 8])).map_err(|_| "not three parts")?;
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
    let mut d = Draft::new(weights, halves, &given, &["ways"]);
    let ((a, seen_a), (b, seen_b)) = (d.picture("a")?, d.picture("b")?);
    // The instant, at each point.
    let nothing = d.op("Sub", &["across", "across"], &[]);
    let when = d.op("Add", &["t", &nothing], &[]);
    let nothing = d.op("Sub", &["down", "down"], &[]);
    let when = d.op("Add", &[&when, &nothing], &[]);
    let when = d.light(&when);

    let [mut ways, mut which, mut says] = d.look(0, &[&a, &b, &seen_a, &seen_b, &when], None)?;
    for k in 1..LOOKS.len() {
        let way = d.cut(&ways, 1, &[2, 2]);
        let moved = [(&a, 0), (&b, 1), (&seen_a, 0), (&seen_b, 1)].map(|(x, n)| d.moved(x, &way[n]));
        let [more, next, said] = d.look(k, &[&moved[0], &moved[1], &moved[2], &moved[3], &when, &which, &says], Some(&ways))?;
        ways = d.op("Add", &[&ways, &more], &[]);
        (which, says) = (next, said);
    }
    let which = d.op("Sigmoid", &[&which], &[]);
    let which = d.exact(&which);
    let all = d.joined(1, &[&ways, &which]);
    // A place for four points: as good, since each look tells them by four, and four times less to send.
    let all = d.op("AveragePool", &[&all], &[("kernel_shape", Setting::Ints(&[CELL, CELL])), ("strides", Setting::Ints(&[CELL, CELL]))]);
    d.g.add(Node { op: "Cast", inputs: &[&all], outputs: &["ways"], settings: &[("to", Setting::Int(10))] });
    d.g.tidy()?;
    Ok(d.g)
}

/// The file of the model, from the weights its author publishes (`flownet.pkl`).
pub fn pack_rife(flownet: &[u8]) -> Result<Vec<u8>, String> {
    let weights = Weights::torch(flownet)?;
    pack_with(&[(crate::between::MODEL, graph(&weights, false)?, Some(graph(&weights, true)?))])
}
