//! Audio mixer: one strip per audio track and the master bus.
//!
//! Each strip has a volume fader (in dB, at the cursor instant if the volume is animated;
//! double-click: 0 dB), a stereo VU meter with peak hold and a clipping indicator
//! (click to clear it), pan, mute / solo and access to its effects. The levels
//! come from the mix actually played (see `Playback::take_levels`).

use std::time::Instant;

use rveg_core::i18n::n_;
use rveg_core::tr;
use rveg_engine::{Id, Levels};
use eframe::egui::{self, Align2, Color32, CursorIcon, FontId, Rect, Sense, Stroke, StrokeKind, pos2, vec2};

use crate::app::{FxTarget, State};
use crate::dock::Tab;
use crate::inspector::{half_frame, set_at};

/// Silence shown (below it: VU meter off).
pub(crate) const FLOOR_DB: f32 = -60.0;
pub(crate) const TOP_DB: f32 = 12.0;
/// Needle fall, in dB per second.
const DECAY_DB_S: f32 = 24.0;
/// Peak hold duration.
const HOLD_S: f32 = 1.5;

/// Scale shared by the fader and the VU meter: (dB, position 0 bottom .. 1 top). Finer
/// around 0 dB, as on a console.
const SCALE: [(f32, f32); 9] = [(-60.0, 0.0), (-40.0, 0.15), (-30.0, 0.26), (-20.0, 0.40), (-12.0, 0.54), (-6.0, 0.66), (0.0, 0.78), (6.0, 0.9), (12.0, 1.0)];

/// Pan in short form: "Center", "L 74" (left), "R 30" (right).
pub(crate) fn balance_text(pan: f32) -> String {
    if pan.abs() < 0.005 {
        tr!("Center").to_owned()
    } else if pan < 0.0 {
        tr!("L {value}", value = format!("{:.0}", -pan * 100.0))
    } else {
        tr!("R {value}", value = format!("{:.0}", pan * 100.0))
    }
}

/// Position (0..1) of a level in dB (also used by the timeline's volume envelope).
pub(crate) fn pos_of(db: f32) -> f32 {
    if db <= FLOOR_DB {
        return 0.0;
    }
    for w in SCALE.windows(2) {
        let ((d0, p0), (d1, p1)) = (w[0], w[1]);
        if db <= d1 {
            return p0 + (db - d0) / (d1 - d0) * (p1 - p0);
        }
    }
    1.0
}

/// Level in dB of a position (0..1).
pub(crate) fn db_of(pos: f32) -> f32 {
    let pos = pos.clamp(0.0, 1.0);
    for w in SCALE.windows(2) {
        let ((d0, p0), (d1, p1)) = (w[0], w[1]);
        if pos <= p1 {
            return d0 + (pos - p0) / (p1 - p0) * (d1 - d0);
        }
    }
    TOP_DB
}

fn to_db(peak: f32) -> f32 {
    if peak <= 1e-6 { -120.0 } else { 20.0 * peak.log10() }
}

fn db_text(db: f32) -> String {
    if db <= FLOOR_DB - 0.05 { "−∞".into() } else { format!("{db:+.1}").replace('-', "−") }
}

/// Needle of a channel: displayed level, held peak.
#[derive(Clone, Copy)]
struct Needle {
    level: f32,
    hold: f32,
    held_at: Instant,
}

struct Meter {
    key: Option<Id>,
    needles: [Needle; 2],
    clip: bool,
}

impl Meter {
    fn new(key: Option<Id>) -> Meter {
        let n = Needle { level: -120.0, hold: -120.0, held_at: Instant::now() };
        Meter { key, needles: [n; 2], clip: false }
    }

    fn feed(&mut self, peak: [f32; 2], dt: f32, now: Instant) {
        for (n, p) in self.needles.iter_mut().zip(peak) {
            let db = to_db(p);
            n.level = if db >= n.level { db } else { (n.level - DECAY_DB_S * dt).max(db) };
            if db >= n.hold || now.duration_since(n.held_at).as_secs_f32() > HOLD_S {
                n.hold = db.max(n.level);
                n.held_at = now;
            }
            // Beyond 0 dBFS, the output clips (it is clipped at the sound card).
            self.clip |= p > 1.0;
        }
    }

    fn active(&self) -> bool {
        self.needles.iter().any(|n| n.level > FLOOR_DB - 10.0 || n.hold > FLOOR_DB - 10.0)
    }

    fn hold_db(&self) -> f32 {
        self.needles[0].hold.max(self.needles[1].hold)
    }
}

pub struct Mixer {
    meters: Vec<Meter>,
    last: Instant,
}

