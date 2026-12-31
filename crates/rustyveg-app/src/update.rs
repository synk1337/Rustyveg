//! Updates: Rustyveg asks GitHub for the published releases, offers the newest one,
//! downloads its installer, checks its fingerprint, then installs it.
//!
//! - Requests go through `curl.exe`, shipped with Windows 10 and 11: no network or TLS library
//!   to embed. Nothing else is sent than the request itself, with the agent
//!   "Rustyveg/x.y.z".
//! - The check happens at startup (published releases only, can be turned off in the Help
//!   menu) and on demand.
//! - The installer is downloaded into the temporary folder. Its SHA-256 must match
//!   `SHA256SUMS.txt`, published with the release. It is then run silently, once the
//!   project is saved and the editor closed; it reopens the editor on the project.
//! - A portable copy (zip, no uninstaller next to the executable) does not install
//!   itself: the release page is opened instead.
//!
//! For tests: `RUSTYVEG_UPDATE_FEED` replaces the list address (a `file:///` is
//! accepted, and any download address), `RUSTYVEG_UPDATE_CURRENT` replaces the running
//! version, `RUSTYVEG_UPDATE_DRYRUN` stops before launching the installer.

use std::cmp::Ordering;
use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering as Memory};
use std::sync::{Arc, Mutex};

use eframe::egui::{self, RichText};
use rveg_core::i18n::tr;
use rveg_core::tr;

use crate::keys::Choice;
use crate::proxies::Wanted;
use crate::{icons, theme};

/// GitHub repository of the published releases.
pub const REPO: &str = "synk1337/Rustyveg";

/// Version of this executable.
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");

// ---------------------------------------------------------------------------------------------
// Versions

/// Version number `MAJOR.MINOR.PATCH[-prerelease]`; a prerelease precedes the final version
/// of the same number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: String,
}

