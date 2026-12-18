//! Fenêtre principale : menus, aperçu et transport, timeline ; autour, les panneaux ancrables
//! (voir `dock`).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rveg_core::Time;
use rveg_engine::edit::{self, Kind};
use rveg_engine::{Document, Id, Project, Quality, Runtime, document};
use eframe::egui::{self, Color32, Key, Modifiers};

use crate::color_ui::{self, ColorPanel, Pick};
use crate::dock::{Dock, Tab};
use crate::export_ui::ExportDialog;
use crate::file_drop::{self, Files};
use crate::gpu;
use crate::gallery::{CompareRef, Gallery, GalleryRequest};
use crate::mixer::Mixer;
use crate::pancrop_ui::PanCropEditor;
use crate::playback::Playback;
use crate::preview::Preview;
use crate::scopes::{self, Scopes};
use crate::timeline::{DropSpot, Timeline, snap_to_frame};
use crate::keys::Cmd;
use crate::update::{self, Updater};
use crate::{inspector, keys, panels};

mod commands;

/// Ce qu'on peut glisser depuis les panneaux vers la timeline.
#[derive(Clone, Debug)]
pub enum Payload {
    Media(Id),
    VideoFx(&'static str),
    AudioFx(&'static str),
    Transition(&'static str),
}

/// Chaîne d'effets affichée dans le panneau « Effets ».
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FxTarget {
    /// Un événement vidéo.
    Event(Id),
    VideoTrack(Id),
    AudioTrack(Id),
    /// Sortie vidéo du projet.
    VideoOutput,
    /// Bus maître audio.
    Master,
}

/// État partagé par tous les panneaux.
pub struct State {
    pub doc: Document,
    pub rt: Arc<Runtime>,
    rt_revision: u64,
    pub cursor: Time,
    /// Le curseur a été déplacé par l'utilisateur (la lecture repart de là).
    pub cursor_moved: bool,
    pub selection: Vec<Id>,
    pub selected_track: Option<(Kind, usize)>,
    pub selected_media: Option<Id>,
    pub snapping: bool,
    /// Édition ondulante (Ctrl+L) : ce qui suit un montage se décale avec lui.
    pub ripple: edit::Ripple,
    /// Portée choisie pour l'ondulation, retrouvée quand on la réactive.
    pub ripple_scope: edit::Ripple,
    pub status: String,
    /// Modification « en direct » en cours (curseur d'un réglage…) : enregistrée dans
    /// l'historique quand la souris est relâchée.
    pub live_label: Option<&'static str>,
    /// Événement affiché dans le panneau Pan/Crop (sinon : l'événement sélectionné).
    pub pancrop: Option<Id>,
    /// Chaîne affichée dans le panneau « Effets » (sinon : la sélection).
    pub fx_target: Option<FxTarget>,
    /// Panneaux à montrer (ou à basculer, `true`) à la fin de l'image.
    pub tab_requests: Vec<(Tab, bool)>,
    /// Fichiers choisis dans un panneau, importés par l'application à l'image suivante.
    pub import: Option<Vec<PathBuf>>,
    /// Région de rendu (début < fin), tracée dans la bande au-dessus de la règle : l'export peut
    /// s'y limiter, et la lecture en boucle la répète.
    pub region: Option<(Time, Time)>,
    /// La région vient d'être tracée (ou choisie) : la tête de lecture est à son début et la
    /// lecture s'arrête à sa fin. Placer le curseur ailleurs désactive ce mode.
    pub region_play: bool,
    /// Cible du panneau Couleur choisie à la main (piste, sortie) ; sinon le clip.
    pub color_target: Option<FxTarget>,
    /// Comparaison avant / après : position du rideau dans l'aperçu (0..1).
    pub compare: Option<f32>,
    /// Image de la galerie montrée à gauche du rideau (à la place de l'« avant »).
    pub compare_ref: Option<CompareRef>,
    /// Demandes à la galerie (capture, égalisation), traitées à la fin de l'image.
    pub gallery_requests: Vec<GalleryRequest>,
    /// Zébras sur les hautes lumières écrêtées de l'aperçu.
    pub zebra: bool,
    /// Pipette en cours : le prochain clic dans l'aperçu mesure une couleur.
    pub pick: Option<Pick>,
    /// Étalonnage copié (« Coller » dans le panneau Couleur ou le menu d'un clip).
    pub grade_clipboard: Option<rveg_video::color::Grade>,
    /// Couche réglée dans le panneau Couleur : 0 = correction primaire, n = n-ième couche.
    pub color_layer: usize,
    /// Fenêtre de cette couche réglée (poignées dans l'aperçu).
    pub color_window: Option<usize>,
    /// Masque de la couche montré dans l'aperçu.
    pub mask_style: Option<rveg_video::secondary::MaskStyle>,
    /// Suivi de mouvement des fenêtres (demandes, calcul en cours).
    pub tracking: crate::tracker::Tracking,
    /// Rognage au clavier (pavé 7 / 9, [ / ]) : l'événement et son bord (`true` : le début).
    pub trim_edge: Option<(Id, bool)>,
}

impl State {
    fn new(doc: Document) -> State {
        let rt = runtime_for(&doc);
        // Région de rendu et curseur retrouvés tels qu'enregistrés avec le projet.
        let view = doc.view;
        State {
            rt_revision: doc.revision(),
            doc,
            rt: Arc::new(rt),
            cursor: view.cursor,
            cursor_moved: true,
            selection: Vec::new(),
            selected_track: None,
            selected_media: None,
            snapping: true,
            ripple: edit::Ripple::Off,
            ripple_scope: edit::Ripple::Tracks,
            status: String::new(),
            live_label: None,
            pancrop: None,
            fx_target: None,
            tab_requests: Vec::new(),
            import: None,
            region: view.region,
            region_play: false,
            color_target: None,
            compare: None,
            compare_ref: None,
            gallery_requests: Vec::new(),
            zebra: false,
            pick: None,
            grade_clipboard: None,
            color_layer: 0,
            color_window: None,
            mask_style: None,
            tracking: Default::default(),
            trim_edge: None,
        }
    }

    /// Montre un panneau (au premier plan dans son groupe, ou en fenêtre s'il était fermé).
    pub fn show_tab(&mut self, tab: Tab) {
        self.tab_requests.push((tab, false));
    }

    /// Place le curseur (geste de l'utilisateur : la lecture limitée à la région s'arrête).
    pub fn set_cursor(&mut self, t: Time) {
        self.cursor = t.max(Time::ZERO);
        self.cursor_moved = true;
        self.region_play = false;
    }

    /// Région de rendu tracée ou choisie : la tête de lecture va à son début, et la lecture
    /// s'arrêtera à sa fin (pour revenir à son début), tant que le curseur n'est pas déplacé.
    pub fn use_region(&mut self) {
        if let Some((a, _)) = self.region {
            self.set_cursor(a);
            self.region_play = true;
        }
    }

    /// Remplace le projet pendant un geste (glisser), seulement s'il a changé : sinon l'aperçu
    /// recommencerait son rendu à chaque image sans jamais l'afficher.
    pub fn set_live_project(&mut self, project: Project) {
        if project != self.doc.project {
            self.doc.project = project;
            self.doc.touch();
        }
    }

    /// Signale une modification en direct (voir `live_label`).
    pub fn live(&mut self, label: &'static str) {
        self.doc.touch();
        self.live_label = Some(label);
    }

    fn sync_runtime(&mut self) {
        if self.rt_revision == self.doc.revision() {
            return;
        }
        self.rt_revision = self.doc.revision();
        let mut rt = (*self.rt).clone();
        if rt.sync(&self.doc.project) {
            self.rt = Arc::new(rt);
        }
    }

    /// Fractionne au curseur (S) : les événements sélectionnés, ou à défaut tous ceux sous le curseur.
    pub fn split_selection(&mut self) {
        let t = snap_to_frame(self.cursor, self.doc.project.settings.frame_rate);
        let under = |p: &Project, id: Id| edit::span(p, id).is_some_and(|(s, e, _)| s < t && t < e);
        let mut targets: Vec<Id> = self.selection.iter().copied().filter(|id| under(&self.doc.project, *id)).collect();
        if targets.is_empty() {
            let p = &self.doc.project;
            targets = p.video_tracks.iter().flat_map(|tr| tr.events.iter().map(|e| e.id)).chain(p.audio_tracks.iter().flat_map(|tr| tr.events.iter().map(|e| e.id))).filter(|id| under(p, *id)).collect();
        }
        if targets.is_empty() {
            self.status = "Rien à fractionner sous le curseur".into();
            return;
        }
        let mut right = Vec::new();
        self.doc.edit("Fractionner", |p| {
            for id in &targets {
                // Un membre de groupe a pu être coupé avec le précédent.
                if under(p, *id) {
                    right.extend(edit::split(p, *id, t));
                }
            }
        });
        self.selection = right;
    }

    pub fn delete_selection(&mut self) {
        if self.selection.is_empty() {
            return;
        }
        let ids = std::mem::take(&mut self.selection);
        let ripple = self.ripple;
        self.doc.edit(if ripple.is_on() { "Supprimer en ondulant" } else { "Supprimer" }, |p| edit::delete_ripple(p, &ids, ripple));
        if self.pancrop.is_some_and(|id| ids.contains(&id)) {
            self.pancrop = None;
        }
    }

    /// Ctrl+L : active ou coupe l'édition ondulante (avec la dernière portée choisie).
    pub fn toggle_ripple(&mut self) {
        self.set_ripple(if self.ripple.is_on() { edit::Ripple::Off } else { self.ripple_scope });
    }

    pub fn set_ripple(&mut self, mode: edit::Ripple) {
        self.ripple = mode;
        if mode.is_on() {
            self.ripple_scope = mode;
        }
        self.status = match mode {
            edit::Ripple::Off => "Édition ondulante désactivée".into(),
            m => format!("Édition ondulante : {}  ·  supprimer referme le trou, rogner ou déplacer entraîne la suite, poser un média l'insère (Ctrl+L)", m.label().to_lowercase()),
        };
    }

    pub fn group_selection(&mut self) {
        let ids = self.selection.clone();
        self.doc.edit("Grouper", |p| {
            let g = p.new_id();
            for id in &ids {
                set_group(p, *id, Some(g));
            }
        });
    }

    pub fn ungroup_selection(&mut self) {
        let ids: Vec<Id> = self.selection.iter().flat_map(|id| edit::with_group(&self.doc.project, *id)).collect();
        self.doc.edit("Dégrouper", |p| {
            for id in &ids {
                set_group(p, *id, None);
            }
        });
    }
}

fn set_group(p: &mut Project, id: Id, g: Option<Id>) {
    if let Some(e) = edit::video_event_mut(p, id) {
        e.group = g;
    } else if let Some(e) = edit::audio_event_mut(p, id) {
        e.group = g;
    }
}

pub(crate) const VIDEO_EXT: [&str; 14] = ["mp4", "mov", "m4v", "mkv", "avi", "webm", "mts", "m2ts", "mxf", "wmv", "flv", "mpg", "mpeg", "3gp"];
pub(crate) const IMAGE_EXT: [&str; 9] = ["png", "jpg", "jpeg", "bmp", "tif", "tiff", "webp", "tga", "gif"];
const AUDIO_EXT: [&str; 10] = ["wav", "mp3", "flac", "ogg", "opus", "m4a", "aac", "aif", "aiff", "wma"];

/// Images par seconde que l'aperçu calcule au plus pendant la lecture (l'écran n'en montre pas plus).
const PREVIEW_MAX_FPS: f64 = 120.0;

/// Pendant la lecture à `speed`, l'aperçu ne calcule qu'une image sur `preview_step` (sur une
/// grille fixe, pour que le cache et l'aperçu en RAM servent d'une image à l'autre).
fn preview_step(rate: rveg_core::FrameRate, speed: f64) -> i64 {
    (rate.fps() * speed.abs().max(1.0) / PREVIEW_MAX_FPS).ceil().max(1.0) as i64
}
/// Navette : vitesse maximale (L ou J répétés) et ralenti (K + J ou L).
const MAX_SHUTTLE: f64 = 8.0;
const SLOW_SHUTTLE: f64 = 0.25;

/// Vitesse de navette affichée : « ×¼ », « ×2 »…
fn speed_label(speed: f64) -> String {
    let s = speed.abs();
    if (s - 0.25).abs() < 1e-9 { "×¼".to_owned() } else if (s - 0.5).abs() < 1e-9 { "×½".to_owned() } else { format!("×{s}") }
}

/// Boîte de dialogue d'import : vidéos, images et sons.
pub fn pick_media() -> Option<Vec<PathBuf>> {
    let all: Vec<&str> = VIDEO_EXT.iter().chain(&IMAGE_EXT).chain(&AUDIO_EXT).copied().collect();
    rfd::FileDialog::new()
        .set_title("Importer des médias")
        .add_filter("Médias", &all)
        .add_filter("Vidéos", &VIDEO_EXT)
        .add_filter("Images", &IMAGE_EXT)
        .add_filter("Sons", &AUDIO_EXT)
        .add_filter("Tous les fichiers", &["*"])
        .pick_files()
}

/// « 29,97 », « 25 »…
pub fn fps_label(rate: rveg_core::FrameRate) -> String {
    let fps = rate.fps();
    if (fps - fps.round()).abs() < 1e-6 { format!("{}", fps.round()) } else { format!("{fps:.3}").trim_end_matches('0').replace('.', ",") }
}

fn runtime_for(doc: &Document) -> Runtime {
    let mut rt = Runtime::new(Arc::new(rveg_engine::Registry::builtin()));
    rt.base_dir = doc.path.as_ref().and_then(|p| p.parent().map(|d| d.to_path_buf()));
    rt.sync(&doc.project);
    rt
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum QualityMode {
    Draft,
    Preview,
    Good,
    Best,
}

impl QualityMode {
    const ALL: [QualityMode; 4] = [QualityMode::Draft, QualityMode::Preview, QualityMode::Good, QualityMode::Best];

    fn label(self) -> &'static str {
        match self {
            QualityMode::Draft => "Brouillon (¼)",
            QualityMode::Preview => "Aperçu (½)",
            QualityMode::Good => "Bonne (pleine)",
            QualityMode::Best => "Optimale (pleine + flou)",
        }
    }

    fn quality(self) -> Quality {
        match self {
            QualityMode::Draft => Quality::preview(0.25),
            QualityMode::Preview => Quality::preview(0.5),
            QualityMode::Good => Quality::preview(1.0),
            QualityMode::Best => Quality::FULL,
        }
    }
}

/// Action en attente d'une réponse à « Enregistrer les modifications ? ».
enum Pending {
    /// Nouveau projet ; `properties` : ouvrir ensuite ses propriétés (Ctrl+N, comme Vegas).
    New { properties: bool },
    Open(Option<PathBuf>),
    Demo,
    Quit,
    /// Lancer l'installeur vérifié d'une nouvelle version, puis fermer.
    Update(PathBuf),
}

pub struct App {
    st: State,
    timeline: Timeline,
    preview: Preview,
    playback: Playback,
    pancrop: PanCropEditor,
    dock: Dock,
    mixer: Mixer,
    color: ColorPanel,
    scopes: Scopes,
    gallery: Gallery,
    updater: Updater,
    quality: QualityMode,
    /// Carte graphique (rendu de l'aperçu et de l'export), ouverte en arrière-plan.
    gpu: gpu::Shared,
    snapshot: (u64, Arc<Project>),
    autosave: (Instant, (u64, Option<(Time, Time)>)),
    pending: Option<Pending>,
    allow_close: bool,
    fit: bool,
    loop_playback: bool,
    /// Ralenti en cours (K maintenu avec J ou L) : relâcher met en pause.
    slow_shuttle: bool,
    export: ExportDialog,
    /// Vérification automatique : capture d'écran PNG puis fermeture (`RUSTYVEG_CAPTURE`).
    capture: Option<Capture>,
    /// Fenêtre des raccourcis (F1).
    help: bool,
    /// « Aller à » (Ctrl+G) : texte tapé, et le champ a-t-il déjà reçu le focus.
    goto: Option<(String, bool)>,
    /// Alt+D tapé à cet instant : la touche suivante choisit une disposition.
    layout_chord: Option<f64>,
    /// Événements copiés (Ctrl+C), gardés d'un projet à l'autre.
    clipboard: Option<commands::EventClip>,
    /// Régions précédentes (Retour arrière), la plus récente à la fin.
    regions: Vec<(Time, Time)>,
    /// Région connue à la fin du dernier geste.
    settled_region: Option<(Time, Time)>,
    /// Aperçu du curseur (pavé 0) : la lecture s'arrête à cet instant.
    preview_until: Option<Time>,
    /// Aperçu en RAM (Maj+B) en calcul : le passage à lire une fois prêt.
    ram_play: Option<commands::RamPlay>,
    /// Fichiers glissés depuis l'Explorateur (fantôme sur la timeline).
    files: Files,
    /// Premier média d'un projet neuf : proposer de régler le projet sur lui.
    match_offer: Option<MatchOffer>,
}

/// Réglages qu'un projet neuf pourrait prendre de son premier média.
struct MatchOffer {
    name: String,
    width: u32,
    height: u32,
    /// Cadence de la vidéo (`None` : image fixe, la cadence du projet ne change pas).
    rate: Option<rveg_core::FrameRate>,
}

struct Capture {
    /// Entrées simulées (`RUSTYVEG_SCRIPT`), une étape par image.
    script: std::collections::VecDeque<String>,
    modifiers: Modifiers,
    shot: Option<PathBuf>,
    path: PathBuf,
    frames: u32,
    min_frames: u32,
    requested: bool,
    /// Fichiers « glissés depuis l'Explorateur » (`hoverfile`), et la position de la souris.
    files: Vec<PathBuf>,
    file_pos: Option<egui::Pos2>,
}

/// Fichier « lâché » par une vérification automatique (`dropfile`).
#[derive(Debug)]
struct ScriptedFile(PathBuf);

impl egui::DroppedFile for ScriptedFile {
    fn path(&self) -> &std::path::Path {
        &self.0
    }

    fn bytes(&self) -> Result<Vec<u8>, String> {
        std::fs::read(&self.0).map_err(|e| e.to_string())
    }
}

impl App {
    /// `path` : projet à ouvrir ; sinon un projet vide, ou celui de démonstration si `demo`
    /// (développement : `--demo`).
    pub fn new(cc: &eframe::CreationContext<'_>, path: Option<PathBuf>, demo: bool) -> App {
        style(&cc.egui_ctx);
        let empty = || Document::new(Project::new(Default::default()));
        let (doc, status) = match path {
            Some(p) => match Document::open(&p) {
                Ok(d) => {
                    let status = opened_status(&p, &d);
                    (d, status)
                }
                Err(e) => (empty(), format!("Impossible d'ouvrir {} : {e}", p.display())),
            },
            None if demo => (demo_doc(), "Projet de démonstration : Espace pour lire, S pour fractionner, Ctrl+Z pour annuler, F1 pour les raccourcis".into()),
            None => (empty(), "Nouveau projet : importez un média (Ctrl+I, ou glissez-le depuis l'Explorateur) · Ctrl+O : ouvrir un projet · F1 : raccourcis".into()),
        };
        let mut st = State::new(doc);
        st.status = status;
        let snapshot = Arc::new(st.doc.project.clone());
        let playback = Playback::new(snapshot.clone(), st.rt.clone());
        let audio = playback.device.clone();
        st.status = format!("{}   ·   Audio : {audio}", st.status);
        let updater = Updater::new(std::env::var_os("RUSTYVEG_CAPTURE").is_none());
        let gpu = gpu::Shared::open(&cc.egui_ctx, updater.prefs().gpu);
        let mut app = App {
            snapshot: (st.doc.revision(), snapshot),
            st,
            timeline: Timeline::default(),
            preview: Preview::new(&cc.egui_ctx, gpu.clone()),
            playback,
            pancrop: PanCropEditor::default(),
            // Les vérifications automatiques partent toujours de la disposition par défaut.
            dock: Dock::load(std::env::var_os("RUSTYVEG_CAPTURE").is_none()),
            mixer: Mixer::default(),
            color: ColorPanel::new(),
            scopes: Scopes::new(),
            gallery: Gallery::new(&cc.egui_ctx, std::env::var_os("RUSTYVEG_CAPTURE").is_none()),
            updater,
            quality: QualityMode::Preview,
            gpu: gpu.clone(),
            autosave: (Instant::now(), (0, None)),
            pending: None,
            allow_close: false,
            fit: true,
            loop_playback: false,
            slow_shuttle: false,
            export: ExportDialog::with_gpu(gpu),
            help: false,
            goto: None,
            layout_chord: None,
            clipboard: None,
            regions: Vec::new(),
            settled_region: None,
            preview_until: None,
            ram_play: None,
            files: Files::default(),
            match_offer: None,
            capture: std::env::var_os("RUSTYVEG_CAPTURE").map(|p| Capture {
                script: std::env::var("RUSTYVEG_SCRIPT").unwrap_or_default().split(';').map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).collect(),
                modifiers: Modifiers::NONE,
                shot: None,
                path: p.into(),
                frames: 0,
                min_frames: 20,
                requested: false,
                files: Vec::new(),
                file_pos: None,
            }),
        }
        .with_setup(&cc.egui_ctx, std::env::var("RUSTYVEG_SETUP").unwrap_or_default());
        let capture = app.capture.is_some();
        app.updater.start(&cc.egui_ctx, capture);
        app
    }

    /// État de départ pour les vérifications automatiques : `select:N` (N-ième événement
    /// vidéo), `audio:N`, `track:N`, `media:N`, `cursor:SECONDES`, `pancrop`, `play`, `quality:N`,
    /// `new` (projet vide), `import:FICHIER`, `adapt` / `keep` (réponse à « Régler le projet
    /// sur ce média ? »), `place` (média sélectionné au curseur),
    /// `export:FICHIER`, `wait:N` ; couleur : `color`, `scopes:N`, `compare:F`, `zebra`, `output`,
    /// `hdr:CRÊTE` (sortie HDR10 PQ, 1000 cd/m² par défaut), `hlg:CRÊTE` (sortie HLG),
    /// `layout:N` (disposition toute prête), `looks` (section des looks ouverte), `look:N` (le N-ième
    /// look sur l'événement sélectionné), `grade:exposure=1,saturation=1.2` (`layer=sec|ellipse|…` : voir `color_ui::apply_text`),
    /// `pick` (pipette), `qpick` (pipette du qualificateur), `clayer:N` (couche réglée), `cwin:N`
    /// (fenêtre réglée), `trackfwd`, `trackback`, `trackone` (suivre cette fenêtre), `mask`,
    /// `matte` (vue du masque), `curve:N`. Les chemins ne doivent pas contenir d'espace.
    fn with_setup(mut self, ctx: &egui::Context, setup: String) -> App {
        for token in setup.split_whitespace() {
            let (k, v) = token.split_once(':').unwrap_or((token, ""));
            let n: usize = v.parse().unwrap_or(0);
            let p = &self.st.doc.project;
            match k {
                "new" => self.replace_document(Document::new(Project::new(Default::default()))),
                "import" => self.import_files(vec![PathBuf::from(v)], ctx, None),
                // Réponse à « Régler le projet sur ce média ? ».
                "adapt" => self.answer_match(true),
                "keep" => self.answer_match(false),
                "place" => {
                    if let Some(m) = self.st.selected_media {
                        let (rt, at) = (self.st.rt.clone(), self.st.cursor);
                        self.st.doc.edit("Placer", |p| {
                            edit::place_media(p, &rt, m, at, 0, 0);
                        });
                        self.fit = true;
                    }
                }
                "select" => self.st.selection = p.video_tracks.iter().flat_map(|t| &t.events).nth(n).map(|e| e.id).into_iter().collect(),
                "audio" => self.st.selection = p.audio_tracks.iter().flat_map(|t| &t.events).nth(n).map(|e| e.id).into_iter().collect(),
                "track" => self.st.selected_track = Some((Kind::Video, n)),
                "atrack" => self.st.selected_track = Some((Kind::Audio, n)),
                "media" => self.st.selected_media = p.media.get(n).map(|m| m.id),
                "cursor" => self.st.set_cursor(Time::from_seconds(v.parse().unwrap_or(0.0))),
                "pancrop" => {
                    self.st.pancrop = self.st.selection.first().copied();
                    self.st.show_tab(Tab::PanCrop);
                }
                "props" => self.st.show_tab(Tab::Project),
                "fx" => self.st.show_tab(Tab::Fx),
                "color" => self.st.show_tab(Tab::Color),
                "scopes" => {
                    self.scopes.mode = scopes::ScopeMode::ALL[n.min(3)];
                    self.st.show_tab(Tab::Scopes);
                }
                "compare" => self.st.compare = Some(v.replace(',', ".").parse().unwrap_or(0.5)),
                "gallery" => self.st.show_tab(Tab::Gallery),
                "looks" => self.color.looks.open = true,
                "look" => {
                    // look:N : le N-ième look sur l'événement sélectionné.
                    if let Some(id) = self.st.selection.first().copied() {
                        self.st.doc.edit("Appliquer un look", |p| {
                            if let Some(e) = edit::video_event_mut(p, id) {
                                rveg_video::looks::apply(e.grade.get_or_insert_with(Default::default), &rveg_video::looks::LOOKS[n.min(rveg_video::looks::LOOKS.len() - 1)]);
                            }
                        });
                    }
                }
                "layout" => self.dock.apply(crate::dock::Preset::ALL[n.min(crate::dock::Preset::ALL.len() - 1)]),
                "still" => self.st.gallery_requests.push(GalleryRequest::Capture),
                "refimg" => self.gallery.import(PathBuf::from(v), &self.st, ctx),
                "stillcmp" => self.gallery.auto.push(crate::gallery::Auto::Compare),
                "stillmatch" => self.gallery.auto.push(crate::gallery::Auto::Match),
                "matchto" => {
                    // matchto:N : égaliser la sélection sur le N-ième événement vidéo.
                    if let Some(reference) = p.video_tracks.iter().flat_map(|t| &t.events).nth(n).map(|e| e.id) {
                        let targets = self.st.selection.iter().copied().filter(|id| *id != reference).collect();
                        self.st.gallery_requests.push(GalleryRequest::MatchToEvent { reference, targets });
                    }
                }
                "zebra" => self.st.zebra = true,
                "hdr" | "hlg" => {
                    let transfer = if k == "hlg" { rveg_video::color::HdrTransfer::Hlg } else { rveg_video::color::HdrTransfer::Pq };
                    let peak = v.parse().unwrap_or(1000.0);
                    let mut s = self.st.doc.project.settings.clone();
                    s.hdr = Some(rveg_video::color::Hdr { transfer, peak });
                    self.st.doc.edit("Sortie HDR", |p| p.settings = s);
                }
                "output" => self.st.color_target = Some(FxTarget::VideoOutput),
                "grade" => color_ui::apply_text(&mut self.st, v),
                "pick" => self.st.pick = Some(Pick::WhiteBalance),
                "qpick" => self.st.pick = Some(Pick::Qualifier { extend: false }),
                "clayer" => self.st.color_layer = n,
                "cwin" => self.st.color_window = Some(n),
                "trackfwd" | "trackback" | "trackone" => {
                    // Suivre la fenêtre réglée de la couche réglée, sur le clip du panneau Couleur.
                    if let (Some(FxTarget::Event(event)), Some(layer)) = (color_ui::color_target(&self.st), self.st.color_layer.checked_sub(1)) {
                        let target = crate::tracker::TrackTarget { event, layer, window: self.st.color_window.unwrap_or(0) };
                        self.st.tracking.requests.push(crate::tracker::TrackRequest { target, forward: k != "trackback", single: k == "trackone" });
                    }
                }
                "maj" => self.updater.window = true,
                "mask" => self.st.mask_style = Some(rveg_video::secondary::MaskStyle::Highlight),
                "matte" => self.st.mask_style = Some(rveg_video::secondary::MaskStyle::Matte),
                "curve" => self.color.curve = rveg_video::color::CurveKind::ALL[n.min(8)],
                "solo" => {
                    self.st.doc.edit("Solo", |p| p.audio_tracks.get_mut(n).into_iter().for_each(|t| t.solo = true));
                }
                "vsolo" => {
                    self.st.doc.edit("Solo", |p| p.video_tracks.get_mut(n).into_iter().for_each(|t| t.solo = true));
                }
                "region" => {
                    let (a, b) = v.split_once('-').unwrap_or((v, v));
                    let (a, b) = (a.replace(',', ".").parse().unwrap_or(0.0), b.replace(',', ".").parse().unwrap_or(0.0));
                    self.st.region = Some((Time::from_seconds(a), Time::from_seconds(b))).filter(|(a, b)| a < b);
                }
                "loop" => self.loop_playback = true,
                "ripple" => self.st.set_ripple(if n >= 2 { edit::Ripple::All } else { edit::Ripple::Tracks }),
                "play" => self.start_play(self.st.cursor, 1.0),
                "quality" => self.quality = QualityMode::ALL[n.min(3)],
                "export" => {
                    let project = self.project_arc();
                    self.export.open = true;
                    self.export.start(PathBuf::from(v), project, self.st.rt.clone(), self.st.region);
                }
                "wait" => {
                    if let Some(c) = &mut self.capture {
                        c.min_frames = n as u32;
                    }
                }
                _ => {}
            }
        }
        self
    }

    fn project_arc(&mut self) -> Arc<Project> {
        if self.snapshot.0 != self.st.doc.revision() {
            self.snapshot = (self.st.doc.revision(), Arc::new(self.st.doc.project.clone()));
        }
        self.snapshot.1.clone()
    }

    fn replace_document(&mut self, doc: Document) {
        self.playback.stop();
        self.st = State::new(doc);
        self.match_offer = None;
        self.regions.clear();
        self.settled_region = self.st.region;
        self.fit = true;
        self.pancrop = PanCropEditor::default();
        self.snapshot = (u64::MAX, self.snapshot.1.clone());
        let p = self.project_arc();
        self.playback.update(p, self.st.rt.clone());
    }

    /// Exécute une action qui ferme le projet courant (après confirmation éventuelle).
    fn run(&mut self, action: Pending, ctx: &egui::Context) {
        match action {
            Pending::New { properties } => {
                self.replace_document(Document::new(Project::new(Default::default())));
                self.st.status = "Nouveau projet : importez un média ou ajoutez un générateur (panneau de gauche)".into();
                if properties {
                    self.st.show_tab(Tab::Project);
                }
            }
            Pending::Demo => {
                self.replace_document(demo_doc());
                self.st.status = "Projet de démonstration".into();
            }
            Pending::Open(path) => {
                let path = path.or_else(|| rfd::FileDialog::new().add_filter("Projet Rustyveg", &[document::EXTENSION]).pick_file());
                if let Some(path) = path {
                    match Document::open(&path) {
                        Ok(d) => {
                            let status = opened_status(&path, &d);
                            self.replace_document(d);
                            self.st.status = status;
                        }
                        Err(e) => self.st.status = format!("Impossible d'ouvrir : {e}"),
                    }
                }
            }
            Pending::Quit => {
                self.allow_close = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Pending::Update(setup) => match update::launch_installer(&setup, self.st.doc.path.as_deref()) {
                Ok(()) => {
                    self.allow_close = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                Err(e) => self.updater.failed(format!("Impossible de lancer l'installeur : {e}")),
            },
        }
    }

    fn request(&mut self, action: Pending, ctx: &egui::Context) {
        if self.st.doc.is_dirty() {
            self.pending = Some(action);
        } else {
            self.run(action, ctx);
        }
    }

    fn save(&mut self, save_as: bool) -> bool {
        let path = match (&self.st.doc.path, save_as) {
            (Some(p), false) => Some(p.clone()),
            _ => rfd::FileDialog::new().add_filter("Projet Rustyveg", &[document::EXTENSION]).set_file_name(format!("projet.{}", document::EXTENSION)).save_file(),
        };
        let Some(path) = path else { return false };
        self.save_to(path)
    }

    fn save_to(&mut self, mut path: PathBuf) -> bool {
        if path.extension().is_none() {
            path.set_extension(document::EXTENSION);
        }
        self.st.doc.view = document::View { region: self.st.region, cursor: self.st.cursor };
        match self.st.doc.save_as(&path) {
            Ok(()) => {
                self.st.status = format!("Enregistré : {}", path.display());
                true
            }
            Err(e) => {
                self.st.status = format!("Échec de l'enregistrement : {e}");
                false
            }
        }
    }

    /// Importe des fichiers dans les médias du projet ; `spot` : les poser aussi sur la timeline,
    /// à la suite les uns des autres (fichiers lâchés sur les pistes). Un projet `.rveg` s'ouvre.
    fn import_files(&mut self, paths: Vec<PathBuf>, ctx: &egui::Context, spot: Option<DropSpot>) {
        if let Some(project) = paths.iter().find(|p| file_drop::is_project(p)) {
            self.request(Pending::Open(Some(project.clone())), ctx);
            return;
        }
        if paths.is_empty() {
            return;
        }
        // Projet neuf (ni média ni événement) : on proposera de le régler sur son premier média.
        let p = &self.st.doc.project;
        let fresh = p.media.is_empty() && p.video_tracks.iter().all(|t| t.events.is_empty()) && p.audio_tracks.iter().all(|t| t.events.is_empty());
        let label = match (spot.is_some(), paths.len()) {
            (true, 1) => "Ajouter un média",
            (true, _) => "Ajouter des médias",
            (false, 1) => "Importer un média",
            (false, _) => "Importer des médias",
        };
        // Une seule étape d'annulation : import, ouverture des fichiers, pose.
        self.st.doc.checkpoint("Modification");
        let before = self.st.doc.project.clone();
        let mut ids = Vec::new();
        for path in &paths {
            let name = path.file_name().map_or("média".into(), |n| n.to_string_lossy().into_owned());
            ids.push((self.st.doc.project.add_media(&name, rveg_engine::MediaSource::File { path: path.clone() }), name));
        }
        self.st.doc.touch();
        // Ouverture (en parallèle) : lecture des en-têtes et décodage du son.
        self.st.sync_runtime();
        let rt = self.st.rt.clone();
        let mut placed = Vec::new();
        if let Some(spot) = spot {
            let mut at = spot.at;
            for (id, _) in ids.iter().filter(|(id, _)| rt.error(*id).is_none()) {
                let created = edit::place_media(&mut self.st.doc.project, &rt, *id, at, spot.video_track, spot.audio_track);
                edit::insert_ripple(&mut self.st.doc.project, &created, at, self.st.ripple);
                at += edit::footprint(&rt, *id).length;
                placed.extend(created);
            }
        }
        self.st.doc.commit(label, before);
        let errors: Vec<String> = ids.iter().filter_map(|(id, name)| rt.error(*id).map(|e| format!("{name} : {e}"))).collect();
        self.st.selected_media = ids.last().map(|(id, _)| *id);
        if !placed.is_empty() {
            self.st.selection = placed.clone();
        }
        self.st.status = if let Some(e) = errors.first() {
            if errors.len() > 1 { format!("{e} (et {} autre(s) problème(s))", errors.len() - 1) } else { e.clone() }
        } else {
            let what = if ids.len() == 1 { format!("« {} »", ids[0].1) } else { format!("{} médias", ids.len()) };
            match (placed.is_empty(), self.st.ripple.is_on()) {
                (true, _) if ids.len() == 1 => format!("{what} importé : glissez-le sur la timeline"),
                (true, _) => format!("{what} importés : glissez-les sur la timeline"),
                (false, false) => format!("{what} ajouté(s) à la timeline"),
                (false, true) => format!("{what} inséré(s) : la suite a reculé d'autant (édition ondulante)"),
            }
        };
        // Comme Vegas : le premier média d'un projet neuf propose ses réglages (taille, cadence).
        if fresh {
            let settings = &self.st.doc.project.settings;
            self.match_offer = ids
                .iter()
                .find_map(|(id, name)| rt.video_format(*id).map(|(w, h, r)| (name, w, h, rt.duration(*id).map(|_| r))))
                .filter(|(_, w, h, rate)| (*w, *h) != (settings.width, settings.height) || rate.is_some_and(|r| r != settings.frame_rate))
                .map(|(name, width, height, rate)| MatchOffer { name: name.clone(), width, height, rate });
        }
    }

    fn toggle_play(&mut self) {
        if self.playback.is_playing() {
            self.playback.stop();
            // Comme Vegas : Espace arrête et ramène le curseur au point de départ (le début de la
            // région, si on la lisait : elle reste active).
            let region_play = self.st.region_play;
            self.st.set_cursor(self.playback.started_at);
            self.st.region_play = region_play;
        } else {
            self.start_play(self.st.cursor, 1.0);
        }
    }

    /// Lecture depuis `from` à la vitesse `speed` (1 = normale, négative = marche arrière). Au
    /// bout du projet, l'avant repart du début ; au début, l'arrière repart de la fin.
    fn start_play(&mut self, from: Time, speed: f64) {
        let end = self.st.doc.project.duration();
        let from = if speed > 0.0 && from >= end {
            Time::ZERO
        } else if speed < 0.0 && from <= Time::ZERO {
            end
        } else {
            from
        };
        let p = self.project_arc();
        self.playback.update(p, self.st.rt.clone());
        if speed == 1.0 && !self.playback.is_playing() {
            self.playback.play(from);
        } else {
            self.playback.shuttle(from, speed);
        }
        self.st.cursor = from;
        self.st.cursor_moved = false;
    }

    /// J / L : part dans ce sens, ou accélère si l'on y va déjà (×1, ×2, ×4, ×8).
    fn shuttle(&mut self, direction: f64) {
        let current = if self.playback.is_playing() { self.playback.speed() } else { 0.0 };
        let speed = if current * direction > 0.0 && current.abs() >= 1.0 { (current.abs() * 2.0).min(MAX_SHUTTLE) * direction } else { direction };
        self.shuttle_at(speed);
    }

    /// Navette à la vitesse `speed`, depuis la position actuelle.
    fn shuttle_at(&mut self, speed: f64) {
        let from = if self.playback.is_playing() { self.playback.position() } else { self.st.cursor };
        self.start_play(from, speed);
        self.st.status = format!(
            "Navette {} {}{}  ·  L : avant / plus vite · J : arrière · K : pause · K + J ou L maintenus : ralenti",
            if speed < 0.0 { "arrière" } else { "avant" },
            speed_label(speed),
            if speed.abs() > crate::playback::MAX_AUDIBLE_SPEED { " (sans le son)" } else { "" }
        );
    }

    /// K / Entrée : pause, le curseur reste où en est la lecture.
    fn pause_here(&mut self) {
        let rate = self.st.doc.project.settings.frame_rate;
        self.playback.stop();
        let t = self.playback.position().clamp(Time::ZERO, self.st.doc.project.duration());
        self.st.set_cursor(snap_to_frame(t, rate));
    }

    fn timeline_idle(&self) -> bool {
        !self.st.doc.is_live()
    }

    fn undo(&mut self) {
        // Pendant un suivi, Ctrl+Z l'arrête et l'annule en entier (et seulement lui).
        if crate::tracker::cancel(&mut self.st) == Some(false) {
            self.st.status = "Suivi annulé".into();
            return;
        }
        match self.st.doc.undo() {
            Some(l) => self.st.status = format!("Annulé : {l}"),
            None => self.st.status = "Rien à annuler".into(),
        }
        self.clean_selection();
    }

    fn redo(&mut self) {
        crate::tracker::cancel(&mut self.st);
        match self.st.doc.redo() {
            Some(l) => self.st.status = format!("Rétabli : {l}"),
            None => self.st.status = "Rien à rétablir".into(),
        }
        self.clean_selection();
    }

    fn clean_selection(&mut self) {
        let p = &self.st.doc.project;
        self.st.selection.retain(|id| edit::locate(p, *id).is_some());
        if self.st.trim_edge.is_some_and(|(id, _)| edit::locate(p, id).is_none()) {
            self.st.trim_edge = None;
        }
        if self.st.pancrop.is_some_and(|id| edit::video_event(p, id).is_none()) {
            self.st.pancrop = None;
        }
        if let Some((k, t)) = self.st.selected_track {
            let n = match k {
                Kind::Video => p.video_tracks.len(),
                Kind::Audio => p.audio_tracks.len(),
            };
            if t >= n {
                self.st.selected_track = None;
            }
        }
    }

    fn menu_bar(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        // Une entrée de menu : son texte, la touche de la commande, et la commande elle-même.
        let item = |ui: &mut egui::Ui, text: &str, cmd: Cmd| ui.button(format!("{text}\t{}", keys::key_of(cmd))).clicked();
        let mut run: Option<Cmd> = None;
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("Fichier", |ui| {
                for (text, cmd) in [("Nouveau…", Cmd::NewProject), ("Ouvrir…", Cmd::Open)] {
                    if item(ui, text, cmd) {
                        run = Some(cmd);
                    }
                }
                if ui.button("Projet de démonstration").clicked() {
                    self.request(Pending::Demo, &ctx);
                }
                if item(ui, "Fermer le projet", Cmd::CloseProject) {
                    run = Some(Cmd::CloseProject);
                }
                ui.separator();
                for (text, cmd) in [("Enregistrer", Cmd::Save), ("Enregistrer sous…", Cmd::SaveAs), ("Enregistrer une version", Cmd::SaveVersion)] {
                    if item(ui, text, cmd) {
                        run = Some(cmd);
                    }
                }
                ui.separator();
                for (text, cmd) in [("Importer un média…", Cmd::Import), ("Exporter la vidéo…", Cmd::Export)] {
                    if item(ui, text, cmd) {
                        run = Some(cmd);
                    }
                }
                ui.separator();
                if item(ui, "Propriétés du projet…", Cmd::ProjectProperties) {
                    self.st.show_tab(Tab::Project);
                }
                ui.separator();
                if ui.button("Quitter\tAlt+F4").clicked() {
                    self.request(Pending::Quit, &ctx);
                }
            });
            ui.menu_button("Édition", |ui| {
                let undo = self.st.doc.history.undo_label().map(|l| format!("Annuler « {l} »\tCtrl+Z"));
                if ui.add_enabled(undo.is_some(), egui::Button::new(undo.unwrap_or("Annuler\tCtrl+Z".into()))).clicked() {
                    self.undo();
                }
                let redo = self.st.doc.history.redo_label().map(|l| format!("Rétablir « {l} »\tCtrl+Y"));
                if ui.add_enabled(redo.is_some(), egui::Button::new(redo.unwrap_or("Rétablir\tCtrl+Y".into()))).clicked() {
                    self.redo();
                }
                ui.separator();
                for (text, cmd) in [("Couper", Cmd::Cut), ("Copier", Cmd::Copy), ("Coller", Cmd::Paste), ("Coller en insérant", Cmd::PasteInsert), ("Supprimer", Cmd::Delete)] {
                    if item(ui, text, cmd) {
                        run = Some(cmd);
                    }
                }
                ui.separator();
                for (text, cmd) in [("Tout sélectionner", Cmd::SelectAll), ("Ne rien sélectionner", Cmd::SelectNone)] {
                    if item(ui, text, cmd) {
                        run = Some(cmd);
                    }
                }
                ui.separator();
                for (text, cmd) in [("Fractionner au curseur", Cmd::Split), ("Rogner à la région", Cmd::TrimToRegion), ("Grouper", Cmd::Group), ("Sortir du groupe", Cmd::Ungroup), ("Défaire tout le groupe", Cmd::ClearGroup)] {
                    if item(ui, text, cmd) {
                        run = Some(cmd);
                    }
                }
                ui.separator();
                ui.menu_button(format!("Édition ondulante\t{}", keys::key_of(Cmd::Ripple)), |ui| self.ripple_menu(ui));
                ui.checkbox(&mut self.st.snapping, format!("Magnétisme (Maj pour l'ignorer)\t{}", keys::key_of(Cmd::Snapping)));
            });
            ui.menu_button("Insertion", |ui| {
                for (text, cmd) in [("Piste vidéo", Cmd::InsertVideoTrack), ("Piste audio", Cmd::InsertAudioTrack), ("Repère", Cmd::Marker)] {
                    if item(ui, text, cmd) {
                        run = Some(cmd);
                    }
                }
            });
            ui.menu_button("Affichage", |ui| {
                for (text, cmd) in [("Tout le projet", Cmd::ZoomAll), ("Zoom avant", Cmd::ZoomIn), ("Zoom arrière", Cmd::ZoomOut), ("Centrer sur le curseur", Cmd::CenterCursor), ("Aller à…", Cmd::GoTo)] {
                    if item(ui, text, cmd) {
                        run = Some(cmd);
                    }
                }
                ui.separator();
                ui.checkbox(&mut self.timeline.show_buttons, format!("Boutons des événements\t{}", keys::key_of(Cmd::ToggleEventButtons)));
                ui.checkbox(&mut self.timeline.show_waves, format!("Formes d'onde\t{}", keys::key_of(Cmd::ToggleWaveforms)));
                ui.checkbox(&mut self.timeline.show_envs, format!("Enveloppes\t{}", keys::key_of(Cmd::ToggleEnvelopes)));
                ui.separator();
                if item(ui, "Couleur", Cmd::ShowColor) {
                    self.st.show_tab(Tab::Color);
                    ui.close();
                }
                if item(ui, "Oscilloscopes", Cmd::ShowScopes) {
                    self.st.show_tab(Tab::Scopes);
                    ui.close();
                }
                if item(ui, "Capturer l'aperçu dans la galerie", Cmd::GalleryCapture) {
                    run = Some(Cmd::GalleryCapture);
                    ui.close();
                }
                if item(ui, "Aperçu RAM (région, ou 10 s au curseur)", Cmd::RamPreview) {
                    run = Some(Cmd::RamPreview);
                    ui.close();
                }
                let mut compare = self.st.compare.is_some() && self.st.compare_ref.is_none();
                if ui.checkbox(&mut compare, "Comparer avant / après").changed() {
                    self.st.compare_ref = None;
                    self.st.compare = compare.then_some(self.st.compare.unwrap_or(0.5));
                }
                ui.checkbox(&mut self.st.zebra, "Zébras (hautes lumières écrêtées)");
            });
            ui.menu_button("Fenêtres", |ui| {
                let screen = ui.ctx().viewport_rect();
                self.dock.windows_menu(ui, screen);
            });
            ui.menu_button("Aide", |ui| {
                if item(ui, "Raccourcis clavier et souris", Cmd::Help) {
                    self.help = true;
                    ui.close();
                }
                ui.separator();
                self.updater.help_menu(ui);
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                self.edit_buttons(ui);
                self.updater.badge(ui);
            });
        });
        if let Some(cmd) = run {
            self.run_cmd(cmd, &ctx);
        }
    }

    /// Barre sous l'aperçu : lecture, temps, qualité, et à droite les infos du rendu.
    fn transport(&mut self, ui: &mut egui::Ui, frame: i64) {
        let rate = self.st.doc.project.settings.frame_rate;
        ui.horizontal(|ui| {
            let playing = self.playback.is_playing();
            if icon_button(ui, if playing { Icon::Pause } else { Icon::Play }, false).on_hover_text("Lecture / arrêt (Espace)").clicked() {
                self.toggle_play();
            }
            if icon_button(ui, Icon::Stop, false).on_hover_text("Arrêter et revenir au début de la lecture (Échap)").clicked() && playing {
                self.toggle_play();
            }
            if icon_button(ui, Icon::ToStart, false).on_hover_text("Début du projet (Ctrl+Origine ou W)").clicked() {
                self.st.set_cursor(Time::ZERO);
            }
            if icon_button(ui, Icon::ToEnd, false).on_hover_text("Fin du projet (Ctrl+Fin)").clicked() {
                self.st.set_cursor(self.st.doc.project.duration());
            }
            if icon_button(ui, Icon::Loop, self.loop_playback).on_hover_text("Lecture en boucle (Q) : de la région de rendu, s'il y en a une").clicked() {
                self.loop_playback ^= true;
            }
            ui.separator();
            ui.label(egui::RichText::new(rate.timecode(self.st.cursor)).monospace().size(20.0).color(Color32::from_rgb(255, 150, 60)));
            ui.label(egui::RichText::new(format!("/ {}", rate.timecode(self.st.doc.project.duration()))).monospace().color(Color32::GRAY));
            let speed = self.playback.speed();
            if playing && speed != 1.0 {
                let arrows = if speed < 0.0 { "◀◀" } else { "▶▶" };
                ui.label(egui::RichText::new(format!("{arrows} {}", speed_label(speed))).monospace().strong().color(Color32::from_rgb(120, 200, 255)))
                    .on_hover_text("Navette (J / K / L)");
            }
            ui.separator();
            ui.label("Qualité :");
            egui::ComboBox::from_id_salt("qualite").selected_text(self.quality.label()).show_ui(ui, |ui| {
                for q in QualityMode::ALL {
                    ui.selectable_value(&mut self.quality, q, q.label());
                }
            });
            self.engine_choice(ui);
            let s = &self.st.doc.project.settings;
            let info = format!(
                "{}×{} · {} im/s · image {frame}{} · {:.0} ms/image ({})",
                s.width,
                s.height,
                fps_label(rate),
                if self.preview.in_ram(frame) {
                    " (RAM)"
                } else if self.preview.is_ready(frame) {
                    ""
                } else {
                    " (rendu…)"
                },
                self.preview.last_ms,
                if self.preview.last_gpu { "GPU" } else { "CPU" }
            );
            let hdr = s.hdr;
            let ram = self.preview.ram_status();
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(r) = ram {
                    let text = if r.building { format!("RAM {} %", r.ready * 100 / r.total.max(1)) } else { format!("RAM ✔ {} im", r.ready) };
                    ui.label(egui::RichText::new(text).size(12.0).strong().color(Color32::from_rgb(120, 220, 150)))
                        .on_hover_text(format!("Aperçu RAM (Maj+B) : {} images prêtes sur {}, {} Mo.\nToute modification du projet l'efface.", r.ready, r.total, r.bytes >> 20));
                }
                if let Some(h) = hdr {
                    ui.label(egui::RichText::new(h.label()).size(12.0).strong().color(Color32::from_rgb(255, 196, 120)))
                        .on_hover_text("Projet HDR : sur cet écran SDR, les hautes lumières au-delà du blanc sont adoucies dans l'aperçu.\nLes oscilloscopes et l'export gardent l'image entière.\nRéglage : propriétés du projet (Alt+Entrée).");
                }
                ui.add(egui::Label::new(egui::RichText::new(info).size(12.0).color(Color32::GRAY)).truncate());
            });
        });
    }