impl Default for Mixer {
    fn default() -> Self {
        Mixer { meters: vec![Meter::new(None)], last: Instant::now() }
    }
}

/// What a strip changes.
#[derive(Clone, Copy, PartialEq)]
enum Strip {
    Track(usize, Id),
    Master,
}

impl Mixer {
    /// New peaks (every frame, even with the mixer hidden); `true` if a VU meter is still moving.
    pub fn update(&mut self, levels: &Levels) -> bool {
        let now = Instant::now();
        let dt = now.duration_since(self.last).as_secs_f32().min(0.25);
        self.last = now;
        for m in &mut self.meters {
            let peak = match m.key {
                None => levels.master,
                Some(id) => levels.track(id),
            };
            m.feed(peak, dt, now);
        }
        for (id, peak) in &levels.tracks {
            if !self.meters.iter().any(|m| m.key == Some(*id)) {
                let mut m = Meter::new(Some(*id));
                m.feed(*peak, dt, now);
                self.meters.push(m);
            }
        }
        self.meters.iter().any(Meter::active)
    }

    fn meter(&mut self, key: Option<Id>) -> &mut Meter {
        if let Some(i) = self.meters.iter().position(|m| m.key == key) {
            &mut self.meters[i]
        } else {
            self.meters.push(Meter::new(key));
            self.meters.last_mut().expect("just added")
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, st: &mut State) {
        let area = ui.available_rect_before_wrap();
        ui.allocate_rect(area, Sense::hover());
        if area.height() < 120.0 || area.width() < 90.0 {
            ui.painter().text(area.center(), Align2::CENTER_CENTER, tr!("Enlarge the panel"), FontId::proportional(12.0), Color32::GRAY);
            return;
        }
        let master_w = 104.0;
        let master = Rect::from_min_max(pos2(area.right() - master_w, area.top()), area.max);
        let tracks = Rect::from_min_max(area.min, pos2(master.left() - 6.0, area.bottom()));
        // Track strips: horizontal scrolling if there are many.
        let strip_w = 84.0;
        let n = st.doc.project.audio_tracks.len();
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(tracks).id_salt("rveg_mixer_pistes"));
        egui::ScrollArea::horizontal().id_salt("rveg_mixer_scroll").auto_shrink(false).show(&mut child, |ui| {
            let h = ui.available_height();
            let (row, _) = ui.allocate_exact_size(vec2((strip_w + 4.0) * n as f32, h), Sense::hover());
            for i in 0..n {
                let id = st.doc.project.audio_tracks[i].id;
                let r = Rect::from_min_size(pos2(row.left() + i as f32 * (strip_w + 4.0), row.top()), vec2(strip_w, h));
                self.strip(ui, st, r, Strip::Track(i, id));
            }
            if n == 0 {
                ui.painter().text(tracks.center(), Align2::CENTER_CENTER, tr!("No audio tracks"), FontId::proportional(12.0), Color32::GRAY);
            }
        });
        ui.painter().vline(master.left() - 3.0, area.y_range(), Stroke::new(1.0, Color32::from_rgb(60, 64, 76)));
        self.strip(ui, st, master, Strip::Master);
    }