impl Version {
    /// `v0.2.0`, `0.2`, `1.0.0-beta.2`, `1.0.0+build` (metadata is ignored).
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
        std::env::var("RUSTYVEG_UPDATE_CURRENT").ok().and_then(|v| Version::parse(&v)).or_else(|| Version::parse(CURRENT)).expect("package version")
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

/// Prereleases: field by field, numbers compared as numbers (`beta.10` > `beta.9`).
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
// List of published releases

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

/// The newest published version, if it is newer than `current`. `json` is the
/// response of the GitHub `releases` API (drafts are ignored, prereleases count).
pub fn newest(json: &str, current: &Version) -> Result<Option<Release>, String> {
    let list: serde_json::Value = serde_json::from_str(json).map_err(|e| tr!("unreadable response: {error}", error = e))?;
    let Some(list) = list.as_array() else {
        let message = list.get("message").and_then(|m| m.as_str()).unwrap_or(tr("unexpected response"));
        return Err(tr!("GitHub: {message}", message = message));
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

/// Expected fingerprint of `file` in a `SHA256SUMS.txt` (`<hex>  <name>` or `<hex> *<name>`).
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
            self.block(block.try_into().expect("64-byte block"));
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
// Network (curl.exe)

/// Address of the release list, and whether it was replaced for a test.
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
    let out = c.output().map_err(|e| tr!("curl not found ({error})", error = e))?;
    result(&out)?;
    Ok(out.stdout)
}

/// What went wrong, in curl's words.
fn result(out: &std::process::Output) -> Result<(), String> {
    if out.status.success() {
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        let line = err.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or(tr("download failed"));
        Err(line.trim_start_matches("curl: ").to_owned())
    }
}

/// Text of an address (release list, fingerprints).
fn get(url: &str, test: bool) -> Result<String, String> {
    let mut c = curl(test);
    c.args(["--max-time", "20", "--header", "Accept: application/vnd.github+json", url]);
    String::from_utf8(run(c)?).map_err(|_| tr("unreadable response").to_owned())
}

/// Version newer than `current` at `feed_url`.
pub fn check_feed(feed_url: &str, current: &Version, test: bool) -> Result<Option<Release>, String> {
    newest(&get(feed_url, test)?, current)
}

/// Downloads must come from the repository's published releases (except in a test).
fn allowed(url: &str, test: bool) -> bool {
    test || url.starts_with(&format!("https://github.com/{REPO}/releases/download/"))
}

/// Downloads the installer of `release` into `dir` and checks its fingerprint.
pub fn download(release: &Release, dir: &Path, test: bool) -> Result<PathBuf, String> {
    let (Some(installer), Some(sums)) = (&release.installer, &release.sums) else {
        return Err(tr("this version has no verifiable installer").into());
    };
    if !allowed(&installer.url, test) || !allowed(&sums.url, test) {
        return Err(tr("unexpected download address").into());
    }
    let expected = expected_hash(&get(&sums.url, test)?, &installer.name).ok_or(tr("installer checksum missing from SHA256SUMS.txt"))?;
    let name: String = installer.name.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')).collect();
    std::fs::create_dir_all(dir).map_err(|e| tr!("temporary folder: {error}", error = e))?;
    let path = dir.join(if name.is_empty() { "Rustyveg-setup.exe".to_owned() } else { name });
    let _ = std::fs::remove_file(&path);
    let mut c = curl(test);
    c.args(["--max-time", "1800", "--output"]).arg(&path).arg(&installer.url);
    run(c)?;
    let actual = sha256_file(&path).map_err(|e| tr!("reading the installer: {error}", error = e))?;
    if actual != expected {
        let _ = std::fs::remove_file(&path);
        return Err(tr!("the installer checksum does not match ({actual} instead of {expected}): file deleted", actual = &to_hex(&actual)[..12], expected = &to_hex(&expected)[..12]));
    }
    Ok(path)
}

/// Downloads a large file of known size and fingerprint to `to`, beside which its beginning is kept
/// (`.part`): stopped, or cut, it goes on from there the next time.
pub fn fetch(url: &str, to: &Path, bytes: u64, sha256: &str, test: bool, stop: &AtomicBool) -> Result<(), String> {
    let failed = |e: std::io::Error| tr!("{path}: {error}", path = to.display(), error = e);
    if !test && !url.starts_with("https://") {
        return Err(tr("unexpected download address").into());
    }
    std::fs::create_dir_all(to.parent().unwrap_or(Path::new("."))).map_err(failed)?;
    let part = to.with_file_name(format!("{}.part", to.file_name().unwrap_or_default().to_string_lossy()));
    let have = std::fs::metadata(&part).map_or(0, |m| m.len());
    if have > bytes {
        std::fs::remove_file(&part).map_err(failed)?;
    }
    if have != bytes {
        let mut c = curl(test);
        // Given up when nothing comes for a minute.
        c.args(["--speed-limit", "1", "--speed-time", "60", "--continue-at", "-", "--output"]).arg(&part).arg(url);
        c.stdout(Stdio::null());
        let mut child = c.spawn().map_err(|e| tr!("curl not found ({error})", error = e))?;
        loop {
            if stop.load(Memory::Relaxed) {
                let _ = child.kill();
                let _ = child.wait();
                return Ok(());
            }
            if child.try_wait().map_err(failed)?.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        result(&child.wait_with_output().map_err(failed)?)?;
    }
    if to_hex(&sha256_file(&part).map_err(failed)?) != sha256 {
        let _ = std::fs::remove_file(&part);
        return Err(tr("the file received is not the one expected: it was deleted").into());
    }
    std::fs::rename(&part, to).map_err(failed)
}

/// Editor installed (uninstaller next to the executable) rather than a portable copy.
pub fn installed() -> bool {
    std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("unins000.exe").is_file())).unwrap_or(false)
}

/// Runs the installer silently; it will reopen the editor, on `project` if there is one.
pub fn launch_installer(setup: &Path, project: Option<&Path>) -> std::io::Result<()> {
    let mut c = Command::new(setup);
    c.args(["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/SP-"]);
    if let Some(p) = project {
        c.arg(format!("/OUVRIR={}", p.display()));
    }
    c.spawn().map(|_| ())
}

/// Opens a page in the browser.
pub fn open_page(url: &str) {
    if !url.starts_with("https://") || crate::robot::is_on() {
        return;
    }
    #[cfg(windows)]
    let _ = Command::new("explorer").arg(url).spawn();
    #[cfg(target_os = "macos")]
    let _ = Command::new("open").arg(url).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = Command::new("xdg-open").arg(url).spawn();
}

/// Release-notes line (Markdown) as plain text: `**`, `` ` `` removed, bullets "•".
/// Returns the heading level (0: text) and the text.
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
            ui.label(theme::strong(text));
        } else {
            ui.label(text);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Preferences

fn prefs_path() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("Rustyveg").join("preferences.txt")
}

