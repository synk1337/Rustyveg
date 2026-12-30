//! The volume of a sound clip, on the clip itself: a line over its whole length, at the height of its
//! volume, dragged up and down. A double-click adds a point; between two points, only that part of
//! the line moves (Ctrl: all of it). Shift: finer. Without points, the clip has one volume (`gain_db`).

use super::*;

/// Not in a band lower than this (px).
const LEAST_H: f32 = 14.0;
/// Clear on the green of the sounds, apart from the blue of the tracks' volume.
pub(super) const COLOR: Color32 = Color32::from_rgb(236, 247, 255);
/// What goes down while someone speaks, and when they do.
const COLOR_LOWERED: Color32 = theme::BUS;
/// The loudest a clip gets (dB): that of its slider in the properties.
pub(crate) const LOUDEST: f32 = rveg_engine::model::LOUDEST_DB;

/// What a drag of the line holds: the clip grabbed and those that follow it, the instant (s) and
/// the height where it was taken, and whether all of the line moves, points or not.
#[derive(Clone, Debug)]
pub(super) struct Held {
    pub id: Id,
    pub ids: Vec<Id>,
    pub t0: f64,
    pub y0: f32,
    pub whole: bool,
}

/// By how much the audio track `track` goes down while someone speaks, all along: by itself, with the buses it goes
/// through.
pub(super) fn lowerings(st: &State, track: usize) -> Vec<&Envelope<f32>> {
    let t = &st.doc.project.audio_tracks[track];
    std::iter::once(t.id).chain(routes::path(&st.doc.project.buses, t.bus).map(|b| b.id)).filter_map(|id| st.ducking.lowered.of(id)).collect()
}

/// All of them together, at the instant `t` of the timeline (dB).
pub(super) fn sum(lowered: &[&Envelope<f32>], t: Time) -> f32 {
    lowered.iter().map(|l| l.value_at(t)).sum()
}

impl Timeline {
    /// Where the volume line of the clips of `row` goes; `None`: hidden, or no room for it.
    fn volume_band(&self, row: &Row) -> Option<(f32, f32)> {
        let (top, bottom) = env_band(row);
        (row.kind == Kind::Audio && self.show_envs && bottom - top >= LEAST_H).then_some((top, bottom))
    }

    /// The point of the volume of the clip `e` under `p`.
    pub(super) fn volume_key(&self, row: &Row, lane_left: f32, e: &AudioEvent, p: Pos2) -> Option<Zone> {
        let (top, bottom) = self.volume_band(row)?;
        let x0 = self.x_of(lane_left, secs(e.start));
        let away = |k: &Keyframe<f32>| pos2(x0 + secs(k.time) as f32 * self.px_per_sec, env_y(TrackEnv::Clip, k.value, top, bottom)).distance(p);
        let shown = e.volume.iter().flat_map(|v| v.keys().iter().enumerate()).filter(|(_, k)| (Time::ZERO..=e.length).contains(&k.time));
        let (i, d) = shown.map(|(i, k)| (i, away(k))).min_by(|a, b| a.1.total_cmp(&b.1))?;
        (d <= 6.0).then_some(Zone::EnvKey(TrackEnv::Clip, i))
    }

    /// Whether `p` is on the volume line of the clip `e`.
    pub(super) fn on_volume(&self, row: &Row, lane_left: f32, e: &AudioEvent, p: Pos2) -> bool {
        let local = Time::from_seconds(self.t_of(lane_left, p.x)) - e.start;
        self.volume_band(row).is_some_and(|(top, bottom)| (env_y(TrackEnv::Clip, e.volume_at(local), top, bottom) - p.y).abs() <= 3.5)
    }

    /// How much lower the clip `e` is while someone speaks: from the line of its volume down to where it is
    /// then.
    pub(super) fn paint_lowered(&self, painter: &egui::Painter, row: &Row, lane_left: f32, e: &AudioEvent, (x0, x1): (f32, f32), lowered: &[&Envelope<f32>]) {
        if let Some(band) = self.volume_band(row).filter(|_| !lowered.is_empty()) {
            self.paint_fall(painter, band, (x0, x1), lane_left, &|t| e.volume_at(t - e.start), lowered);
        }
    }

