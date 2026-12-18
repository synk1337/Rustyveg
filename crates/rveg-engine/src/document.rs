//! Fichier projet `.rveg`, sauvegarde atomique, sauvegarde automatique et historique.
//!
//! Format : JSON lisible, avec un en-tête `format` / `version`. Un fichier d'une version plus
//! récente est refusé avec un message clair plutôt que mal interprété.
//!
//! Sauvegarde **atomique** : le projet est écrit dans un fichier temporaire, vidé sur le disque,
//! puis renommé par-dessus l'ancien (l'ancien devient `.rveg.bak`). Une coupure de courant pendant
//! la sauvegarde laisse toujours un fichier valide.
//!
//! Annuler / rétablir : par instantanés du projet entier. Un projet pèse quelques kilo-octets à
//! quelques méga-octets ; c'est simple, sans cas particulier, et impossible à désynchroniser.
//!
//! L'historique est **enregistré avec le projet**, dans `projet.rveg.history` : à la réouverture,
//! Ctrl+Z remonte les étapes des séances précédentes. Sur disque, chaque état n'est décrit que
//! par sa différence avec le suivant (quelques lignes de JSON), pas en entier. Le fichier ne
//! sert que s'il correspond exactement au projet ouvert ; sinon il est ignoré.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use rveg_core::Time;

use crate::model::Project;

pub const FORMAT: &str = "rustyveg-project";
pub const VERSION: u32 = 1;
pub const EXTENSION: &str = "rveg";

/// Ce qui n'est pas le montage mais se retrouve à la réouverture : la région de rendu et la
/// position du curseur. Hors historique : comme dans Vegas, Ctrl+Z ne revient pas sur la région.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct View {
    /// Région de rendu (début, fin).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<(Time, Time)>,
    #[serde(default)]
    pub cursor: Time,
}

impl View {
    fn is_default(&self) -> bool {
        *self == View::default()
    }
}

#[derive(Serialize)]
struct FileOut<'a> {
    format: &'static str,
    version: u32,
    generator: String,
    project: &'a Project,
    #[serde(skip_serializing_if = "View::is_default")]
    view: &'a View,
}

#[derive(Deserialize)]
struct FileHeader {
    format: String,
    version: u32,
}

#[derive(Deserialize)]
struct FileIn {
    project: Project,
    #[serde(default)]
    view: View,
}

/// Projet → texte du fichier.
pub fn to_json(project: &Project) -> String {
    to_json_with_view(project, &View::default())
}

/// Projet et vue (région, curseur) → texte du fichier.
pub fn to_json_with_view(project: &Project, view: &View) -> String {
    let out = FileOut { format: FORMAT, version: VERSION, generator: format!("Rustyveg {}", env!("CARGO_PKG_VERSION")), project, view };
    serde_json::to_string_pretty(&out).expect("un projet est toujours sérialisable")
}

/// Texte du fichier → projet.
pub fn from_json(text: &str) -> Result<Project, String> {
    from_json_with_view(text).map(|(p, _)| p)
}

/// Texte du fichier → projet et vue (région, curseur).
pub fn from_json_with_view(text: &str) -> Result<(Project, View), String> {
    let header: FileHeader = serde_json::from_str(text).map_err(|e| format!("fichier illisible : {e}"))?;
    if header.format != FORMAT {
        return Err(format!("ce n'est pas un projet Rustyveg (format « {} »)", header.format));
    }
    if header.version > VERSION {
        return Err(format!(
            "projet créé par une version plus récente de Rustyveg (format {} ; cette version lit jusqu'au format {VERSION})",
            header.version
        ));
    }
    let file: FileIn = serde_json::from_str(text).map_err(|e| format!("projet corrompu : {e}"))?;
    let mut project = file.project;
    let mut view = file.view;
    // Une région vide ou à l'envers ne sert à rien.
    view.region = view.region.filter(|(a, b)| b > a && *a >= Time::ZERO);
    view.cursor = view.cursor.max(Time::ZERO);
    // Réparations sans risque : ordre des événements et compteur d'identifiants.
    for t in &mut project.video_tracks {
        t.sort();
    }
    for t in &mut project.audio_tracks {
        t.sort();
    }
    let max_id = project
        .media
        .iter()
        .map(|m| m.id.0)
        .chain(project.video_tracks.iter().flat_map(|t| std::iter::once(t.id.0).chain(t.events.iter().map(|e| e.id.0))))
        .chain(project.audio_tracks.iter().flat_map(|t| std::iter::once(t.id.0).chain(t.events.iter().map(|e| e.id.0))))
        .max()
        .unwrap_or(0);
    project.next_id = project.next_id.max(max_id + 1);
    Ok((project, view))
}