#[derive(Clone, Debug, PartialEq)]
pub struct Prefs {
    /// Check at startup.
    pub auto: bool,
    /// Version the user chose to ignore.
    pub skip: Option<String>,
    /// Render on the GPU (otherwise on the CPU).
    pub gpu: bool,
    /// Memory of the RAM preview (MB); 0: automatic (half of the free memory).
    pub ram_mb: u32,
    /// Clips are moved, sized and turned in the preview.
    pub reframe: bool,
    /// The points of the speed and of the frame follow the edges of a trimmed clip.
    pub points_follow: bool,
    /// The mouse wheel sizes the frame of the Pan/Crop panel (otherwise, it zooms the view).
    pub wheel_frame: bool,
    /// The graphics card may decode the videos that weigh on the processor.
    pub card_reads: bool,
    /// What is taken with the mouse waits until it has clearly moved ([`crate::grip`]).
    pub hold: bool,
    /// Minutes between two automatic copies of the project.
    pub copy_minutes: u32,
    /// How a voice is recorded.
    pub voice: crate::record_ui::Settings,
    /// How a photo of the picture is taken.
    pub photo: crate::photo::Options,
    /// The other screen where the picture was alone the last time.
    pub screen: Option<crate::full_screen::Place>,
    /// Which videos get a proxy, and the space they may take (GB).
    pub proxies: Wanted,
    pub proxy_gb: u32,
    /// The keyboard shortcuts; `None`: never chosen.
    pub keys: Option<Choice>,
    /// Settings of the last export, before they had a file of their own
    /// ([`crate::export_presets`]): only read, and kept as they are.
    pub export: String,
}

impl Prefs {
    pub fn parse(text: &str) -> Prefs {
        let mut p = Prefs::default();
        for line in text.lines() {
            match line.split_once('=') {
                Some(("maj_auto", v)) => p.auto = v.trim() != "0",
                Some(("maj_ignoree", v)) if !v.trim().is_empty() => p.skip = Some(v.trim().to_owned()),
                Some(("moteur_gpu", v)) => p.gpu = v.trim() != "0",
                Some(("apercu_ram_mo", v)) => p.ram_mb = v.trim().parse().unwrap_or(0),
                Some(("recadrer_apercu", v)) => p.reframe = v.trim() != "0",
                Some(("points_suivent_bords", v)) => p.points_follow = v.trim() != "0",
                Some(("molette_cadre", v)) => p.wheel_frame = v.trim() == "1",
                Some(("carte_lit", v)) => p.card_reads = v.trim() != "0",
                Some(("retenue_souris", v)) => p.hold = v.trim() == "1",
                Some(("copie_auto_min", v)) => p.copy_minutes = v.trim().parse().unwrap_or(p.copy_minutes).clamp(1, 120),
                Some(("micro", v)) if !v.trim().is_empty() => p.voice.microphone = Some(v.trim().to_owned()),
                Some(("micro_decompte", v)) => p.voice.count = v.trim().parse().ok().filter(|n| crate::record_ui::COUNTS.contains(n)).unwrap_or(p.voice.count),
                Some(("micro_ecoute", v)) => p.voice.hear = v.trim() != "0",
                Some(("micro_nettoie", v)) => p.voice.clean = v.trim() == "1",
                Some(("micro_retard_ms", v)) => p.voice.delay = v.trim().parse().unwrap_or(0).clamp(-500, 1000),
                Some(("photo_transparente", v)) => p.photo.clear = v.trim() == "1",
                Some(("photo_dans_medias", v)) => p.photo.keep = v.trim() == "1",
                Some(("photo_jpeg", v)) => p.photo.jpeg = v.trim() == "1",
                Some(("image_ecran", v)) => p.screen = crate::full_screen::Place::read(v.trim()),
                Some(("proxys", v)) => p.proxies = v.trim().parse().ok().and_then(|i: usize| Wanted::ALL.get(i).copied()).unwrap_or_default(),
                Some(("proxys_go", v)) => p.proxy_gb = v.trim().parse().unwrap_or(p.proxy_gb).clamp(5, 1000),
                Some(("export", v)) => p.export = v.trim().to_owned(),
                Some((name, v)) if name.starts_with("touches") => drop(p.keys.get_or_insert_default().read(name, v)),
                _ => {}
            }
        }
        p
    }

