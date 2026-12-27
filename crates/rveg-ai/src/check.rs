//! Does the engine work here? Two small models whose answer is known, the second one reading what the
//! first left on the graphics card.

use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use crate::client::{Engine, Feed, Got, Trouble, Want};
use crate::onnx::{Node, Setting, model};
use crate::tensor::{Kind, Tensor};
use crate::wire::About;

/// What the check found.
#[derive(Clone, Debug, PartialEq)]
pub struct Checked {
    pub about: About,
    /// From nothing to the answer.
    pub took: Duration,
}

const SIDE: usize = 64;
const DEPTH: [usize; 3] = [3, 16, 2];

/// Numbers without a pattern, the same every time: whole ones, so that every card gives them exactly.
fn numbers(n: usize, seed: u32, most: u32) -> Vec<f32> {
    let mut x = seed;
    (0..n).map(|_| {
        x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        ((x >> 16) % (2 * most + 1)) as f32 - most as f32
    }).collect()
}

/// A 3 × 3 filter from `from` pictures to `to`, black beyond their edges.
fn filtered(x: &[f32], w: &[f32], from: usize, to: usize) -> Vec<f32> {
    let at = |c: usize, y: usize, x0: usize| if y < SIDE && x0 < SIDE { x[(c * SIDE + y) * SIDE + x0] } else { 0.0 };
    let mut out = Vec::with_capacity(to * SIDE * SIDE);
    for o in 0..to {
        for y in 0..SIDE {
            for x in 0..SIDE {
                let one = |k: usize| at(k / 9, (y + k % 9 / 3).wrapping_sub(1), (x + k % 3).wrapping_sub(1)) * w[o * from * 9 + k];
                out.push((0..from * 9).map(one).sum());
            }
        }
    }
    out
}

/// Tries the engine.
pub fn check(engine: &Engine, stop: &AtomicBool) -> Result<Checked, Trouble> {
    let start = Instant::now();
    let side = SIDE as i64;
    let [a, b, c] = DEPTH;
    let shape = |n: usize| [1, n as i64, side, side];
    let filter = |from: usize, to: usize, seed: u32| Tensor::f32(&[to, from, 3, 3], &numbers(from * to * 9, seed, 3));
    let (w1, w2) = (filter(a, b, 1), filter(b, c, 2));
    let x = Tensor::f32(&[1, a, SIDE, SIDE], &numbers(a * SIDE * SIDE, 3, 8));
    let conv = |inputs, outputs| Node { op: "Conv", inputs, outputs, settings: &[("kernel_shape", Setting::Ints(&[3, 3])), ("pads", Setting::Ints(&[1, 1, 1, 1]))] };
    let models = [
        ("check-1.onnx", model(&[("x", Kind::F32, &shape(a))], &[("m", Kind::F32, &shape(b))], &[("w", &w1)], &[conv(&["x", "w"], &["f"]), Node { op: "Relu", inputs: &["f"], outputs: &["m"], settings: &[] }])),
        ("check-2.onnx", model(&[("m", Kind::F32, &shape(b))], &[("y", Kind::F32, &shape(c))], &[("w", &w2)], &[conv(&["m", "w"], &["y"])])),
    ];
    let folder = std::env::temp_dir().join(format!("rustyveg-ai-check-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&folder);
    let written = models.map(|(name, bytes)| {
        let path = folder.join(name);
        std::fs::write(&path, bytes).map(|()| path)
    });
    let [one, two] = written.map(|r| r.map_err(|e| Trouble::Refused(format!("{}: {e}", folder.display()))));
    let (one, two) = (one?, two?);
    let done = engine.work(stop, |job| {
        let (first, second) = (job.load(&one)?, job.load(&two)?);
        let kept = job.run(&first, &[("x", Feed::Data(&x))], &[("m", Want::Stay)])?.pop().and_then(Got::kept);
        let kept = kept.ok_or_else(|| Trouble::Refused("nothing kept".into()))?;
        let y = job.run(&second, &[("m", Feed::Kept(&kept))], &[("y", Want::Back)])?.pop().and_then(Got::data);
        Ok((job.about().clone(), y))
    });
    let _ = std::fs::remove_file(&one);
    let _ = std::fs::remove_file(&two);
    let _ = std::fs::remove_dir(&folder);
    let (about, y) = done?;
    let values = |t: &Tensor| t.as_f32().unwrap_or_default().to_vec();
    let middle: Vec<f32> = filtered(&values(&x), &values(&w1), a, b).into_iter().map(|v| v.max(0.0)).collect();
    let expected = filtered(&middle, &values(&w2), b, c);
    let right = y.as_ref().and_then(Tensor::as_f32).is_some_and(|y| y.len() == expected.len() && y.iter().zip(&expected).all(|(a, b)| (a - b).abs() <= 1e-3 * (1.0 + b.abs())));
    if right { Ok(Checked { about, took: start.elapsed() }) } else { Err(Trouble::Refused("a wrong answer".into())) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_filter_adds_up_what_is_around() {
        let mut x = vec![0.0; SIDE * SIDE];
        (x[0], x[SIDE + 1], x[SIDE * SIDE - 1]) = (1.0, 10.0, 5.0);
        let y = filtered(&x, &[1.0; 9], 1, 1);
        assert_eq!((y[0], y[1], y[2 * SIDE + 2], y[3 * SIDE + 3]), (11.0, 11.0, 10.0, 0.0));
        assert_eq!((y[SIDE * SIDE - 1], y[SIDE - 1]), (5.0, 0.0), "nothing comes round from the other edge");
        // Only what is at the right place.
        let mut w = [0.0; 9];
        w[5] = 1.0;
        assert_eq!(filtered(&x, &w, 1, 1)[SIDE], 10.0);
    }
}
