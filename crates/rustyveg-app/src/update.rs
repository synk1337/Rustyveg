//! Mises à jour : Rustyveg demande à GitHub les versions publiées, propose la plus récente,
//! télécharge son installeur, vérifie son empreinte puis l'installe.
//!
//! - Les requêtes passent par `curl.exe`, fourni avec Windows 10 et 11 : pas de bibliothèque
//!   réseau ni TLS à embarquer. Rien d'autre n'est envoyé que la requête elle-même, avec l'agent
//!   « Rustyveg/x.y.z ».
//! - La vérification a lieu au démarrage (version publiée seulement, désactivable dans le menu
//!   Aide) et sur demande.
//! - L'installeur est téléchargé dans le dossier temporaire. Son SHA-256 doit correspondre à
//!   `SHA256SUMS.txt`, publié avec la version. Il est ensuite lancé en silence, une fois le
//!   projet enregistré et l'éditeur fermé ; il rouvre l'éditeur sur le projet.
//! - Une copie portable (zip, sans désinstalleur à côté de l'exécutable) ne s'installe pas
//!   d'elle-même : on ouvre la page de la version.
//!
//! Pour les essais : `RUSTYVEG_UPDATE_FEED` remplace l'adresse de la liste (un `file:///` est
//! accepté, et toute adresse de téléchargement), `RUSTYVEG_UPDATE_CURRENT` remplace la version en
//! cours, `RUSTYVEG_UPDATE_DRYRUN` s'arrête avant de lancer l'installeur.

use std::cmp::Ordering;
use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Color32, RichText};

/// Dépôt GitHub des versions publiées.
pub const REPO: &str = "synk1337/Rustyveg";

/// Version de cet exécutable.
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");

// ---------------------------------------------------------------------------------------------
// Versions

/// Numéro de version `MAJEUR.MINEUR.CORRECTIF[-préversion]` ; une préversion précède la version
/// finale du même numéro.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: String,
}

impl Version {
    /// `v0.2.0`, `0.2`, `1.0.0-beta.2`, `1.0.0+build` (les métadonnées sont ignorées).
    pub fn parse(text: &str) -> Option<Version> {
        let text = text.trim().trim_start_matches(['v', 'V']);
        let text = text.split('+').next()?;
        let (core, pre) = text.split_once('-').unwrap_or((text, ""));
        let mut parts = core.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next()?.parse().ok()?;
        let patch = match parts.next() {
            Some(p) => p.parse().ok()?,
            None => 0,
        };
        if parts.next().is_some() {
            return None;
        }
        Some(Version { major, minor, patch, pre: pre.to_owned() })
    }

    pub fn current() -> Version {
        std::env::var("RUSTYVEG_UPDATE_CURRENT").ok().and_then(|v| Version::parse(&v)).or_else(|| Version::parse(CURRENT)).expect("version du paquet")
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Version) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => cmp_pre(&self.pre, &other.pre),
            })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Version) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Préversions : champ par champ, les nombres comme des nombres (`beta.10` > `beta.9`).