/// Écrit `contents` dans `path` de façon atomique, en gardant l'ancienne version en `.bak`.
pub fn write_atomic(path: &Path, contents: &[u8], keep_backup: bool) -> std::io::Result<()> {
    let tmp = sibling(path, "tmp");
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(contents)?;
        f.sync_all()?;
    }
    if keep_backup && path.exists() {
        fs::copy(path, sibling(path, "bak"))?;
    }
    fs::rename(&tmp, path)
}

/// `projet.rveg` → `projet.rveg.<suffix>`.
fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(".");
    name.push(suffix);
    path.with_file_name(name)
}

pub fn save(project: &Project, path: &Path) -> Result<(), String> {
    save_with_view(project, &View::default(), path)
}

pub fn save_with_view(project: &Project, view: &View, path: &Path) -> Result<(), String> {
    write_atomic(path, to_json_with_view(project, view).as_bytes(), true).map_err(|e| format!("impossible d'enregistrer {} : {e}", path.display()))
}

pub fn load(path: &Path) -> Result<Project, String> {
    load_with_view(path).map(|(p, _)| p)
}

pub fn load_with_view(path: &Path) -> Result<(Project, View), String> {
    let text = fs::read_to_string(path).map_err(|e| format!("impossible d'ouvrir {} : {e}", path.display()))?;
    from_json_with_view(&text)
}

/// Fichier de sauvegarde automatique associé à un projet (ou au projet sans nom).
pub fn autosave_path(path: Option<&Path>) -> PathBuf {
    match path {
        Some(p) => sibling(p, "autosave"),
        None => std::env::temp_dir().join("rustyveg-sans-titre.rveg.autosave"),
    }
}

/// Fichier de l'historique d'un projet : `projet.rveg` → `projet.rveg.history`.
pub fn history_path(path: &Path) -> PathBuf {
    sibling(path, "history")
}

pub const HISTORY_FORMAT: &str = "rustyveg-history";

