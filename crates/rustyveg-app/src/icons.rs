//! The icons of the interface, as a font made here at start-up.
//!
//! Every icon is a character of a private range, so it goes wherever text goes (buttons, menus,
//! labels, painted text), in the size and the color of that text. They are all drawn the same
//! way: on a 24 × 24 grid, with round-ended strokes of one width, or as plain shapes.
//!
//! [`font`] turns the drawings into a small TrueType font: each stroke becomes a few
//! overlapping polygons, all turning the same way (the non-zero rule fills their union), and a
//! hole is a polygon turning the other way.

use eframe::egui::{Pos2, pos2, vec2};

/// Declares the icons: a constant holding its character, and its drawing.
macro_rules! icons {
    ($($(#[$doc:meta])* $name:ident = $pen:ident => $draw:block)*) => {
        icons!(@consts 0xF0000u32; $($(#[$doc])* $name)*);
        /// Every icon, drawn, in the order of the constants.
        fn drawings() -> Vec<Pen> {
            vec![$({
                let mut $pen = Pen::default();
                $draw
                $pen
            }),*]
        }
        #[cfg(test)]
        const ALL: &[(&str, &str)] = &[$((stringify!($name), $name)),*];
    };
    (@consts $code:expr; $(#[$doc:meta])* $name:ident $($(#[$docs:meta])* $rest:ident)*) => {
        $(#[$doc])*
        pub const $name: &str = {
            const CHAR: char = char::from_u32($code).expect("private character");
            const BYTES: ([u8; 4], usize) = encode(CHAR);
            match std::str::from_utf8(BYTES.0.split_at(BYTES.1).0) {
                Ok(s) => s,
                Err(_) => panic!("icon"),
            }
        };
        icons!(@consts $code + 1; $($(#[$docs])* $rest)*);
    };
    (@consts $code:expr;) => {};
}

const fn encode(c: char) -> ([u8; 4], usize) {
    let mut bytes = [0; 4];
    let n = c.encode_utf8(&mut bytes).len();
    (bytes, n)
}

/// First character of the range.
const FIRST: u32 = 0xF0000;

/// An icon and the text it introduces.
pub fn with(icon: &str, text: impl std::fmt::Display) -> String {
    format!("{icon} {text}")
}

/// Width of the strokes, on the 24 × 24 grid.
const W: f32 = 1.9;

#[derive(Default)]
struct Pen {
    contours: Vec<Vec<Pos2>>,
}

impl Pen {
    /// A plain polygon, whichever way it turns.
    fn poly(&mut self, points: &[(f32, f32)]) {
        self.push(points.iter().map(|&(x, y)| pos2(x, y)).collect(), true);
    }

    fn push(&mut self, mut points: Vec<Pos2>, solid: bool) {
        let area: f32 = (0..points.len()).map(|i| (points[i], points[(i + 1) % points.len()])).map(|(a, b)| a.x * b.y - b.x * a.y).sum();
        if (area > 0.0) != solid {
            points.reverse();
        }
        self.contours.push(points);
    }

    fn round(c: Pos2, r: f32) -> Vec<Pos2> {
        let n = 32;
        (0..n).map(|k| std::f32::consts::TAU * k as f32 / n as f32).map(|a| c + vec2(a.cos(), a.sin()) * r).collect()
    }

    fn disc(&mut self, x: f32, y: f32, r: f32) {
        self.push(Pen::round(pos2(x, y), r), true);
    }

    /// Cuts a disc out of what is drawn (once: where two shapes overlap, it stays filled).
    fn hole(&mut self, x: f32, y: f32, r: f32) {
        self.push(Pen::round(pos2(x, y), r), false);
    }

    fn ring(&mut self, x: f32, y: f32, r: f32) {
        self.disc(x, y, r + W / 2.0);
        self.hole(x, y, r - W / 2.0);
    }

    /// A round-ended segment.
    fn segment(&mut self, a: Pos2, b: Pos2, w: f32) {
        let start = (b - a).angle();
        let n = 10;
        let half = |c: Pos2, from: f32| (0..=n).map(move |k| from + std::f32::consts::PI * k as f32 / n as f32).map(move |t| c + vec2(t.cos(), t.sin()) * (w / 2.0));
        let quarter = std::f32::consts::FRAC_PI_2;
        self.push(half(b, start - quarter).chain(half(a, start + quarter)).collect(), true);
    }

    /// Joined round-ended segments.
    fn line(&mut self, points: &[(f32, f32)]) {
        for w in points.windows(2) {
            self.segment(pos2(w[0].0, w[0].1), pos2(w[1].0, w[1].1), W);
        }
    }

    /// An arc from the angle `from` to `to`, in turns, clockwise from the right.
    fn arc(&mut self, c: (f32, f32), r: f32, from: f32, to: f32) -> Pos2 {
        let n = ((to - from).abs() * 32.0).ceil().max(2.0) as usize;
        let at = |k: usize| {
            let a = std::f32::consts::TAU * (from + (to - from) * k as f32 / n as f32);
            (c.0 + a.cos() * r, c.1 + a.sin() * r)
        };
        let points: Vec<(f32, f32)> = (0..=n).map(at).collect();
        self.line(&points);
        let end = at(n);
        pos2(end.0, end.1)
    }

    /// The outline of a rectangle with round corners.
    fn frame(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, r: f32) {
        self.push(Pen::rounded(x0 - W / 2.0, y0 - W / 2.0, x1 + W / 2.0, y1 + W / 2.0, r + W / 2.0), true);
        self.push(Pen::rounded(x0 + W / 2.0, y0 + W / 2.0, x1 - W / 2.0, y1 - W / 2.0, (r - W / 2.0).max(0.1)), false);
    }

    fn block(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, r: f32) {
        self.push(Pen::rounded(x0, y0, x1, y1, r), true);
    }

    fn rounded(x0: f32, y0: f32, x1: f32, y1: f32, r: f32) -> Vec<Pos2> {
        let corners = [(x1 - r, y1 - r), (x0 + r, y1 - r), (x0 + r, y0 + r), (x1 - r, y0 + r)];
        corners
            .into_iter()
            .enumerate()
            .flat_map(|(q, (x, y))| (0..=6).map(move |k| std::f32::consts::FRAC_PI_2 * (q as f32 + k as f32 / 6.0)).map(move |a| pos2(x, y) + vec2(a.cos(), a.sin()) * r))
            .collect()
    }

    /// A star with five points.
    fn star() -> Vec<(f32, f32)> {
        (0..10).map(|k| (std::f32::consts::PI * (k as f32 / 5.0 - 0.5), if k % 2 == 0 { 9.6 } else { 4.3 })).map(|(a, r)| (12.0 + a.cos() * r, 12.7 + a.sin() * r)).collect()
    }
}

icons! {
    /// A video.
    FILM = p => {
        p.frame(3.0, 5.0, 21.0, 19.0, 2.0);
        p.line(&[(7.5, 5.5), (7.5, 18.5)]);
        p.line(&[(16.5, 5.5), (16.5, 18.5)]);
        for y in [9.7, 14.3] {
            p.line(&[(3.5, y), (7.0, y)]);
            p.line(&[(17.0, y), (20.5, y)]);
        }
    }
    /// A still picture.
    IMAGE = p => {
        p.frame(3.0, 5.0, 21.0, 19.0, 2.0);
        p.disc(8.3, 9.8, 1.7);
        p.line(&[(3.6, 17.2), (9.5, 13.0), (12.4, 15.2), (16.2, 11.0), (20.4, 15.4)]);
    }
    /// A sound file.
    MUSIC = p => {
        p.line(&[(9.0, 17.5), (9.0, 5.8), (19.5, 3.8), (19.5, 15.5)]);
        p.disc(6.6, 17.6, 3.1);
        p.disc(17.1, 15.6, 3.1);
    }
    /// A generated picture.
    SHAPES = p => {
        p.ring(8.0, 8.4, 4.6);
        p.frame(11.6, 11.8, 20.4, 20.4, 1.4);
    }
    /// A sound.
    SPEAKER = p => {
        p.poly(&[(3.0, 9.0), (6.8, 9.0), (12.0, 4.6), (12.0, 19.4), (6.8, 15.0), (3.0, 15.0)]);
        p.arc((12.4, 12.0), 3.9, -0.13, 0.13);
        p.arc((12.4, 12.0), 8.0, -0.13, 0.13);
    }
    /// A volume that goes down for a while.
    LOWERED = p => {
        p.line(&[(2.6, 6.6), (6.6, 6.6), (9.0, 17.4), (15.0, 17.4), (17.4, 6.6), (21.4, 6.6)]);
    }
    /// A microphone on its stand.
    MICROPHONE = p => {
        p.block(8.8, 3.0, 15.2, 14.0, 3.1);
        p.arc((12.0, 11.0), 6.6, 0.0, 0.5);
        p.line(&[(12.0, 17.6), (12.0, 21.0)]);
        p.line(&[(8.2, 21.0), (15.8, 21.0)]);
    }
    /// What it hears is written.
    RECORD = p => {
        p.disc(12.0, 12.0, 6.6);
    }
    HEADPHONES = p => {
        p.arc((12.0, 12.6), 8.0, 0.5, 1.0);
        p.block(3.0, 12.4, 7.8, 20.0, 1.4);
        p.block(16.2, 12.4, 21.0, 20.0, 1.4);
    }
    /// Something needs attention.
    WARNING = p => {
        p.line(&[(12.0, 4.0), (21.0, 19.6), (3.0, 19.6), (12.0, 4.0)]);
        p.line(&[(12.0, 10.0), (12.0, 14.0)]);
        p.disc(12.0, 16.9, 1.2);
    }
    /// The settings of a panel.
    OPTIONS = p => {
        for (y, x) in [(6.0, 15.5), (12.0, 8.5), (18.0, 13.5)] {
            p.line(&[(3.5, y), (20.5, y)]);
            p.disc(x, y, 2.9);
        }
    }
    SEARCH = p => {
        p.ring(10.4, 10.4, 6.6);
        p.line(&[(15.4, 15.4), (20.4, 20.4)]);
    }
    /// Takes a color in the picture.
    PIPETTE = p => {
        p.line(&[(4.4, 19.6), (5.2, 15.8), (13.4, 7.6)]);
        p.line(&[(4.4, 19.6), (8.2, 18.8), (16.4, 10.6)]);
        p.segment(pos2(11.4, 6.0), pos2(18.0, 12.6), W);
        p.segment(pos2(15.6, 8.4), pos2(18.4, 5.6), 4.6);
    }
    CLOSE = p => {
        p.line(&[(6.2, 6.2), (17.8, 17.8)]);
        p.line(&[(17.8, 6.2), (6.2, 17.8)]);
    }
    CHECK = p => {
        p.line(&[(4.8, 12.6), (9.8, 17.6), (19.6, 6.8)]);
    }
    MINUS = p => {
        p.line(&[(5.0, 12.0), (19.0, 12.0)]);
    }
    PLUS = p => {
        p.line(&[(12.0, 5.0), (12.0, 19.0)]);
        p.line(&[(5.0, 12.0), (19.0, 12.0)]);
    }
    CHEVRON_DOWN = p => {
        p.line(&[(6.4, 9.4), (12.0, 15.0), (17.6, 9.4)]);
    }
    CHEVRON_RIGHT = p => {
        p.line(&[(9.4, 6.4), (15.0, 12.0), (9.4, 17.6)]);
    }
    ARROW_UP = p => {
        p.line(&[(12.0, 19.0), (12.0, 5.4)]);
        p.line(&[(6.4, 11.0), (12.0, 5.4), (17.6, 11.0)]);
    }
    ARROW_DOWN = p => {
        p.line(&[(12.0, 5.0), (12.0, 18.6)]);
        p.line(&[(6.4, 13.0), (12.0, 18.6), (17.6, 13.0)]);
    }
    ARROW_RIGHT = p => {
        p.line(&[(5.0, 12.0), (18.6, 12.0)]);
        p.line(&[(13.0, 6.4), (18.6, 12.0), (13.0, 17.6)]);
    }
    /// The in and out points: a bracket and an arrow toward what is kept.
    MARK_IN = p => {
        p.line(&[(9.0, 4.6), (4.6, 4.6), (4.6, 19.4), (9.0, 19.4)]);
        p.poly(&[(10.4, 7.4), (18.6, 12.0), (10.4, 16.6)]);
    }
    MARK_OUT = p => {
        p.line(&[(15.0, 4.6), (19.4, 4.6), (19.4, 19.4), (15.0, 19.4)]);
        p.poly(&[(13.6, 7.4), (5.4, 12.0), (13.6, 16.6)]);
    }
    /// Back to the default settings.
    RESET = p => {
        p.arc((12.4, 12.6), 7.2, 0.62, 1.42);
        p.line(&[(4.6, 3.8), (5.4, 9.2), (10.8, 8.6)]);
    }
    /// Try again.
    REFRESH = p => {
        p.arc((12.0, 12.0), 7.6, 0.54, 0.93);
        p.arc((12.0, 12.0), 7.6, 0.04, 0.43);
        p.line(&[(19.6, 4.2), (19.2, 8.8), (14.6, 8.2)]);
        p.line(&[(4.4, 19.8), (4.8, 15.2), (9.4, 15.8)]);
    }
    UNDO = p => {
        p.line(&[(9.4, 4.6), (4.4, 9.4), (9.4, 14.2)]);
        p.line(&[(4.8, 9.4), (14.6, 9.4)]);
        p.arc((14.6, 14.4), 5.0, -0.25, 0.25);
        p.line(&[(14.6, 19.4), (10.0, 19.4)]);
    }
    REDO = p => {
        p.line(&[(14.6, 4.6), (19.6, 9.4), (14.6, 14.2)]);
        p.line(&[(19.2, 9.4), (9.4, 9.4)]);
        p.arc((9.4, 14.4), 5.0, 0.25, 0.75);
        p.line(&[(9.4, 19.4), (14.0, 19.4)]);
    }
    /// Snapping.
    MAGNET = p => {
        p.line(&[(5.6, 4.4), (5.6, 12.6)]);
        p.line(&[(18.4, 4.4), (18.4, 12.6)]);
        p.arc((12.0, 12.6), 6.4, 0.0, 0.5);
        p.line(&[(10.4, 4.4), (10.4, 12.6)]);
        p.line(&[(13.6, 4.4), (13.6, 12.6)]);
        p.arc((12.0, 12.6), 1.6, 0.0, 0.5);
        for (x0, x1) in [(5.6, 10.4), (13.6, 18.4)] {
            p.line(&[(x0, 4.4), (x1, 4.4)]);
            p.line(&[(x0, 8.6), (x1, 8.6)]);
        }
    }
    /// Ripple editing: what follows moves along.
    RIPPLE = p => {
        p.line(&[(4.0, 5.0), (4.0, 19.0)]);
        p.line(&[(8.4, 12.0), (20.0, 12.0)]);
        p.line(&[(15.2, 7.2), (20.0, 12.0), (15.2, 16.8)]);
    }
    /// The language.
    GLOBE = p => {
        p.ring(12.0, 12.0, 8.4);
        p.line(&[(4.0, 12.0), (20.0, 12.0)]);
        for side in [-1.0, 1.0] {
            let points: Vec<(f32, f32)> = (0..=14).map(|k| std::f32::consts::PI * (k as f32 / 14.0 - 0.5)).map(|a| (12.0 + side * a.cos() * 3.9, 12.0 + a.sin() * 8.4)).collect();
            p.line(&points);
        }
    }
    PLAY = p => {
        p.poly(&[(6.6, 4.2), (19.6, 12.0), (6.6, 19.8)]);
    }
    PAUSE = p => {
        p.block(6.0, 4.8, 10.2, 19.2, 0.6);
        p.block(13.8, 4.8, 18.0, 19.2, 0.6);
    }
    /// Pauses where it is, and goes on from there.
    PLAY_PAUSE = p => {
        p.poly(&[(2.6, 5.4), (12.8, 12.0), (2.6, 18.6)]);
        p.block(14.6, 5.4, 17.4, 18.6, 0.6);
        p.block(19.4, 5.4, 22.2, 18.6, 0.6);
    }
    STOP = p => {
        p.block(5.6, 5.6, 18.4, 18.4, 1.0);
    }
    TO_START = p => {
        p.block(4.6, 5.0, 7.4, 19.0, 0.6);
        p.poly(&[(19.4, 5.0), (8.6, 12.0), (19.4, 19.0)]);
    }
    TO_END = p => {
        p.block(16.6, 5.0, 19.4, 19.0, 0.6);
        p.poly(&[(4.6, 5.0), (15.4, 12.0), (4.6, 19.0)]);
    }
    /// Faster than normal, forward.
    FORWARD = p => {
        p.poly(&[(3.0, 5.4), (12.4, 12.0), (3.0, 18.6)]);
        p.poly(&[(12.0, 5.4), (21.4, 12.0), (12.0, 18.6)]);
    }
    /// Playing backward.
    BACKWARD = p => {
        p.poly(&[(21.0, 5.4), (11.6, 12.0), (21.0, 18.6)]);
        p.poly(&[(12.0, 5.4), (2.6, 12.0), (12.0, 18.6)]);
    }
    LOOP = p => {
        p.line(&[(4.4, 11.4), (4.4, 9.6), (6.4, 7.0), (19.0, 7.0)]);
        p.line(&[(15.8, 3.4), (19.4, 7.0), (15.8, 10.6)]);
        p.line(&[(19.6, 12.6), (19.6, 14.4), (17.6, 17.0), (5.0, 17.0)]);
        p.line(&[(8.2, 13.4), (4.6, 17.0), (8.2, 20.6)]);
    }
    STAR = p => {
        p.poly(&Pen::star());
    }
    STAR_OUTLINE = p => {
        let mut points = Pen::star();
        points.push(points[0]);
        p.line(&points);
    }
    /// Something of the user's own.
    PENCIL = p => {
        p.line(&[(4.4, 19.6), (5.4, 14.8), (15.8, 4.4), (19.6, 8.2), (9.2, 18.6), (4.4, 19.6)]);
        p.line(&[(13.0, 7.2), (16.8, 11.0)]);
    }
    TRASH = p => {
        p.line(&[(4.0, 6.8), (20.0, 6.8)]);
        p.line(&[(9.0, 6.4), (9.0, 3.8), (15.0, 3.8), (15.0, 6.4)]);
        p.line(&[(6.0, 7.2), (6.9, 20.2), (17.1, 20.2), (18.0, 7.2)]);
        p.line(&[(10.0, 11.0), (10.0, 16.4)]);
        p.line(&[(14.0, 11.0), (14.0, 16.4)]);
    }
    FOLDER = p => {
        p.line(&[(3.4, 19.0), (3.4, 5.4), (9.4, 5.4), (11.8, 8.2), (20.6, 8.2), (20.6, 19.0), (3.4, 19.0)]);
    }
    /// A folder that fills itself: a flash in it.
    FOLDER_AUTO = p => {
        p.line(&[(3.4, 19.0), (3.4, 5.4), (9.4, 5.4), (11.8, 8.2), (20.6, 8.2), (20.6, 19.0), (3.4, 19.0)]);
        p.poly(&[(13.4, 9.6), (8.4, 14.6), (11.6, 14.6), (10.4, 18.0), (15.6, 12.8), (12.4, 12.8)]);
    }
    /// A tag on its string.
    TAG = p => {
        p.line(&[(4.0, 4.0), (12.2, 4.0), (20.4, 12.2), (12.2, 20.4), (4.0, 12.2), (4.0, 4.0)]);
        p.disc(8.3, 8.3, 1.7);
    }
    /// Something written about it.
    NOTE = p => {
        p.line(&[(4.6, 4.0), (19.4, 4.0), (19.4, 14.4), (13.8, 20.0), (4.6, 20.0), (4.6, 4.0)]);
        p.line(&[(19.0, 14.2), (13.6, 14.2), (13.6, 19.6)]);
        p.line(&[(8.4, 8.4), (15.6, 8.4)]);
        p.line(&[(8.4, 12.0), (12.0, 12.0)]);
    }
    /// A part cut out of a media.
    SCISSORS = p => {
        p.ring(6.4, 6.6, 2.9);
        p.ring(6.4, 17.4, 2.9);
        p.line(&[(8.8, 8.4), (20.0, 17.8)]);
        p.line(&[(8.8, 15.6), (20.0, 6.2)]);
    }
    CAMERA = p => {
        p.line(&[(3.2, 7.8), (7.6, 7.8), (9.4, 4.8), (14.6, 4.8), (16.4, 7.8), (20.8, 7.8), (20.8, 19.2), (3.2, 19.2), (3.2, 7.8)]);
        p.ring(12.0, 13.0, 3.4);
    }
    /// The picture as large as the screen: its corners go outwards.
    LARGER = p => {
        for (x, y, dx, dy) in [(4.0, 4.0, 1.0, 1.0), (20.0, 4.0, -1.0, 1.0), (20.0, 20.0, -1.0, -1.0), (4.0, 20.0, 1.0, -1.0)] {
            p.line(&[(x, y + 5.6 * dy), (x, y), (x + 5.6 * dx, y)]);
        }
    }
    /// Back from there: they go inwards.
    SMALLER = p => {
        for (x, y, dx, dy) in [(9.4, 9.4, -1.0, -1.0), (14.6, 9.4, 1.0, -1.0), (14.6, 14.6, 1.0, 1.0), (9.4, 14.6, -1.0, 1.0)] {
            p.line(&[(x, y + 5.6 * dy), (x, y), (x + 5.6 * dx, y)]);
        }
    }
    /// The screens of the computer: the one in front is on its stand.
    SCREENS = p => {
        p.line(&[(7.4, 7.0), (7.4, 3.8), (21.4, 3.8), (21.4, 13.0), (18.6, 13.0)]);
        p.frame(2.6, 8.6, 16.6, 17.8, 0.8);
        p.line(&[(6.6, 21.0), (12.6, 21.0)]);
    }
    /// Several cameras side by side, one of them chosen.
    CAMERAS = p => {
        p.frame(3.0, 5.0, 21.0, 19.0, 2.0);
        p.line(&[(12.0, 5.5), (12.0, 18.5)]);
        p.line(&[(3.5, 12.0), (20.5, 12.0)]);
        p.block(3.0, 5.0, 12.0, 12.0, 1.4);
    }
    /// Before / after.
    COMPARE = p => {
        p.frame(3.4, 4.8, 20.6, 19.2, 1.6);
        p.block(3.4, 4.8, 12.0, 19.2, 1.0);
    }
    /// Stripes over the clipped highlights.
    ZEBRA = p => {
        p.frame(3.4, 4.8, 20.6, 19.2, 1.6);
        p.line(&[(4.6, 13.0), (12.4, 5.2)]);
        p.line(&[(7.0, 18.4), (19.8, 5.6)]);
        p.line(&[(14.2, 18.8), (20.0, 13.0)]);
    }
    /// Two sheets, one over the other.
    COPY = p => {
        p.frame(8.4, 8.0, 19.8, 20.6, 1.4);
        p.line(&[(5.6, 16.4), (4.4, 16.4), (4.4, 3.6), (15.6, 3.6), (15.6, 4.8)]);
    }
    /// Several versions of a picture, one behind the other.
    TAKES = p => {
        p.frame(3.4, 10.6, 20.6, 20.2, 1.4);
        p.line(&[(5.6, 7.2), (18.4, 7.2)]);
        p.line(&[(7.8, 3.8), (16.2, 3.8)]);
    }
    /// A sheet on its board.
    PASTE = p => {
        p.line(&[(8.0, 5.4), (4.8, 5.4), (4.8, 20.4), (19.2, 20.4), (19.2, 5.4), (16.0, 5.4)]);
        p.block(8.4, 3.2, 15.6, 7.6, 1.0);
        p.line(&[(8.4, 12.0), (15.6, 12.0)]);
        p.line(&[(8.4, 16.0), (13.2, 16.0)]);
    }
    /// The speed of a clip.
    SPEED = p => {
        p.arc((12.0, 14.4), 8.6, 0.46, 1.04);
        p.line(&[(12.0, 14.4), (16.2, 9.4)]);
        p.disc(12.0, 14.4, 2.0);
    }
    /// The beat of a music.
    BEAT = p => {
        for (x, h) in [(3.6, 2.4), (7.8, 7.4), (12.0, 3.6), (16.2, 7.4), (20.4, 2.4)] {
            p.line(&[(x, 12.0 - h), (x, 12.0 + h)]);
        }
    }
    /// Another one of the same kind, at random.
    DICE = p => {
        p.frame(4.0, 4.0, 20.0, 20.0, 3.0);
        for (x, y) in [(8.4, 8.4), (15.6, 8.4), (12.0, 12.0), (8.4, 15.6), (15.6, 15.6)] {
            p.disc(x, y, 1.4);
        }
    }
    /// A keyframe.
    KEY = p => {
        p.poly(&[(12.0, 4.0), (20.0, 12.0), (12.0, 20.0), (4.0, 12.0)]);
    }
    /// Where a keyframe can be put.
    KEY_OUTLINE = p => {
        p.line(&[(12.0, 5.0), (19.0, 12.0), (12.0, 19.0), (5.0, 12.0), (12.0, 5.0)]);
    }
    /// Hover it to read how a panel works.
    HELP = p => {
        p.ring(12.0, 12.0, 8.6);
        p.disc(12.0, 7.9, 1.25);
        p.line(&[(12.0, 11.4), (12.0, 16.4)]);
    }
    DOWNLOAD = p => {
        p.line(&[(12.0, 3.8), (12.0, 14.6)]);
        p.line(&[(7.0, 9.8), (12.0, 14.8), (17.0, 9.8)]);
        p.line(&[(4.4, 19.8), (19.6, 19.8)]);
    }
    /// Out in a window of its own.
    DETACH = p => {
        p.line(&[(11.0, 5.4), (5.0, 5.4), (5.0, 19.0), (18.6, 19.0), (18.6, 13.0)]);
        p.line(&[(11.4, 12.6), (19.6, 4.4)]);
        p.line(&[(14.4, 4.2), (19.8, 4.2), (19.8, 9.6)]);
    }
    /// Back in the main window.
    ATTACH = p => {
        p.line(&[(11.0, 5.4), (5.0, 5.4), (5.0, 19.0), (18.6, 19.0), (18.6, 13.0)]);
        p.line(&[(19.8, 4.2), (11.6, 12.4)]);
        p.line(&[(11.4, 7.2), (11.4, 12.6), (16.8, 12.6)]);
    }
    /// A transition: one picture gives way to the other.
    TRANSITION = p => {
        p.frame(3.0, 5.6, 21.0, 18.4, 1.4);
        p.poly(&[(3.4, 18.0), (20.6, 6.0), (20.6, 18.0)]);
    }
    /// An effect made by others.
    PLUG = p => {
        p.line(&[(8.4, 3.4), (8.4, 8.0)]);
        p.line(&[(15.6, 3.4), (15.6, 8.0)]);
        p.block(4.8, 7.6, 19.2, 15.6, 3.4);
        p.line(&[(12.0, 15.6), (12.0, 20.6)]);
    }
    /// Effects.
    WAND = p => {
        p.line(&[(4.4, 19.6), (14.2, 9.8)]);
        for (x, y, r) in [(17.0, 7.0, 4.6), (7.6, 6.6, 3.0), (18.4, 16.6, 2.8)] {
            let k = r * 0.26;
            p.poly(&[(x, y - r), (x + k, y - k), (x + r, y), (x + k, y + k), (x, y + r), (x - k, y + k), (x - r, y), (x - k, y - k)]);
        }
    }
    /// A color that is picked out.
    PALETTE = p => {
        p.arc((12.0, 12.0), 8.4, 0.12, 1.0);
        p.arc((17.4, 12.6), 3.0, -0.06, 0.25);
        p.line(&[(17.4, 15.6), (15.0, 15.6), (14.0, 17.4), (15.6, 19.4)]);
        for (x, y) in [(7.6, 13.0), (9.2, 8.6), (14.0, 7.6)] {
            p.disc(x, y, 1.4);
        }
    }
    /// A zone of the picture.
    ZONE = p => {
        p.ring(12.0, 12.0, 7.6);
    }
    /// A marker of the ruler: its flag.
    FLAG = p => {
        p.line(&[(6.0, 3.6), (6.0, 20.4)]);
        p.block(6.0, 4.2, 19.0, 12.6, 0.8);
    }
    /// A cross put on an object, to follow it.
    TARGET = p => {
        p.ring(12.0, 12.0, 5.6);
        for (dx, dy) in [(1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0)] {
            p.line(&[(12.0 + 3.2 * dx, 12.0 + 3.2 * dy), (12.0 + 9.6 * dx, 12.0 + 9.6 * dy)]);
        }
        p.disc(12.0, 12.0, 1.0);
    }
    /// A flat surface seen in perspective, by its four corners.
    SURFACE = p => {
        let corners = [(4.6, 4.6), (19.4, 7.6), (19.4, 16.4), (4.6, 19.4)];
        p.line(&corners);
        p.line(&[corners[3], corners[0]]);
        for (x, y) in corners {
            p.disc(x, y, 2.3);
        }
    }
    /// A sign planted in the ground, which goes away from us.
    SCENE = p => {
        p.line(&[(2.6, 20.6), (7.0, 13.8), (17.0, 13.8), (21.4, 20.6), (2.6, 20.6)]);
        p.line(&[(12.0, 17.2), (12.0, 10.2)]);
        p.frame(6.2, 3.4, 17.8, 10.2, 1.0);
    }
    /// The ways to stand on it: lying, upright, and upright but turning.
    LYING = p => {
        p.line(&[(2.8, 18.4), (7.6, 8.0), (16.4, 8.0), (21.2, 18.4), (2.8, 18.4)]);
    }
    UPRIGHT = p => {
        p.frame(5.6, 4.0, 18.4, 16.2, 1.0);
        p.line(&[(2.8, 20.2), (21.2, 20.2)]);
    }
    TURNING = p => {
        p.frame(6.4, 3.2, 17.6, 12.6, 1.0);
        p.line(&[(3.6, 14.6), (7.4, 18.2), (12.0, 19.3), (16.6, 18.2), (20.4, 14.6)]);
        p.line(&[(3.4, 18.6), (3.6, 14.6), (7.4, 14.4)]);
        p.line(&[(20.6, 18.6), (20.4, 14.6), (16.6, 14.4)]);
    }
    /// A light, and its reflections in the lens.
    FLARE = p => {
        p.disc(8.6, 8.6, 2.5);
        for k in 0..8 {
            let (s, c) = (std::f32::consts::TAU * k as f32 / 8.0).sin_cos();
            p.line(&[(8.6 + 4.6 * c, 8.6 + 4.6 * s), (8.6 + 6.4 * c, 8.6 + 6.4 * s)]);
        }
        p.disc(15.4, 15.4, 1.3);
        p.ring(19.2, 19.2, 2.0);
    }
    /// A picture to move and size by its corners.
    REFRAME = p => {
        p.frame(6.0, 6.0, 18.0, 18.0, 0.4);
        for (x, y) in [(6.0, 6.0), (18.0, 6.0), (18.0, 18.0), (6.0, 18.0)] {
            p.block(x - 2.6, y - 2.6, x + 2.6, y + 2.6, 0.6);
        }
    }
    /// A track matte: a shape seen through another.
    MATTE = p => {
        p.frame(4.0, 4.0, 20.0, 20.0, 1.4);
        p.poly(&[(4.0, 4.0), (20.0, 4.0), (4.0, 20.0)]);
    }
    EXPORT = p => {
        p.line(&[(12.0, 15.0), (12.0, 4.2)]);
        p.line(&[(7.0, 8.8), (12.0, 3.8), (17.0, 8.8)]);
        p.line(&[(4.4, 13.6), (4.4, 19.8), (19.6, 19.8), (19.6, 13.6)]);
    }
    /// The settings of a whole project.
    /// A screen that plays: a video site.
    SCREEN = p => {
        p.frame(2.8, 5.0, 21.2, 19.0, 3.4);
        p.poly(&[(9.8, 8.4), (15.8, 12.0), (9.8, 15.6)]);
    }
    PHONE = p => {
        p.frame(6.8, 2.8, 17.2, 21.2, 2.4);
        p.line(&[(10.6, 18.2), (13.4, 18.2)]);
    }
    CHAT = p => {
        p.line(&[(5.4, 4.6), (18.6, 4.6), (20.4, 6.4), (20.4, 14.2), (18.6, 16.0), (11.6, 16.0), (7.0, 20.0), (7.0, 16.0), (5.4, 16.0), (3.6, 14.2), (3.6, 6.4), (5.4, 4.6)]);
        for x in [8.2, 12.0, 15.8] {
            p.disc(x, 10.3, 1.2);
        }
    }
    /// Words written under a picture.
    CAPTIONS = p => {
        p.frame(2.8, 4.6, 21.2, 19.4, 2.4);
        p.line(&[(6.4, 12.0), (10.6, 12.0)]);
        p.line(&[(13.6, 12.0), (17.6, 12.0)]);
        p.line(&[(6.4, 15.6), (13.4, 15.6)]);
        p.line(&[(16.4, 15.6), (17.6, 15.6)]);
    }
    PROJECT = p => {
        p.line(&[(6.0, 3.8), (14.0, 3.8), (18.6, 8.4), (18.6, 20.2), (6.0, 20.2), (6.0, 3.8)]);
        p.line(&[(13.4, 4.4), (13.4, 9.0), (18.0, 9.0)]);
    }
    /// A track.
    TRACKS = p => {
        p.frame(3.4, 5.0, 14.0, 10.2, 1.0);
        p.frame(8.6, 13.8, 20.6, 19.0, 1.0);
    }
    /// A timeline: its clips.
    TIMELINE = p => {
        p.frame(3.0, 5.0, 21.0, 19.0, 2.0);
        p.block(6.2, 8.2, 13.0, 11.0, 0.7);
        p.block(10.6, 13.0, 17.8, 15.8, 0.7);
    }
    /// The pen that draws curves point by point: its nib.
    PEN = p => {
        p.line(&[(4.2, 19.8), (6.4, 10.6), (13.2, 6.4), (17.6, 10.8), (13.4, 17.6), (4.2, 19.8)]);
        p.line(&[(4.2, 19.8), (10.4, 13.6)]);
        p.disc(11.4, 12.6, 1.7);
        p.line(&[(12.8, 3.6), (20.4, 11.2)]);
    }
    /// A line drawn by hand around something.
    LASSO = p => {
        p.line(&[(8.6, 15.4), (5.0, 13.4), (3.6, 9.8), (5.6, 6.2), (10.0, 4.2), (15.0, 4.4), (19.2, 6.6), (20.4, 10.2), (18.4, 13.6), (14.0, 15.4), (8.6, 15.4)]);
        p.line(&[(8.6, 15.4), (6.6, 17.2), (8.0, 19.0), (6.4, 21.0)]);
    }
    /// Someone in a viewfinder: an object to cut out.
    SUBJECT = p => {
        for (x, y) in [(1.0f32, 1.0f32), (-1.0, 1.0), (1.0, -1.0), (-1.0, -1.0)] {
            let at = |u: f32, v: f32| (12.0 + 9.0 * x - u * x, 12.0 + 9.0 * y - v * y);
            p.line(&[at(4.0, 0.0), at(0.0, 0.0), at(0.0, 4.0)]);
        }
        p.disc(12.0, 9.2, 2.9);
        p.poly(&[(6.8, 18.2), (7.3, 15.6), (9.2, 13.9), (12.0, 13.3), (14.8, 13.9), (16.7, 15.6), (17.2, 18.2)]);
    }
    /// A list, one line each.
    LIST = p => {
        for y in [6.4, 12.0, 17.6] {
            p.disc(4.6, y, 1.4);
            p.line(&[(9.0, y), (20.4, y)]);
        }
    }
    /// The whole length, from edge to edge.
    WHOLE = p => {
        p.line(&[(3.6, 5.6), (3.6, 18.4)]);
        p.line(&[(20.4, 5.6), (20.4, 18.4)]);
        p.line(&[(7.0, 12.0), (17.0, 12.0)]);
        p.line(&[(10.2, 8.6), (6.8, 12.0), (10.2, 15.4)]);
        p.line(&[(13.8, 8.6), (17.2, 12.0), (13.8, 15.4)]);
    }
    /// Off: the sign of the buttons that turn things on and off.
    POWER = p => {
        p.arc((12.0, 13.0), 7.6, -0.14, 0.64);
        p.line(&[(12.0, 3.6), (12.0, 11.6)]);
    }
    /// How something speeds up and slows down between two keyframes.
    CURVE = p => {
        let at = |s: f32| {
            let r = 1.0 - s;
            (4.6 * r * r * r + 3.0 * r * r * s * 14.6 + 3.0 * r * s * s * 9.4 + 19.4 * s * s * s, 18.6 * r * r * (r + 3.0 * s) + 5.4 * s * s * (s + 3.0 * r))
        };
        let points: Vec<(f32, f32)> = (0..=14).map(|k| at(k as f32 / 14.0)).collect();
        p.line(&points);
        p.disc(4.6, 18.6, 2.5);
        p.disc(19.4, 5.4, 2.5);
    }
    /// A keyframe with both its handles in line.
    SMOOTH = p => {
        p.line(&[(4.4, 15.4), (19.6, 8.6)]);
        p.disc(4.4, 15.4, 2.2);
        p.disc(19.6, 8.6, 2.2);
        p.poly(&[(12.0, 7.2), (16.8, 12.0), (12.0, 16.8), (7.2, 12.0)]);
    }
    /// In sight.
    EYE = p => {
        let lid = |up: f32| (0..=10).map(|k| k as f32 / 10.0).map(move |u| (2.8 + 18.4 * u, 12.0 - up * 6.6 * (std::f32::consts::PI * u).sin().powf(0.85))).collect::<Vec<_>>();
        p.line(&lid(1.0));
        p.line(&lid(-1.0));
        p.disc(12.0, 12.0, 2.9);
    }
    /// Sheets laid over one another.
    LAYERS = p => {
        p.line(&[(12.0, 3.6), (20.6, 8.4), (12.0, 13.2), (3.4, 8.4), (12.0, 3.6)]);
        p.line(&[(3.4, 12.4), (12.0, 17.2), (20.6, 12.4)]);
        p.line(&[(3.4, 16.2), (12.0, 21.0), (20.6, 16.2)]);
    }
}

/// Units of the font for one unit of the grid.
const UNIT: f32 = 100.0;
/// Units from the baseline down to the bottom of the grid: puts the middle of an icon at half
/// the height of a capital letter, whose size it slightly exceeds (see `theme::fonts`).
const DESCENT: f32 = 5.0;

/// The icons, as a TrueType font.
pub fn font() -> Vec<u8> {
    let drawings = drawings();
    // Glyph 0 stands for what is missing: empty.
    let (mut glyf, mut loca) = (Vec::<u8>::new(), vec![0u32, 0]);
    let (mut most_points, mut most_contours) = (0, 0);
    for d in &drawings {
        let contours: Vec<Vec<(i16, i16)>> = d.contours.iter().map(|c| c.iter().map(|p| ((p.x * UNIT).round() as i16, ((24.0 - DESCENT - p.y) * UNIT).round() as i16)).collect()).collect();
        let points: Vec<(i16, i16)> = contours.iter().flatten().copied().collect();
        most_points = most_points.max(points.len());
        most_contours = most_contours.max(contours.len());
        let bound = |f: fn(&(i16, i16)) -> i16| (points.iter().map(f).min().unwrap_or(0), points.iter().map(f).max().unwrap_or(0));
        let ((x0, x1), (y0, y1)) = (bound(|p| p.0), bound(|p| p.1));
        words(&mut glyf, &[contours.len() as i16, x0, y0, x1, y1]);
        let mut end = 0;
        for c in &contours {
            end += c.len();
            words(&mut glyf, &[end as i16 - 1]);
        }
        // No instruction; every point is on the outline, and written in full.
        words(&mut glyf, &[0]);
        glyf.extend(std::iter::repeat_n(1u8, points.len()));
        for axis in [|p: &(i16, i16)| p.0, |p: &(i16, i16)| p.1] {
            let mut last = 0;
            for v in points.iter().map(axis) {
                words(&mut glyf, &[v - last]);
                last = v;
            }
        }
        while glyf.len() % 4 != 0 {
            glyf.push(0);
        }
        loca.push(glyf.len() as u32);
    }
    let glyphs = drawings.len() as u16 + 1;
    let em = (24.0 * UNIT) as i16;
    let (ascent, descent) = (((24.0 - DESCENT) * UNIT) as i16, (-DESCENT * UNIT) as i16);

    let mut head = vec![0, 1, 0, 0, 0, 1, 0, 0];
    head.extend([0; 4]); // checksum of the file, not verified
    head.extend(0x5F0F_3CF5u32.to_be_bytes());
    words(&mut head, &[0, em]);
    head.extend([0; 16]); // dates
    words(&mut head, &[0, descent, em, ascent, 0, 8, 2, 1, 0]);
    let mut hhea = vec![0, 1, 0, 0];
    words(&mut hhea, &[ascent, descent, 0, em, 0, 0, em, 1, 0, 0, 0, 0, 0, 0, 0, 1]);
    let mut maxp = vec![0, 1, 0, 0];
    words(&mut maxp, &[glyphs as i16, most_points as i16, most_contours as i16, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0]);
    // One width for all of them, then a side bearing each.
    let mut hmtx = Vec::new();
    words(&mut hmtx, &[em, 0]);
    words(&mut hmtx, &vec![0; glyphs as usize - 1]);
    // One group of characters, mapped in order.
    let mut cmap = Vec::new();
    words(&mut cmap, &[0, 1, 3, 10]);
    for v in [12u32, 12 << 16, 28, 0, 1, FIRST, FIRST + drawings.len() as u32 - 1, 1] {
        cmap.extend(v.to_be_bytes());
    }
    let loca: Vec<u8> = loca.iter().flat_map(|v| v.to_be_bytes()).collect();

    let tables: [(&[u8; 4], Vec<u8>); 7] = [(b"cmap", cmap), (b"glyf", glyf), (b"head", head), (b"hhea", hhea), (b"hmtx", hmtx), (b"loca", loca), (b"maxp", maxp)];
    let mut out = vec![0, 1, 0, 0];
    words(&mut out, &[tables.len() as i16, 64, 2, tables.len() as i16 * 16 - 64]);
    let mut at = 12 + 16 * tables.len();
    for (tag, data) in &tables {
        out.extend(*tag);
        for v in [0, at as u32, data.len() as u32] {
            out.extend(v.to_be_bytes());
        }
        at += data.len().next_multiple_of(4);
    }
    for (_, data) in &tables {
        out.extend(data);
        out.resize(out.len().next_multiple_of(4), 0);
    }
    out
}

fn words(out: &mut Vec<u8>, values: &[i16]) {
    out.extend(values.iter().flat_map(|v| v.to_be_bytes()));
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui;

    #[test]
    fn every_icon_is_drawn_and_has_its_own_character() {
        let mut fonts = egui::FontDefinitions::empty();
        fonts.font_data.insert("icons".into(), std::sync::Arc::new(egui::FontData::from_owned(font())));
        fonts.families.insert(egui::FontFamily::Proportional, vec!["icons".into()]);
        fonts.families.insert(egui::FontFamily::Monospace, vec!["icons".into()]);
        let ctx = egui::Context::default();
        ctx.set_fonts(fonts);
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            let mut seen = Vec::new();
            for (name, icon) in ALL {
                assert_eq!(icon.chars().count(), 1, "{name}");
                assert!(!seen.contains(icon), "{name}");
                seen.push(icon);
                let galley = ui.painter().layout_no_wrap((*icon).to_owned(), egui::FontId::proportional(24.0), egui::Color32::WHITE);
                let glyph = &galley.rows[0].glyphs[0];
                assert_eq!(glyph.advance_width, 24.0, "{name}");
                let size = glyph.uv_rect.size;
                assert!(size.x > 5.0 && size.x <= 25.0 && size.y >= 2.0 && size.y <= 25.0, "{name}: {size:?}");
            }
        });
    }
}