    /// Choix du moteur de rendu : carte graphique (GPU) ou processeur (CPU).
    fn engine_choice(&mut self, ui: &mut egui::Ui) {
        let (ready, about) = self.gpu.status();
        let on = self.gpu.enabled.load(std::sync::atomic::Ordering::Relaxed);
        let shown = match (on, ready) {
            (false, _) => "CPU",
            (true, true) => "GPU",
            (true, false) if self.gpu.opening() => "GPU (ouverture…)",
            (true, false) => "GPU (indisponible)",
        };
        let hover = format!(
            "Moteur de rendu de l'aperçu et de l'export.\nCarte graphique : {about}\n\nLes deux moteurs donnent la même image ; la carte graphique est bien plus rapide.\nCe qu'elle ne sait pas encore calculer (couches de correction, code temporel) passe par le processeur."
        );
        let mut choice = on;
        egui::ComboBox::from_id_salt("moteur").selected_text(shown).show_ui(ui, |ui| {
            ui.selectable_value(&mut choice, true, "Carte graphique (GPU)");
            ui.selectable_value(&mut choice, false, "Processeur (CPU)");
        })
        .response
        .on_hover_text(hover);
        if choice != on {
            self.gpu.enabled.store(choice, std::sync::atomic::Ordering::Relaxed);
            self.updater.set_gpu(choice);
            // Même image : seule la vitesse change, on recalcule pour la montrer.
            self.preview.invalidate();
        }
    }