    pub fn serialize(&self) -> String {
        format!(
            "maj_auto={}\nmaj_ignoree={}\nmoteur_gpu={}\napercu_ram_mo={}\nrecadrer_apercu={}\npoints_suivent_bords={}\nmolette_cadre={}\ncarte_lit={}\nretenue_souris={}\ncopie_auto_min={}\nmicro={}\nmicro_decompte={}\nmicro_ecoute={}\nmicro_nettoie={}\nmicro_retard_ms={}\nphoto_transparente={}\nphoto_dans_medias={}\nphoto_jpeg={}\nimage_ecran={}\nproxys={}\nproxys_go={}\nexport={}\n{}",
            u8::from(self.auto),
            self.skip.as_deref().unwrap_or(""),
            u8::from(self.gpu),
            self.ram_mb,
            u8::from(self.reframe),
            u8::from(self.points_follow),
            u8::from(self.wheel_frame),
            u8::from(self.card_reads),
            u8::from(self.hold),
            self.copy_minutes,
            self.voice.microphone.as_deref().unwrap_or(""),
            self.voice.count,
            u8::from(self.voice.hear),
            u8::from(self.voice.clean),
            self.voice.delay,
            u8::from(self.photo.clear),
            u8::from(self.photo.keep),
            u8::from(self.photo.jpeg),
            self.screen.map_or(String::new(), crate::full_screen::Place::write),
            Wanted::ALL.iter().position(|w| *w == self.proxies).unwrap_or(0),
            self.proxy_gb,
            self.export,
            self.keys.as_ref().map_or(String::new(), Choice::write)
        )
    }
}

impl Default for Prefs {
    fn default() -> Prefs {
        Prefs { auto: true, skip: None, gpu: true, ram_mb: 0, reframe: true, points_follow: true, wheel_frame: false, card_reads: true, hold: false, copy_minutes: 5, voice: Default::default(), photo: Default::default(), screen: None, proxies: Wanted::Heavy, proxy_gb: 50, keys: None, export: String::new() }
    }
}

// ---------------------------------------------------------------------------------------------
// State and interface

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
    /// Update window open.
    pub window: bool,
    /// "Later": no more reminders until the next startup.
    snoozed: bool,
    /// A preference changed but not written yet (a slider being dragged).
    unsaved: bool,
}

/// What the application must do for the update.
pub enum Action {
    /// Save the project if needed, run this installer and close the editor.
    Install(PathBuf),
}

impl Updater {
    /// `persist`: read and write the preferences (not during automatic captures).
    pub fn new(persist: bool) -> Updater {
        let prefs = if persist { Prefs::parse(&std::fs::read_to_string(prefs_path()).unwrap_or_default()) } else { Prefs::default() };
        Updater { phase: Arc::new(Mutex::new(Phase::Idle)), prefs, persist, window: false, snoozed: false, unsaved: false }
    }

