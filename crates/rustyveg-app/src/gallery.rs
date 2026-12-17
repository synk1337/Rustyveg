//! Galerie d'images de référence (panneau « Galerie », Ctrl+Alt+G pour y capturer l'aperçu).
//!
//! Une image vient de l'aperçu (avec l'étalonnage du clip d'où elle vient) ou d'un fichier (une
//! photo, l'image d'un film qu'on aime). On s'en sert pour :
//! - comparer : elle prend la place de l'« avant » du rideau dans l'aperçu ;
//! - égaliser des clips sur elle (`rveg_video::matching`) ;
//! - reprendre son étalonnage sur d'autres clips.
//!
//! Les images sont gardées entre les projets dans `%APPDATA%\Rustyveg\galerie` : pour chacune, un
//! `.json` (nom, origine, étalonnage) et un `.rgb` (pixels 8 bits, 960 pixels de côté au plus).
//! Les captures, les imports et les égalisations se font hors de l'interface, sur un fil à part.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Color32, RichText, Sense, vec2};
use rveg_core::Time;
use rveg_engine::{Id, Project, Quality, Runtime, VideoEvent, edit};
use rveg_video::color::Grade;
use rveg_video::matching::{ColorStats, Matched, SAMPLE, reduce};
use rveg_video::{Frame, Rgba};

use crate::app::{FxTarget, State};
use crate::color_ui;
use crate::inspector::{half_frame, set_at};
use crate::timeline::snap_to_frame;

/// Plus grand côté d'une image gardée.
const STILL_SIDE: u32 = 960;
/// Largeur d'une vignette dans le panneau.
const THUMB_W: f32 = 128.0;
const ACCENT: Color32 = Color32::from_rgb(110, 150, 240);
const COMPARED: Color32 = Color32::from_rgb(255, 170, 80);

/// Ce qu'un autre panneau demande à la galerie (traité à l'image suivante).
#[derive(Clone, Debug, PartialEq)]
pub enum GalleryRequest {
    /// Ajouter l'image de l'aperçu au curseur.
    Capture,
    /// Égaliser des clips sur un autre (« Égaliser la sélection sur ce plan »).
    MatchToEvent { reference: Id, targets: Vec<Id> },
}

/// Image de la galerie comparée dans l'aperçu (à gauche du rideau).
#[derive(Clone)]
pub struct CompareRef {
    pub id: String,
    pub texture: egui::TextureHandle,
    pub size: [usize; 2],
}

/// Une image de la galerie.
pub struct Still {
    id: String,
    label: String,
    origin: String,
    grade: Option<Grade>,
    size: [usize; 2],
    rgb: Vec<u8>,
    stats: Option<ColorStats>,
    texture: Option<egui::TextureHandle>,
}

impl Still {
    /// `hdr` : sortie HDR du projet, dont l'image est gardée comme l'aperçu la montre.
    fn from_frame(frame: &Frame, label: String, origin: String, grade: Option<Grade>, hdr: Option<&rveg_video::color::Hdr>) -> Still {
        let small = reduce(frame, STILL_SIDE);
        let size = [small.width() as usize, small.height() as usize];
        let rgb = crate::preview::display_rgb(&small, hdr);
        let mut s = Still { id: new_id(), label, origin, grade, size, rgb, stats: None, texture: None };
        s.stats = ColorStats::of(&s.frame());
        s
    }

    /// L'image (opaque), pour la mesurer.
    fn frame(&self) -> Frame {
        let w = self.size[0];
        Frame::from_fn(self.size[0] as u32, self.size[1] as u32, |x, y| {
            let i = (y as usize * w + x as usize) * 3;
            Rgba::from_straight([0, 1, 2].map(|k| self.rgb[i + k] as f32 / 255.0), 1.0)
        })
    }

    fn texture(&mut self, ctx: &egui::Context) -> egui::TextureHandle {
        self.texture
            .get_or_insert_with(|| ctx.load_texture(format!("galerie-{}", self.id), egui::ColorImage::from_rgb(self.size, &self.rgb), egui::TextureOptions::LINEAR))
            .clone()
    }

    fn save(&self, dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let meta = serde_json::json!({
            "version": 1,
            "label": self.label,
            "origin": self.origin,
            "width": self.size[0],
            "height": self.size[1],
            "grade": self.grade,
        });
        std::fs::write(dir.join(format!("{}.rgb", self.id)), &self.rgb).map_err(|e| e.to_string())?;
        std::fs::write(dir.join(format!("{}.json", self.id)), serde_json::to_string_pretty(&meta).map_err(|e| e.to_string())?).map_err(|e| e.to_string())
    }