    fn strip(&mut self, ui: &mut egui::Ui, st: &mut State, r: Rect, which: Strip) {
        let painter = ui.painter().with_clip_rect(r.intersect(ui.clip_rect()));
        let salt = match which {
            Strip::Track(_, id) => ("piste", id.0),
            Strip::Master => ("maitre", 0),
        };
        let uid = egui::Id::unique(("rveg_mixer", salt));
        let selected = matches!(which, Strip::Track(i, _) if st.selected_track == Some((rveg_engine::edit::Kind::Audio, i)));
        painter.rect_filled(r, 4.0, if selected { Color32::from_rgb(46, 52, 68) } else { Color32::from_rgb(40, 42, 50) });
        painter.rect_stroke(r, 4.0, Stroke::new(1.0, if selected { Color32::from_rgb(90, 120, 200) } else { Color32::from_rgb(54, 58, 68) }), StrokeKind::Inside);

        let cursor = st.cursor;
        let rate = st.doc.project.settings.frame_rate;
        let p = &st.doc.project;
        let (name, accent, volume, pan, muted, solo, fx) = match which {
            Strip::Track(i, _) => {
                let t = &p.audio_tracks[i];
                (format!("{}  {}", i + 1, t.name), Color32::from_rgb(80, 190, 150), t.volume_db.value_at(cursor), Some(t.pan.value_at(cursor)), t.muted, t.solo, !t.fx.is_empty())
            }
            Strip::Master => (tr!("Master").to_owned(), Color32::from_rgb(230, 170, 70), p.master_volume_db.value_at(cursor), None, false, false, !p.master_fx.is_empty()),
        };

        // ---- Header: name (click: selects the track) ----
        let head = Rect::from_min_size(r.min, vec2(r.width(), 20.0));
        painter.rect_filled(Rect::from_min_size(r.min, vec2(r.width(), 3.0)), egui::CornerRadius { nw: 4, ne: 4, sw: 0, se: 0 }, accent);
        painter.with_clip_rect(head.shrink(3.0).intersect(painter.clip_rect())).text(head.center() + vec2(0.0, 2.0), Align2::CENTER_CENTER, &name, FontId::proportional(12.0), Color32::WHITE);
        if let Strip::Track(i, _) = which {
            let resp = ui.interact(head, uid.with("nom"), Sense::click()).on_hover_text(&name);
            if resp.clicked() {
                st.selected_track = Some((rveg_engine::edit::Kind::Audio, i));
                st.selection.clear();
                st.selected_media = None;
            }
        }

        // ---- Buttons: FX, M, S ----
        let mut y = head.bottom() + 3.0;
        let bw = 22.0;
        let buttons: &[(&str, bool, Color32)] = match which {
            Strip::Track(..) => &[("FX", fx, Color32::from_rgb(70, 140, 90)), ("M", muted, Color32::from_rgb(200, 70, 60)), ("S", solo, Color32::from_rgb(230, 190, 40))],
            Strip::Master => &[("FX", fx, Color32::from_rgb(70, 140, 90))],
        };
        let total = buttons.len() as f32 * bw + (buttons.len() as f32 - 1.0) * 3.0;
        let mut x = r.center().x - total / 2.0;
        for &(label, on, color) in buttons {
            let b = Rect::from_min_size(pos2(x, y), vec2(bw, 17.0));
            let tip = match label {
                "FX" => tr!("FX (opens the Effects panel)"),
                "M" => tr!("Mute"),
                _ => tr!("Solo: only soloed audio tracks play"),
            };
            let resp = ui.interact(b, uid.with(label), Sense::click()).on_hover_text(tip);
            let bg = if on { color } else if resp.hovered() { Color32::from_rgb(72, 77, 92) } else { Color32::from_rgb(58, 62, 74) };
            painter.rect_filled(b, 3.0, bg);
            painter.text(b.center(), Align2::CENTER_CENTER, label, FontId::proportional(11.0), if on && label == "S" { Color32::BLACK } else { Color32::WHITE });
            if resp.clicked() {
                match (label, which) {
                    ("FX", Strip::Track(_, id)) => {
                        st.fx_target = Some(FxTarget::AudioTrack(id));
                        st.show_tab(Tab::Fx);
                    }
                    ("FX", Strip::Master) => {
                        st.fx_target = Some(FxTarget::Master);
                        st.show_tab(Tab::Fx);
                    }
                    ("M", Strip::Track(i, _)) => {
                        st.doc.edit(n_("Mute track"), |p| p.audio_tracks[i].muted ^= true);
                    }
                    ("S", Strip::Track(i, _)) => {
                        st.doc.edit(n_("Solo"), |p| p.audio_tracks[i].solo ^= true);
                    }
                    _ => {}
                }
            }
            x += bw + 3.0;
        }
        y += 21.0;

        // ---- Pan ----
        if let (Some(pan), Strip::Track(i, _)) = (pan, which) {
            let bar = Rect::from_min_size(pos2(r.left() + 8.0, y + 2.0), vec2(r.width() - 16.0, 10.0));
            let resp = ui.interact(bar.expand2(vec2(0.0, 3.0)), uid.with("pan"), Sense::click_and_drag()).on_hover_cursor(CursorIcon::ResizeHorizontal);
            let label = balance_text(pan);
            let resp = resp.on_hover_text(tr!("Pan: {pan} (double-click: center)\nThe side you leave folds into the other one, at the same perceived loudness", pan = label));
            painter.rect_filled(bar, 3.0, Color32::from_rgb(26, 28, 34));
            let cx = bar.center().x + pan * bar.width() / 2.0;
            painter.rect_filled(Rect::from_x_y_ranges(cx.min(bar.center().x)..=cx.max(bar.center().x), bar.y_range()), 2.0, Color32::from_rgb(90, 130, 210));
            painter.vline(bar.center().x, bar.y_range(), Stroke::new(1.0, Color32::from_gray(120)));
            painter.vline(cx, bar.expand(2.0).y_range(), Stroke::new(2.0, Color32::WHITE));
            let mut new_pan = None;
            if resp.double_clicked() {
                new_pan = Some(0.0);
            } else if resp.dragged() {
                // Fine adjustment: Ctrl (as in Vegas) or Shift.
                let fine = if ui.input(|i| i.modifiers.ctrl || i.modifiers.shift) { 0.2 } else { 1.0 };
                new_pan = Some((pan + resp.drag_delta().x / (bar.width() / 2.0) * fine).clamp(-1.0, 1.0));
            }
            if let Some(v) = new_pan {
                set_at(&mut st.doc.project.audio_tracks[i].pan, cursor, half_frame(rate), v);
                st.live(n_("Pan"));
            }
            painter.text(pos2(r.center().x, bar.bottom() + 7.0), Align2::CENTER_CENTER, label, FontId::proportional(10.0), Color32::from_gray(170));
            y += 26.0;
        }

        // ---- Fader, scale, VU meter ----
        let bottom_h = 34.0;
        let zone = Rect::from_min_max(pos2(r.left() + 6.0, y + 6.0), pos2(r.right() - 6.0, r.bottom() - bottom_h));
        if zone.height() < 30.0 {
            return;
        }
        let y_of = |db: f32| zone.bottom() - pos_of(db) * zone.height();
        let fader_x = zone.left() + 11.0;
        let meter_w = 7.0;
        let meter_left = zone.right() - 2.0 * meter_w - 2.0;
        let scale_x = meter_left - 3.0;
        // Scale.
        for (db, _) in SCALE {
            let yy = y_of(db);
            let strong = db == 0.0;
            painter.hline((fader_x + 8.0)..=(meter_left - 1.0), yy, Stroke::new(1.0, if strong { Color32::from_gray(110) } else { Color32::from_gray(62) }));
            let txt = if db == FLOOR_DB {
                "−∞".to_owned()
            } else if db > 0.0 {
                format!("+{}", db as i32)
            } else if db < 0.0 {
                format!("−{}", -db as i32)
            } else {
                "0".to_owned()
            };
            painter.text(pos2(scale_x, yy), Align2::RIGHT_CENTER, txt, FontId::proportional(9.0), if strong { Color32::from_gray(210) } else { Color32::from_gray(140) });
        }
        // Stereo VU meter.
        let key = match which {
            Strip::Track(_, id) => Some(id),
            Strip::Master => None,
        };
        let meter = self.meter(key);
        for (c, n) in meter.needles.iter().enumerate() {
            let bar = Rect::from_min_max(pos2(meter_left + c as f32 * (meter_w + 2.0), zone.top()), pos2(meter_left + c as f32 * (meter_w + 2.0) + meter_w, zone.bottom()));
            painter.rect_filled(bar, 1.0, Color32::from_rgb(20, 21, 26));
            let level = n.level.min(TOP_DB);
            if level > FLOOR_DB {
                // Green, then yellow above −12 dB, red above 0 dB.
                for (from, to, color) in [(FLOOR_DB, -12.0, Color32::from_rgb(70, 200, 110)), (-12.0, 0.0, Color32::from_rgb(230, 200, 60)), (0.0, TOP_DB, Color32::from_rgb(235, 70, 60))] {
                    if level > from {
                        let seg = Rect::from_x_y_ranges(bar.x_range(), y_of(level.min(to))..=y_of(from));
                        painter.rect_filled(seg, 0.0, color);
                    }
                }
            }
            if n.hold > FLOOR_DB {
                let color = if n.hold > 0.0 { Color32::from_rgb(255, 90, 80) } else { Color32::from_gray(235) };
                painter.hline(bar.x_range(), y_of(n.hold.min(TOP_DB)), Stroke::new(2.0, color));
            }
        }
        // Clipping indicator (click: clears it).
        let clip_r = Rect::from_min_size(pos2(meter_left, zone.top() - 8.0), vec2(2.0 * meter_w + 2.0, 5.0));
        let clip_resp = ui.interact(clip_r.expand(2.0), uid.with("clip"), Sense::click()).on_hover_text(tr!("Clipping (above 0 dB): click to clear"));
        painter.rect_filled(clip_r, 1.0, if meter.clip { Color32::from_rgb(240, 50, 40) } else { Color32::from_rgb(60, 30, 30) });
        if clip_resp.clicked() {
            meter.clip = false;
        }
        let hold = meter.hold_db();
        // Fader.
        let track = Rect::from_center_size(pos2(fader_x, zone.center().y), vec2(4.0, zone.height()));
        painter.rect_filled(track, 2.0, Color32::from_rgb(20, 21, 26));
        let cap = Rect::from_center_size(pos2(fader_x, y_of(volume)), vec2(20.0, 11.0));
        let fresp = ui.interact(Rect::from_x_y_ranges((fader_x - 11.0)..=(fader_x + 11.0), (zone.top() - 6.0)..=(zone.bottom() + 6.0)), uid.with("fader"), Sense::click_and_drag()).on_hover_cursor(CursorIcon::ResizeVertical);
        let hot = fresp.hovered() || fresp.dragged();
        painter.rect_filled(cap, 2.0, if hot { Color32::from_rgb(235, 238, 245) } else { Color32::from_rgb(200, 204, 214) });
        painter.hline(cap.shrink2(vec2(3.0, 0.0)).x_range(), cap.center().y, Stroke::new(1.5, Color32::from_rgb(30, 32, 40)));
        let what = if which == Strip::Master { tr!("Master volume") } else { tr!("Track volume") };
        let fresp = fresp.on_hover_text(tr!("{what}: {value} dB (double-click: 0 dB; Ctrl: fine adjustment)", what = what, value = db_text(volume)));
        let mut new_volume = None;
        if fresp.double_clicked() {
            new_volume = Some(0.0);
        } else if fresp.dragged() {
            // Fine adjustment: Ctrl (as in Vegas) or Shift.
                let fine = if ui.input(|i| i.modifiers.ctrl || i.modifiers.shift) { 0.2 } else { 1.0 };
            new_volume = Some(db_of(pos_of(volume) - fresp.drag_delta().y / zone.height() * fine).clamp(FLOOR_DB, TOP_DB));
        }
        if let Some(v) = new_volume {
            let tolerance = half_frame(rate);
            match which {
                Strip::Track(i, _) => {
                    set_at(&mut st.doc.project.audio_tracks[i].volume_db, cursor, tolerance, v);
                    st.live(n_("Volume"));
                }
                Strip::Master => {
                    set_at(&mut st.doc.project.master_volume_db, cursor, tolerance, v);
                    st.live(n_("Master volume"));
                }
            }
        }

        // ---- Values: volume (left) and peak (right) ----
        let ty = r.bottom() - bottom_h / 2.0 + 2.0;
        let vol_box = Rect::from_center_size(pos2(r.left() + r.width() * 0.27, ty), vec2(r.width() * 0.46 - 4.0, 18.0));
        let peak_box = Rect::from_center_size(pos2(r.left() + r.width() * 0.73, ty), vec2(r.width() * 0.46 - 4.0, 18.0));
        for (b, text, color) in [(vol_box, db_text(volume), Color32::from_rgb(210, 214, 225)), (peak_box, db_text(hold.max(FLOOR_DB - 1.0)), if hold > 0.0 { Color32::from_rgb(255, 100, 90) } else { Color32::from_rgb(120, 220, 140) })] {
            painter.rect_filled(b, 3.0, Color32::from_rgb(22, 23, 28));
            painter.text(b.center(), Align2::CENTER_CENTER, text, FontId::monospace(10.5), color);
        }
        ui.interact(vol_box, uid.with("vol_txt"), Sense::hover()).on_hover_text(tr!("Volume (dB)"));
        ui.interact(peak_box, uid.with("pk_txt"), Sense::hover()).on_hover_text(tr!("Recent peak (dB)"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fader_scale_is_monotonic_and_invertible() {
        let mut last = -1.0;
        for db in (-60..=12).map(|d| d as f32) {
            let p = pos_of(db);
            assert!(p > last || db == -60.0, "increasing at {db} dB");
            assert!((db_of(p) - db).abs() < 1e-3, "round trip at {db} dB");
            last = p;
        }
        assert_eq!(pos_of(-200.0), 0.0);
        assert_eq!(pos_of(40.0), 1.0);
        assert!((pos_of(0.0) - 0.78).abs() < 1e-6);
    }

    #[test]
    fn meter_falls_holds_and_clips() {
        let mut m = Meter::new(None);
        let t0 = Instant::now();
        m.feed([0.5, 1.2], 0.016, t0);
        assert!((m.needles[0].level - to_db(0.5)).abs() < 1e-4);
        assert!(m.clip, "above 1.0: clipping");
        // Silence: the needle falls at 24 dB/s, the peak stays.
        m.feed([0.0, 0.0], 0.5, t0);
        assert!((m.needles[0].level - (to_db(0.5) - 12.0)).abs() < 1e-3);
        assert!((m.needles[0].hold - to_db(0.5)).abs() < 1e-4);
        assert!(m.hold_db() > 1.0);
    }
}