fn cmp_pre(a: &str, b: &str) -> Ordering {
    let (mut x, mut y) = (a.split('.'), b.split('.'));
    loop {
        match (x.next(), y.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(p), Some(q)) => {
                let o = match (p.parse::<u64>(), q.parse::<u64>()) {
                    (Ok(m), Ok(n)) => m.cmp(&n),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    _ => p.cmp(q),
                };
                if o != Ordering::Equal {
                    return o;
                }
            }
        }
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.pre.is_empty() {
            write!(f, "-{}", self.pre)?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------
// Liste des versions publiées

#[derive(Clone, Debug, PartialEq)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: Version,
    pub title: String,
    pub notes: String,
    pub page: String,
    /// `Rustyveg-x.y.z-setup.exe`.
    pub installer: Option<Asset>,
    /// `SHA256SUMS.txt`.
    pub sums: Option<Asset>,
}

/// La version publiée la plus récente, si elle est plus récente que `current`. `json` est la
/// réponse de l'API GitHub `releases` (les brouillons sont ignorés, les préversions comptent).
pub fn newest(json: &str, current: &Version) -> Result<Option<Release>, String> {
    let list: serde_json::Value = serde_json::from_str(json).map_err(|e| format!("réponse illisible : {e}"))?;
    let Some(list) = list.as_array() else {
        let message = list.get("message").and_then(|m| m.as_str()).unwrap_or("réponse inattendue");
        return Err(format!("GitHub : {message}"));
    };
    let text = |v: &serde_json::Value, k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or_default().to_owned();
    let mut best: Option<Release> = None;
    for r in list {
        if r.get("draft").and_then(|d| d.as_bool()).unwrap_or(false) {
            continue;
        }
        let Some(version) = Version::parse(&text(r, "tag_name")) else { continue };
        if version <= *current || best.as_ref().is_some_and(|b| b.version >= version) {
            continue;
        }
        let assets: Vec<Asset> = r
            .get("assets")
            .and_then(|a| a.as_array())
            .into_iter()
            .flatten()
            .map(|a| Asset { name: text(a, "name"), url: text(a, "browser_download_url"), size: a.get("size").and_then(|s| s.as_u64()).unwrap_or(0) })
            .collect();
        let find = |pred: &dyn Fn(&str) -> bool| assets.iter().find(|a| pred(&a.name.to_lowercase())).cloned();
        let title = text(r, "name");
        best = Some(Release {
            title: if title.is_empty() { format!("Rustyveg {version}") } else { title },
            version,
            notes: text(r, "body"),
            page: text(r, "html_url"),
            installer: find(&|n| n.ends_with("-setup.exe")),
            sums: find(&|n| n == "sha256sums.txt"),
        });
    }
    Ok(best)
}

/// Empreinte attendue de `file` dans un `SHA256SUMS.txt` (`<hex>  <nom>` ou `<hex> *<nom>`).
pub fn expected_hash(sums: &str, file: &str) -> Option<[u8; 32]> {
    sums.lines().find_map(|line| {
        let (hex, name) = line.trim().split_once(char::is_whitespace)?;
        let name = name.trim_start().trim_start_matches('*');
        (name == file).then(|| parse_hex(hex)).flatten()
    })
}

fn parse_hex(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 || !hex.is_ascii() {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

pub fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

// ---------------------------------------------------------------------------------------------
// SHA-256 (FIPS 180-4)

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

pub struct Sha256 {
    h: [u32; 8],
    buf: [u8; 64],
    used: usize,
    total: u64,
}

impl Default for Sha256 {
    fn default() -> Sha256 {
        Sha256 { h: [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19], buf: [0; 64], used: 0, total: 0 }
    }
}

impl Sha256 {
    pub fn update(&mut self, mut data: &[u8]) {
        self.total += data.len() as u64;
        if self.used > 0 {
            let n = (64 - self.used).min(data.len());
            self.buf[self.used..self.used + n].copy_from_slice(&data[..n]);
            self.used += n;
            data = &data[n..];
            if self.used < 64 {
                return;
            }
            let block = self.buf;
            self.block(&block);
            self.used = 0;
        }
        let mut chunks = data.chunks_exact(64);
        for block in &mut chunks {
            self.block(block.try_into().expect("bloc de 64 octets"));
        }
        let rest = chunks.remainder();
        self.buf[..rest.len()].copy_from_slice(rest);
        self.used = rest.len();
    }

    pub fn finish(mut self) -> [u8; 32] {
        let bits = self.total.wrapping_mul(8);
        let mut pad = vec![0x80u8];
        pad.resize(if self.used < 56 { 56 - self.used } else { 120 - self.used }, 0);
        pad.extend_from_slice(&bits.to_be_bytes());
        let total = self.total;
        self.update(&pad);
        self.total = total;
        let mut out = [0u8; 32];
        for (o, h) in out.chunks_exact_mut(4).zip(self.h) {
            o.copy_from_slice(&h.to_be_bytes());
        }
        out
    }

    fn block(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (i, c) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([c[0], c[1], c[2], c[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.h;
        for (k, wi) in K.iter().zip(w) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = h.wrapping_add(s1).wrapping_add(ch).wrapping_add(*k).wrapping_add(wi);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            (h, g, f, e, d, c, b, a) = (g, f, e, d.wrapping_add(t1), c, b, a, t1.wrapping_add(t2));
        }
        for (x, y) in self.h.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *x = x.wrapping_add(y);
        }
    }
}

pub fn sha256_file(path: &Path) -> std::io::Result<[u8; 32]> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::default();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            return Ok(hasher.finish());
        }
        hasher.update(&buf[..n]);
    }
}

// ---------------------------------------------------------------------------------------------
// Réseau (curl.exe)

/// Adresse de la liste des versions, et si elle a été remplacée pour un essai.
fn feed() -> (String, bool) {
    match std::env::var("RUSTYVEG_UPDATE_FEED") {
        Ok(url) if !url.is_empty() => (url, true),
        _ => (format!("https://api.github.com/repos/{REPO}/releases?per_page=20"), false),
    }
}

fn curl(test: bool) -> Command {
    let program = std::env::var_os("SystemRoot").map(|r| PathBuf::from(r).join(r"System32\curl.exe")).filter(|p| p.is_file()).unwrap_or_else(|| PathBuf::from("curl"));
    let mut c = Command::new(program);
    c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    let protocols = if test { "=https,file" } else { "=https" };
    c.args(["--silent", "--show-error", "--fail", "--location", "--proto", protocols, "--proto-redir", "=https"]);
    c.args(["--user-agent", &format!("Rustyveg/{CURRENT}")]);
    c
}

fn run(mut c: Command) -> Result<Vec<u8>, String> {
    let out = c.output().map_err(|e| format!("curl introuvable ({e})"))?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        let line = err.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("échec du téléchargement");
        Err(line.trim_start_matches("curl: ").to_owned())
    }
}