    /// From a volume `own` (dB, at an instant of the timeline) down to where `lowered` takes it, between two places of
    /// the screen.
    pub(super) fn paint_fall(&self, painter: &egui::Painter, (top, bottom): (f32, f32), (x0, x1): (f32, f32), lane_left: f32, own: &dyn Fn(Time) -> f32, lowered: &[&Envelope<f32>]) {
        let clip = painter.clip_rect();
        let (a, b) = (x0.max(clip.left()), x1.min(clip.right()));
        let y = |v: f32| env_y(TrackEnv::Clip, v, top, bottom);
        let fill = COLOR_LOWERED.gamma_multiply(0.28);
        let (mut mesh, mut line) = (egui::Mesh::default(), Vec::new());
        let draw = |line: &mut Vec<Pos2>| {
            if line.len() > 1 {
                painter.add(egui::Shape::line(std::mem::take(line), Stroke::new(1.5, COLOR_LOWERED)));
            }
            line.clear();
        };
        for i in 0..=((b - a).max(0.0) / 2.0) as usize {
            let x = a + 2.0 * i as f32;
            let t = Time::from_seconds(self.t_of(lane_left, x));
            let (own, by) = (own(t), sum(lowered, t));
            if by > -0.05 {
                draw(&mut line);
                continue;
            }
            let n = mesh.vertices.len() as u32;
            mesh.colored_vertex(pos2(x, y(own)), fill);
            mesh.colored_vertex(pos2(x, y(own + by)), fill);
            if !line.is_empty() {
                mesh.add_triangle(n - 2, n - 1, n);
                mesh.add_triangle(n - 1, n, n + 1);
            }
            line.push(pos2(x, y(own + by)));
        }
        painter.add(mesh);
        draw(&mut line);
    }

    /// When someone speaks in the clip drawn in `r`, if that makes something go down: a line at its foot.
    pub(super) fn paint_spoken(&self, painter: &egui::Painter, r: Rect, lane_left: f32, spoken: &[(Time, Time)]) {
        let seen = r.intersect(painter.clip_rect());
        if spoken.is_empty() || seen.width() <= 0.0 {
            return;
        }
        let at = |x: f32| Time::from_seconds(self.t_of(lane_left, x));
        let first = spoken.partition_point(|p| p.1 <= at(seen.left()));
        let bar = |x0: f32, x1: f32| painter.rect_filled(Rect::from_min_max(pos2(x0, r.bottom() - 3.0), pos2(x1.max(x0 + 1.0), r.bottom() - 1.0)), 0.0, COLOR_LOWERED);
        let mut drawn: Option<(f32, f32)> = None;
        for (from, to) in spoken[first..].iter().take_while(|p| p.0 < at(seen.right())) {
            let (x0, x1) = (self.x_of(lane_left, secs(*from)).max(seen.left()), self.x_of(lane_left, secs(*to)).min(seen.right()));
            match &mut drawn {
                // Seen from afar, they touch.
                Some(d) if x0 < d.1 + 1.0 => d.1 = d.1.max(x1),
                _ => {
                    if let Some((a, b)) = drawn.replace((x0, x1)) {
                        bar(a, b);
                    }
                }
            }
        }
        if let Some((a, b)) = drawn {
            bar(a, b);
        }
    }

    /// The line and its points, on the clip `e` drawn between `x0` and `x1`: discreet as long as
    /// nobody touched it.
    pub(super) fn paint_volume(&self, painter: &egui::Painter, row: &Row, e: &AudioEvent, (x0, x1): (f32, f32), selected: bool, zone: Option<Zone>) {
        let Some((top, bottom)) = self.volume_band(row) else { return };
        let clip = painter.clip_rect();
        let (a, b) = (x0.max(clip.left()), x1.min(clip.right()));
        if b <= a {
            return;
        }
        let held = matches!(&self.drag, Drag::ClipVolume(h) if h.ids.contains(&e.id));
        let hot = held || zone == Some(Zone::EnvLine(TrackEnv::Clip));
        let y = |v: f32| env_y(TrackEnv::Clip, v, top, bottom);
        let (width, color) = if hot {
            (2.5, Color32::WHITE)
        } else if selected || zone.is_some() || e.volume.is_some() || e.gain_db.abs() > 0.05 {
            (1.5, COLOR)
        } else {
            (1.5, COLOR.gamma_multiply(0.75))
        };
        if held {
            painter.hline(a..=b, y(0.0), Stroke::new(1.0, Color32::from_white_alpha(60)));
        }
        let points = match &e.volume {
            None => vec![pos2(a, y(e.gain_db)), pos2(b, y(e.gain_db))],
            // Every other pixel, and at each point: the line goes through them.
            Some(v) => {
                let at_keys = v.keys().iter().map(|k| x0 + secs(k.time) as f32 * self.px_per_sec).filter(|x| *x > a && *x < b);
                let mut xs: Vec<f32> = (0..=((b - a) / 2.0) as usize).map(|i| a + 2.0 * i as f32).chain(at_keys).chain([b]).collect();
                xs.sort_by(f32::total_cmp);
                xs.into_iter().map(|x| pos2(x, y(v.value_at(Time::from_seconds(((x - x0) / self.px_per_sec) as f64))))).collect()
            }
        };
        painter.add(egui::Shape::line(points.clone(), Stroke::new(width + 2.0, Color32::from_black_alpha(130))));
        painter.add(egui::Shape::line(points, Stroke::new(width, color)));
        let dragged = match self.drag {
            Drag::EnvKey { track, env: TrackEnv::Clip, index, .. } if track == e.id => Some(index),
            _ => None,
        };
        for (index, k) in e.volume.iter().flat_map(|v| v.keys().iter().enumerate()).filter(|(_, k)| (Time::ZERO..=e.length).contains(&k.time)) {
            let hot = dragged == Some(index) || zone == Some(Zone::EnvKey(TrackEnv::Clip, index));
            let chosen = self.env_sel.contains(&EnvPoint { kind: Kind::Audio, track: e.id, env: TrackEnv::Clip, index });
            let side = if hot || chosen { 9.0 } else { 7.0 };
            let r = Rect::from_center_size(pos2(x0 + secs(k.time) as f32 * self.px_per_sec, y(k.value)), vec2(side, side));
            painter.rect_filled(r, 1.0, if hot { Color32::WHITE } else if chosen { HANDLE } else { COLOR });
            painter.rect_stroke(r, 1.0, Stroke::new(1.0, Color32::BLACK), StrokeKind::Outside);
            if chosen {
                painter.rect_stroke(r.expand(2.0), 2.0, Stroke::new(1.5, HANDLE), StrokeKind::Outside);
            }
        }
    }

