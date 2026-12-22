//! The way a clip's frame goes, drawn on the picture (Pan/Crop panel) or in the preview (a picture
//! that moves in the frame): a line, dots the closer together the slower it goes, and its keyframes,
//! which can be taken with the mouse wherever the cursor is.

use eframe::egui::{self, Color32, Painter, Pos2, Rect, Stroke, Ui, vec2};
use rveg_core::i18n::trc;
use rveg_core::{Curve, FrameRate, Time, tr};
use rveg_engine::{Id, edit};
use rveg_video::{CropRect, PanCrop};

use crate::app::State;
use crate::keys_view::Keys;
use crate::theme;

/// How near a keyframe is taken (px).
const GRAB: f32 = 9.0;
/// Past so many, they are too close to be taken: a hand-held camera, a move on every beat.
const MOST_KEYS: usize = 40;

/// The way drawn on screen.
pub struct Way {
    line: Vec<Pos2>,
    dots: Vec<Pos2>,
    /// The keyframes over the clip: instant, place, gliding or not.
    keys: Vec<(Time, Pos2, bool)>,
}

impl Way {
    /// The way over a clip of this `length`, `place` being where it is on screen at an instant.
    /// `None`: it does not move.
    pub fn new(pc: &PanCrop, length: Time, rate: FrameRate, place: impl Fn(Time) -> Pos2) -> Option<Way> {
        if pc.frame.is_constant() && pc.follow.is_none() {
            return None;
        }
        let over = pc.frame.keys().iter().filter(|k| k.time >= Time::ZERO && k.time <= length);
        let mut times: Vec<Time> = (0..=160).map(|k| length.scale(k as f64 / 160.0)).chain(over.clone().map(|k| k.time)).collect();
        times.sort();
        let line: Vec<Pos2> = times.into_iter().map(&place).collect();
        if line.iter().all(|p| p.distance(line[0]) < 4.0) {
            return None;
        }
        let long: f32 = line.windows(2).map(|w| w[0].distance(w[1])).sum();
        let frames = rate.frame_at(length).max(1);
        // One every so many frames, for them to stay apart.
        let step = [1, 2, 5, 10, 15, 30, 60, 120, 300, 600].into_iter().find(|n| (frames / n) as f32 * 7.0 <= long);
        let dots = step.map_or(Vec::new(), |n| (0..=frames / n).map(|k| place(rate.time_of_frame(k * n))).collect());
        let keys = if pc.frame.keys().len() > MOST_KEYS { Vec::new() } else { over.map(|k| (k.time, place(k.time), k.glide > 0.0)).collect() };
        Some(Way { line, dots, keys })
    }

    /// The keyframe under the mouse; not the one at the cursor, whose frame is there to be moved.
    pub fn key_at(&self, p: Pos2, local: Time, tolerance: Time) -> Option<Time> {
        let near = |k: &&(Time, Pos2, bool)| k.1.distance(p) < GRAB && (k.0 - local).0.abs() > tolerance.0;
        self.keys.iter().filter(near).min_by(|a, b| a.1.distance(p).total_cmp(&b.1.distance(p))).map(|k| k.0)
    }

    /// `hot`: the keyframe under the mouse, or held.
    pub fn draw(&self, p: &Painter, hot: Option<Time>, local: Time, tolerance: Time) {
        for (width, color) in [(3.0, Color32::from_black_alpha(90)), (1.2, theme::MARK.gamma_multiply(0.6))] {
            p.add(egui::Shape::line(self.line.clone(), Stroke::new(width, color)));
        }
        for d in &self.dots {
            p.circle_filled(*d, 1.6, theme::MARK);
        }
        for (t, at, glides) in &self.keys {
            let here = (*t - local).0.abs() <= tolerance.0;
            let r = if hot == Some(*t) { 6.0 } else { 4.0 };
            let color = if hot == Some(*t) { theme::BRIGHT } else if here { theme::MARK } else { theme::TEXT };
            let edge = Stroke::new(1.0, Color32::BLACK);
            // As on the timeline of the keyframes: round where the way is.
            if *glides {
                p.circle(*at, r, color, edge);
            } else {
                p.rect(Rect::from_center_size(*at, vec2(2.0 * r - 1.0, 2.0 * r - 1.0)), 0.0, color, edge, egui::StrokeKind::Middle);
            }
        }
    }
}

/// The Pan/Crop whose keyframe `t` shows the frame `shown`, its curve and its instant kept.
pub fn with_key(pc: &PanCrop, t: Time, shown: CropRect, src: (u32, u32)) -> PanCrop {
    let mut pc = pc.clone();
    if let Some(i) = pc.frame.keys().iter().position(|k| k.time == t) {
        let keyed = pc.keyed_for(shown, t, src);
        pc.frame.move_key(i, t, keyed);
    }
    pc
}

pub fn key_hint(t: Time, rate: FrameRate) -> String {
    tr!("Keyframe {time} — drag to move it, click to go there, right-click for its options", time = rate.timecode(t))
}

pub fn glide_hint() -> &'static str {
    tr!("Through a keyframe, the frame follows a curve instead of turning sharply, and its speed does not jump. At the first and the last, it starts and stops gently.")
}

/// How much some keyframes glide, in a menu. `Some`: changed.
pub fn glide_slider(ui: &mut Ui, glide: f32) -> Option<f32> {
    ui.label(tr!("Smooth path")).on_hover_text(glide_hint());
    let mut percent = glide * 100.0;
    let slider = egui::Slider::new(&mut percent, 0.0..=100.0).suffix(trc("unit suffix", "%")).max_decimals(0);
    ui.add(slider).on_hover_text(tr!("0%: a sharp turn · 100%: a curve")).changed().then_some(percent / 100.0)
}

