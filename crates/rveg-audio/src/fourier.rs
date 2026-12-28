//! Sounds as frequencies, and back.

use std::f32::consts::TAU;

/// A fast Fourier transform of a fixed size, its sines computed once.
pub struct Fourier {
    n: usize,
    order: Vec<u32>,
    turns: Vec<[f32; 2]>,
}

impl Fourier {
    /// `n`: a power of two.
    pub fn new(n: usize) -> Fourier {
        let bits = n.trailing_zeros();
        Fourier {
            n,
            order: (0..n as u32).map(|i| i.reverse_bits() >> (32 - bits)).collect(),
            turns: (0..n / 2).map(|k| (-TAU * k as f32 / n as f32).sin_cos()).map(|(s, c)| [c, s]).collect(),
        }
    }

    /// Transformed where it is; not divided by its size.
    pub fn run(&self, v: &mut [[f32; 2]]) {
        for (i, j) in self.order.iter().enumerate() {
            if i < *j as usize {
                v.swap(i, *j as usize);
            }
        }
        let mut half = 1;
        while half < self.n {
            let step = self.n / (2 * half);
            for block in v.chunks_exact_mut(2 * half) {
                let (a, b) = block.split_at_mut(half);
                for (k, (a, b)) in a.iter_mut().zip(b).enumerate() {
                    let [c, s] = self.turns[k * step];
                    let x = [b[0] * c - b[1] * s, b[0] * s + b[1] * c];
                    *b = [a[0] - x[0], a[1] - x[1]];
                    *a = [a[0] + x[0], a[1] + x[1]];
                }
            }
            half *= 2;
        }
    }

    /// The frequencies, up to half the rate, of two real sounds (the two numbers of each `v`).
    pub fn forth(&self, v: &mut [[f32; 2]], one: &mut [[f32; 2]], other: &mut [[f32; 2]]) {
        self.run(v);
        for (k, (one, other)) in one.iter_mut().zip(other).enumerate().take(self.n / 2 + 1) {
            let (p, q) = (v[k], v[(self.n - k) % self.n]);
            *one = [(p[0] + q[0]) / 2.0, (p[1] - q[1]) / 2.0];
            *other = [(p[1] + q[1]) / 2.0, (q[0] - p[0]) / 2.0];
        }
    }

    /// The way back: two real sounds from their frequencies.
    pub fn back(&self, one: &[[f32; 2]], other: &[[f32; 2]], v: &mut [[f32; 2]]) {
        let by = 1.0 / self.n as f32;
        // Transformed the other way: what is given and what comes out are mirrored.
        for (k, (a, b)) in one.iter().zip(other).enumerate().take(self.n / 2 + 1) {
            v[(self.n - k) % self.n] = [(a[0] + b[1]) * by, (b[0] - a[1]) * -by];
            v[k] = [(a[0] - b[1]) * by, (a[1] + b[0]) * -by];
        }
        // What is alone in its place is real.
        for k in [0, self.n / 2] {
            v[k] = [one[k][0] * by, -other[k][0] * by];
        }
        self.run(v);
        v.iter_mut().for_each(|v| v[1] = -v[1]);
    }

    /// The strengths, up to half the rate, of two real sounds transformed as one.
    pub(crate) fn strengths(&self, v: &mut [[f32; 2]], one: &mut [f32], other: &mut [f32]) {
        self.run(v);
        for k in 0..=self.n / 2 {
            let (p, q) = (v[k], v[(self.n - k) % self.n]);
            let len = |x: f32, y: f32| (x * x + y * y).sqrt() / 2.0;
            one[k] = len(p[0] + q[0], p[1] - q[1]);
            other[k] = len(p[1] + q[1], q[0] - p[0]);
        }
    }
}

/// A window that sums to a constant with those that start every half, every quarter… of it.
pub fn hann(n: usize) -> Vec<f32> {
    (0..n).map(|i| 0.5 - 0.5 * (TAU * i as f32 / n as f32).cos()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_sounds_go_and_come_back() {
        let n = 256;
        let fourier = Fourier::new(n);
        let sounds: Vec<[f32; 2]> = (0..n).map(|i| [(i as f32 * 0.3).sin() + 0.2, ((i * i) % 17) as f32 / 17.0 - 0.4]).collect();
        let (mut v, mut one, mut other) = (sounds.clone(), vec![[0.0; 2]; n / 2 + 1], vec![[0.0; 2]; n / 2 + 1]);
        fourier.forth(&mut v, &mut one, &mut other);
        // As the sums say.
        for k in [0, 1, 12, 77, n / 2] {
            for (side, got) in [&one, &other].into_iter().enumerate() {
                let sum = sounds.iter().enumerate().fold([0.0f64; 2], |s, (i, v)| {
                    let (sin, cos) = (-std::f64::consts::TAU * (i * k) as f64 / n as f64).sin_cos();
                    [s[0] + f64::from(v[side]) * cos, s[1] + f64::from(v[side]) * sin]
                });
                assert!((0..2).all(|p| (f64::from(got[k][p]) - sum[p]).abs() < 1e-3), "{k}: {:?} for {sum:?}", got[k]);
            }
        }
        fourier.back(&one, &other, &mut v);
        for (got, want) in v.iter().zip(&sounds) {
            assert!((0..2).all(|p| (got[p] - want[p]).abs() < 1e-5), "{got:?} for {want:?}");
        }
    }
}
