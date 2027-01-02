//! What is attached to a tracked detail of a clip: a title, a picture, the center of an effect, a
//! mask…
//!
//! The detail is followed by a **cross** put on the media ([`Attach::cross`], in the project). What
//! is attached keeps its own place, and is carried from there: by how far the cross has gone since
//! [`Attach::from`], where it was when the thing was attached. Moving the thing afterwards only
//! changes how far from the cross it stays; correcting the cross corrects everything attached to it.

use serde::{Deserialize, Serialize};

use crate::plane::Quad;
use crate::window::Motion;

/// Stable identifier (media, track, event, cross). Never changes, even after a move or a
/// reorder: the interface and the history refer to it.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Id(pub u64);

/// The attachment of something to a cross, or to two of them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Attach {
    /// The media the cross is on.
    pub media: Id,
    pub cross: Id,
    /// A second cross on the same media: the size and the rotation are then those of the line from
    /// the first to the second, instead of those of the detail itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub second: Option<Id>,
    /// Where the cross was when the thing was attached, in the frame of reference the thing is in
    /// (heights of the picture, from its center).
    pub from: Motion,
    /// What it takes of the motion.
    pub position: bool,
    pub size: bool,
    pub rotation: bool,
    /// How long the motion is averaged over, in seconds: the longer, the steadier.
    #[serde(skip_serializing_if = "is_zero")]
    pub smooth: f32,
    /// It goes when the detail is hidden, and comes back with it.
    #[serde(skip_serializing_if = "is_false")]
    pub hides: bool,
    /// The cross is that of a flat surface: the clip is laid on it, in perspective, instead of going beside it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lay: Option<Lay>,
    /// The cross is that of a flat surface, and the thing a window drawn on it: it goes with it in perspective. Where
    /// the corners of the surface were when the window was put there, in the same frame of reference as `from`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub corners: Option<Quad>,
}

/// How a clip is laid on a surface.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Lay {
    pub fill: Fill,
    /// What goes beyond the edges of the surface is cut.
    pub cut: bool,
    /// The part of its own frame that is on the surface, from its left, its top, its right and its bottom (heights of it,
    /// from its center): the letters of a title rather than all the frame they are in. `None`: its whole picture.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub part: Option<[f32; 4]>,
    /// How wide its edges fade, for a surface of height 1.
    #[serde(skip_serializing_if = "is_zero")]
    pub soft: f32,
    /// What passes in front of the surface stays in front of it: a hand, someone.
    #[serde(skip_serializing_if = "is_false")]
    pub front: bool,
    /// How much it is lit as the surface is (0 to 1): its shadows, its texture, its grain.
    #[serde(skip_serializing_if = "is_zero")]
    pub light: f32,
    /// How much of what shines on the surface is seen on it (0 to 1).
    #[serde(skip_serializing_if = "is_zero")]
    pub shine: f32,
}

/// The softest edges of what is laid on a surface ([`Lay::soft`]).
pub const MAX_SOFT: f32 = 0.5;

impl Lay {
    /// Whether it depends on the picture the surface is in: what it left past its own edges goes away, where what is
    /// laid is cut at them.
    pub fn looks_at_it(&self) -> bool {
        self.cut || self.front || self.light > 0.0 || self.shine > 0.0
    }
}

impl Default for Lay {
    fn default() -> Lay {
        Lay { fill: Fill::Cover, cut: true, part: None, soft: 0.0, front: false, light: 0.0, shine: 0.0 }
    }
}

/// How the picture of a clip takes the place of a surface of other proportions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Fill {
    /// The surface is covered: what is too wide or too high goes beyond.
    #[default]
    Cover,
    /// The whole picture is on the surface.
    Whole,
    /// It is stretched to the edges of the surface.
    Stretch,
}

impl Fill {
    /// How many times larger a picture of `w` × `h` is made, across and down, for a surface `wide` times
    /// wider than high (1 high).
    pub fn scales(self, (w, h): (f64, f64), wide: f64) -> [f64; 2] {
        let (x, y) = (wide / w.max(1e-9), 1.0 / h.max(1e-9));
        match self {
            Fill::Cover => [x.max(y); 2],
            Fill::Whole => [x.min(y); 2],
            Fill::Stretch => [x, y],
        }
    }
}

fn is_zero(v: &f32) -> bool {
    *v == 0.0
}

fn is_false(v: &bool) -> bool {
    !*v
}

impl Default for Attach {
    fn default() -> Attach {
        Attach { media: Id(0), cross: Id(0), second: None, from: Motion::IDENTITY, position: true, size: false, rotation: false, smooth: 0.0, hides: false, lay: None, corners: None }
    }
}

/// The longest smoothing ([`Attach::smooth`]), in seconds.
pub const MAX_SMOOTH: f32 = 2.0;

impl Attach {
    pub fn new(media: Id, cross: Id, from: Motion) -> Attach {
        Attach { media, cross, from, ..Attach::default() }
    }

    /// Whether the thing is on a surface, in perspective, rather than beside it.
    pub fn is_on(&self) -> bool {
        self.lay.is_some() || self.corners.is_some()
    }

    /// Whether it holds this cross.
    pub fn holds(&self, media: Id, cross: Id) -> bool {
        self.media == media && (self.cross == cross || self.second == Some(cross))
    }

    /// What carries the thing from its own place to where it is once the cross is at `now`.
    pub fn motion(&self, now: &Motion) -> Motion {
        let sane = |v: f32, other: f32| if v.is_finite() { v } else { other };
        let scale = if self.size { sane(now.scale / self.from.scale, 1.0).clamp(0.01, 100.0) } else { 1.0 };
        let angle = if self.rotation { sane(now.angle - self.from.angle, 0.0) } else { 0.0 };
        let to = if self.position { [sane(now.x, self.from.x), sane(now.y, self.from.y)] } else { [self.from.x, self.from.y] };
        // Around the cross.
        let turned = Motion { x: 0.0, y: 0.0, scale, angle }.apply([self.from.x, self.from.y]);
        Motion { x: to[0] - turned[0], y: to[1] - turned[1], scale, angle }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_attached_goes_with_the_cross() {
        let from = Motion { x: 0.2, y: -0.1, scale: 0.5, angle: 10.0 };
        let now = Motion { x: 0.5, y: 0.3, scale: 1.0, angle: 100.0 };
        let near = |a: [f32; 2], b: [f32; 2]| assert!((a[0] - b[0]).abs() < 1e-5 && (a[1] - b[1]).abs() < 1e-5, "{a:?} {b:?}");
        let a = Attach::new(Id(1), Id(2), from);
        assert_eq!(a.motion(&from), Motion::IDENTITY);
        // Its distance to the cross stays.
        near(a.motion(&now).apply([0.3, -0.1]), [0.6, 0.3]);
        // Twice the size, a quarter turn: to the right of the cross, it is below it.
        let all = Attach { size: true, rotation: true, ..a.clone() };
        near(all.motion(&now).apply([0.3, -0.1]), [0.5, 0.5]);
        near(all.motion(&now).apply([0.2, -0.1]), [0.5, 0.3]);
        let still = Attach { position: false, rotation: true, ..a };
        near(still.motion(&now).apply([0.2, -0.1]), [0.2, -0.1]);
        // Damaged, it stays in place.
        let nothing = Motion { scale: 0.0, ..from };
        assert_eq!(Attach { size: true, from: nothing, ..all }.motion(&nothing).scale, 1.0);
    }
}