    /// Magnétisme, annuler et rétablir : à droite de la barre de menus.
    fn edit_buttons(&mut self, ui: &mut egui::Ui) {
        let redo = self.st.doc.history.redo_label().map(|l| format!("Rétablir « {l} »  (Ctrl+Y)")).unwrap_or_else(|| "Rien à rétablir".into());
        if ui.add_enabled(self.st.doc.history.redo_label().is_some(), egui::Button::new("↷")).on_hover_text(redo).clicked() {
            self.redo();
        }
        let undo = self.st.doc.history.undo_label().map(|l| format!("Annuler « {l} »  (Ctrl+Z)")).unwrap_or_else(|| "Rien à annuler".into());
        if ui.add_enabled(self.st.doc.history.undo_label().is_some(), egui::Button::new("↶")).on_hover_text(undo).clicked() {
            self.undo();
        }
        ui.separator();
        ui.toggle_value(&mut self.st.snapping, "🧲 Magnétisme").on_hover_text("Accroche aux bords, au curseur et aux repères (Maj pour l'ignorer)");
        let on = self.st.ripple.is_on();
        let resp = ui
            .selectable_label(on, "⇶ Ondulation")
            .on_hover_text(format!("Édition ondulante (Ctrl+L) : {}\nSupprimer referme le trou, rogner ou déplacer entraîne la suite, poser un média l'insère.\nClic droit : portée", self.st.ripple.label().to_lowercase()));
        if resp.clicked() {
            self.st.toggle_ripple();
        }
        resp.context_menu(|ui| self.ripple_menu(ui));
    }

