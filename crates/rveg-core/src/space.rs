//! The world a picture was filmed in: a camera somewhere in it ([`Eye`]), and the lens it looks through
//! ([`Lens`]).
//!
//! As on a picture, x goes to the right and y goes **down**; z goes away from the camera. Places in a picture are
//! in heights of it, from its center.

use crate::plane::Warp;

/// A place, or a way to go, in the world.
pub type V3 = [f64; 3];

pub fn add(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

pub fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

pub fn times(a: V3, k: f64) -> V3 {
    a.map(|v| v * k)
}

pub fn dot(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

pub fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

pub fn long(a: V3) -> f64 {
    dot(a, a).sqrt()
}

/// The same way, 1 long (nowhere stays nowhere).
pub fn unit(a: V3) -> V3 {
    times(a, 1.0 / long(a).max(1e-300))
}

/// Two ways at a right angle to `n`, and to each other.
pub fn beside(n: V3) -> [V3; 2] {
    let n = unit(n);
    let a = unit(cross(n, if n[0].abs() < 0.6 { [1.0, 0.0, 0.0] } else { [0.0, 1.0, 0.0] }));
    [a, cross(n, a)]
}

/// A rotation, by rows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Turn(pub [V3; 3]);

impl Turn {
    pub const NONE: Turn = Turn([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);

    /// Around `w`, by its length (radians).
    pub fn around(w: V3) -> Turn {
        let angle = long(w);
        // Near nothing, both tend to these.
        let (a, b) = if angle < 1e-6 { (1.0, 0.5) } else { (angle.sin() / angle, (1.0 - angle.cos()) / (angle * angle)) };
        let c = 1.0 - b * angle * angle;
        let [x, y, z] = w;
        Turn([[c + b * x * x, b * x * y - a * z, b * x * z + a * y], [b * x * y + a * z, c + b * y * y, b * y * z - a * x], [b * x * z - a * y, b * y * z + a * x, c + b * z * z]])
    }

    /// What it turns around, as long as the angle (radians, up to half a turn): [`around`](Self::around), back.
    pub fn axis(&self) -> V3 {
        let m = &self.0;
        let v = [m[2][1] - m[1][2], m[0][2] - m[2][0], m[1][0] - m[0][1]];
        let (s, c) = (0.5 * long(v), 0.5 * (m[0][0] + m[1][1] + m[2][2] - 1.0));
        let angle = s.atan2(c);
        if s > 1e-7 {
            return times(v, angle / (2.0 * s));
        }
        if c > 0.0 {
            return times(v, 0.5);
        }
        // Half a turn: the axis is on the diagonal.
        let k = (0..3).max_by(|a, b| m[*a][*a].total_cmp(&m[*b][*b])).unwrap_or(0);
        let mut a = [0, 1, 2].map(|i| 0.5 * (m[i][k] + m[k][i]));
        a[k] += 1.0;
        times(unit(a), std::f64::consts::PI)
    }

    pub fn of(&self, v: V3) -> V3 {
        [dot(self.0[0], v), dot(self.0[1], v), dot(self.0[2], v)]
    }

    /// The other way round.
    pub fn back(&self) -> Turn {
        let m = &self.0;
        Turn([0, 1, 2].map(|i| [m[0][i], m[1][i], m[2][i]]))
    }

    /// This one, then `next`.
    pub fn then(&self, next: &Turn) -> Turn {
        let b = self.back();
        Turn(next.0.map(|r| [dot(r, b.0[0]), dot(r, b.0[1]), dot(r, b.0[2])]))
    }

    /// Made a true rotation again: many small ones one after the other are no longer quite one.
    pub fn even(&self) -> Turn {
        let x = unit(self.0[0]);
        let z = unit(cross(x, self.0[1]));
        Turn([x, cross(z, x), z])
    }

    /// On the way to `to`: 0 is this one, 1 is `to`.
    pub fn toward(&self, to: &Turn, part: f64) -> Turn {
        self.then(&Turn::around(times(self.back().then(to).axis(), part))).even()
    }

    /// The angle between both (radians).
    pub fn far(&self, other: &Turn) -> f64 {
        long(self.back().then(other).axis())
    }
}

/// The lens of a camera.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Lens {
    /// In heights of the picture: the longer, the narrower what is seen.
    pub focal: f64,
    /// How much straight lines are bent: below 0 for a wide lens, which bulges. What is seen at `q` is where it would
    /// be seen without it, divided by 1 + bend·q².
    pub bend: f64,
}

impl Default for Lens {
    fn default() -> Lens {
        Lens { focal: 1.2, bend: 0.0 }
    }
}

impl Lens {
    /// How much larger a straight picture is than what is seen, where it is `u`.
    fn grown(&self, r2: f64) -> f64 {
        0.5 * (1.0 + (1.0 - 4.0 * self.bend * r2).max(0.0).sqrt())
    }

    /// Where something in front of the eye is seen. `None`: it is beside it, or behind.
    pub fn seen(&self, p: V3) -> Option<[f64; 2]> {
        (p[2] > 1e-9).then(|| {
            let u = [self.focal * p[0] / p[2], self.focal * p[1] / p[2]];
            let k = self.grown(u[0] * u[0] + u[1] * u[1]);
            u.map(|v| v / k)
        })
    }

    /// Which way the place `q` of the picture is from the eye: 1 long.
    pub fn way(&self, q: [f64; 2]) -> V3 {
        let k = self.focal * (1.0 + self.bend * (q[0] * q[0] + q[1] * q[1])).max(0.05);
        unit([q[0] / k, q[1] / k, 1.0])
    }

    /// The bend of the lens right around the place where a straight picture would show `u`, as a map: what is small
    /// is drawn by it as the lens would.
    pub fn bending(&self, u: [f64; 2]) -> Warp {
        let r2 = u[0] * u[0] + u[1] * u[1];
        let root = (1.0 - 4.0 * self.bend * r2).max(1e-6).sqrt();
        let k = 2.0 / (1.0 + root);
        // How fast k changes with u.
        let d = 8.0 * self.bend / (root * (1.0 + root).powi(2));
        let m = [[k + d * u[0] * u[0], d * u[0] * u[1]], [d * u[0] * u[1], k + d * u[1] * u[1]]];
        let at = [k * u[0] - m[0][0] * u[0] - m[0][1] * u[1], k * u[1] - m[1][0] * u[0] - m[1][1] * u[1]];
        Warp([m[0][0], m[0][1], at[0], m[1][0], m[1][1], at[1], 0.0, 0.0, 1.0])
    }
}

/// What brings a flat surface to the picture through a lens that bends straight lines.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bent {
    /// To the picture the lens would show if it bent nothing. Its sign says what is behind the camera.
    pub flat: Warp,
    pub bend: f64,
}

impl Bent {
    /// The same as a map that bends nothing, which draws it as the lens does where most of what is between (0, 0) and
    /// (1, 1) is seen.
    pub fn nearly(&self) -> Warp {
        if self.bend == 0.0 {
            return self.flat;
        }
        let corners = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        let some = (0..17).map(|k| { let (c, part) = (corners[k % 4], (k / 4) as f64 / 4.0); [0, 1].map(|i| 0.5 + part * (c[i] - 0.5)) });
        let nearest = some.filter_map(|p| self.flat.apply(p)).min_by(|a, b| a[0].hypot(a[1]).total_cmp(&b[0].hypot(b[1])));
        nearest.map_or(self.flat, |u| self.flat.then(&Lens { focal: 1.0, bend: self.bend }.bending(u.map(|v| v.clamp(-3.0, 3.0)))))
    }

    /// Where the place `p` of the surface is seen. `None`: behind the camera.
    pub fn apply(&self, p: [f64; 2]) -> Option<[f64; 2]> {
        let u = self.flat.apply(p)?;
        let k = Lens { focal: 1.0, bend: self.bend }.grown(u[0] * u[0] + u[1] * u[1]);
        Some(u.map(|v| v / k))
    }

    /// What of the surface is seen at `q`.
    pub fn back(&self, q: [f64; 2]) -> Option<[f64; 2]> {
        let k = (1.0 + self.bend * (q[0] * q[0] + q[1] * q[1])).max(0.05);
        self.flat.inverse()?.apply(q.map(|v| v / k))
    }
}

/// Where a camera is, and which way it looks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Eye {
    /// From the world to what the camera sees.
    pub turn: Turn,
    pub at: V3,
}