/// Texte d'une adresse (liste des versions, empreintes).
fn get(url: &str, test: bool) -> Result<String, String> {
    let mut c = curl(test);
    c.args(["--max-time", "20", "--header", "Accept: application/vnd.github+json", url]);
    String::from_utf8(run(c)?).map_err(|_| "réponse illisible".to_owned())
}

/// Version plus récente que `current` à `feed_url`.
pub fn check_feed(feed_url: &str, current: &Version, test: bool) -> Result<Option<Release>, String> {
    newest(&get(feed_url, test)?, current)
}

/// Les téléchargements doivent venir des versions publiées du dépôt (sauf essai).
fn allowed(url: &str, test: bool) -> bool {
    test || url.starts_with(&format!("https://github.com/{REPO}/releases/download/"))
}

/// Télécharge l'installeur de `release` dans `dir` et vérifie son empreinte.
pub fn download(release: &Release, dir: &Path, test: bool) -> Result<PathBuf, String> {
    let (Some(installer), Some(sums)) = (&release.installer, &release.sums) else {
        return Err("cette version n'a pas d'installeur vérifiable".into());
    };
    if !allowed(&installer.url, test) || !allowed(&sums.url, test) {
        return Err("adresse de téléchargement inattendue".into());
    }
    let expected = expected_hash(&get(&sums.url, test)?, &installer.name).ok_or("empreinte de l'installeur absente de SHA256SUMS.txt")?;
    let name: String = installer.name.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')).collect();
    std::fs::create_dir_all(dir).map_err(|e| format!("dossier temporaire : {e}"))?;
    let path = dir.join(if name.is_empty() { "Rustyveg-setup.exe".to_owned() } else { name });
    let _ = std::fs::remove_file(&path);
    let mut c = curl(test);
    c.args(["--max-time", "1800", "--output"]).arg(&path).arg(&installer.url);
    run(c)?;
    let actual = sha256_file(&path).map_err(|e| format!("lecture de l'installeur : {e}"))?;
    if actual != expected {
        let _ = std::fs::remove_file(&path);
        return Err(format!("l'empreinte de l'installeur ne correspond pas ({} au lieu de {}) : fichier supprimé", &to_hex(&actual)[..12], &to_hex(&expected)[..12]));
    }
    Ok(path)
}

/// Éditeur installé (désinstalleur à côté de l'exécutable) plutôt que copie portable.
pub fn installed() -> bool {
    std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("unins000.exe").is_file())).unwrap_or(false)
}