    /// Choix de la portée de l'édition ondulante.
    fn ripple_menu(&mut self, ui: &mut egui::Ui) {
        for mode in [edit::Ripple::Off, edit::Ripple::Tracks, edit::Ripple::All] {
            if ui.radio(self.st.ripple == mode, mode.label()).clicked() {
                self.st.set_ripple(mode);
                ui.close();
            }
        }
    }

    fn preview_panel(&mut self, ui: &mut egui::Ui) {
        let rate = self.st.doc.project.settings.frame_rate;
        let s = &self.st.doc.project.settings;
        let (w, h) = (s.width as f32, s.height as f32);
        let frame = rate.frame_at(snap_to_frame(self.st.cursor, rate));
        let avail = ui.available_rect_before_wrap();
        // Sous l'image : la barre de transport (lecture, temps, qualité).
        let bar_h = 34.0;
        let (area, _) = ui.allocate_exact_size(egui::vec2(avail.width(), (avail.height() - bar_h).max(40.0)), egui::Sense::hover());
        ui.painter().rect_filled(area, 0.0, Color32::from_rgb(12, 12, 14));
        let k = (area.width() / w).min(area.height() / h);
        let img = egui::Rect::from_center_size(area.center(), egui::vec2(w * k, h * k));
        let ctx = ui.ctx().clone();
        if let Some(tex) = self.preview.texture(&ctx, frame) {
            ui.painter().image(tex.id(), img, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
        }
        if self.dock.is_visible(Tab::Color) {
            crate::layers_ui::window_overlay(ui, &mut self.st, img, area);
        }
        self.color_overlays(ui, img);
        ui.add_space(5.0);
        self.transport(ui, frame);
    }

    /// Par-dessus l'aperçu : zébras, rideau avant / après, pipette.
    fn color_overlays(&mut self, ui: &mut egui::Ui, img: egui::Rect) {
        let ctx = ui.ctx().clone();
        let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
        if self.st.zebra {
            if let Some((stamp, image)) = self.preview.shown() {
                // En HDR, les zébras lisent le signal de l'image (ce qui touche la crête).
                let hdr = self.st.doc.project.settings.hdr;
                let levels = self.preview.shown_signal().filter(|_| hdr.is_some()).unwrap_or(image);
                let tex = self.scopes.zebra(&ctx, stamp, levels, scopes::zebra_threshold(hdr.as_ref()));
                ui.painter().image(tex.id(), img, uv, Color32::WHITE);
            }
        }
        if let Some(f) = self.st.compare {
            let x = img.left() + f * img.width();
            if let Some(r) = &self.st.compare_ref {
                // Image de la galerie à gauche du rideau, à ses proportions.
                let left = egui::Rect::from_min_max(img.min, egui::pos2(x, img.max.y));
                let painter = ui.painter().with_clip_rect(left.intersect(ui.clip_rect()));
                painter.rect_filled(left, 0.0, Color32::BLACK);
                let (w, h) = (r.size[0] as f32, r.size[1] as f32);
                let k = (img.width() / w).min(img.height() / h);
                painter.image(r.texture.id(), egui::Rect::from_center_size(img.center(), egui::vec2(w * k, h * k)), uv, Color32::WHITE);
            }
            let grip = egui::Rect::from_center_size(egui::pos2(x, img.center().y), egui::vec2(16.0, img.height()));
            let resp = ui.interact(grip, ui.scope_id().with("rideau avant-apres"), egui::Sense::drag());
            if resp.hovered() || resp.dragged() {
                ctx.set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
            }
            if resp.dragged() {
                if let Some(p) = resp.interact_pointer_pos() {
                    self.st.compare = Some(((p.x - img.left()) / img.width()).clamp(0.0, 1.0));
                }
            }
            let painter = ui.painter();
            painter.line_segment([egui::pos2(x, img.top()), egui::pos2(x, img.bottom())], egui::Stroke::new(2.0, Color32::from_white_alpha(230)));
            painter.circle(egui::pos2(x, img.center().y), 7.0, Color32::from_rgb(40, 42, 50), egui::Stroke::new(2.0, Color32::WHITE));
            let (left, right) = if self.st.compare_ref.is_some() { ("Référence", "Plan") } else { ("Avant", "Après") };
            for (text, pos, align) in [(left, img.left_top() + egui::vec2(8.0, 8.0), egui::Align2::LEFT_TOP), (right, img.right_top() + egui::vec2(-8.0, 8.0), egui::Align2::RIGHT_TOP)] {
                let galley = painter.layout_no_wrap(text.to_owned(), egui::FontId::proportional(12.5), Color32::WHITE);
                let r = align.anchor_size(pos, galley.size());
                painter.rect_filled(r.expand2(egui::vec2(5.0, 2.0)), 3.0, Color32::from_black_alpha(160));
                painter.galley(r.min, galley, Color32::WHITE);
            }
        }
        if let Some(pick) = self.st.pick {
            let resp = ui.interact(img, ui.scope_id().with("pipette"), egui::Sense::click());
            if resp.hovered() {
                ctx.set_cursor_icon(egui::CursorIcon::Crosshair);
            }
            if resp.clicked() {
                if let (Some(p), Some((_, image))) = (resp.interact_pointer_pos(), self.preview.shown()) {
                    let rgb = scopes::sample(image, (p.x - img.left()) / img.width(), (p.y - img.top()) / img.height());
                    // En HDR, l'aperçu est adouci : on retrouve la couleur de l'image.
                    let rgb = self.st.doc.project.settings.hdr.map_or(rgb, |h| h.from_sdr(rgb));
                    color_ui::picked(&mut self.st, pick, rgb);
                }
                self.st.pick = None;
            }
        }
    }

    /// Premier média d'un projet neuf (comme Vegas) : régler le projet sur lui ? Entrée : oui ;
    /// Échap ou clic à côté : garder les réglages.
    fn match_dialog(&mut self, ctx: &egui::Context) {
        let Some(offer) = &self.match_offer else { return };
        if self.pending.is_some() {
            return;
        }
        let s = &self.st.doc.project.settings;
        let mut choice = None;
        let modal = egui::Modal::new(egui::Id::unique("adapter-projet")).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.heading("Régler le projet sur ce média ?");
            let what = match offer.rate {
                Some(r) => format!("vidéo {}×{} à {} im/s", offer.width, offer.height, fps_label(r)),
                None => format!("image {}×{}", offer.width, offer.height),
            };
            ui.label(format!("« {} » : {what}.", offer.name));
            ui.label(format!("Projet actuel : {}×{} à {} im/s.", s.width, s.height, fps_label(s.frame_rate)));
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Régler le projet").clicked() {
                    choice = Some(true);
                }
                if ui.button("Garder les réglages").clicked() {
                    choice = Some(false);
                }
            });
        });
        if ctx.input(|i| i.key_pressed(Key::Enter)) {
            choice = Some(true);
        } else if modal.should_close() {
            choice = Some(false);
        }
        if let Some(accept) = choice {
            self.answer_match(accept);
        }
    }

    /// Réponse à la proposition de régler le projet sur son premier média.
    fn answer_match(&mut self, accept: bool) {
        let Some(offer) = self.match_offer.take() else { return };
        if !accept {
            self.st.status = "Réglages du projet conservés (Ctrl+K pour les changer)".into();
            return;
        }
        let rate = offer.rate.unwrap_or(self.st.doc.project.settings.frame_rate);
        self.st.doc.edit("Régler le projet sur le média", |p| {
            p.settings.width = offer.width;
            p.settings.height = offer.height;
            p.settings.frame_rate = rate;
        });
        self.st.status = format!("Projet réglé sur {}×{} à {} im/s, comme « {} »", offer.width, offer.height, fps_label(rate), offer.name);
    }

    fn close_dialog(&mut self, ctx: &egui::Context) {
        let Some(_) = &self.pending else { return };
        let mut choice = None;
        egui::Modal::new(egui::Id::unique("enregistrer?")).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.heading("Enregistrer les modifications ?");
            ui.label(format!("« {} » a été modifié.", self.st.doc.title()));
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Enregistrer").clicked() {
                    choice = Some(0);
                }
                if ui.button("Ne pas enregistrer").clicked() {
                    choice = Some(1);
                }
                if ui.button("Annuler").clicked() {
                    choice = Some(2);
                }
            });
        });
        match choice {
            Some(0) => {
                if self.save(false) {
                    let a = self.pending.take().expect("action");
                    self.run(a, ctx);
                }
            }
            Some(1) => {
                let a = self.pending.take().expect("action");
                // On repart d'un document propre : l'action n'est plus bloquée.
                self.st.doc = Document::new(self.st.doc.project.clone());
                self.run(a, ctx);
            }
            Some(2) => self.pending = None,
            _ => {}
        }
    }
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw: &mut egui::RawInput) {
        let Some(c) = &mut self.capture else { return };
        // Seuls les gestes du script comptent : la vraie souris (et le vrai clavier) de qui se
        // sert du PC pendant la vérification ne doivent pas déplacer le pointeur simulé.
        raw.events.retain(|e| {
            !matches!(
                e,
                egui::Event::PointerMoved(_)
                    | egui::Event::MouseMoved(_)
                    | egui::Event::PointerButton { .. }
                    | egui::Event::PointerGone
                    | egui::Event::MouseWheel { .. }
                    | egui::Event::Key { .. }
                    | egui::Event::Text(_)
                    | egui::Event::ModifiersChanged(_)
                    | egui::Event::Copy
                    | egui::Event::Cut
                    | egui::Event::Paste(_)
                    | egui::Event::Zoom(_)
                    | egui::Event::Touch { .. }
            )
        });
        // Fichiers « glissés depuis l'Explorateur » : ils survolent la fenêtre à chaque image.
        raw.hovered_files = c.files.iter().map(|p| egui::HoveredFile { path: Some(p.clone()), ..Default::default() }).collect();
        if c.frames < 20 {
            return;
        }
        let Some(step) = c.script.pop_front() else { return };
        let w: Vec<&str> = step.split_whitespace().collect();
        let num = |i: usize| w.get(i).and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.0);
        let pos = egui::pos2(num(1), num(2));
        match w.first().copied() {
            Some("move") => raw.events.push(egui::Event::PointerMoved(pos)),
            Some("down" | "up" | "rdown" | "rup") => {
                let button = if w[0].starts_with('r') { egui::PointerButton::Secondary } else { egui::PointerButton::Primary };
                raw.events.push(egui::Event::PointerMoved(pos));
                raw.events.push(egui::Event::PointerButton { pos, button, pressed: w[0].ends_with("down"), modifiers: c.modifiers });
            }
            Some("drag") => {
                // drag X0 Y0 X1 Y1 N : appui, N déplacements, relâchement (sur N+2 images).
                let (x1, y1, n) = (num(3), num(4), num(5).max(1.0) as usize);
                let mut steps = vec![format!("down {} {}", pos.x, pos.y)];
                for k in 1..=n {
                    let t = k as f32 / n as f32;
                    steps.push(format!("move {} {}", pos.x + (x1 - pos.x) * t, pos.y + (y1 - pos.y) * t));
                }
                steps.push(format!("up {x1} {y1}"));
                for s in steps.into_iter().rev() {
                    c.script.push_front(s);
                }
            }
            Some("mods") => {
                c.modifiers = Modifiers { ctrl: w.contains(&"ctrl"), command: w.contains(&"ctrl"), shift: w.contains(&"shift"), alt: w.contains(&"alt"), ..Modifiers::NONE };
                raw.events.push(egui::Event::ModifiersChanged(c.modifiers));
            }
            // numpad N : chiffre N du pavé numérique ; key N : celui du clavier principal.
            Some(step @ ("key" | "numpad")) => {
                if let Some(d) = w.get(1).and_then(|k| k.parse::<u8>().ok()).filter(|d| *d <= 9) {
                    keys::simulate_pad(d, step == "numpad");
                }
                if let Some(key) = w.get(1).and_then(|k| Key::from_name(k)) {
                    for pressed in [true, false] {
                        raw.events.push(egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: c.modifiers });
                    }
                }
            }
            // keydown / keyup NOM : touche maintenue puis relâchée (K + L…).
            Some(step @ ("keydown" | "keyup")) => {
                if let Some(key) = w.get(1).and_then(|k| Key::from_name(k)) {
                    raw.events.push(egui::Event::Key { key, physical_key: None, pressed: step == "keydown", repeat: false, modifiers: c.modifiers });
                }
            }
            Some("text") => raw.events.push(egui::Event::Text(w[1..].join(" "))),
            Some("wheel") => {
                // wheel X Y CRANS : molette (avec les modificateurs en cours) au point X Y.
                raw.events.push(egui::Event::PointerMoved(pos));
                raw.events.push(egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Line, delta: egui::vec2(0.0, num(3)), modifiers: c.modifiers, phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Wheel });
            }
            Some("wait") => {
                for _ in 1..num(1) as usize {
                    c.script.push_front("noop".into());
                }
            }
            Some("shot") => c.shot = w.get(1).map(PathBuf::from),
            // hoverfile X Y CHEMIN… : des fichiers de l'Explorateur survolent la fenêtre en X Y ;
            // dropfile : on les lâche là.
            Some("hoverfile") => {
                c.files = w.iter().skip(3).map(PathBuf::from).collect();
                c.file_pos = Some(pos);
                raw.hovered_files = c.files.iter().map(|p| egui::HoveredFile { path: Some(p.clone()), ..Default::default() }).collect();
            }
            Some("dropfile") => {
                raw.hovered_files.clear();
                raw.dropped_files = std::mem::take(&mut c.files).into_iter().map(|p| Arc::new(ScriptedFile(p)) as egui::DroppedFileHandle).collect();
            }
            _ => {}
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();

        // Fermeture de la fenêtre : demander s'il faut enregistrer.
        if ctx.input(|i| i.viewport().close_requested()) && !self.allow_close && self.st.doc.is_dirty() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.pending = Some(Pending::Quit);
        }
        // Fichiers glissés depuis l'Explorateur : leur fantôme sur la timeline pendant le survol ;
        // lâchés sur les pistes, ils s'y posent (ailleurs, ils rejoignent les médias du projet).
        let scripted = self.capture.as_ref().and_then(|c| c.file_pos);
        self.timeline.file_drag = self.files.hover(&ctx).map(|d| file_drop::FileDrag { pos: scripted.or(d.pos), ..d });
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).filter(|p| !p.as_os_str().is_empty()).collect());
        if !dropped.is_empty() {
            let spot = scripted.or_else(|| file_drop::pointer(&ctx)).and_then(|p| self.timeline.drop_spot(&self.st.doc.project, p));
            self.import_files(dropped, &ctx, spot);
        }
        if let Some(paths) = self.st.import.take() {
            self.import_files(paths, &ctx, None);
        }
        if self.pending.is_none() && self.match_offer.is_none() {
            self.shortcuts(&ctx);
        }

        // Lecture : la position vient de l'horloge audio.
        if self.playback.is_playing() {
            if self.st.cursor_moved {
                // L'utilisateur a cliqué ailleurs pendant la lecture : on repart de là, même vitesse.
                self.start_play(self.st.cursor, self.playback.speed());
            }
            let t = self.playback.position();
            let speed = self.playback.speed();
            // En boucle, une région de rendu se répète ; une région qui vient d'être tracée se
            // lit jusqu'à sa fin ; sinon tout le projet.
            let region = self.st.region.filter(|_| self.loop_playback || self.st.region_play);
            let (loop_start, end) = region.unwrap_or((Time::ZERO, self.st.doc.project.duration()));
            if speed < 0.0 && t <= loop_start {
                // Marche arrière : au début (de la région), on s'arrête, ou on boucle par la fin.
                if self.loop_playback {
                    self.start_play(end, speed);
                } else {
                    self.playback.stop();
                    self.st.cursor = loop_start;
                }
            } else if speed > 0.0 && t >= end {
                if self.loop_playback {
                    self.start_play(loop_start, speed);
                } else if region.is_some() {
                    // Fin de la région : retour à son début, prête à être relue.
                    self.playback.stop();
                    self.st.cursor = loop_start;
                } else {
                    self.playback.stop();
                    self.st.cursor = end;
                }
            } else {
                self.st.cursor = t;
            }
            self.timeline.follow(self.st.cursor, speed < 0.0);
            ctx.request_repaint();
        }
        self.st.cursor_moved = false;

        // ---- Panneaux --------------------------------------------------------------------------
        egui::Panel::top("menus").show(ui, |ui| {
            self.menu_bar(ui);
        });
        egui::Panel::bottom("etat").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(&self.st.status).size(12.0));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let n = self.st.doc.history.len();
                    ui.label(egui::RichText::new(format!("{n} étape(s) d'historique")).size(12.0).color(Color32::GRAY));
                });
            });
        });
        egui::Panel::bottom("timeline").resizable(true).default_size(330.0).min_size(160.0).show(ui, |ui| {
            if self.fit {
                self.timeline.zoom_to_fit(&self.st.doc.project);
                self.fit = false;
            }
            self.timeline.show(ui, &mut self.st);
        });
        // Vu-mètres : crêtes du son joué depuis l'image précédente.
        if self.mixer.update(&self.playback.take_levels()) {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
        {
            let mut panels = Panels { st: &mut self.st, pancrop: &mut self.pancrop, mixer: &mut self.mixer, color: &mut self.color, scopes: &mut self.scopes, gallery: &mut self.gallery, preview: &self.preview };
            let mut show = |ui: &mut egui::Ui, tab: Tab| panels.show(ui, tab);
            self.dock.side_panels(ui, &mut show);
        }
        let center = egui::CentralPanel::default().show(ui, |ui| self.preview_panel(ui)).response.rect;
        self.dock.center_targets(center);
        {
            let mut panels = Panels { st: &mut self.st, pancrop: &mut self.pancrop, mixer: &mut self.mixer, color: &mut self.color, scopes: &mut self.scopes, gallery: &mut self.gallery, preview: &self.preview };
            let mut show = |ui: &mut egui::Ui, tab: Tab| panels.show(ui, tab);
            self.dock.floating_windows(&ctx, &mut show);
        }
        // Panneaux demandés pendant l'image (icônes des clips, Ctrl+K…), dépôt d'un onglet glissé.
        let screen = ctx.viewport_rect();
        for (tab, toggle) in std::mem::take(&mut self.st.tab_requests) {
            if toggle {
                self.dock.toggle_tab(tab, screen);
            } else {
                self.dock.show_tab(tab, screen);
            }
            ctx.request_repaint();
        }
        self.dock.finish(&ctx);

        // Fin de geste : enregistrer la modification en direct dans l'historique.
        let idle = ctx.input(|i| !i.pointer.any_down()) && !ctx.egui_wants_keyboard_input();
        if idle {
            if let Some(label) = self.st.live_label.take() {
                self.st.doc.checkpoint(label);
            }
            self.remember_region();
        }
        self.cursor_preview();
        self.clean_selection();
        self.dock.save_if_changed(idle);

        // Contenu modifié → runtime, aperçu et audio à jour (le suivi de mouvement lit les
        // médias du runtime, et ses images suivies entrent dans le projet).
        self.st.sync_runtime();
        crate::tracker::poll(&mut self.st, &ctx);
        let revision = self.st.doc.revision();
        let project = self.project_arc();
        let rt = self.st.rt.clone();
        for r in std::mem::take(&mut self.st.gallery_requests) {
            self.gallery.request(r, &mut self.st, project.clone(), rt.clone(), &ctx);
        }
        self.gallery.poll(&mut self.st, &ctx);
        if self.st.compare.is_none() {
            self.st.compare_ref = None;
        }
        self.export.show(&ctx, &mut self.st, || (project.clone(), rt.clone()));
        if self.playback.is_playing() {
            self.playback.update(project.clone(), rt.clone());
        }
        let mask_view = crate::layers_ui::mask_view(&self.st, self.dock.is_visible(Tab::Color));
        // Comparaison avec une image de la galerie : le rendu est entier, l'image est posée par-dessus.
        let compare = self.st.compare.filter(|_| self.st.compare_ref.is_none());
        let quality = Quality { compare, mask_view, ..self.quality.quality() };
        self.preview.set_content(revision, quality, || (project, rt));
        let rate = self.st.doc.project.settings.frame_rate;
        let current = rate.frame_at(snap_to_frame(self.st.cursor, rate));
        let frames: Vec<i64> = if self.playback.is_playing() {
            // L'écran n'affiche pas plus de ~120 images par seconde : à 1000 im/s, on ne calcule
            // qu'une image sur 9, sur une grille fixe pour que le cache serve d'une image à l'autre.
            // En navette rapide, on saute d'autant plus d'images ; en arrière, on prépare celles d'avant.
            let speed = self.playback.speed();
            let step = preview_step(rate, speed);
            let base = current.div_euclid(step) * step;
            let dir = if speed < 0.0 { -1 } else { 1 };
            (0..24).map(|k| base + dir * k * step).filter(|f| *f >= 0).collect()
        } else {
            vec![current]
        };
        self.preview.request(&frames);
        self.ram_preview_poll();

        // Région et curseur partent avec le projet ; une région changée le marque « modifié ».
        self.st.doc.view = document::View { region: self.st.region, cursor: self.st.cursor };
        // Titre et sauvegarde automatique (toutes les 30 s s'il y a du nouveau).
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(format!("{} — Rustyveg", self.st.doc.title())));
        if self.st.doc.is_dirty() && self.autosave.1 != (revision, self.st.region) && self.autosave.0.elapsed() > Duration::from_secs(30) && idle {
            if let Err(e) = self.st.doc.autosave() {
                self.st.status = format!("Sauvegarde automatique impossible : {e}");
            }
            self.autosave = (Instant::now(), (revision, self.st.region));
        }

        self.help_window(&ctx);
        self.goto_window(&ctx);
        self.close_dialog(&ctx);
        self.match_dialog(&ctx);
        if let Some(update::Action::Install(setup)) = self.updater.show(&ctx) {
            self.request(Pending::Update(setup), &ctx);
        }
        self.capture_step(&ctx, current);
    }
}

