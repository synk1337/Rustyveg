//! Ready-made looks, in the Color panel: one thumbnail per look, computed on the image
//! at the cursor (without the look already applied), a click to apply it, then its intensity. The look is
//! a layer of the stack: it is adjusted and animated like the others. The looks themselves are in
//! `rveg_video::looks`.

use std::sync::mpsc::{Receiver, TryRecvError, channel};

use eframe::egui::{self, Color32, CornerRadius, FontId, RichText, Sense, Stroke, StrokeKind, TextureHandle, pos2, vec2};
use rveg_core::i18n::{n_, tr, trc};
use rveg_core::{FrameRate, Time, tr};
use rveg_engine::{Quality, edit, event_graded, render_at};
use rveg_video::color::{ColorSpace, Grade, GradeOp, Hdr};
use rveg_video::looks::{self, LOOKS, Look};
use rveg_video::Frame;

use crate::app::{FxTarget, State};
use crate::color_ui::slot;
use crate::inspector::{half_frame, set_at};

const THUMB_W: f32 = 112.0;
const ACCENT: Color32 = Color32::from_rgb(255, 190, 110);

/// What the thumbnails show: the target, the instant and the project version.
type Key = (FxTarget, Time, u64);

pub struct LookBrowser {
    /// Displayed thumbnails (the first: without a look) and what they show.
    textures: Vec<TextureHandle>,
    shown: Option<Key>,
    /// Computation in progress.
    job: Option<(Key, Receiver<Vec<egui::ColorImage>>)>,
    /// Open the section on the next frame.
    pub open: bool,
}

impl LookBrowser {
    pub fn new() -> LookBrowser {
        LookBrowser { textures: Vec::new(), shown: None, job: None, open: false }
    }