    fn load(json: &Path) -> Option<Still> {
        let meta: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(json).ok()?).ok()?;
        let text = |k: &str| meta[k].as_str().unwrap_or_default().to_owned();
        let (width, height) = (meta["width"].as_u64()? as usize, meta["height"].as_u64()? as usize);
        // Un étalonnage illisible (fichier d'une version future…) n'empêche pas de garder l'image.
        let grade = serde_json::from_value::<Option<Grade>>(meta["grade"].clone()).ok().flatten();
        let id = json.file_stem()?.to_string_lossy().into_owned();
        let rgb = std::fs::read(json.with_extension("rgb")).ok()?;
        if width == 0 || height == 0 || rgb.len() != width * height * 3 {
            return None;
        }
        let mut s = Still { id, label: text("label"), origin: text("origin"), grade, size: [width, height], rgb, stats: None, texture: None };
        s.stats = ColorStats::of(&s.frame());
        Some(s)
    }
}

/// Identifiant d'une nouvelle image : l'heure en millisecondes (les plus récentes d'abord).
fn new_id() -> String {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    format!("{ms:015}-{}", COUNT.fetch_add(1, Ordering::Relaxed))
}

fn gallery_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("Rustyveg").join("galerie")
}

/// Résultat d'un travail fait hors de l'interface.
enum Done {
    Loaded(Vec<Still>),
    Added(Result<Box<Still>, String>),
    Matched { label: String, results: Vec<(Id, Time, Matched)>, failed: usize },
}

/// Action automatique des captures d'écran de test (`RUSTYVEG_SETUP`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Auto {
    /// Comparer avec la première image arrivée.
    Compare,
    /// Égaliser le clip du panneau Couleur sur la première image arrivée.
    Match,
}

pub struct Gallery {
    stills: Vec<Still>,
    selected: Option<String>,
    /// Dossier où les images sont gardées (aucun pendant les captures de test).
    dir: Option<PathBuf>,
    done: Arc<Mutex<Vec<Done>>>,
    busy: Arc<AtomicUsize>,
    pub auto: Vec<Auto>,
}