/// Ce dont les panneaux ancrables ont besoin.
struct Panels<'a> {
    st: &'a mut State,
    pancrop: &'a mut PanCropEditor,
    mixer: &'a mut Mixer,
    color: &'a mut ColorPanel,
    scopes: &'a mut Scopes,
    gallery: &'a mut Gallery,
    preview: &'a Preview,
}

impl Panels<'_> {
    /// Contenu d'un panneau ancrable.
    fn show(&mut self, ui: &mut egui::Ui, tab: Tab) {
        let st = &mut *self.st;
        match tab {
            Tab::Media | Tab::Effects | Tab::Transitions | Tab::AudioFx => panels::show(ui, st, tab),
            Tab::Properties => inspector::show(ui, st),
            Tab::Mixer => self.mixer.show(ui, st),
            Tab::PanCrop => self.pancrop.panel(ui, st),
            Tab::Fx => inspector::fx_panel(ui, st),
            Tab::Project => inspector::project_panel(ui, st),
            Tab::Color => self.color.show(ui, st),
            Tab::Scopes => self.scopes.show(ui, st, self.preview.shown(), self.preview.shown_signal()),
            Tab::Gallery => self.gallery.show(ui, st),
        }
    }
}

/// Message d'ouverture d'un projet (avec l'historique retrouvé, s'il y en a un).
fn opened_status(path: &std::path::Path, d: &Document) -> String {
    match d.history.len() {
        0 => format!("Ouvert : {}", path.display()),
        n => format!("Ouvert : {}  ·  historique retrouvé : {n} étape(s), Ctrl+Z pour remonter", path.display()),
    }
}