    /// `base` with the line taken as `held` now at height `y`, and the volume it has there. `fine`:
    /// it moves four times less than the mouse.
    pub(super) fn volume_dragged(&self, base: &Project, rows: &[Row], held: &Held, y: f32, fine: bool) -> Option<(Project, f32)> {
        let (top, bottom) = env_band(&self.env_row(base, rows, TrackEnv::Clip, held.id)?);
        let down = (y - held.y0) / (bottom - top) * if fine { 0.25 } else { 1.0 };
        let near = self.pull.y / (bottom - top);
        let moved = |v: f32| TrackEnv::Clip.moved(v, down, near);
        let mut project = base.clone();
        let e = edit::audio_event_mut(&mut project, held.id)?;
        let local = Time::from_seconds(held.t0) - e.start;
        // The two points around the place it was taken at; before the first or after the last, that
        // one alone.
        if let Some(v) = e.volume.as_mut().filter(|v| !held.whole && v.keys().len() > 1) {
            let i = v.keys().partition_point(|k| k.time <= local).saturating_sub(1);
            let last = if v.keys()[i].time > local || i + 1 >= v.keys().len() { i } else { i + 1 };
            for j in i..=last {
                let k = v.keys()[j].clone();
                v.move_key(j, k.time, moved(k.value));
            }
            let now = v.value_at(local);
            return Some((project, now));
        }
        let before = e.volume_at(local);
        let now = moved(before);
        // From silence, the others rise as if it had been barely heard.
        let by = now - before.max(if now > before { crate::mixer::FLOOR_DB } else { SILENCE_DB });
        for id in &held.ids {
            if let Some(e) = edit::audio_event_mut(&mut project, *id) {
                e.louder(if *id == held.id { now - before } else { by }, SILENCE_DB..=LOUDEST);
            }
        }
        Some((project, now))
    }
}