/// Lance l'installeur en silence ; il rouvrira l'éditeur, sur `project` s'il y en a un.
pub fn launch_installer(setup: &Path, project: Option<&Path>) -> std::io::Result<()> {
    let mut c = Command::new(setup);
    c.args(["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/SP-"]);
    if let Some(p) = project {
        c.arg(format!("/OUVRIR={}", p.display()));
    }
    c.spawn().map(|_| ())
}

/// Ouvre une page dans le navigateur.
pub fn open_page(url: &str) {
    if !url.starts_with("https://") {
        return;
    }
    #[cfg(windows)]
    let _ = Command::new("explorer").arg(url).spawn();
    #[cfg(target_os = "macos")]
    let _ = Command::new("open").arg(url).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = Command::new("xdg-open").arg(url).spawn();
}

/// Ligne de notes de version (Markdown) en texte simple : `**`, `` ` `` retirés, puces « • ».
/// Renvoie le niveau de titre (0 : texte) et le texte.
pub fn plain_line(line: &str) -> (usize, String) {
    let trimmed = line.trim_start();
    let level = trimmed.chars().take_while(|c| *c == '#').count();
    let text = if level > 0 { trimmed[level..].trim_start() } else { line.trim_end() };
    let mut text = text.replace("**", "").replace('`', "");
    let indent = line.len() - trimmed.len();
    if level == 0 && (trimmed.starts_with("- ") || trimmed.starts_with("* ")) {
        let bullet = if indent >= 2 { "    ◦ " } else { "• " };
        text = format!("{bullet}{}", text.trim_start()[2..].trim_start());
    }
    (level, text)
}