fn demo_doc() -> Document {
    Document::new(rveg_engine::demo::build())
}

fn style(ctx: &egui::Context) {
    let mut v = egui::Visuals::dark();
    v.panel_fill = Color32::from_rgb(36, 38, 45);
    v.window_fill = Color32::from_rgb(40, 42, 50);
    v.extreme_bg_color = Color32::from_rgb(24, 25, 30);
    v.selection.bg_fill = Color32::from_rgb(70, 96, 170);
    ctx.set_visuals(v);
}

/// La souris, dans l'aide (F1) ; les raccourcis clavier viennent de `keys::BINDINGS`.
const MOUSE_HELP: &str = "Curseur : clic dans la règle ou la timeline ; glisser la tête de lecture
Sélection : clic ; Ctrl + clic = ajouter / retirer ; Maj + clic = plage (des pistes et des instants entre les deux)
Déplacer : glisser l'événement (Maj : sans magnétisme), aussi vers une autre piste
Rogner : glisser un bord (dans un chevauchement, la fin du clip recouvert passe devant)   ·   Débit (ralenti/accéléré) : Ctrl + glisser le bord droit
Fondus : tirer le coin supérieur d'un événement, puis glisser la barre jaune ; clic droit sur elle : sa courbe
Transition : superposer deux événements (fondu enchaîné) ; autre effet : le glisser du panneau dessus
Courbe d'un fondu ou d'une transition : clic droit dedans (linéaire, rapide, lente, douce, nette)
  par défaut, comme Vegas : douce pour l'image ; son : rapide à l'entrée, lente à la sortie, fondu enchaîné rapide
  (puissance constante entre deux sons différents ; douce garde le niveau d'un même son raccordé)
Glisser vers un bord de la timeline : elle défile (plus vite en s'éloignant)
Médias : les glisser du panneau « Médias du projet » ou de l'Explorateur Windows sur la timeline ; leur fantôme montre
  la place qu'ils prendront (image, son, durée), sur la piste visée ou sur de nouvelles pistes ; le premier média
  d'un projet neuf propose d'y régler le projet (taille, cadence)
Aperçu RAM (Maj+B) : la région (sinon 10 s au curseur) est calculée en mémoire, puis lue sans à-coups
Région de rendu : glisser dans le vide des pistes, la bande du haut, ou Ctrl + Maj + glisser sur un événement ;
  double-clic sur un clip : région sur tout le clip ;
  points bleus = ajuster ; double-clic dans la bande du haut = enlever ; une fois tracée, la tête de lecture est à son début et Espace la lit
  jusqu'à sa fin (« ▶ ») ; cliquer ailleurs : lecture normale
Vélocité : clic droit sur l'événement → enveloppe ; double-clic sur la ligne : point
  survol d'un point : sa vitesse ; clic droit dessus : taper la vitesse (Entrée), vitesses toutes faites, supprimer, courbe
Enveloppes de piste (V, P ou clic droit sur l'en-tête) : glisser la ligne = monter / descendre ; double-clic = point ;
  glisser un point ; clic droit = courbe, supprimer, masquer
Pan/Crop, effets et étalonnage d'un clip : ses icônes en haut à droite (panneaux « Pan/Crop », « Effets », « Couleur »)
Couleur : le clip sous le curseur (ou sélectionné), sa piste ou la sortie ; roues (Ctrl : réglage fin), courbes, LUT,
  couches secondaires et fenêtres (placées dans l'aperçu), suivi d'une fenêtre (Échap arrête) ; ◧ avant / après
Galerie : « Importer une image… » pour une référence ; double-clic = la comparer dans l'aperçu ; ≈ Égaliser
Pistes : M = muette, S = solo, FX = effets de la piste ; hauteur : glisser le bord inférieur de l'en-tête (double-clic : normale)
Panneaux : glisser un onglet par son titre pour le ranger ailleurs ou le détacher ; menu « Fenêtres » pour en rouvrir
Mixeur : faders en dB (double-clic : 0 dB ; Ctrl : réglage fin), vu-mètres, témoin de saturation (clic : éteint)
Moteur de rendu (sous l'aperçu, à côté de la qualité) : GPU = carte graphique, CPU = processeur ; même image, choix retenu
Molette : zoom   ·   Ctrl : pistes   ·   Maj : défiler   ·   Ctrl + Maj : curseur (ou bord en rognage au clavier) ;
  avec Alt en plus : image par image   ·   barre de défilement : double-clic = tout le projet
Échap pendant un glisser : annule le geste
Annuler : 300 étapes, gardées avec le projet à l'enregistrement";

impl App {
    /// Mode vérification : attend que l'aperçu soit prêt, enregistre une capture, puis quitte.
    fn capture_step(&mut self, ctx: &egui::Context, frame: i64) {
        let Some(c) = &mut self.capture else { return };
        c.frames += 1;
        ctx.request_repaint();
        if let Some(path) = c.shot.take() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |img| save_png(&path, &img))));
        }
        if !c.script.is_empty() {
            return;
        }
        // Un suivi en cours : on attend sa fin, puis l'aperçu de sa dernière image.
        if self.st.tracking.busy() {
            c.frames = 0;
            return;
        }
        if c.requested || c.frames < c.min_frames || (!self.preview.is_ready(frame) && c.frames < 600) || self.export.is_running() {
            return;
        }
        c.requested = true;
        self.allow_close = true;
        let path = c.path.clone();
        // État final du projet et de l'historique, pour vérifier les gestes simulés.
        let report = format!("{}\n// historique : {:?}\n// sélection : {:?}\n// curseur : {:.3} s\n// lecture : {}\n// région : {}\n// aperçu : {:.1} ms/image ({})\n// aperçu RAM : {}\n// état : {}\n", document::to_json(&self.st.doc.project), self.st.doc.history.labels().collect::<Vec<_>>(), self.st.selection, self.st.cursor.seconds(), if self.playback.is_playing() { format!("en cours ×{}", self.playback.speed()) } else { "arrêtée".to_owned() }, self.st.region.map_or("aucune".to_owned(), |(a, b)| format!("{:.3} → {:.3} s", a.seconds(), b.seconds())), self.preview.last_ms, self.quality.label(), self.preview.ram_status().map_or("aucun".to_owned(), |r| format!("{}/{} images ({}…{}){}{}", r.ready, r.total, r.first, r.last, if r.building { ", calcul en cours" } else { "" }, if r.full { ", mémoire pleine" } else { "" })), self.st.status);
        let _ = std::fs::write(path.with_extension("txt"), report);
        let ctx2 = ctx.clone();
        ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |img| {
            save_png(&path, &img);
            ctx2.send_viewport_cmd(egui::ViewportCommand::Close);
            ctx2.request_repaint();
        })));
    }
}