impl Eye {
    pub const HOME: Eye = Eye { turn: Turn::NONE, at: [0.0; 3] };

    /// A place of the world, from the camera.
    pub fn from_here(&self, p: V3) -> V3 {
        self.turn.of(sub(p, self.at))
    }

    /// Where the way `v`, from the camera, goes in the world.
    pub fn out(&self, v: V3) -> V3 {
        self.turn.back().of(v)
    }

    pub fn toward(&self, to: &Eye, part: f64) -> Eye {
        Eye { turn: self.turn.toward(&to.turn, part), at: add(times(self.at, 1.0 - part), times(to.at, part)) }
    }

    /// What brings a flat surface to the picture: the place (u, v) of it is `from` + u·`across` + v·`down`.
    pub fn onto(&self, lens: &Lens, from: V3, across: V3, down: V3) -> Warp {
        let (o, a, b) = (self.from_here(from), self.turn.of(across), self.turn.of(down));
        let f = lens.focal;
        Warp([f * a[0], f * b[0], f * o[0], f * a[1], f * b[1], f * o[1], a[2], b[2], o[2]])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_surface_is_seen_through_a_lens_that_bends() {
        let (eye, lens) = (Eye { turn: Turn::around([0.1, -0.2, 0.05]), at: [0.3, -1.6, 0.0] }, Lens { focal: 0.6, bend: -0.25 });
        let (from, across, down) = ([-2.0, -2.5, 3.0], [1.5, 0.0, 2.0], [0.0, 1.2, 0.0]);
        let on = Bent { flat: eye.onto(&lens, from, across, down), bend: lens.bend };
        for p in [[0.0, 0.0], [1.0, 0.0], [0.4, 0.9], [1.0, 1.0]] {
            let seen = lens.seen(eye.from_here(add(from, add(times(across, p[0]), times(down, p[1]))))).unwrap();
            assert!(near(&on.apply(p).unwrap(), &seen, 1e-9) && near(&on.back(seen).unwrap(), &p, 1e-9), "{p:?}");
            // Not far from there without its bend.
            assert!(near(&on.nearly().apply(p).unwrap(), &seen, 0.2));
        }
    }

    fn near(a: &[f64], b: &[f64], most: f64) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < most)
    }

    #[test]
    fn a_turn_is_told_by_what_it_turns_around() {
        for w in [[0.3, -0.2, 0.9], [1e-9, 0.0, 0.0], [0.0; 3], [3.0, 0.4, -0.2], [0.0, std::f64::consts::PI, 0.0]] {
            let t = Turn::around(w);
            let again = Turn::around(t.axis());
            assert!((0..3).all(|i| near(&t.0[i], &again.0[i], 1e-9)), "{w:?}: {t:?} {again:?}");
            assert!((0..3).all(|i| near(&t.then(&t.back()).0[i], &Turn::NONE.0[i], 1e-12)));
        }
        // A quarter turn around what goes down brings the right to the front.
        assert!(near(&Turn::around([0.0, std::f64::consts::FRAC_PI_2, 0.0]).of([0.0, 0.0, 1.0]), &[1.0, 0.0, 0.0], 1e-12));
        let (a, b) = (Turn::around([0.1, 0.2, 0.0]), Turn::around([-0.4, 0.3, 0.8]));
        assert!(near(&a.then(&b).of([1.0, 2.0, 3.0]), &b.of(a.of([1.0, 2.0, 3.0])), 1e-12));
        assert!(a.toward(&b, 1.0).far(&b) < 1e-9 && a.toward(&b, 0.0).far(&a) < 1e-9);
        assert!((a.toward(&b, 0.25).far(&a) - 0.25 * a.far(&b)).abs() < 1e-9);
    }

    #[test]
    fn a_lens_shows_what_is_on_the_way_it_says() {
        for bend in [0.0, -0.35, 0.1] {
            let lens = Lens { focal: 0.7, bend };
            for q in [[0.0, 0.0], [0.3, -0.2], [-0.85, 0.48]] {
                let p = times(lens.way(q), 7.0);
                assert!(near(&lens.seen(p).unwrap(), &q, 1e-9), "{bend} {q:?}");
                // Right around it, the map does the same.
                let u = [0.7 * p[0] / p[2], 0.7 * p[1] / p[2]];
                let by = lens.bending(u);
                let beside = [u[0] + 1e-4, u[1] - 2e-4];
                let true_one = lens.seen([beside[0] / 0.7, beside[1] / 0.7, 1.0]).unwrap();
                assert!(near(&by.apply(beside).unwrap(), &true_one, 1e-7), "{bend} {q:?}");
            }
        }
        assert_eq!(Lens::default().seen([0.1, 0.1, -1.0]), None);
    }

    #[test]
    fn a_surface_of_the_world_is_seen_where_its_places_are() {
        let eye = Eye { turn: Turn::around([0.1, -0.3, 0.05]), at: [0.5, -1.6, -2.0] };
        let lens = Lens { focal: 1.1, bend: 0.0 };
        let (from, across, down) = ([-1.0, 0.0, 3.0], [2.0, 0.0, 0.3], [0.0, 0.2, 1.5]);
        let on = eye.onto(&lens, from, across, down);
        for [u, v] in [[0.0, 0.0], [1.0, 0.0], [0.4, 0.9]] {
            let there = add(from, add(times(across, u), times(down, v)));
            assert!(near(&on.apply([u, v]).unwrap(), &lens.seen(eye.from_here(there)).unwrap(), 1e-12));
        }
        // What is behind the eye is not seen.
        assert_eq!(eye.onto(&lens, [0.0, 0.0, -9.0], across, [0.0, 1.0, 0.0]).apply([0.0, 0.0]), None);
    }
}