/// The volume of a sound clip, in its menu. `true`: done.
pub(super) fn menu(ui: &mut egui::Ui, st: &mut State, id: Id) -> bool {
    let Some(e) = edit::audio_event(&st.doc.project, id) else { return false };
    let local = (st.cursor - e.start).max(Time::ZERO).min(e.length);
    let (now, points) = (e.volume_at(local), e.volume.is_some());
    if !points {
        if ui.button(tr!("Insert volume envelope")).on_hover_text(tr!("Points along the clip, each with its volume: double-click the line to add some, drag them")).clicked() {
            st.doc.edit(TrackEnv::Clip.undo_label(), |p| {
                if let Some(e) = edit::audio_event_mut(p, id) {
                    e.volume_mut();
                }
            });
            return true;
        }
        if now != 0.0 && ui.button(tr!("Volume back to 0 dB")).clicked() {
            st.doc.edit(TrackEnv::Clip.undo_label(), |p| {
                if let Some(e) = edit::audio_event_mut(p, id) {
                    e.set_gain(0.0);
                }
            });
            return true;
        }
        return false;
    }
    if ui.button(tr!("Remove volume envelope")).on_hover_text(tr!("One volume for the whole clip: the one at the cursor")).clicked() {
        st.doc.edit(TrackEnv::Clip.undo_label(), |p| {
            if let Some(e) = edit::audio_event_mut(p, id) {
                e.set_gain(now);
            }
        });
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_engine::Document;

    /// A timeline with the demo project, the rows of its tracks and its first sound clip.
    fn sound() -> (Timeline, Project, Vec<Row>, Id) {
        let p = Document::new(rveg_engine::demo::build()).project;
        let t = Timeline::default();
        let rows = t.rows(&p, 0.0);
        let id = p.audio_tracks[0].events[0].id;
        (t, p, rows, id)
    }

    fn audio(p: &Project, id: Id) -> &AudioEvent {
        edit::audio_event(p, id).unwrap()
    }

    #[test]
    fn the_line_is_where_its_volume_is_and_moves_it() {
        let (t, mut p, rows, id) = sound();
        edit::audio_event_mut(&mut p, id).unwrap().set_gain(-12.0);
        let e = audio(&p, id).clone();
        let row = t.env_row(&p, &rows, TrackEnv::Clip, id).unwrap();
        let (top, bottom) = env_band(&row);
        let x = t.x_of(0.0, secs(e.start) + 0.5 * secs(e.length));
        let at = |v: f32| pos2(x, env_y(TrackEnv::Clip, v, top, bottom));
        assert!(t.on_volume(&row, 0.0, &e, at(-12.0)) && !t.on_volume(&row, 0.0, &e, at(0.0)));
        // Up to 0 dB, where it stops for a moment; to the bottom: silence.
        let held = Held { id, ids: vec![id], t0: t.t_of(0.0, x), y0: at(-12.0).y, whole: false };
        let (after, v) = t.volume_dragged(&p, &rows, &held, at(0.3).y, false).unwrap();
        assert_eq!((v, audio(&after, id).volume_at(e.length), audio(&after, id).volume.is_none()), (0.0, 0.0, true));
        let (after, v) = t.volume_dragged(&p, &rows, &held, bottom + 50.0, false).unwrap();
        assert_eq!((v, audio(&after, id).gain_db), (SILENCE_DB, SILENCE_DB));
    }

    #[test]
    fn a_part_of_the_line_moves_between_two_points() {
        let (t, mut p, rows, id) = sound();
        let (start, length) = (audio(&p, id).start, audio(&p, id).length);
        let points = [0.2, 0.4, 0.6].map(|u| rveg_core::Keyframe::new(length.scale(u), 0.0f32, Curve::Linear));
        edit::audio_event_mut(&mut p, id).unwrap().volume = Some(Envelope::from_keys(points));
        let row = t.env_row(&p, &rows, TrackEnv::Clip, id).unwrap();
        let (top, bottom) = env_band(&row);
        let y = |v: f32| env_y(TrackEnv::Clip, v, top, bottom);
        let drag = |u: f64, whole: bool| {
            let held = Held { id, ids: vec![id], t0: secs(start + length.scale(u)), y0: y(0.0), whole };
            let (after, _) = t.volume_dragged(&p, &rows, &held, y(-6.0), false).unwrap();
            let v = audio(&after, id).volume.clone().unwrap();
            v.keys().iter().map(|k| k.value.round()).collect::<Vec<_>>()
        };
        assert_eq!(drag(0.5, false), [0.0, -6.0, -6.0]);
        assert_eq!(drag(0.1, false), [-6.0, 0.0, 0.0]);
        assert_eq!(drag(0.9, false), [0.0, 0.0, -6.0]);
        assert_eq!(drag(0.5, true), [-6.0, -6.0, -6.0]);
    }

    #[test]
    fn the_selected_clips_follow() {
        let (t, mut p, rows, id) = sound();
        let other = p.audio_tracks.iter().flat_map(|t| &t.events).map(|e| e.id).find(|e| *e != id).unwrap();
        edit::audio_event_mut(&mut p, other).unwrap().set_gain(-6.0);
        let row = t.env_row(&p, &rows, TrackEnv::Clip, id).unwrap();
        let (top, bottom) = env_band(&row);
        let y = |v: f32| env_y(TrackEnv::Clip, v, top, bottom);
        edit::audio_event_mut(&mut p, id).unwrap().set_gain(0.0);
        let held = Held { id, ids: vec![id, other], t0: secs(audio(&p, id).start), y0: y(0.0), whole: false };
        let (after, _) = t.volume_dragged(&p, &rows, &held, y(-6.0), false).unwrap();
        assert!((audio(&after, id).gain_db + 6.0).abs() < 0.11 && (audio(&after, other).gain_db + 12.0).abs() < 0.11);
    }
}