    /// Check at startup: published version and preference enabled, or test address.
    pub fn start(&mut self, ctx: &egui::Context, capture: bool) {
        // Installer of a previous update (already installed: the editor was relaunched).
        let _ = std::fs::remove_dir_all(std::env::temp_dir().join("rustyveg-mise-a-jour"));
        let test = feed().1;
        let allowed = std::env::var_os("RUSTYVEG_NO_UPDATE").is_none() && !capture && !cfg!(debug_assertions) && self.prefs.auto;
        if allowed || test {
            self.check(ctx, false);
        }
    }

    fn phase(&self) -> Phase {
        self.phase.lock().expect("update state").clone()
    }

    fn set(&self, p: Phase) {
        *self.phase.lock().expect("update state") = p;
    }

    /// Editor preferences (read at startup).
    pub fn prefs(&self) -> &Prefs {
        &self.prefs
    }

    /// Render engine choice, kept for the next startups.
    pub fn set_gpu(&mut self, on: bool) {
        self.prefs.gpu = on;
        self.save_prefs();
    }

    /// Clips reframed in the preview or not, kept for the next startups.
    pub fn set_reframe(&mut self, on: bool) {
        self.prefs.reframe = on;
        self.save_prefs();
    }

    /// Points that follow the edges of clips or not, kept for the next startups.
    pub fn set_points_follow(&mut self, on: bool) {
        if self.prefs.points_follow != on {
            self.prefs.points_follow = on;
            self.save_prefs();
        }
    }

    /// What the wheel does in the Pan/Crop panel, kept for the next startups.
    pub fn set_wheel_frame(&mut self, on: bool) {
        if self.prefs.wheel_frame != on {
            self.prefs.wheel_frame = on;
            self.save_prefs();
        }
    }

    /// Whether the graphics card may read videos, now and for the next startups.
    pub fn set_card_reads(&mut self, on: bool) {
        rveg_media::decode_on_card(on);
        if self.prefs.card_reads != on {
            self.prefs.card_reads = on;
            self.save_prefs();
        }
    }

    /// How a photo is taken and where the picture is alone, kept for the next startups.
    pub fn set_picture(&mut self, photo: crate::photo::Options, screen: Option<crate::full_screen::Place>) {
        if (self.prefs.photo, self.prefs.screen) != (photo, screen) {
            (self.prefs.photo, self.prefs.screen) = (photo, screen);
            self.save_prefs();
        }
    }

    /// Whether what is taken with the mouse waits before it moves, kept for the next startups.
    pub fn set_hold(&mut self, ctx: &egui::Context, on: bool) {
        crate::grip::set_hold(ctx, on);
        self.prefs.hold = on;
        self.save_prefs();
    }

    /// Minutes between two automatic copies of the project, kept for the next startups.
    pub fn set_copy_minutes(&mut self, minutes: u32) {
        self.prefs.copy_minutes = minutes;
        self.save_prefs();
    }

    /// How a voice is recorded, kept for the next startups.
    pub fn set_voice(&mut self, voice: &crate::record_ui::Settings) {
        if self.prefs.voice != *voice {
            self.prefs.voice = voice.clone();
            self.save_prefs();
        }
    }

    /// Which videos get a proxy, kept for the next startups.
    pub fn set_proxies(&mut self, wanted: Wanted) {
        self.prefs.proxies = wanted;
        self.save_prefs();
    }

    /// Space the proxies may take (GB); `save`: as for [`Updater::set_ram_mb`].
    pub fn set_proxy_gb(&mut self, gb: u32, save: bool) {
        let changed = self.prefs.proxy_gb != gb;
        self.prefs.proxy_gb = gb;
        if save && (changed || self.unsaved) {
            self.save_prefs();
        }
        self.unsaved = !save && (changed || self.unsaved);
    }

    /// The keyboard shortcuts, from now on and for the next startups.
    pub fn set_keys(&mut self, choice: Choice) {
        crate::keys::activate(&choice);
        self.prefs.keys = Some(choice);
        self.save_prefs();
    }