fn notes_ui(ui: &mut egui::Ui, notes: &str) {
    for line in notes.trim().lines() {
        let (level, text) = plain_line(line);
        if text.trim().is_empty() {
            ui.add_space(4.0);
        } else if level > 0 {
            ui.label(RichText::new(text).strong());
        } else {
            ui.label(text);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Préférences

fn prefs_path() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("Rustyveg").join("preferences.txt")
}

#[derive(Clone, Debug, PartialEq)]
pub struct Prefs {
    /// Vérifier au démarrage.
    pub auto: bool,
    /// Version que l'utilisateur a choisi d'ignorer.
    pub skip: Option<String>,
    /// Rendre sur la carte graphique (sinon sur le processeur).
    pub gpu: bool,
}

impl Prefs {
    pub fn parse(text: &str) -> Prefs {
        let mut p = Prefs::default();
        for line in text.lines() {
            match line.split_once('=') {
                Some(("maj_auto", v)) => p.auto = v.trim() != "0",
                Some(("maj_ignoree", v)) if !v.trim().is_empty() => p.skip = Some(v.trim().to_owned()),
                Some(("moteur_gpu", v)) => p.gpu = v.trim() != "0",
                _ => {}
            }
        }
        p
    }

    pub fn serialize(&self) -> String {
        format!("maj_auto={}\nmaj_ignoree={}\nmoteur_gpu={}\n", u8::from(self.auto), self.skip.as_deref().unwrap_or(""), u8::from(self.gpu))
    }
}

impl Default for Prefs {
    fn default() -> Prefs {
        Prefs { auto: true, skip: None, gpu: true }
    }
}

// ---------------------------------------------------------------------------------------------
// État et interface

#[derive(Clone, Debug)]
enum Phase {
    Idle,
    Checking,
    UpToDate,
    Available(Release),
    Downloading(Release),
    Ready(Release, PathBuf),
    Failed(String),
}

pub struct Updater {
    phase: Arc<Mutex<Phase>>,
    prefs: Prefs,
    persist: bool,
    /// Fenêtre de mise à jour ouverte.
    pub window: bool,
    /// « Plus tard » : plus de rappel jusqu'au prochain démarrage.
    snoozed: bool,
}

/// Ce que l'application doit faire pour la mise à jour.
pub enum Action {
    /// Enregistrer le projet si besoin, lancer cet installeur et fermer l'éditeur.
    Install(PathBuf),
}

impl Updater {
    /// `persist` : lire et écrire les préférences (pas pendant les captures automatiques).
    pub fn new(persist: bool) -> Updater {
        let prefs = if persist { Prefs::parse(&std::fs::read_to_string(prefs_path()).unwrap_or_default()) } else { Prefs::default() };
        Updater { phase: Arc::new(Mutex::new(Phase::Idle)), prefs, persist, window: false, snoozed: false }
    }

    /// Vérification au démarrage : version publiée et préférence active, ou adresse d'essai.
    pub fn start(&mut self, ctx: &egui::Context, capture: bool) {
        // Installeur d'une mise à jour précédente (déjà installé : l'éditeur a été relancé).
        let _ = std::fs::remove_dir_all(std::env::temp_dir().join("rustyveg-mise-a-jour"));
        let test = feed().1;
        let allowed = std::env::var_os("RUSTYVEG_NO_UPDATE").is_none() && !capture && !cfg!(debug_assertions) && self.prefs.auto;
        if allowed || test {
            self.check(ctx, false);
        }
    }

    fn phase(&self) -> Phase {
        self.phase.lock().expect("état de la mise à jour").clone()
    }

    fn set(&self, p: Phase) {
        *self.phase.lock().expect("état de la mise à jour") = p;
    }

    /// Préférences de l'éditeur (lues au démarrage).
    pub fn prefs(&self) -> &Prefs {
        &self.prefs
    }

    /// Choix du moteur de rendu, gardé pour les prochains démarrages.
    pub fn set_gpu(&mut self, on: bool) {
        self.prefs.gpu = on;
        self.save_prefs();
    }

    fn save_prefs(&self) {
        if self.persist {
            let path = prefs_path();
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(path, self.prefs.serialize());
        }
    }

    /// Demande la liste des versions en arrière-plan. `manual` : le résultat s'affiche même s'il
    /// n'y a rien de neuf, et une version ignorée est quand même proposée.
    pub fn check(&mut self, ctx: &egui::Context, manual: bool) {
        if matches!(self.phase(), Phase::Checking | Phase::Downloading(_)) {
            return;
        }
        if manual {
            self.window = true;
            self.snoozed = false;
        }
        self.set(Phase::Checking);
        let (phase, ctx, skip) = (self.phase.clone(), ctx.clone(), self.prefs.skip.clone());
        std::thread::spawn(move || {
            let (url, test) = feed();
            let next = match check_feed(&url, &Version::current(), test) {
                Ok(Some(r)) if manual || skip.as_deref() != Some(&r.version.to_string()) => Phase::Available(r),
                Ok(_) if manual => Phase::UpToDate,
                Err(e) if manual => Phase::Failed(format!("Vérification impossible : {e}")),
                _ => Phase::Idle,
            };
            *phase.lock().expect("état de la mise à jour") = next;
            ctx.request_repaint();
        });
    }

    fn download(&mut self, ctx: &egui::Context, release: Release) {
        self.set(Phase::Downloading(release.clone()));
        let (phase, ctx) = (self.phase.clone(), ctx.clone());
        std::thread::spawn(move || {
            let dir = std::env::temp_dir().join("rustyveg-mise-a-jour");
            let next = match download(&release, &dir, feed().1) {
                Ok(path) => Phase::Ready(release, path),
                Err(e) => Phase::Failed(format!("Mise à jour impossible : {e}")),
            };
            *phase.lock().expect("état de la mise à jour") = next;
            ctx.request_repaint();
        });
    }

    /// L'installeur n'a pas pu être lancé.
    pub fn failed(&mut self, message: String) {
        self.set(Phase::Failed(message));
        self.window = true;
    }

    /// Bouton dans la barre de menus quand une version plus récente existe.
    pub fn badge(&mut self, ui: &mut egui::Ui) {
        let text = match self.phase() {
            Phase::Available(r) if !self.snoozed => format!("⬆ Rustyveg {} disponible", r.version),
            Phase::Downloading(r) => format!("⬇ Rustyveg {}…", r.version),
            Phase::Ready(r, _) => format!("⬆ Installer Rustyveg {}", r.version),
            _ => return,
        };
        let button = egui::Button::new(RichText::new(text).color(Color32::BLACK)).fill(Color32::from_rgb(120, 200, 120));
        if ui.add(button).on_hover_text("Nouvelle version de Rustyveg").clicked() {
            self.window = true;
        }
    }

    /// Entrées du menu Aide.
    pub fn help_menu(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new(format!("Rustyveg {CURRENT}")).strong());
        if ui.button("Rechercher des mises à jour…").clicked() {
            let ctx = ui.ctx().clone();
            self.check(&ctx, true);
            ui.close();
        }
        if ui.checkbox(&mut self.prefs.auto, "Vérifier au démarrage").on_hover_text("Demande à GitHub s'il existe une version plus récente (aucune autre donnée n'est envoyée)").changed() {
            self.save_prefs();
        }
    }

    /// Fenêtre de mise à jour ; renvoie l'action à mener par l'application.
    pub fn show(&mut self, ctx: &egui::Context) -> Option<Action> {
        if !self.window {
            return None;
        }
        let phase = self.phase();
        if matches!(phase, Phase::Idle) {
            self.window = false;
            return None;
        }
        let mut open = true;
        let mut action = None;
        let mut retry = false;
        let mut next: Option<Phase> = None;
        egui::Window::new("Mise à jour de Rustyveg").collapsible(false).resizable(false).default_width(440.0).anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO).open(&mut open).show(ctx, |ui| {
            ui.set_width(440.0);
            match &phase {
                Phase::Idle => {}
                Phase::Checking => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Recherche d'une nouvelle version…");
                    });
                }
                Phase::UpToDate => {
                    ui.label(format!("Rustyveg est à jour (version {}).", Version::current()));
                    if ui.button("Fermer").clicked() {
                        next = Some(Phase::Idle);
                    }
                }
                Phase::Failed(e) => {
                    ui.label(RichText::new(e).color(Color32::from_rgb(255, 140, 120)));
                    ui.horizontal(|ui| {
                        if ui.button("Réessayer").clicked() {
                            retry = true;
                        }
                        if ui.button("Page des versions").clicked() {
                            open_page(&format!("https://github.com/{REPO}/releases"));
                        }
                        if ui.button("Fermer").clicked() {
                            next = Some(Phase::Idle);
                        }
                    });
                }
                Phase::Available(r) | Phase::Downloading(r) | Phase::Ready(r, _) => {
                    ui.heading(&r.title);
                    ui.label(RichText::new(format!("Version installée : {}", Version::current())).color(Color32::GRAY));
                    if !r.notes.trim().is_empty() {
                        ui.add_space(4.0);
                        egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                            notes_ui(ui, &r.notes);
                        });
                    }
                    ui.add_space(8.0);
                    match &phase {
                        Phase::Downloading(_) => {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                let size = r.installer.as_ref().map_or(String::new(), |a| format!(" ({:.0} Mo)", a.size as f64 / 1e6));
                                ui.label(format!("Téléchargement et vérification{size}…"));
                            });
                        }
                        Phase::Ready(_, path) => {
                            ui.label("L'installeur est prêt et vérifié. L'éditeur va se fermer (le projet est d'abord enregistré) puis se rouvrir à jour.");
                            if ui.button("Installer et redémarrer").clicked() {
                                action = Some(Action::Install(path.clone()));
                            }
                        }
                        _ => {
                            ui.horizontal_wrapped(|ui| {
                                if installed() && r.installer.is_some() && r.sums.is_some() {
                                    if ui.button("Mettre à jour").on_hover_text("Télécharge l'installeur, vérifie son empreinte, puis l'installe").clicked() {
                                        next = Some(Phase::Downloading(r.clone()));
                                    }
                                } else if ui.button("Télécharger…").on_hover_text("Copie portable : ouvre la page de la version").clicked() {
                                    open_page(&r.page);
                                }
                                if ui.button("Plus tard").clicked() {
                                    self.snoozed = true;
                                    self.window = false;
                                }
                                if ui.button("Ignorer cette version").clicked() {
                                    self.prefs.skip = Some(r.version.to_string());
                                    self.save_prefs();
                                    next = Some(Phase::Idle);
                                }
                                if !r.page.is_empty() && ui.link("Notes sur GitHub").clicked() {
                                    open_page(&r.page);
                                }
                            });
                        }
                    }
                }
            }
        });
        if !open {
            self.window = false;
            if matches!(phase, Phase::UpToDate | Phase::Failed(_)) {
                self.set(Phase::Idle);
            }
        }
        match next {
            Some(Phase::Downloading(r)) => self.download(ctx, r),
            Some(p) => self.set(p),
            None => {}
        }
        if retry {
            self.set(Phase::Idle);
            self.check(ctx, true);
        }
        if let Some(Action::Install(path)) = &action {
            if std::env::var_os("RUSTYVEG_UPDATE_DRYRUN").is_some() {
                self.set(Phase::Failed(format!("Essai : l'installeur vérifié serait lancé ({}).", path.display())));
                return None;
            }
        }
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hash(data: &[u8]) -> String {
        let mut h = Sha256::default();
        h.update(data);
        to_hex(&h.finish())
    }

    #[test]
    fn sha256_matches_the_published_vectors() {
        assert_eq!(hash(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(hash(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(hash(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"), "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1");
        // Un million de « a », donné par morceaux de tailles irrégulières.
        let data = vec![b'a'; 1_000_000];
        let mut h = Sha256::default();
        for chunk in data.chunks(997) {
            h.update(chunk);
        }
        assert_eq!(to_hex(&h.finish()), "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0");
    }

    #[test]
    fn versions_compare_like_semver() {
        let v = |s| Version::parse(s).unwrap();
        assert!(v("v0.2.0") > v("0.1.9"));
        assert!(v("0.10.0") > v("0.9.3"));
        assert!(v("1.0.0") > v("1.0.0-rc.1"));
        assert!(v("1.0.0-beta.10") > v("1.0.0-beta.9"));
        assert!(v("1.0.0-beta") > v("1.0.0-alpha.3"));
        assert_eq!(v("0.2"), v("0.2.0"));
        assert_eq!(v("1.2.3+abc"), v("1.2.3"));
        assert_eq!(v("1.2.3-rc.1").to_string(), "1.2.3-rc.1");
        assert!(Version::parse("vingt").is_none() && Version::parse("1.2.3.4").is_none());
        assert!(Version::parse(CURRENT).is_some());
    }

    const FEED: &str = r#"[
        {"tag_name": "v0.3.0", "draft": true, "name": "brouillon", "assets": []},
        {"tag_name": "v0.2.1", "draft": false, "prerelease": true, "name": "Rustyveg 0.2.1", "body": "Corrections",
         "html_url": "https://github.com/synk1337/Rustyveg/releases/tag/v0.2.1",
         "assets": [
            {"name": "Rustyveg-0.2.1-windows-x64.zip", "browser_download_url": "https://github.com/synk1337/Rustyveg/releases/download/v0.2.1/Rustyveg-0.2.1-windows-x64.zip", "size": 9000000},
            {"name": "Rustyveg-0.2.1-setup.exe", "browser_download_url": "https://github.com/synk1337/Rustyveg/releases/download/v0.2.1/Rustyveg-0.2.1-setup.exe", "size": 8000000},
            {"name": "SHA256SUMS.txt", "browser_download_url": "https://github.com/synk1337/Rustyveg/releases/download/v0.2.1/SHA256SUMS.txt", "size": 300}
         ]},
        {"tag_name": "v0.2.0", "draft": false, "name": "", "assets": []},
        {"tag_name": "nightly", "draft": false, "assets": []}
    ]"#;

    #[test]
    fn the_newest_published_release_is_offered() {
        let current = Version::parse("0.1.0").unwrap();
        let r = newest(FEED, &current).unwrap().unwrap();
        assert_eq!(r.version.to_string(), "0.2.1", "le brouillon 0.3.0 est ignoré");
        assert_eq!(r.installer.as_ref().unwrap().name, "Rustyveg-0.2.1-setup.exe");
        assert_eq!(r.sums.as_ref().unwrap().size, 300);
        assert!(allowed(&r.installer.unwrap().url, false));
        assert!(!allowed("https://example.com/Rustyveg-0.2.1-setup.exe", false));
        // À jour, ou plus récent que tout ce qui est publié : rien.
        assert_eq!(newest(FEED, &Version::parse("0.2.1").unwrap()).unwrap(), None);
        assert_eq!(newest("[]", &current).unwrap(), None);
        // Erreur de l'API (limite de requêtes…) : le message est rendu.
        assert!(newest(r#"{"message": "API rate limit exceeded"}"#, &current).unwrap_err().contains("rate limit"));
        // Une version sans titre en reçoit un.
        let older = newest(FEED, &Version::parse("0.1.0").unwrap()).unwrap();
        assert!(older.is_some());
        let only_020 = r#"[{"tag_name": "0.2.0", "assets": []}]"#;
        assert_eq!(newest(only_020, &current).unwrap().unwrap().title, "Rustyveg 0.2.0");
    }

    #[test]
    fn release_notes_are_shown_as_plain_text() {
        assert_eq!(plain_line("## Installer"), (2, "Installer".to_owned()));
        assert_eq!(plain_line("- **`Rustyveg-0.1.0-setup.exe`** : installeur"), (0, "• Rustyveg-0.1.0-setup.exe : installeur".to_owned()));
        assert_eq!(plain_line("  - Cliquez « Exécuter quand même »."), (0, "    ◦ Cliquez « Exécuter quand même ».".to_owned()));
        assert_eq!(plain_line("Une **version** inachevée"), (0, "Une version inachevée".to_owned()));
    }

    #[test]
    fn checksums_and_preferences_are_read_back() {
        let sums = "0000000000000000000000000000000000000000000000000000000000000000  autre.zip\nba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad *Rustyveg-0.2.1-setup.exe\n";
        assert_eq!(to_hex(&expected_hash(sums, "Rustyveg-0.2.1-setup.exe").unwrap()), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert!(expected_hash(sums, "absent.exe").is_none());
        let p = Prefs { auto: false, skip: Some("0.2.1".into()), gpu: false };
        assert_eq!(Prefs::parse(&p.serialize()), p);
        assert_eq!(Prefs::parse(""), Prefs { auto: true, skip: None, gpu: true });
        // Fichier d'une version précédente : la carte graphique par défaut.
        assert!(Prefs::parse("maj_auto=0\nmaj_ignoree=\n").gpu);
    }

    /// De bout en bout avec `curl` sur des fichiers locaux : liste, téléchargement, empreinte ;
    /// un installeur altéré est refusé et supprimé.
    #[test]
    fn download_verifies_the_installer() {
        let dir = std::env::temp_dir().join(format!("rustyveg-maj-tests-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("publie")).unwrap();
        let setup = dir.join("publie").join("Rustyveg-9.9.9-setup.exe");
        std::fs::write(&setup, b"faux installeur").unwrap();
        let digest = to_hex(&sha256_file(&setup).unwrap());
        let sums = dir.join("publie").join("SHA256SUMS.txt");
        std::fs::write(&sums, format!("{digest}  Rustyveg-9.9.9-setup.exe\n")).unwrap();
        let url = |p: &Path| format!("file:///{}", p.display().to_string().replace('\\', "/"));
        let feed = format!(
            r#"[{{"tag_name": "v9.9.9", "assets": [{{"name": "Rustyveg-9.9.9-setup.exe", "browser_download_url": "{}", "size": 15}}, {{"name": "SHA256SUMS.txt", "browser_download_url": "{}", "size": 90}}]}}]"#,
            url(&setup),
            url(&sums)
        );
        let feed_file = dir.join("versions.json");
        std::fs::write(&feed_file, feed).unwrap();
        let release = check_feed(&url(&feed_file), &Version::parse("0.1.0").unwrap(), true).unwrap().unwrap();
        // Hors essai, une adresse locale est refusée.
        assert!(download(&release, &dir.join("recu"), false).is_err());
        let got = download(&release, &dir.join("recu"), true).unwrap();
        assert_eq!(std::fs::read(&got).unwrap(), b"faux installeur");
        // Installeur altéré après la publication des empreintes.
        std::fs::write(&setup, b"installeur piege").unwrap();
        let err = download(&release, &dir.join("recu"), true).unwrap_err();
        assert!(err.contains("empreinte"), "{err}");
        assert!(!dir.join("recu").join("Rustyveg-9.9.9-setup.exe").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