#[derive(Copy, Clone)]
enum Icon {
    Play,
    Pause,
    Stop,
    ToStart,
    ToEnd,
    Loop,
}

/// Bouton de transport dessiné (pas de dépendance aux polices d'icônes).
fn icon_button(ui: &mut egui::Ui, icon: Icon, active: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(32.0, 24.0), egui::Sense::click());
    let visuals = ui.style().interact_selectable(&resp, active);
    let p = ui.painter();
    p.rect(rect, 4.0, visuals.weak_bg_fill, visuals.bg_stroke, egui::StrokeKind::Inside);
    let c = rect.center();
    let col = if active { Color32::WHITE } else { visuals.fg_stroke.color };
    let tri = |dir: f32, x: f32| egui::Shape::convex_polygon(vec![egui::pos2(x - 4.0 * dir, c.y - 6.0), egui::pos2(x + 5.0 * dir, c.y), egui::pos2(x - 4.0 * dir, c.y + 6.0)], col, egui::Stroke::NONE);
    match icon {
        Icon::Play => {
            p.add(tri(1.0, c.x));
        }
        Icon::Pause => {
            for dx in [-3.5, 3.5] {
                p.rect_filled(egui::Rect::from_center_size(c + egui::vec2(dx, 0.0), egui::vec2(3.5, 12.0)), 0.0, col);
            }
        }
        Icon::Stop => {
            p.rect_filled(egui::Rect::from_center_size(c, egui::vec2(11.0, 11.0)), 1.0, col);
        }
        Icon::ToStart => {
            p.rect_filled(egui::Rect::from_center_size(c + egui::vec2(-6.0, 0.0), egui::vec2(2.5, 12.0)), 0.0, col);
            p.add(tri(-1.0, c.x + 1.5));
        }
        Icon::ToEnd => {
            p.rect_filled(egui::Rect::from_center_size(c + egui::vec2(6.0, 0.0), egui::vec2(2.5, 12.0)), 0.0, col);
            p.add(tri(1.0, c.x - 1.5));
        }
        Icon::Loop => {
            let r = 6.0;
            let pts: Vec<egui::Pos2> = (0..=20).map(|k| {
                let a = 0.4 + k as f32 / 20.0 * 5.2;
                c + egui::vec2(a.cos() * r, a.sin() * r)
            }).collect();
            let end = *pts.last().expect("points");
            p.add(egui::Shape::line(pts, egui::Stroke::new(1.8, col)));
            p.add(egui::Shape::convex_polygon(vec![end + egui::vec2(-1.0, -4.0), end + egui::vec2(4.5, 0.5), end + egui::vec2(-1.5, 3.5)], col, egui::Stroke::NONE));
        }
    }
    resp
}

fn save_png(path: &std::path::Path, img: &egui::ColorImage) {
    let [w, h] = img.resolution();
    let rgb: Vec<u8> = img.pixels().iter().flat_map(|p| [p.r(), p.g(), p.b()]).collect();
    if let Err(e) = std::fs::write(path, rveg_video::png::encode_rgb8(w as u32, h as u32, &rgb)) {
        eprintln!("capture : {e}");
    }
}