impl Gallery {
    /// `persist` : retrouver et garder les images dans le dossier de l'utilisateur.
    pub fn new(ctx: &egui::Context, persist: bool) -> Gallery {
        let mut g = Gallery { stills: Vec::new(), selected: None, dir: persist.then(gallery_dir), done: Arc::default(), busy: Arc::default(), auto: Vec::new() };
        if let Some(dir) = g.dir.clone() {
            g.spawn(ctx, move || {
                let mut stills: Vec<Still> = std::fs::read_dir(&dir)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.extension().is_some_and(|x| x == "json"))
                    .filter_map(|p| Still::load(&p))
                    .collect();
                stills.sort_by(|a, b| b.id.cmp(&a.id));
                Done::Loaded(stills)
            });
        }
        g
    }

    /// Lance un travail sur un fil à part ; son résultat est repris par [`Gallery::poll`].
    fn spawn(&mut self, ctx: &egui::Context, job: impl FnOnce() -> Done + Send + 'static) {
        let (done, busy, ctx) = (self.done.clone(), self.busy.clone(), ctx.clone());
        busy.fetch_add(1, Ordering::SeqCst);
        std::thread::spawn(move || {
            let result = job();
            done.lock().expect("galerie").push(result);
            busy.fetch_sub(1, Ordering::SeqCst);
            ctx.request_repaint();
        });
    }

    fn is_busy(&self) -> bool {
        self.busy.load(Ordering::SeqCst) > 0
    }

    /// Traite une demande d'un autre panneau.
    pub fn request(&mut self, r: GalleryRequest, st: &mut State, project: Arc<Project>, rt: Arc<Runtime>, ctx: &egui::Context) {
        match r {
            GalleryRequest::Capture => self.capture(st, project, rt, ctx),
            GalleryRequest::MatchToEvent { reference, targets } => {
                let Some(e) = edit::video_event(&project, reference).cloned() else { return };
                let name = event_name(&project, &e);
                let t = shot_time(&e, st.cursor);
                let shots = shots(&project, &targets, st.cursor);
                let hdr = project.settings.hdr;
                st.status = format!("Égalisation sur « {name} »…");
                self.spawn(ctx, move || {
                    let target = ColorStats::of(&rveg_engine::event_graded(&rt, &e, t, SAMPLE, hdr.as_ref()));
                    let label = format!("Égaliser sur « {name} »");
                    match target {
                        Some(target) => match_all(&rt, shots, &target, label),
                        None => Done::Matched { label, failed: shots.len(), results: Vec::new() },
                    }
                });
            }
        }
    }

    /// Image de l'aperçu au curseur, rendue à part (sans rideau ni masque), avec l'étalonnage de
    /// la cible du panneau Couleur.
    fn capture(&mut self, st: &mut State, project: Arc<Project>, rt: Arc<Runtime>, ctx: &egui::Context) {
        let rate = project.settings.frame_rate;
        let t = snap_to_frame(st.cursor, rate);
        let target = color_ui::color_target(st);
        let grade = target.and_then(|tg| color_ui::grade_of(&project, tg)).cloned();
        let tc = rate.timecode(t);
        let label = match target {
            Some(FxTarget::Event(id)) => edit::video_event(&project, id).map_or(tc.clone(), |e| format!("{} · {tc}", event_name(&project, e))),
            _ => tc,
        };
        let origin = st.doc.title().trim_end_matches(" *").to_owned();
        let side = project.settings.width.max(project.settings.height).max(1) as f32;
        let quality = Quality::preview((STILL_SIDE as f32 / side).min(1.0));
        st.status = "Capture de l'aperçu dans la galerie…".into();
        self.spawn(ctx, move || Done::Added(Ok(Box::new(Still::from_frame(&rveg_engine::render_at(&project, &rt, t, quality), label, origin, grade, project.settings.hdr.as_ref())))));
    }

    /// Ajoute une image prise dans un fichier (sa première image, pour une vidéo).
    pub fn import(&mut self, path: PathBuf, st: &State, ctx: &egui::Context) {
        let rate = st.doc.project.settings.frame_rate;
        self.spawn(ctx, move || {
            let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
            let opened = rveg_media::open(&path, 48_000, 2, rate).and_then(|o| o.video.ok_or_else(|| "pas d'image dans ce fichier".to_owned()));
            Done::Added(opened.map(|v| Box::new(Still::from_frame(&v.frame(0), name, "Image importée".into(), None, None))).map_err(|e| format!("{}: {e}", path.display())))
        });
    }

    /// Reprend les travaux terminés : images ajoutées, égalisations à poser dans le projet.
    pub fn poll(&mut self, st: &mut State, ctx: &egui::Context) {
        let done = std::mem::take(&mut *self.done.lock().expect("galerie"));
        for d in done {
            match d {
                Done::Loaded(mut stills) => {
                    stills.retain(|s| !self.stills.iter().any(|x| x.id == s.id));
                    self.stills.extend(stills);
                    self.stills.sort_by(|a, b| b.id.cmp(&a.id));
                }
                Done::Added(Ok(still)) => {
                    let still = *still;
                    if let Some(dir) = &self.dir {
                        if let Err(e) = still.save(dir) {
                            st.status = format!("Image gardée pour cette séance seulement : {e}");
                        }
                    }
                    st.status = format!("Ajouté à la galerie : {}", still.label);
                    self.selected = Some(still.id.clone());
                    self.stills.insert(0, still);
                    self.run_auto(st, ctx);
                }
                Done::Added(Err(e)) => st.status = format!("Image illisible : {e}"),
                Done::Matched { label, results, failed } => apply_matches(st, &label, &results, failed),
            }
        }
    }

    fn run_auto(&mut self, st: &mut State, ctx: &egui::Context) {
        for a in std::mem::take(&mut self.auto) {
            match a {
                Auto::Compare => {
                    if let Some(id) = self.selected.clone() {
                        self.toggle_compare(st, &id, ctx);
                    }
                }
                Auto::Match => {
                    if let Some(i) = self.selected_index() {
                        self.match_to(i, st, ctx);
                    }
                }
            }
        }
    }

    fn selected_index(&self) -> Option<usize> {
        self.selected.as_ref().and_then(|id| self.stills.iter().position(|s| &s.id == id))
    }

    fn toggle_compare(&mut self, st: &mut State, id: &str, ctx: &egui::Context) {
        if st.compare_ref.as_ref().is_some_and(|c| c.id == id) {
            st.compare_ref = None;
            st.compare = None;
            return;
        }
        if let Some(s) = self.stills.iter_mut().find(|s| s.id == id) {
            st.compare_ref = Some(CompareRef { id: s.id.clone(), texture: s.texture(ctx), size: s.size });
            st.compare = Some(st.compare.unwrap_or(0.5));
        }
    }

    /// Égalise les clips choisis (voir [`targets`]) sur l'image `i`.
    fn match_to(&mut self, i: usize, st: &mut State, ctx: &egui::Context) {
        let ids = targets(st);
        let s = &self.stills[i];
        let Some(target) = s.stats.clone() else {
            st.status = "Cette image ne peut pas servir de référence.".into();
            return;
        };
        if ids.is_empty() {
            st.status = "Sélectionnez les clips à égaliser (ou placez le curseur sur un clip).".into();
            return;
        }
        let shots = shots(&st.doc.project, &ids, st.cursor);
        let rt = st.rt.clone();
        let label = format!("Égaliser sur « {} »", s.label);
        st.status = format!("Égalisation sur « {} »…", s.label);
        self.spawn(ctx, move || match_all(&rt, shots, &target, label));
    }

    /// Contenu du panneau.
    pub fn show(&mut self, ui: &mut egui::Ui, st: &mut State) {
        let ctx = ui.ctx().clone();
        ui.horizontal_wrapped(|ui| {
            if ui.button("📷 Capturer l'aperçu").on_hover_text("Ajoute l'image au curseur, avec l'étalonnage du clip (Ctrl+Alt+G)").clicked() {
                st.gallery_requests.push(GalleryRequest::Capture);
            }
            if ui.button("Importer une image…").on_hover_text("Une image de référence : une photo, l'image d'un film…").clicked() {
                let ext: Vec<&str> = crate::app::IMAGE_EXT.iter().chain(&crate::app::VIDEO_EXT).copied().collect();
                if let Some(path) = rfd::FileDialog::new().set_title("Image de référence").add_filter("Images et vidéos", &ext).pick_file() {
                    self.import(path, st, &ctx);
                }
            }
            if self.is_busy() {
                ui.spinner();
            }
        });
        ui.add_space(4.0);
        if self.stills.is_empty() {
            ui.label(
                RichText::new("Aucune image. Capturez l'aperçu (Ctrl+Alt+G) ou importez une image de référence : vous pourrez y comparer vos plans, les égaliser sur elle, ou reprendre son étalonnage.")
                    .color(Color32::GRAY),
            );
            return;
        }

        let mut action: Option<(usize, Action)> = None;
        let thumb_h = THUMB_W * 9.0 / 16.0;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            for (i, s) in self.stills.iter_mut().enumerate() {
                let (rect, resp) = ui.allocate_exact_size(vec2(THUMB_W, thumb_h + 16.0), Sense::click());
                let frame = egui::Rect::from_min_size(rect.min, vec2(THUMB_W, thumb_h));
                let painter = ui.painter();
                painter.rect_filled(frame, 2.0, Color32::BLACK);
                let (w, h) = (s.size[0] as f32, s.size[1] as f32);
                let k = (THUMB_W / w).min(thumb_h / h);
                let fit = egui::Rect::from_center_size(frame.center(), vec2(w * k, h * k));
                let tex = s.texture(&ctx);
                painter.image(tex.id(), fit, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
                let compared = st.compare_ref.as_ref().is_some_and(|c| c.id == s.id);
                let selected = self.selected.as_deref() == Some(&s.id);
                if compared || selected || resp.hovered() {
                    let color = if compared { COMPARED } else if selected { ACCENT } else { Color32::from_gray(120) };
                    painter.rect_stroke(frame.expand(1.0), 2.0, egui::Stroke::new(2.0, color), egui::StrokeKind::Outside);
                }
                let galley = painter.layout(s.label.clone(), egui::FontId::proportional(11.0), Color32::from_gray(200), THUMB_W);
                let line = egui::Rect::from_min_max(egui::pos2(rect.left(), frame.bottom() + 2.0), rect.max);
                painter.with_clip_rect(line).galley(line.min, galley, Color32::from_gray(200));
                let resp = resp.on_hover_text(format!("{}\n{}\nDouble-clic : comparer dans l'aperçu", s.label, s.origin));
                if resp.clicked() {
                    self.selected = Some(s.id.clone());
                }
                if resp.double_clicked() {
                    action = Some((i, Action::Compare));
                }
                resp.context_menu(|ui| {
                    if let Some(a) = actions(ui, s, st, compared) {
                        action = Some((i, a));
                        ui.close();
                    }
                });
            }
        });

        if let Some(i) = self.selected_index() {
            ui.separator();
            let s = &self.stills[i];
            ui.label(RichText::new(&s.label).strong());
            ui.label(RichText::new(&s.origin).size(11.0).color(Color32::GRAY));
            let compared = st.compare_ref.as_ref().is_some_and(|c| c.id == s.id);
            ui.horizontal_wrapped(|ui| {
                if let Some(a) = actions(ui, s, st, compared) {
                    action = Some((i, a));
                }
            });
        }

        if let Some((i, a)) = action {
            self.selected = Some(self.stills[i].id.clone());
            match a {
                Action::Compare => {
                    let id = self.stills[i].id.clone();
                    self.toggle_compare(st, &id, &ctx);
                }
                Action::Match => self.match_to(i, st, &ctx),
                Action::ApplyGrade => {
                    let s = &self.stills[i];
                    let ids = targets(st);
                    let grade = s.grade.clone();
                    st.doc.edit("Reprendre l'étalonnage de la galerie", |p| {
                        for id in &ids {
                            if let Some(e) = edit::video_event_mut(p, *id) {
                                e.grade = grade.clone();
                            }
                        }
                    });
                    st.status = format!("Étalonnage de « {} » repris sur {} clip(s).", s.label, ids.len());
                }
                Action::Delete => {
                    let s = self.stills.remove(i);
                    if let Some(dir) = &self.dir {
                        std::fs::remove_file(dir.join(format!("{}.json", s.id))).ok();
                        std::fs::remove_file(dir.join(format!("{}.rgb", s.id))).ok();
                    }
                    if st.compare_ref.as_ref().is_some_and(|c| c.id == s.id) {
                        st.compare_ref = None;
                        st.compare = None;
                    }
                    self.selected = None;
                    st.status = format!("Retiré de la galerie : {}", s.label);
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Compare,
    Match,
    ApplyGrade,
    Delete,
}

/// Boutons d'une image (sous la grille, ou dans son menu).
fn actions(ui: &mut egui::Ui, s: &Still, st: &State, compared: bool) -> Option<Action> {
    let n = targets(st).len();
    let mut out = None;
    if ui.selectable_label(compared, "◧ Comparer").on_hover_text("Dans l'aperçu : cette image à gauche du rideau, le plan à droite").clicked() {
        out = Some(Action::Compare);
    }
    let what = if n > 1 { format!("≈ Égaliser les {n} clips") } else { "≈ Égaliser le clip".to_owned() };
    let tip = "Rapproche les couleurs du clip (ou des clips sélectionnés) de cette image : roues lift, gamma, gain et saturation du panneau Couleur";
    if ui.add_enabled(n > 0 && s.stats.is_some(), egui::Button::new(what)).on_hover_text(tip).on_disabled_hover_text("Sélectionnez un clip vidéo, ou placez le curseur sur l'un d'eux").clicked() {
        out = Some(Action::Match);
    }
    if ui
        .add_enabled(n > 0 && s.grade.is_some(), egui::Button::new("Reprendre son étalonnage"))
        .on_hover_text("Pose l'étalonnage du plan capturé sur le clip (ou les clips sélectionnés)")
        .on_disabled_hover_text("Une image importée, ou capturée sans étalonnage, n'en a pas")
        .clicked()
    {
        out = Some(Action::ApplyGrade);
    }
    if ui.button("🗑").on_hover_text("Retirer de la galerie").clicked() {
        out = Some(Action::Delete);
    }
    out
}

/// Clips à égaliser : les clips vidéo sélectionnés, sinon celui du panneau Couleur.
fn targets(st: &State) -> Vec<Id> {
    let p = &st.doc.project;
    let selected: Vec<Id> = st.selection.iter().copied().filter(|id| edit::video_event(p, *id).is_some()).collect();
    if !selected.is_empty() {
        return selected;
    }
    match color_ui::color_target(st) {
        Some(FxTarget::Event(id)) => vec![id],
        _ => Vec::new(),
    }
}

/// Instant mesuré d'un clip : le curseur s'il est dessus, sinon son milieu.
fn shot_time(e: &VideoEvent, cursor: Time) -> Time {
    if e.start <= cursor && cursor < e.end() { cursor } else { e.start + e.length.scale(0.5) }
}

fn shots(p: &Project, ids: &[Id], cursor: Time) -> Vec<(VideoEvent, Time)> {
    ids.iter().filter_map(|id| edit::video_event(p, *id)).map(|e| (e.clone(), shot_time(e, cursor))).collect()
}

fn event_name(p: &Project, e: &VideoEvent) -> String {
    p.media_item(e.media).map_or_else(|| "clip".to_owned(), |m| m.name.clone())
}

fn match_all(rt: &Runtime, shots: Vec<(VideoEvent, Time)>, target: &ColorStats, label: String) -> Done {
    let mut results = Vec::new();
    let mut failed = 0;
    for (e, t) in shots {
        match rveg_engine::match_event(rt, &e, t, target) {
            Some((local, m)) => results.push((e.id, local, m)),
            None => failed += 1,
        }
    }
    Done::Matched { label, results, failed }
}

/// Pose les réglages trouvés (une seule étape d'historique) : à l'instant mesuré si le réglage
/// est animé, sinon comme valeur fixe.
fn apply_matches(st: &mut State, label: &str, results: &[(Id, Time, Matched)], failed: usize) {
    let tol = half_frame(st.doc.project.settings.frame_rate);
    if !results.is_empty() {
        st.doc.edit(label, |p| {
            for (id, local, m) in results {
                if let Some(e) = edit::video_event_mut(p, *id) {
                    let g = e.grade.get_or_insert_with(Grade::default);
                    g.enabled = true;
                    set_at(&mut g.lift, *local, tol, m.lift);
                    set_at(&mut g.gamma, *local, tol, m.gamma);
                    set_at(&mut g.gain, *local, tol, m.gain);
                    set_at(&mut g.saturation, *local, tol, m.saturation);
                }
            }
        });
    }
    let n = results.len() as f32;
    let (before, after) = results.iter().fold((0.0, 0.0), |(b, a), (_, _, m)| (b + m.before / n, a + m.after / n));
    st.status = match (results.len(), failed) {
        (0, _) => "Égalisation impossible : l'image du clip est vide ou transparente.".to_owned(),
        (k, 0) => format!("{label} : {k} clip(s), écart {before:.3} → {after:.3}. Retouchez les roues dans le panneau Couleur si besoin."),
        (k, f) => format!("{label} : {k} clip(s) ({f} sans image), écart {before:.3} → {after:.3}."),
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_core::Envelope;

    #[test]
    fn stills_are_kept_on_disk_with_their_grade() {
        let dir = std::env::temp_dir().join(format!("rustyveg-galerie-essai-{}", std::process::id()));
        let frame = Frame::from_fn(1920, 1080, |x, y| Rgba::from_straight([x as f32 / 1919.0, y as f32 / 1079.0, 0.3], 1.0));
        let grade = Grade { saturation: Envelope::constant(1.4), ..Grade::default() };
        let s = Still::from_frame(&frame, "Plan · 00:00:01:00".into(), "Projet".into(), Some(grade), None);
        assert_eq!(s.size, [960, 540], "réduite à 960 pixels de côté");
        assert!(s.stats.is_some());
        s.save(&dir).unwrap();
        let json = dir.join(format!("{}.json", s.id));
        let back = Still::load(&json).unwrap();
        assert_eq!((&back.id, &back.label, &back.origin, &back.grade, back.size), (&s.id, &s.label, &s.origin, &s.grade, s.size));
        assert_eq!(back.rgb, s.rgb);
        assert_eq!(back.stats, s.stats);
        // Pixels tronqués : l'image est ignorée au lieu de faire planter la galerie.
        std::fs::write(json.with_extension("rgb"), [0u8; 10]).unwrap();
        assert!(Still::load(&json).is_none());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn newer_stills_sort_first() {
        let (a, b) = (new_id(), new_id());
        assert!(b > a, "{a} puis {b}");
    }

    #[test]
    fn a_shot_is_measured_under_the_cursor_or_in_its_middle() {
        let mut p = Project::new(Default::default());
        let (id, media) = (p.new_id(), p.new_id());
        let s = Time::from_seconds;
        let e = VideoEvent::new(id, media, s(2.0), s(4.0));
        assert_eq!(shot_time(&e, s(3.0)), s(3.0));
        assert_eq!(shot_time(&e, s(9.0)), s(4.0));
        assert_eq!(shot_time(&e, s(6.0)), s(4.0), "la fin de l'événement n'en fait plus partie");
    }
}