/// Un état de l'historique sur disque : son texte JSON, décrit par différence avec l'état voisin
/// (lignes communes gardées au début et à la fin, le milieu remplacé).
#[derive(Serialize, Deserialize)]
struct StepFile {
    label: String,
    head: usize,
    tail: usize,
    lines: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct HistoryFile {
    format: String,
    version: u32,
    /// État auquel mène l'historique : il doit être identique au projet ouvert.
    project: Project,
    /// Du plus récent au plus ancien ; chaque état est décrit par rapport au précédent de la
    /// liste (le premier, par rapport à `project`).
    undo: Vec<StepFile>,
    /// Du plus proche au plus lointain, même principe.
    redo: Vec<StepFile>,
}

fn json_lines(p: &Project) -> Vec<String> {
    serde_json::to_string_pretty(p).expect("un projet est toujours sérialisable").lines().map(str::to_owned).collect()
}

/// `to` décrit par rapport à `from`.
fn diff_lines(label: &str, from: &[String], to: &[String]) -> StepFile {
    let head = from.iter().zip(to).take_while(|(a, b)| a == b).count();
    let room = from.len().min(to.len()) - head;
    let tail = from.iter().rev().zip(to.iter().rev()).take(room).take_while(|(a, b)| a == b).count();
    StepFile { label: label.to_owned(), head, tail, lines: to[head..to.len() - tail].to_vec() }
}

/// Inverse de [`diff_lines`] ; `None` si l'étape ne s'applique pas à `from`.
fn patch_lines(from: &[String], step: &StepFile) -> Option<Vec<String>> {
    if step.head + step.tail > from.len() {
        return None;
    }
    let mut out = Vec::with_capacity(step.head + step.lines.len() + step.tail);
    out.extend_from_slice(&from[..step.head]);
    out.extend(step.lines.iter().cloned());
    out.extend_from_slice(&from[from.len() - step.tail..]);
    Some(out)
}

/// Historique d'annulation par instantanés.
#[derive(Clone, Debug, Default)]
pub struct History {
    undo: Vec<(String, Project)>,
    redo: Vec<(String, Project)>,
}

const HISTORY_LIMIT: usize = 300;

impl History {
    /// Enregistre l'état **d'avant** une modification nommée `label`.
    pub fn record(&mut self, label: &str, before: Project) {
        self.undo.push((label.to_owned(), before));
        if self.undo.len() > HISTORY_LIMIT {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    pub fn undo(&mut self, current: &mut Project) -> Option<String> {
        let (label, before) = self.undo.pop()?;
        self.redo.push((label.clone(), std::mem::replace(current, before)));
        Some(label)
    }

    pub fn redo(&mut self, current: &mut Project) -> Option<String> {
        let (label, after) = self.redo.pop()?;
        self.undo.push((label.clone(), std::mem::replace(current, after)));
        Some(label)
    }

    pub fn undo_label(&self) -> Option<&str> {
        self.undo.last().map(|(l, _)| l.as_str())
    }

    pub fn redo_label(&self) -> Option<&str> {
        self.redo.last().map(|(l, _)| l.as_str())
    }

    /// Libellés des étapes annulables, de la plus ancienne à la plus récente.
    pub fn labels(&self) -> impl Iterator<Item = &str> {
        self.undo.iter().map(|(l, _)| l.as_str())
    }

    pub fn len(&self) -> usize {
        self.undo.len()
    }

    pub fn is_empty(&self) -> bool {
        self.undo.is_empty()
    }

    /// Texte du fichier d'historique, pour un projet dans l'état `current`.
    pub fn to_file(&self, current: &Project) -> String {
        let base = json_lines(current);
        let chain = |stack: &[(String, Project)]| {
            let mut prev = base.clone();
            stack
                .iter()
                .rev()
                .map(|(label, p)| {
                    let next = json_lines(p);
                    let step = diff_lines(label, &prev, &next);
                    prev = next;
                    step
                })
                .collect()
        };
        let file = HistoryFile { format: HISTORY_FORMAT.into(), version: VERSION, project: current.clone(), undo: chain(&self.undo), redo: chain(&self.redo) };
        serde_json::to_string(&file).expect("un historique est toujours sérialisable")
    }

    /// Historique lu dans un fichier, s'il mène bien au projet `current` (sinon `None`).
    pub fn from_file(text: &str, current: &Project) -> Option<History> {
        let file: HistoryFile = serde_json::from_str(text).ok()?;
        if file.format != HISTORY_FORMAT || file.version > VERSION || file.project != *current {
            return None;
        }
        let base = json_lines(current);
        let unchain = |steps: &[StepFile]| -> Option<Vec<(String, Project)>> {
            let mut prev = base.clone();
            let mut out = Vec::with_capacity(steps.len());
            for step in steps {
                let next = patch_lines(&prev, step)?;
                out.push((step.label.clone(), serde_json::from_str(&next.join("\n")).ok()?));
                prev = next;
            }
            out.reverse();
            Some(out)
        };
        let mut undo = unchain(&file.undo)?;
        undo.drain(..undo.len().saturating_sub(HISTORY_LIMIT));
        Some(History { undo, redo: unchain(&file.redo)? })
    }
}

/// Un projet ouvert : contenu, chemin, historique, état « modifié ».
///
/// Deux façons de modifier le projet :
/// - [`Document::edit`] : une opération ponctuelle (couper, supprimer…), une étape d'historique ;
/// - modification « en direct » de `project` (glisser un événement, un curseur), signalée par
///   [`Document::touch`] pour que l'aperçu suive, puis [`Document::checkpoint`] au relâchement :
///   tout le geste devient **une seule** étape d'annulation.
#[derive(Clone, Debug)]
pub struct Document {
    pub project: Project,
    pub path: Option<PathBuf>,
    pub history: History,
    /// Région de rendu et curseur, enregistrés avec le projet (hors historique).
    pub view: View,
    /// Vue au dernier enregistrement (seule la région compte pour « modifié »).
    saved_view: View,
    /// État au dernier point d'historique.
    baseline: Project,
    revision: u64,
    saved_revision: u64,
}

/// Numéros de version uniques dans tout le programme. L'aperçu, le moteur et l'audio gardent
/// leur copie du projet tant que le numéro ne change pas : un document neuf (Nouveau, Ouvrir)
/// qui reprendrait le numéro de l'ancien laisserait l'aperçu sur l'ancien projet.
fn next_revision() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl Default for Document {
    fn default() -> Document {
        Document::new(Project::default())
    }
}

impl Document {
    pub fn new(project: Project) -> Document {
        let revision = next_revision();
        Document {
            baseline: project.clone(),
            project,
            path: None,
            history: History::default(),
            view: View::default(),
            saved_view: View::default(),
            revision,
            saved_revision: revision,
        }
    }

    pub fn open(path: &Path) -> Result<Document, String> {
        let (project, view) = load_with_view(path)?;
        let mut d = Document::new(project);
        d.path = Some(path.to_path_buf());
        (d.view, d.saved_view) = (view, view);
        // L'historique des séances précédentes, s'il a été enregistré avec ce projet.
        if let Some(h) = fs::read_to_string(history_path(path)).ok().and_then(|t| History::from_file(&t, &d.project)) {
            d.history = h;
        }
        Ok(d)
    }

    /// Modifie le projet ; l'étape n'entre dans l'historique que si quelque chose a changé.
    pub fn edit(&mut self, label: &str, f: impl FnOnce(&mut Project)) -> bool {
        self.checkpoint("Modification");
        f(&mut self.project);
        self.checkpoint(label)
    }

    /// Signale une modification en direct (pas encore dans l'historique).
    pub fn touch(&mut self) {
        self.revision = next_revision();
    }

    /// État du projet au dernier point d'historique (point de départ d'un geste en cours).
    pub fn baseline(&self) -> &Project {
        &self.baseline
    }

    /// Enregistre les modifications en direct comme une étape nommée `label`.
    pub fn checkpoint(&mut self, label: &str) -> bool {
        if self.project == self.baseline {
            return false;
        }
        let before = std::mem::replace(&mut self.baseline, self.project.clone());
        self.history.record(label, before);
        self.revision = next_revision();
        true
    }

    /// Des modifications en direct attendent-elles un point d'historique ?
    pub fn is_live(&self) -> bool {
        self.project != self.baseline
    }

    /// Abandonne les modifications en direct (Échap pendant un glisser).
    pub fn revert_live(&mut self) {
        if self.project != self.baseline {
            self.project = self.baseline.clone();
            self.revision = next_revision();
        }
    }

    /// Termine une modification commencée sur `before`.
    pub fn commit(&mut self, label: &str, before: Project) -> bool {
        if self.project == before {
            return false;
        }
        self.history.record(label, before);
        self.baseline = self.project.clone();
        self.revision = next_revision();
        true
    }

    pub fn undo(&mut self) -> Option<String> {
        self.checkpoint("Modification");
        let l = self.history.undo(&mut self.project)?;
        self.baseline = self.project.clone();
        self.revision = next_revision();
        Some(l)
    }

    pub fn redo(&mut self) -> Option<String> {
        self.revert_live();
        let l = self.history.redo(&mut self.project)?;
        self.baseline = self.project.clone();
        self.revision = next_revision();
        Some(l)
    }

    /// Numéro de version du contenu (change à chaque modification, annulation comprise) ; jamais
    /// le même pour deux documents différents.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Modifié depuis l'enregistrement ? Le montage, ou la région de rendu (pas le curseur).
    pub fn is_dirty(&self) -> bool {
        self.revision != self.saved_revision || self.view.region != self.saved_view.region
    }

    pub fn save_as(&mut self, path: &Path) -> Result<(), String> {
        save_with_view(&self.project, &self.view, path)?;
        self.path = Some(path.to_path_buf());
        self.saved_revision = self.revision;
        self.saved_view = self.view;
        fs::remove_file(autosave_path(Some(path))).ok();
        // L'historique accompagne le projet ; s'il ne peut pas être écrit, le projet, lui, l'est.
        let history = history_path(path);
        if self.history.undo.is_empty() && self.history.redo.is_empty() {
            fs::remove_file(history).ok();
        } else if let Err(e) = write_atomic(&history, self.history.to_file(&self.project).as_bytes(), false) {
            eprintln!("historique non enregistré ({}) : {e}", history.display());
        }
        Ok(())
    }

    /// Sauvegarde automatique (n'écrase jamais le fichier du projet lui-même).
    pub fn autosave(&self) -> Result<PathBuf, String> {
        let path = autosave_path(self.path.as_deref());
        write_atomic(&path, to_json_with_view(&self.project, &self.view).as_bytes(), false).map_err(|e| e.to_string())?;
        Ok(path)
    }

    pub fn title(&self) -> String {
        let name = self.path.as_ref().and_then(|p| p.file_stem()).map_or("Sans titre".into(), |s| s.to_string_lossy().into_owned());
        if self.is_dirty() { format!("{name} *") } else { name }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::*;
    use rveg_core::params::values;
    use rveg_core::{Curve, Envelope, PluginRef, Time};

    fn sample() -> Project {
        let mut p = Project::default();
        let m = p.add_media("Titre", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.text", values([("text", "SALUT".into())])), width: 1920, height: 1080 });
        let (eid, tid) = (p.new_id(), p.new_id());
        let mut t = VideoTrack::new(tid, "V1");
        t.add(
            VideoEvent::new(eid, m, Time::from_seconds(1.0), Time::from_seconds(4.0))
                .with_velocity(Envelope::ramp(Time::ZERO, 1.0, Time::from_seconds(2.0), 0.25, Curve::Smooth))
                .with_fx(PluginRef::new("rveg.gaussian_blur", values([("radius", 4.0.into())]))),
        );
        p.video_tracks.push(t);
        p
    }

    #[test]
    fn json_round_trip_is_exact() {
        let p = sample();
        let text = to_json(&p);
        assert!(text.contains("\"format\": \"rustyveg-project\""));
        assert!(text.contains("rveg.gaussian_blur"));
        assert_eq!(from_json(&text).unwrap(), p);
    }

    /// Nouveau projet après un projet ouvert sans modification : l'aperçu ne repart que si le
    /// numéro de version change, il ne doit donc jamais être repris d'un document à l'autre.
    #[test]
    fn a_new_document_never_reuses_another_documents_revision() {
        let opened = Document::new(sample());
        let fresh = Document::new(Project::default());
        assert_ne!(fresh.revision(), opened.revision());
        assert!(!fresh.is_dirty() && !Document::default().is_dirty(), "un document neuf n'est pas modifié");
        // Autant de modifications de part et d'autre : toujours des numéros différents.
        let (mut a, mut b) = (Document::new(sample()), Document::new(sample()));
        let mut seen = std::collections::HashSet::from([a.revision(), b.revision()]);
        for k in 0..3 {
            a.edit("a", |p| p.video_tracks[0].name = format!("A{k}"));
            b.edit("b", |p| p.video_tracks[0].name = format!("B{k}"));
            assert!(seen.insert(a.revision()) && seen.insert(b.revision()));
        }
        // Annuler change aussi le numéro, sans revenir à un ancien.
        a.undo();
        assert!(seen.insert(a.revision()));
    }

    #[test]
    fn region_and_cursor_are_saved_outside_the_history() {
        let s = Time::from_seconds;
        let dir = std::env::temp_dir().join(format!("rveg-vue-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("vue.rveg");
        let mut d = Document::new(sample());
        // Sans région, le fichier reste celui d'avant (pas de section « view »).
        assert!(!to_json_with_view(&d.project, &d.view).contains("\"view\""));
        d.view = View { region: Some((s(1.5), s(3.0))), cursor: s(2.0) };
        assert!(d.is_dirty(), "une région changée est à enregistrer");
        assert!(d.history.is_empty(), "la région n'entre pas dans l'historique");
        d.save_as(&path).unwrap();
        assert!(!d.is_dirty());
        d.view.cursor = s(4.0);
        assert!(!d.is_dirty(), "déplacer le curseur ne modifie pas le projet");
        let back = Document::open(&path).unwrap();
        assert_eq!(back.view, View { region: Some((s(1.5), s(3.0))), cursor: s(2.0) });
        assert_eq!(back.project, sample());
        assert!(!back.is_dirty());
        // Les anciens fichiers (sans vue) s'ouvrent ; une région absurde est ignorée.
        assert_eq!(from_json_with_view(&to_json(&sample())).unwrap().1, View::default());
        let bad = to_json_with_view(&sample(), &View { region: Some((s(3.0), s(1.0))), cursor: Time::ZERO });
        assert_eq!(from_json_with_view(&bad).unwrap().1.region, None);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn newer_or_foreign_files_are_refused_clearly() {
        let newer = to_json(&sample()).replace("\"version\": 1", "\"version\": 99");
        assert!(from_json(&newer).unwrap_err().contains("plus récente"));
        assert!(from_json(r#"{"format":"autre","version":1}"#).unwrap_err().contains("pas un projet"));
        assert!(from_json("{{{").is_err());
    }

    #[test]
    fn loading_repairs_id_counter() {
        let mut text = to_json(&sample());
        let next = format!("\"next_id\": {}", sample().next_id);
        text = text.replace(&next, "\"next_id\": 1");
        let p = from_json(&text).unwrap();
        assert_eq!(p.next_id, sample().next_id);
        assert!(p.validate().is_ok());
    }

    #[test]
    fn undo_redo_and_dirty_state() {
        let mut d = Document::new(sample());
        assert!(!d.is_dirty());
        assert!(!d.edit("Rien", |_| {}), "une étape sans effet n'est pas enregistrée");
        d.edit("Déplacer", |p| p.video_tracks[0].events[0].start = Time::from_seconds(2.0));
        d.edit("Renommer", |p| p.video_tracks[0].name = "Images".into());
        assert!(d.is_dirty());
        assert_eq!(d.history.undo_label(), Some("Renommer"));
        assert_eq!(d.undo().as_deref(), Some("Renommer"));
        assert_eq!(d.undo().as_deref(), Some("Déplacer"));
        assert_eq!(d.project, sample());
        assert_eq!(d.redo().as_deref(), Some("Déplacer"));
        assert_eq!(d.project.video_tracks[0].events[0].start, Time::from_seconds(2.0));
        // Une nouvelle modification efface la branche « rétablir ».
        d.edit("Couper", |p| p.video_tracks[0].events[0].length = Time::from_seconds(1.0));
        assert!(d.redo().is_none());
    }

    #[test]
    fn a_live_gesture_is_one_undo_step() {
        let mut d = Document::new(sample());
        // Glisser : 30 positions intermédiaires, une seule étape.
        for k in 1..=30 {
            d.project = d.baseline().clone();
            d.project.video_tracks[0].events[0].start = Time::from_seconds(1.0 + k as f64 * 0.1);
            d.touch();
        }
        assert!(d.checkpoint("Déplacer"));
        assert!(!d.checkpoint("Déplacer"), "rien de nouveau");
        assert_eq!(d.history.len(), 1);
        assert_eq!(d.project.video_tracks[0].events[0].start, Time::from_seconds(4.0));
        d.undo();
        assert_eq!(d.project, sample());
        // Échap pendant un geste : retour à l'état de départ, rien dans l'historique.
        d.project.video_tracks[0].name = "temp".into();
        d.revert_live();
        assert_eq!(d.project, sample());
        assert!(d.history.is_empty());
    }

    #[test]
    fn line_diffs_round_trip() {
        let l = |s: &str| s.split(' ').filter(|w| !w.is_empty()).map(str::to_owned).collect::<Vec<_>>();
        for (a, b) in [("a b c", "a b c"), ("a b c", "a x c"), ("a b c", "a c"), ("a c", "a b c"), ("", "a"), ("a", ""), ("a a a", "a a"), ("a b", "x y z"), ("a b a", "a b a b a")] {
            let (a, b) = (l(a), l(b));
            let step = diff_lines("", &a, &b);
            assert_eq!(patch_lines(&a, &step).unwrap(), b, "{a:?} → {b:?}");
        }
    }

    #[test]
    fn history_survives_save_and_reopen() {
        let dir = std::env::temp_dir().join(format!("rustyveg-hist-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("essai.rveg");
        let mut d = Document::new(sample());
        let mut states = vec![d.project.clone()];
        for k in 1..=40 {
            d.edit(&format!("Étape {k}"), |p| p.video_tracks[0].events[0].start = Time::from_seconds(1.0 + k as f64 / 10.0));
            states.push(d.project.clone());
        }
        d.edit("Renommer", |p| p.video_tracks[0].name = "Images".into());
        states.push(d.project.clone());
        d.undo();
        d.save_as(&path).unwrap();
        // Sur disque, les états ne sont que des différences : bien plus petit que 41 projets.
        let size = fs::metadata(history_path(&path)).unwrap().len() as usize;
        assert!(size < to_json(&d.project).len() * 8, "historique trop gros : {size} octets");

        let mut r = Document::open(&path).unwrap();
        assert!(!r.is_dirty());
        assert_eq!(r.history.labels().collect::<Vec<_>>(), d.history.labels().collect::<Vec<_>>());
        assert_eq!(r.history.redo_label(), Some("Renommer"));
        assert_eq!(r.redo().as_deref(), Some("Renommer"));
        assert_eq!(r.project, states[41]);
        r.undo();
        for k in (0..40).rev() {
            assert_eq!(r.undo().as_deref(), Some(format!("Étape {}", k + 1).as_str()));
            assert_eq!(r.project, states[k]);
        }
        assert!(r.undo().is_none());

        // Projet modifié ailleurs (sans son historique) : l'historique est ignoré.
        save(&states[3], &path).unwrap();
        assert!(Document::open(&path).unwrap().history.is_empty());
        // Projet enregistré sans historique : l'ancien fichier d'historique disparaît.
        let mut fresh = Document::new(sample());
        fresh.save_as(&path).unwrap();
        assert!(!history_path(&path).exists());
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn atomic_save_keeps_a_backup() {
        let dir = std::env::temp_dir().join(format!("rustyveg-doc-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("essai.rveg");
        let mut d = Document::new(sample());
        d.save_as(&path).unwrap();
        assert!(!d.is_dirty());
        d.edit("Renommer", |p| p.video_tracks[0].name = "B".into());
        assert_eq!(d.title(), "essai *");
        let auto = d.autosave().unwrap();
        assert_eq!(load(&auto).unwrap().video_tracks[0].name, "B");
        d.save_as(&path).unwrap();
        assert_eq!(load(&path).unwrap().video_tracks[0].name, "B");
        assert_eq!(load(&sibling(&path, "bak")).unwrap().video_tracks[0].name, "V1");
        assert!(!sibling(&path, "tmp").exists());
        assert!(!auto.exists(), "la sauvegarde manuelle remplace l'automatique");
        fs::remove_dir_all(dir).ok();
    }
}