    /// "Looks" section of the Color panel, for the grade `g` of `target` (at local instant
    /// `t`). Returns the label of a change to `g`.
    pub fn show(&mut self, ui: &mut egui::Ui, st: &mut State, target: FxTarget, g: &mut Grade, t: Time, rate: FrameRate) -> Option<&'static str> {
        let current = looks::current(g);
        let title = match current {
            Some(l) => RichText::new(tr!("Looks  ·  {name}", name = tr(l.name))).color(ACCENT),
            None if g.layers.iter().any(looks::is_look) => RichText::new(tr!("Looks  ·  custom")).color(ACCENT),
            None => RichText::new(tr!("Looks")),
        };
        let mut changed = None;
        let open = std::mem::take(&mut self.open).then_some(true);
        egui::CollapsingHeader::new(title).id_salt("couleur_looks").default_open(false).open(open).show(ui, |ui| {
            self.refresh(ui.ctx(), st, target, g);
            ui.label(RichText::new(tr!("Click a look to place it under the other layers; Ctrl+Z undoes it.")).color(Color32::GRAY).size(11.0));
            ui.add_space(2.0);
            if let Some(action) = self.grid(ui, current) {
                match action {
                    None => {
                        if looks::remove(g) {
                            changed = Some(n_("Remove look"));
                            st.status = tr!("Look removed.").into();
                        }
                    }
                    Some(look) => {
                        looks::apply(g, look);
                        changed = Some(n_("Apply look"));
                        st.status = tr!("Look “{name}”: adjust its intensity here, or its layers in the stack.", name = tr(look.name));
                    }
                }
                st.color_layer = st.color_layer.min(g.layers.len());
                st.color_window = None;
            }
            if let Some(v) = looks::intensity(g, t) {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(tr!("Intensity"));
                    let mut v = v;
                    let r = ui.add(egui::Slider::new(&mut v, 0.0..=1.0).custom_formatter(|v, _| tr!("{value}%", value = format!("{:.0}", v * 100.0))).custom_parser(|s| s.trim().trim_end_matches('%').trim().replace(',', ".").parse::<f64>().ok().map(|v| v / 100.0)));
                    if r.changed() {
                        for l in g.layers.iter_mut().filter(|l| looks::is_look(l)) {
                            set_at(&mut l.opacity, t, half_frame(rate), v);
                        }
                        changed = Some(n_("Look intensity"));
                    }
                    if ui.button(tr!("Remove")).on_hover_text(tr!("Remove the look (its layers)")).clicked() && looks::remove(g) {
                        st.color_layer = st.color_layer.min(g.layers.len());
                        st.color_window = None;
                        changed = Some(n_("Remove look"));
                    }
                });
            }
        });
        changed
    }

    /// Thumbnail grid; `Some(None)`: "None", `Some(Some(look))`: a chosen look.
    fn grid(&self, ui: &mut egui::Ui, current: Option<&'static Look>) -> Option<Option<&'static Look>> {
        let mut picked = None;
        let aspect = self.textures.first().map_or(9.0 / 16.0, |t| t.resolution_vec2().y / t.resolution_vec2().x.max(1.0)).clamp(0.3, 1.5);
        let thumb = vec2(THUMB_W, (THUMB_W * aspect).round());
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        ui.horizontal_wrapped(|ui| {
            let entries = std::iter::once(None).chain(LOOKS.iter().map(Some));
            for (i, look) in entries.enumerate() {
                let (rect, resp) = ui.allocate_exact_size(thumb + vec2(0.0, 17.0), Sense::click());
                let image = egui::Rect::from_min_size(rect.min, thumb);
                let p = ui.painter();
                match self.textures.get(i) {
                    Some(tex) => {
                        p.image(tex.id(), image, egui::Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                    }
                    None => {
                        p.rect_filled(image, 3.0, Color32::from_rgb(30, 32, 38));
                    }
                }
                let selected = match look {
                    None => current.is_none(),
                    Some(l) => current == Some(l),
                };
                let stroke = if selected {
                    Stroke::new(2.0, ACCENT)
                } else if resp.hovered() {
                    Stroke::new(1.5, Color32::from_rgb(150, 170, 220))
                } else {
                    Stroke::new(1.0, Color32::from_rgb(55, 58, 68))
                };
                p.rect_stroke(image, CornerRadius::same(3), stroke, StrokeKind::Outside);
                let name = look.map_or(trc("look", "None"), |l| tr(l.name));
                let color = if selected { ACCENT } else { Color32::from_rgb(200, 204, 214) };
                p.text(pos2(image.center().x, image.bottom() + 9.0), egui::Align2::CENTER_CENTER, name, FontId::proportional(11.5), color);
                let resp = resp.on_hover_text(look.map_or(tr!("No look"), |l| tr(l.hint))).on_hover_cursor(egui::CursorIcon::PointingHand);
                if resp.clicked() && !selected {
                    picked = Some(look);
                }
            }
        });
        if self.textures.is_empty() {
            ui.label(RichText::new(tr!("Computing thumbnails…")).color(Color32::GRAY).size(11.0));
        }
        picked
    }

    /// Starts the thumbnail computation if the image changed, and collects the ones that are ready.
    fn refresh(&mut self, ctx: &egui::Context, st: &State, target: FxTarget, g: &Grade) {
        if let Some((key, rx)) = &self.job {
            match rx.try_recv() {
                Ok(images) => {
                    self.textures = images.into_iter().enumerate().map(|(i, img)| ctx.load_texture(format!("look-{i}"), img, egui::TextureOptions::LINEAR)).collect();
                    self.shown = Some(*key);
                    self.job = None;
                }
                Err(TryRecvError::Empty) => ctx.request_repaint_after(std::time::Duration::from_millis(50)),
                Err(TryRecvError::Disconnected) => self.job = None,
            }
        }
        let key = (target, st.cursor, st.doc.revision());
        let busy = self.job.is_some();
        // Not during a gesture (wheel, slider…): we wait until it is finished.
        let gesture = ctx.input(|i| i.pointer.any_down()) && !self.textures.is_empty();
        if self.shown == Some(key) || busy || gesture {
            return;
        }
        let Some(base) = Base::new(st, target, g) else { return };
        let (tx, rx) = channel();
        let rt = st.rt.clone();
        let at = st.cursor;
        let hdr = st.doc.project.settings.hdr;
        std::thread::Builder::new()
            .name("look thumbnails".into())
            .spawn(move || {
                let frame = match base {
                    Base::Event(e) => event_graded(&rt, &e, at, (THUMB_W * 2.0) as u32, hdr.as_ref()),
                    Base::Project(p) => {
                        let scale = THUMB_W * 2.0 / p.settings.width.max(1) as f32;
                        render_at(&p, &rt, at, Quality::preview(scale))
                    }
                };
                let _ = tx.send(thumbnails(&frame, hdr.as_ref()));
            })
            .ok();
        self.job = Some((key, rx));
        ctx.request_repaint_after(std::time::Duration::from_millis(50));
    }
}

/// Where the thumbnails start from: the clip's image (graded, without its look), or the project's
/// (the track's or the output's grade without its look).
enum Base {
    Event(Box<rveg_engine::VideoEvent>),
    Project(Box<rveg_engine::Project>),
}

impl Base {
    fn new(st: &State, target: FxTarget, g: &Grade) -> Option<Base> {
        let mut without = g.clone();
        looks::remove(&mut without);
        match target {
            FxTarget::Event(id) => {
                let mut e = edit::video_event(&st.doc.project, id)?.clone();
                e.grade = Some(without);
                Some(Base::Event(Box::new(e)))
            }
            _ => {
                let mut p = st.doc.project.clone();
                *slot(&mut p, target)? = Some(without);
                Some(Base::Project(Box::new(p)))
            }
        }
    }
}

/// The image without a look, then the image of each look.
fn thumbnails(base: &Frame, hdr: Option<&Hdr>) -> Vec<egui::ColorImage> {
    let image = |f: &Frame| crate::preview::display_image(f, hdr);
    let mut out = vec![image(base)];
    for look in &LOOKS {
        let g = Grade { layers: look.layers(), ..Grade::default() };
        let mut f = base.clone();
        GradeOp::new(&g, Time::ZERO, ColorSpace::Rec709, None).apply(&mut f);
        out.push(image(&f));
    }
    out
}