    /// Memory of the RAM preview (MB, 0: automatic); `save`: kept for the next startups (once a
    /// slider is let go, not at each of its steps).
    pub fn set_ram_mb(&mut self, mb: u32, save: bool) {
        let changed = self.prefs.ram_mb != mb;
        self.prefs.ram_mb = mb;
        if save && (changed || self.unsaved) {
            self.save_prefs();
        }
        self.unsaved = !save && (changed || self.unsaved);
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

    /// Requests the release list in the background. `manual`: the result is shown even if there is
    /// nothing new, and an ignored version is still offered.
    pub fn check(&mut self, ctx: &egui::Context, manual: bool) {
        if matches!(self.phase(), Phase::Checking | Phase::Downloading(_)) || crate::robot::is_on() {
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
                Err(e) if manual => Phase::Failed(tr!("Could not check for updates: {error}", error = e)),
                _ => Phase::Idle,
            };
            *phase.lock().expect("update state") = next;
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
                Err(e) => Phase::Failed(tr!("Could not update: {error}", error = e)),
            };
            *phase.lock().expect("update state") = next;
            ctx.request_repaint();
        });
    }

    /// The installer could not be launched.
    pub fn failed(&mut self, message: String) {
        self.set(Phase::Failed(message));
        self.window = true;
    }

    /// Button in the menu bar when a newer version exists.
    pub fn badge(&mut self, ui: &mut egui::Ui) {
        let text = match self.phase() {
            Phase::Available(r) if !self.snoozed => icons::with(icons::DOWNLOAD, tr!("Rustyveg {version} available", version = r.version)),
            Phase::Downloading(r) => icons::with(icons::DOWNLOAD, format!("Rustyveg {}…", r.version)),
            Phase::Ready(r, _) => icons::with(icons::DOWNLOAD, tr!("Install Rustyveg {version}", version = r.version)),
            _ => return,
        };
        let button = egui::Button::new(RichText::new(text).color(theme::GOOD)).fill(theme::faded(theme::GOOD, 0.14));
        if ui.add(button).on_hover_text(tr("New version of Rustyveg")).clicked() {
            self.window = true;
        }
    }

    /// Entries of the Help menu.
    pub fn help_menu(&mut self, ui: &mut egui::Ui) {
        ui.label(theme::note(format!("Rustyveg {CURRENT}")));
        if ui.button(tr("Check for updates…")).clicked() {
            let ctx = ui.ctx().clone();
            self.check(&ctx, true);
            ui.close();
        }
        if ui.checkbox(&mut self.prefs.auto, tr("Check at startup")).on_hover_text(tr("Asks GitHub whether a newer version exists (no other data is sent)")).changed() {
            self.save_prefs();
        }
    }

    /// Update window; returns the action for the application to carry out.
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
        egui::Window::new(tr("Rustyveg update")).title_bar(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO).show(ctx, |ui| {
            ui.set_width(460.0);
            open = !theme::window_head(ui, icons::DOWNLOAD, tr("Rustyveg update"), true);
            match &phase {
                Phase::Idle => {}
                Phase::Checking => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(tr("Looking for a new version…"));
                    });
                }
                Phase::UpToDate => {
                    ui.label(tr!("Rustyveg is up to date (version {version}).", version = Version::current()));
                    ui.add_space(6.0);
                    if ui.button(tr("Close")).clicked() {
                        next = Some(Phase::Idle);
                    }
                }
                Phase::Failed(e) => {
                    ui.label(theme::warning(e));
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.button(tr("Retry")).clicked() {
                            retry = true;
                        }
                        if ui.button(tr("Releases page")).clicked() {
                            open_page(&format!("https://github.com/{REPO}/releases"));
                        }
                        if ui.button(tr("Close")).clicked() {
                            next = Some(Phase::Idle);
                        }
                    });
                }
                Phase::Available(r) | Phase::Downloading(r) | Phase::Ready(r, _) => {
                    ui.label(theme::strong(&r.title));
                    ui.label(theme::note(tr!("Installed version: {version}", version = Version::current())));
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
                                let text = match &r.installer {
                                    Some(a) => tr!("Downloading and verifying ({size} MB)…", size = format!("{:.0}", a.size as f64 / 1e6)),
                                    None => tr("Downloading and verifying…").to_owned(),
                                };
                                ui.label(text);
                            });
                        }
                        Phase::Ready(_, path) => {
                            ui.label(tr("The installer is ready and verified. The editor will close (the project is saved first), then reopen up to date."));
                            ui.add_space(6.0);
                            if theme::main_button(ui, true, tr("Install and restart")).clicked() {
                                action = Some(Action::Install(path.clone()));
                            }
                        }
                        _ => {
                            theme::flow(ui, |ui| {
                                if installed() && r.installer.is_some() && r.sums.is_some() {
                                    if theme::main_button(ui, true, tr("Update")).on_hover_text(tr("Downloads the installer, verifies its checksum, then installs it")).clicked() {
                                        next = Some(Phase::Downloading(r.clone()));
                                    }
                                } else if theme::main_button(ui, true, tr("Download…")).on_hover_text(tr("Portable copy: opens the release page")).clicked() {
                                    open_page(&r.page);
                                }
                                if ui.button(tr("Later")).clicked() {
                                    self.snoozed = true;
                                    self.window = false;
                                }
                                if ui.button(tr("Skip this version")).clicked() {
                                    self.prefs.skip = Some(r.version.to_string());
                                    self.save_prefs();
                                    next = Some(Phase::Idle);
                                }
                                if !r.page.is_empty() && ui.link(tr("Release notes on GitHub")).clicked() {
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
                self.set(Phase::Failed(tr!("Dry run: the verified installer would be launched ({path}).", path = path.display())));
                return None;
            }
        }
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::Profile;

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
        // A million "a"s, given in chunks of irregular sizes.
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
        {"tag_name": "v0.3.0", "draft": true, "name": "draft", "assets": []},
        {"tag_name": "v0.2.1", "draft": false, "prerelease": true, "name": "Rustyveg 0.2.1", "body": "Fixes",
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
        assert_eq!(r.version.to_string(), "0.2.1", "the 0.3.0 draft is ignored");
        assert_eq!(r.installer.as_ref().unwrap().name, "Rustyveg-0.2.1-setup.exe");
        assert_eq!(r.sums.as_ref().unwrap().size, 300);
        assert!(allowed(&r.installer.unwrap().url, false));
        assert!(!allowed("https://example.com/Rustyveg-0.2.1-setup.exe", false));
        // Up to date, or newer than everything published: nothing.
        assert_eq!(newest(FEED, &Version::parse("0.2.1").unwrap()).unwrap(), None);
        assert_eq!(newest("[]", &current).unwrap(), None);
        // API error (rate limit…): the message is returned.
        assert!(newest(r#"{"message": "API rate limit exceeded"}"#, &current).unwrap_err().contains("rate limit"));
        // A release without a title gets one.
        let older = newest(FEED, &Version::parse("0.1.0").unwrap()).unwrap();
        assert!(older.is_some());
        let only_020 = r#"[{"tag_name": "0.2.0", "assets": []}]"#;
        assert_eq!(newest(only_020, &current).unwrap().unwrap().title, "Rustyveg 0.2.0");
    }

    #[test]
    fn release_notes_are_shown_as_plain_text() {
        assert_eq!(plain_line("## Installer"), (2, "Installer".to_owned()));
        assert_eq!(plain_line("- **`Rustyveg-0.1.0-setup.exe`**: installer"), (0, "• Rustyveg-0.1.0-setup.exe: installer".to_owned()));
        assert_eq!(plain_line("  - Click “Run anyway”."), (0, "    ◦ Click “Run anyway”.".to_owned()));
        assert_eq!(plain_line("An **unfinished** version"), (0, "An unfinished version".to_owned()));
    }

    #[test]
    fn checksums_and_preferences_are_read_back() {
        let sums = "0000000000000000000000000000000000000000000000000000000000000000  autre.zip\nba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad *Rustyveg-0.2.1-setup.exe\n";
        assert_eq!(to_hex(&expected_hash(sums, "Rustyveg-0.2.1-setup.exe").unwrap()), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert!(expected_hash(sums, "absent.exe").is_none());
        let p = Prefs { auto: false, skip: Some("0.2.1".into()), gpu: false, ram_mb: 6144, reframe: false, points_follow: false, wheel_frame: true, card_reads: false, hold: true, copy_minutes: 2, voice: crate::record_ui::Settings { microphone: Some("wasapi:{0.0.1.0}.{a=b}".into()), count: 5, hear: false, clean: true, delay: -20 }, photo: crate::photo::Options { clear: true, keep: true, jpeg: true }, screen: crate::full_screen::Place::read("above,1"), proxies: Wanted::Asked, proxy_gb: 120, keys: Some(Choice::of(Profile::Resolve)), export: "av1,0,24".into() };
        assert_eq!(Prefs::parse(&p.serialize()), p);
        assert!(p.screen.is_some());
        assert_eq!(Prefs::parse(""), Prefs { auto: true, skip: None, gpu: true, ram_mb: 0, reframe: true, points_follow: true, wheel_frame: false, card_reads: true, hold: false, copy_minutes: 5, voice: Default::default(), photo: Default::default(), screen: None, proxies: Wanted::Heavy, proxy_gb: 50, keys: None, export: String::new() });
        // File from a previous version: the GPU by default, the RAM preview's memory automatic.
        let old = Prefs::parse("maj_auto=0\nmaj_ignoree=\n");
        assert!(old.gpu);
        assert_eq!((old.ram_mb, old.copy_minutes), (0, 5));
    }

    /// A large file: whole, from where it stopped, and refused when it is another one.
    #[test]
    fn a_download_goes_on_from_where_it_stopped() {
        let dir = std::env::temp_dir().join(format!("rustyveg-fetch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("there")).unwrap();
        let from = dir.join("there").join("model.bin");
        let content: Vec<u8> = (0..200_000u32).map(|i| (i * 7 % 251) as u8).collect();
        std::fs::write(&from, &content).unwrap();
        let sha = to_hex(&sha256_file(&from).unwrap());
        let url = format!("file:///{}", from.display().to_string().replace('\\', "/"));
        let (to, part) = (dir.join("here").join("model.bin"), dir.join("here").join("model.bin.part"));
        let go = |sha: &str, stop: bool| fetch(&url, &to, content.len() as u64, sha, true, &AtomicBool::new(stop));
        assert!(fetch(&url, &to, 1, &sha, false, &AtomicBool::new(false)).is_err(), "only https outside a test");
        go(&sha, true).unwrap();
        assert!(!to.exists(), "stopped at once");
        std::fs::write(&part, &content[..90_000]).unwrap();
        go(&sha, false).unwrap();
        assert!(std::fs::read(&to).unwrap() == content && !part.exists());
        std::fs::remove_file(&to).unwrap();
        assert!(go(&"0".repeat(64), false).is_err());
        assert!(!to.exists() && !part.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// End to end with `curl` on local files: list, download, fingerprint;
    /// a tampered installer is refused and deleted.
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
        // Outside a test, a local address is refused.
        assert!(download(&release, &dir.join("recu"), false).is_err());
        let got = download(&release, &dir.join("recu"), true).unwrap();
        assert_eq!(std::fs::read(&got).unwrap(), b"faux installeur");
        // Installer tampered with after the fingerprints were published.
        std::fs::write(&setup, b"installeur piege").unwrap();
        let err = download(&release, &dir.join("recu"), true).unwrap_err();
        assert!(err.contains("checksum"), "{err}");
        assert!(!dir.join("recu").join("Rustyveg-9.9.9-setup.exe").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