/// What the menu of a keyframe asks for.
#[derive(Default)]
pub struct Asked {
    pub pc: Option<PanCrop>,
    pub cursor: Option<Time>,
}

/// The options of the keyframe `t`, on a right-click on it.
pub fn key_menu(ui: &mut Ui, pc: &PanCrop, t: Time, local: Time, rate: FrameRate) -> Asked {
    let mut asked = Asked::default();
    let Some(key) = pc.frame.keys().iter().find(|k| k.time == t) else {
        ui.close();
        return asked;
    };
    let mut with = |f: &dyn Fn(&mut PanCrop)| {
        let mut pc = pc.clone();
        f(&mut pc);
        asked.pc = Some(pc);
    };
    ui.label(theme::note(tr!("Keyframe {time}", time = rate.timecode(t))));
    let go = ui.button(tr!("Go to this keyframe")).clicked();
    ui.separator();
    if let Some(glide) = glide_slider(ui, key.glide) {
        with(&|pc| pc.set_glide(&[t], glide));
    }
    ui.separator();
    for c in Curve::ALL {
        if ui.selectable_label(key.curve == c, c.label()).clicked() {
            with(&|pc| Keys::set_curve(pc, &[t], c));
            ui.close();
        }
    }
    ui.separator();
    if ui.button(crate::keys_view::delete_label(1)).clicked() {
        with(&|pc| Keys::remove(pc, &[t], local));
        ui.close();
    }
    if go {
        asked.cursor = Some(t);
        ui.close();
    }
    asked
}

/// Automated checks: a keyframe of the clip `id` (instant, center from 0 to 1 of the picture, zoom,
/// angle), or how much all of them glide (one number).
pub fn automate(st: &mut State, id: Id, v: &[f64]) {
    let Some(mut pc) = edit::video_event(&st.doc.project, id).and_then(|e| e.pan_crop.clone()).or_else(|| rveg_engine::moves::default_frame(&st.doc.project, &st.rt, id)) else { return };
    match *v {
        [glide] => {
            let all: Vec<Time> = pc.frame.keys().iter().map(|k| k.time).collect();
            pc.set_glide(&all, glide as f32);
        }
        [t, x, y, zoom, angle] => {
            let Some(e) = edit::video_event(&st.doc.project, id) else { return };
            let (w, h) = st.rt.video(e.media).size();
            let out = &st.doc.project.settings;
            let r = CropRect::fit(w, h, out.width as f64 / out.height as f64).zoom(zoom).centered_at(x * w as f64, y * h as f64).rotated(angle);
            pc.set_at(Time::from_seconds(t), Time::from_seconds(0.001), r);
        }
        _ => return,
    }
    st.doc.edit(rveg_core::i18n::n_("Pan/Crop"), |p| {
        if let Some(e) = edit::video_event_mut(p, id) {
            e.pan_crop = Some(pc);
        }
    });
}

#[cfg(test)]
mod tests {
    use rveg_core::{Envelope, Keyframe};

    use super::*;

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    #[test]
    fn keyframes_are_taken_on_the_way_but_for_the_one_at_the_cursor() {
        let r = CropRect::full(1600, 900).zoom(4.0);
        let pc = PanCrop::new(Envelope::from_keys([(0.0, 300.0), (1.0, 900.0), (2.0, 1200.0)].map(|(t, x)| Keyframe::at(t, r.centered_at(x, 450.0), Curve::Linear))));
        let place = |pc: &PanCrop, t: Time| {
            let r = pc.rect_at(t, (1600, 900), (1600, 900));
            egui::pos2(r.center_x as f32 / 4.0, r.center_y as f32 / 4.0)
        };
        let (rate, half) = (FrameRate::parse("25").unwrap(), s(0.02));
        let way = Way::new(&pc, s(2.0), rate, |t| place(&pc, t)).unwrap();
        assert_eq!(way.key_at(egui::pos2(227.0, 116.0), Time::ZERO, half), Some(s(1.0)));
        assert_eq!(way.key_at(egui::pos2(227.0, 116.0), s(1.0), half), None);
        assert_eq!(way.key_at(egui::pos2(150.0, 112.0), Time::ZERO, half), None, "on the way, but no keyframe");
        // Dots as far apart as it goes fast: twice in the first second.
        let gaps: Vec<f32> = way.dots.windows(2).map(|w| w[1].x - w[0].x).collect();
        assert!((gaps[0] / gaps[gaps.len() - 1] - 2.0).abs() < 0.01 && gaps[0] > 7.0, "{gaps:?}");
        // The keyframe moved: the others and its curve stay.
        let moved = with_key(&pc, s(1.0), pc.keyed_at(s(1.0)).centered_at(900.0, 600.0), (1600, 900));
        assert_eq!(moved.frame.keys()[1].value.center_y, 600.0);
        assert!([0, 2].iter().all(|i| moved.frame.keys()[*i] == pc.frame.keys()[*i]) && moved.frame.keys().len() == 3);
        // A frame that does not move has no way; one with too many keyframes shows its line only.
        assert!(Way::new(&PanCrop::new(Envelope::constant(r)), s(2.0), rate, |_| Pos2::ZERO).is_none());
        let many = PanCrop::new(Envelope::from_keys((0..=60).map(|k| Keyframe::at(k as f64 / 30.0, r.centered_at(300.0 + 10.0 * k as f64, 450.0), Curve::Linear))));
        let way = Way::new(&many, s(2.0), rate, |t| place(&many, t)).unwrap();
        assert!(way.keys.is_empty() && way.line.len() > 160);
    }
}
