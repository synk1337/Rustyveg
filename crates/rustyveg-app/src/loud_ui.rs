//! The loudness of the timeline ([`rveg_engine::loud`]) in the interface: the settings of the master bus in the
//! Properties panel, its mark in the mixer, its line in the export window; and the sound listened to for it, in
//! the background, as soon as it has changed.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use eframe::egui::{self, Align2, CursorIcon, Rect, RichText, Sense, Stroke, pos2, vec2};
use rveg_audio::loud::{Fitted, Heard, Moment, Reading};
use rveg_core::i18n::{decimal, n_, tr, trc};
use rveg_core::{Time, tr};
use rveg_engine::loud::{self, CEILING, Found, LOUDNESS, Loudness, TARGETS};
use rveg_engine::{Project, Runtime};

use crate::app::{FxTarget, State};
use crate::dock::Tab;
use crate::inspector::{float_env, fx_section};
use crate::{icons, theme};

/// How long nothing must have changed before the sound is listened to again.
const STILL: Duration = Duration::from_millis(1200);
/// Milliseconds of sound kept once listened to (8 bytes each), for the settings to act at once.
const KEPT: usize = 8_000_000;
/// Held back by more than this, a sound loses its punch.
const TOO_MUCH: f32 = 6.0;

/// What is known of the loudness, and what is being listened to.
pub struct Listening {
    job: Option<Job>,
    /// What was listened to, the last one first, with its print.
    heard: Vec<(u64, Arc<Heard>)>,
    known: Option<Known>,
    /// The project and its media when last looked at, and since when they are the same.
    seen: (Look, Instant),
    /// Those it was done for; `false`: only to know that the gain is still the right one.
    done: Option<(Look, bool)>,
    /// The settings what is known is for.
    asked: Option<Loudness>,
    /// The settings are in sight: they show how loud it is, brought to a level or not.
    pub in_sight: bool,
    /// How loud it was at the last moment played, since playback started.
    pub live: Option<Moment>,
}

/// The revision of the project, its media.
type Look = (u64, usize);

impl Default for Listening {
    fn default() -> Listening {
        Listening { job: None, heard: Vec::new(), known: None, seen: ((0, 0), Instant::now()), done: None, asked: None, in_sight: false, live: None }
    }
}

/// How loud the timeline is.
struct Known {
    before: Reading,
    /// Brought to its level, or what it would be.
    fitted: Option<Fitted>,
    /// Each tenth of a second, as it comes out.
    curve: Vec<f32>,
}

/// The sound being listened to.
struct Job {
    since: Instant,
    /// What it was started for.
    project: Arc<Project>,
    look: Look,
    whole: bool,
    far: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
    rx: Receiver<Option<Answer>>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

struct Answer {
    print: u64,
    heard: Arc<Heard>,
    known: Known,
    /// The settings it is for.
    asked: Loudness,
}

impl Listening {
    /// How far the listening is (0..1), while there is some that takes a while.
    fn progress(&self) -> Option<f32> {
        let job = self.job.as_ref().filter(|j| j.since.elapsed() > Duration::from_millis(400))?;
        Some(f32::from_bits(job.far.load(Ordering::Relaxed))).filter(|x| *x > 0.0)
    }

    /// Whether there is nothing to find out any more.
    fn is_known(&self, whole: bool) -> bool {
        self.done.is_some_and(|(look, all)| look == self.seen.0 && (all || !whole))
    }

    fn keep(&mut self, print: u64, heard: Arc<Heard>) {
        self.heard.retain(|h| h.0 != print);
        self.heard.insert(0, (print, heard));
        let mut room = KEPT;
        let mut first = true;
        self.heard.retain(|h| {
            let fits = std::mem::take(&mut first) || h.1.len() <= room;
            room = room.saturating_sub(h.1.len());
            fits
        });
    }
}

/// The settings asked for: those of the project, or the usual ones as long as it has none.
fn asked(p: &Project) -> Loudness {
    p.loudness.clone().unwrap_or(Loudness { on: false, ..Loudness::default() })
}

/// `whole`: how loud it is has to be shown; otherwise only the gain matters, and `None` says it is the right one.
fn answer(p: &Project, rt: &Runtime, heard: &[(u64, Arc<Heard>)], whole: bool, go: &(dyn Fn(f32) -> bool + Sync)) -> Option<Answer> {
    let (print, asked) = (loud::print(p, rt), asked(p));
    let heard = match heard.iter().find(|h| h.0 == print) {
        Some(h) => h.1.clone(),
        None if !whole && asked.is_for(print) => return None,
        None => Arc::new(loud::listen(p, rt, Time::ZERO, p.ends(), go)?),
    };
    let fitted = heard.fit(asked.target, asked.ceiling);
    let curve = match &fitted {
        Some(f) if asked.on => heard.curve(f.gain_db, Some(asked.ceiling)),
        _ => heard.curve(0.0, None),
    };
    Some(Answer { print, known: Known { before: heard.reading(), fitted, curve }, heard, asked })
}

/// The gain found goes into the project, if it is another one.
fn learn(st: &mut State, a: &Answer) {
    let Some(l) = st.doc.project.loudness.as_ref().filter(|l| l.on && !l.is_for(a.print)) else { return };
    let gain_db = a.known.fitted.as_ref().map_or(0.0, |f| f.gain_db);
    // Read again from its file, a project may be another one by a hair: that is no reason to change it.
    if l.found.is_some_and(|f| (f.target, f.ceiling) == (l.target, l.ceiling) && (f.gain_db - gain_db).abs() < 0.02) {
        return;
    }
    let found = Found { print: a.print, target: a.asked.target, ceiling: a.asked.ceiling, gain_db };
    st.doc.note(|p| p.loudness.iter_mut().for_each(|l| l.found = Some(found)));
}

/// Listens to the timeline when it has changed, if its loudness is of use. Called at every frame; `project` is
/// the one of `st`.
pub fn poll(st: &mut State, ctx: &egui::Context, project: &Arc<Project>) {
    let look = (st.doc.revision(), Arc::as_ptr(&st.rt) as usize);
    let down = crate::windows::any_down(ctx);
    let l = &mut st.loudness;
    if l.seen.0 != look {
        l.seen = (look, Instant::now());
        // What is being listened to may not be the sound any more.
        l.job = l.job.take().filter(|j| j.look.1 == look.1 && loud::alike(&j.project, project));
        if let Some(j) = l.job.as_mut().filter(|j| j.project.loudness == project.loudness) {
            j.look = look;
        }
    }
    match l.job.as_ref().map(|j| j.rx.try_recv()) {
        Some(Err(TryRecvError::Empty)) => ctx.request_repaint_after(Duration::from_millis(100)),
        Some(end) => {
            let job = l.job.take();
            let a = end.ok().flatten();
            if let Some(a) = &a {
                l.keep(a.print, a.heard.clone());
            }
            // A gesture makes the project again from where it started: what is found out is shown meanwhile, and
            // noted at its end.
            if let Some(job) = job.filter(|j| j.look == look && !down) {
                if let Some(a) = &a {
                    learn(st, a);
                }
                // What was noted is no change of the sound.
                let l = &mut st.loudness;
                l.seen.0.0 = st.doc.revision();
                l.asked.clone_from(&st.doc.project.loudness);
                l.done = Some((l.seen.0, job.whole));
            }
            if let Some(a) = a {
                st.loudness.known = Some(a.known);
            }
        }
        None => {}
    }
    let on = project.loudness.as_ref().filter(|l| l.on);
    let never = on.is_some_and(|l| l.found.is_none());
    let l = &mut st.loudness;
    let whole = std::mem::take(&mut l.in_sight);
    if l.job.is_some() || l.is_known(whole) || !(whole || on.is_some()) || st.doc.revision() != look.0 {
        return;
    }
    // Only the level asked for was changed: the sound was heard already, it is answered at once.
    let turned = l.known.is_some() && l.asked != project.loudness;
    // Its media and its voices have to be known, and a sound that plays comes first, unless it waits for its level.
    let busy = !turned && (down || (st.playing && !never)) || st.rt.opening() > 0 || st.ducking.progress().is_some();
    if busy || (l.known.is_some() && !turned && l.seen.1.elapsed() < STILL) {
        ctx.request_repaint_after(Duration::from_millis(100));
        return;
    }
    l.asked.clone_from(&project.loudness);
    let (far, stop, (tx, rx)) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicBool::new(false)), channel());
    l.job = Some(Job { since: Instant::now(), project: project.clone(), look, whole, far: far.clone(), stop: stop.clone(), rx });
    let (project, rt, heard, ctx) = (project.clone(), st.rt.clone(), l.heard.clone(), ctx.clone());
    std::thread::spawn(move || {
        let go = |x: f32| {
            far.store(x.to_bits(), Ordering::Relaxed);
            !stop.load(Ordering::Relaxed)
        };
        let _ = tx.send(answer(&project, &rt, &heard, whole, &go));
        ctx.request_repaint();
    });
}

impl State {
    /// The master bus is chosen, and nothing else.
    pub fn select_master(&mut self) {
        self.selection.clear();
        self.transitions.ids.clear();
        (self.selected_track, self.selected_media, self.selected_bus, self.selected_master) = (None, None, None, true);
    }
}

/// The settings of the loudness come in sight.
pub fn show(st: &mut State) {
    st.select_master();
    st.show_tab(Tab::Properties);
}

/// In the bar at the bottom of the editor.
pub fn progress(ui: &mut egui::Ui, st: &State) {
    if let Some(share) = st.loudness.progress() {
        theme::progress_chip(ui, &listening(share), share).on_hover_text(tr!("The whole timeline is listened to, to know how loud it is. The work goes on meanwhile"));
    }
}

fn listening(share: f32) -> String {
    tr!("Measuring the loudness: {percent}%", percent = format!("{:.0}", share * 100.0))
}

/// "−14.0", with as many decimals.
fn number(x: f32, decimals: usize) -> String {
    let text = decimal(f64::from(x.abs()), decimals);
    if !x.is_finite() {
        "−∞".to_owned()
    } else if x < 0.0 && text.chars().any(|c| ('1'..='9').contains(&c)) {
        format!("−{text}")
    } else {
        text
    }
}

/// "−14 LUFS".
pub fn lufs(x: f32) -> String {
    format!("{} LUFS", number(x, usize::from((x - x.round()).abs() > 0.04)))
}

/// What is known about the levels asked for: who asks for them, and how surely.
fn about(target: usize) -> &'static str {
    match target {
        0 => tr!("YouTube and Spotify turn down what is louder, and what is quieter sounds weak beside the others. Spotify asks for −14 LUFS; YouTube, TikTok and Instagram do not publish theirs: −14 is what most people use"),
        1 => tr!("−16 LUFS: what Apple Podcasts asks for"),
        2 => tr!("−23 LUFS: the EBU R 128 standard, required by the channels"),
        _ => tr!("−24 LUFS and peaks at −2: the ATSC A/85 standard, required by the channels"),
    }
}

/// The choice of a level, by who asks for it.
fn targets(ui: &mut egui::Ui, l: &mut Loudness, width: f32) -> bool {
    let name = l.known().map_or_else(|| tr!("Custom level").to_owned(), |i| tr(TARGETS[i].name).to_owned());
    let mut changed = false;
    theme::combo("loudness target").selected_text(name).width(width).truncate().show_ui(ui, |ui| {
        for (i, t) in TARGETS.iter().enumerate() {
            let text = theme::entry(&format!("{}\t{}", tr(t.name), lufs(t.target)));
            if ui.add(egui::Button::selectable(l.known() == Some(i), text).min_size(vec2(260.0, 0.0))).on_hover_text(about(i)).clicked() {
                (l.target, l.ceiling) = (t.target, t.ceiling);
                changed = true;
            }
        }
    });
    changed
}

fn tip() -> &'static str {
    tr!("The whole sound is turned up or down once and for all, and its highest peaks are held back so that nothing clips. It is the last thing it goes through, when it plays as in exports: the mix itself stays as it is")
}

/// Its line in the export window. Returns the loudness once changed.
pub fn row(ui: &mut egui::Ui, p: &Project) -> Option<Loudness> {
    let mut l = asked(p);
    theme::name(ui, tr!("Loudness"));
    let mut changed = false;
    ui.horizontal(|ui| {
        changed = ui.checkbox(&mut l.on, tr!("At the level of:")).on_hover_text(tip()).changed();
        ui.add_enabled_ui(l.on, |ui| changed |= targets(ui, &mut l, 190.0));
        if l.on {
            ui.label(theme::note(lufs(l.target)));
        }
    });
    ui.end_row();
    changed.then_some(l)
}

/// The mark of the master bus in the mixer: the level it comes out at. `alone`: there is no room for the bars
/// ([`live`]), and while it plays it says how loud it is so far. Returns whether it was clicked.
pub fn chip(ui: &egui::Ui, st: &State, row: Rect, alone: bool, id: egui::Id) -> bool {
    let on = st.doc.project.loudness.as_ref().filter(|l| l.on);
    let heard = st.loudness.live.filter(|m| alone && st.playing && m.whole.is_finite());
    let resp = ui.interact(row, id, Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
    let color = if resp.hovered() { theme::BRIGHT } else if on.is_some() { theme::MARK } else { theme::DIM };
    let painter = ui.painter();
    painter.rect_filled(row, theme::ROUND, if resp.hovered() { theme::HOVER } else { theme::FIELD });
    if let Some(share) = st.loudness.progress() {
        painter.with_clip_rect(row.with_max_x(row.left() + row.width() * share)).rect_filled(row, theme::ROUND, theme::faded(theme::CHOSEN, 0.75));
    }
    let (text, color) = match heard {
        Some(m) => (format!("{} LUFS", number(m.whole, 1)), color_of(m.whole, &asked(&st.doc.project))),
        None => (on.map_or_else(|| tr!("Loudness").to_owned(), |l| lufs(l.target)), color),
    };
    let text = theme::cut(painter, &text, theme::font(theme::TINY), color, row.width() - 8.0);
    painter.galley(row.center() - text.size() / 2.0, text, color);
    let tip = match on {
        Some(l) => tr!("The whole comes out at {level}. Click for its settings", level = lufs(l.target)),
        None => tr!("Bring the whole to the level YouTube, podcasts or the television expect. Click for its settings").to_owned(),
    };
    let tip = match heard {
        Some(m) => format!("{}\n{}\n\n{tip}", tr!("How loud it is since playback started: {level}", level = lufs(m.whole)), said(m.whole, &asked(&st.doc.project))),
        None => tip,
    };
    resp.on_hover_text(tip).clicked()
}

/// How far under the level asked for, and over it, the bars go (dB).
const UNDER: f32 = 24.0;
const OVER: f32 = 6.0;

/// How loud it is while it plays, in two bars of `height` one under the other from the top of `place`, with a line at
/// the level asked for: over the last three seconds, then since playback started. Clicked: its settings are asked for.
pub fn live(ui: &egui::Ui, st: &State, place: Rect, height: f32, id: egui::Id) -> bool {
    let l = asked(&st.doc.project);
    let m = st.loudness.live;
    let painter = ui.painter().with_clip_rect(place.intersect(ui.clip_rect()));
    // Paused, they stay, a little further away.
    let lit = if st.playing { 1.0 } else { 0.65 };
    let share = |x: f32| ((x - l.target + UNDER) / (UNDER + OVER)).clamp(0.0, 1.0);
    let bar = |row: usize, name: &str, value: Option<f32>, color| {
        let r = Rect::from_min_size(pos2(place.left(), place.top() + row as f32 * height), vec2(place.width(), height - 2.0));
        // The number beside the bar, which has a line across it.
        let (r, beside) = r.split_left_right_at_x(r.right() - 32.0);
        painter.rect_filled(r, 2.0, theme::FIELD);
        let known = value.filter(|v| v.is_finite());
        if let Some(v) = known {
            painter.rect_filled(r.with_max_x(r.left() + share(v) * r.width()), 2.0, theme::faded(color, 0.5 * lit));
        }
        theme::vline(&painter, r.left() + share(l.target) * r.width(), r.y_range(), 1.0, theme::MARK);
        let text = known.map_or_else(|| "–".to_owned(), |v| number(v, 1));
        let number = painter.layout_no_wrap(text, theme::digits(9.5), if known.is_some() { theme::faded(theme::BRIGHT, lit) } else { theme::DIM });
        painter.galley(pos2(beside.right() - number.size().x, r.center().y - number.size().y / 2.0), number, theme::BRIGHT);
        let name = theme::cut(&painter, name, theme::font(theme::TINY), theme::TEXT, r.width() - 7.0);
        painter.galley(pos2(r.left() + 5.0, r.center().y - name.size().y / 2.0), name, theme::TEXT);
    };
    // A loud moment is one that stands out; the whole is too loud, or not loud enough.
    bar(0, trc("loudness meter", "Now"), m.map(|m| m.lately), if m.is_some_and(|m| m.lately > l.target + 3.0) { theme::WARN } else { theme::AUDIO });
    bar(1, tr!("So far"), m.map(|m| m.whole), m.map_or(theme::AUDIO, |m| color_of(m.whole, &l)));
    let resp = ui.interact(Rect::from_min_size(place.min, vec2(place.width(), 2.0 * height)), id, Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
    let resp = resp.on_hover_ui(|ui| {
        ui.label(tr!("How loud it is while it plays, over the last three seconds then since playback started. The line: {level}, the level asked for", level = lufs(l.target)));
        if let Some(m) = m.filter(|m| m.whole.is_finite()) {
            ui.label(theme::strong(said(m.whole, &l)));
            ui.label(tr!("Highest peak: {n} dB", n = number(m.peak, 1)));
        }
    });
    resp.clicked()
}

/// Too loud for the level asked for, close to it, or under it.
fn color_of(loudness: f32, l: &Loudness) -> egui::Color32 {
    if loudness > l.target + 1.0 {
        theme::WARN
    } else if loudness > l.target - 1.0 {
        theme::GOOD
    } else {
        theme::AUDIO
    }
}

/// Where what is heard stands beside the level asked for.
fn said(loudness: f32, l: &Loudness) -> String {
    let db = |x: f32| decimal(f64::from(x.abs()), 1);
    match l.target - loudness {
        off @ 0.5.. => tr!("{n} dB too quiet for this level.", n = db(off)),
        off if off <= -0.5 => tr!("{n} dB too loud for this level.", n = db(off)),
        _ => tr!("It is already at this level.").to_owned(),
    }
}

/// The settings of the master bus, in the Properties panel.
pub fn settings(ui: &mut egui::Ui, st: &mut State) -> Option<&'static str> {
    let (rt, rate, t) = (st.rt.clone(), st.doc.project.settings.frame_rate, st.cursor);
    let mut changed = None;
    theme::title(ui, icons::SPEAKER, tr!("Master"), tr!("Audio master"));
    theme::grid(ui, "master", |ui| {
        theme::name(ui, tr!("Volume"));
        if float_env(ui, &mut st.doc.project.master_volume_db, (-60.0, 12.0, 0.0), "dB", t, rate) {
            changed = Some(n_("Master volume"));
        }
        ui.end_row();
    });
    changed = loudness(ui, st).or(changed);
    if fx_section(ui, "master effects", tr!("Master bus FX (audio)"), &rt.registry, &st.doc.project.master_fx) {
        st.fx_target = Some(FxTarget::Master);
        st.show_tab(Tab::Fx);
    }
    changed
}

fn loudness(ui: &mut egui::Ui, st: &mut State) -> Option<&'static str> {
    let mut l = asked(&st.doc.project);
    let note = l.on.then(|| lufs(l.target));
    if !theme::fold(ui, "loudness", tr!("Loudness"), note.as_deref(), true) {
        return None;
    }
    st.loudness.in_sight = true;
    if !st.loudness.is_known(true) {
        ui.ctx().request_repaint();
    }
    let mut changed = ui.checkbox(&mut l.on, tr!("Bring the sound to this level")).on_hover_text(tip()).changed();
    theme::grid(ui, "loudness target", |ui| {
        theme::name(ui, tr!("Made for")).on_hover_text(tr!("Who the video is for: each asks for its own level"));
        let width = ui.available_width().clamp(80.0, 220.0);
        changed |= targets(ui, &mut l, width);
        ui.end_row();
    });
    ui.add_space(4.0);
    let known = st.loudness.known.as_ref();
    let heard = known.filter(|k| k.before.loudness.is_finite());
    let mut to = None;
    if let Some(share) = st.loudness.progress() {
        theme::progress_bar(ui, &listening(share), share);
    } else if let Some(k) = heard {
        verdict(ui, k, &l);
    } else if known.is_some() {
        ui.label(theme::note(tr!("There is nothing to hear yet.")));
    }
    if let Some(k) = heard {
        ui.add_space(4.0);
        to = graph(ui, k, &l, st.cursor);
        ui.add_space(4.0);
    }
    theme::grid(ui, "loudness settings", |ui| {
        theme::name(ui, tr!("Loudness")).on_hover_text(tr!("How loud the whole is to the ear, silences left out. The nearer to 0, the louder"));
        changed |= crate::grip::slider(ui, &mut l.target, LOUDNESS.0..=LOUDNESS.1, |s| s.clamping(egui::SliderClamping::Edits).max_decimals(1).suffix(" LUFS")).changed();
        ui.end_row();
        theme::name(ui, tr!("Peaks at most")).on_hover_text(tr!("The highest the sound gets, between its samples too. At −1, it still does not clip once compressed in MP3 or AAC"));
        changed |= crate::grip::slider(ui, &mut l.ceiling, CEILING.0..=CEILING.1, |s| s.clamping(egui::SliderClamping::Edits).max_decimals(1).suffix(" dB")).changed();
        ui.end_row();
    });
    if let Some(k) = heard {
        ui.add_space(4.0);
        readings(ui, k, &l);
    }
    // While it plays, and what was heard then.
    if st.playing || st.loudness.live.is_some() {
        ui.add_space(6.0);
        ui.label(theme::note(tr!("While it plays")));
        let (place, _) = ui.allocate_exact_size(vec2(ui.available_width().clamp(60.0, 420.0), 36.0), Sense::hover());
        live(ui, st, place, 18.0, ui.scope_id().with("live"));
    }
    if let Some(t) = to {
        st.set_cursor(crate::timeline::snap_to_frame(t, st.doc.project.settings.frame_rate));
    }
    if changed {
        st.doc.project.loudness = Some(l);
    }
    changed.then_some(LABEL)
}

/// The name of a change of the loudness in the history.
pub const LABEL: &str = n_("Loudness");

/// How loud it was mixed, and how loud it comes out.
fn readings(ui: &mut egui::Ui, k: &Known, l: &Loudness) {
    let after = k.fitted.as_ref().filter(|_| l.on).map(|f| &f.after);
    let digits = |x: f32, unit: &str| RichText::new(format!("{} {unit}", number(x, 1))).font(theme::digits(theme::SMALL));
    egui::Grid::new("loudness readings").num_columns(3).spacing(vec2(14.0, 3.0)).show(ui, |ui| {
        ui.label("");
        ui.label(theme::note(tr!("As mixed")));
        if after.is_some() {
            ui.label(theme::note(tr!("Comes out")));
        }
        ui.end_row();
        let range = tr!("From its quiet passages to its loud ones: small for a video that is loud all along, large for a film");
        for (name, tip, unit, of) in [
            (tr!("Loudness"), "", "LUFS", (|r| r.loudness) as fn(&Reading) -> f32),
            (tr!("Loudest moment"), tr!("The loudest three seconds"), "LUFS", |r| r.loudest),
            (tr!("Highest peak"), "", "dB", |r| r.peak),
            (tr!("Loudness range"), range, "dB", |r| r.range),
        ] {
            let resp = ui.label(theme::note(name));
            if !tip.is_empty() {
                resp.on_hover_text(tip);
            }
            ui.label(digits(of(&k.before), unit));
            if let Some(a) = after {
                ui.label(digits(of(a), unit).color(theme::BRIGHT));
            }
            ui.end_row();
        }
    });
}

/// What it takes to be at the level, in plain words.
fn verdict(ui: &mut egui::Ui, k: &Known, l: &Loudness) {
    let db = |x: f32| decimal(f64::from(x.abs()), 1);
    let Some(f) = k.fitted.as_ref() else { return };
    if !l.on {
        ui.label(theme::note(said(k.before.loudness, l)));
        return;
    }
    let gain = if f.gain_db < 0.0 { tr!("Turned down by {n} dB.", n = db(f.gain_db)) } else { tr!("Turned up by {n} dB.", n = db(f.gain_db)) };
    let held = if f.held_db < 0.1 {
        tr!("No peak needs holding back.").to_owned()
    } else {
        tr!("Peaks held back by {n} dB at most, {percent}% of the time.", n = db(f.held_db), percent = if f.held_share < 0.01 { "< 1".to_owned() } else { format!("{:.0}", f.held_share * 100.0) })
    };
    ui.label(theme::note(format!("{gain} {held}")));
    if f.after.loudness < l.target - 0.3 {
        ui.label(theme::warning(tr!("It cannot get louder: its peaks are too far above the rest. Lower the loudest sounds in the mix.")));
    } else if f.held_db > TOO_MUCH && f.held_share > 0.02 {
        ui.label(theme::warning(tr!("Its peaks are held back a lot: it may sound flat. Lower the loudest sounds in the mix, or ask for less.")));
    }
}

/// How loud it is all along, with the level asked for. Returns where it was clicked.
fn graph(ui: &mut egui::Ui, k: &Known, l: &Loudness, cursor: Time) -> Option<Time> {
    const HEIGHT: f32 = 76.0;
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width().max(60.0), HEIGHT), Sense::click_and_drag());
    let painter = ui.painter_at(r);
    painter.rect_filled(r, theme::ROUND, theme::FIELD);
    let n = k.curve.len();
    if n == 0 {
        return None;
    }
    let top = k.curve.iter().fold(l.target, |m, x| m.max(*x)) + 3.0;
    let bottom = top - 33.0;
    let y_of = |x: f32| r.top() + (top - x.max(bottom)) / (top - bottom) * r.height();
    let columns = r.width().floor().max(1.0) as usize;
    let at = |c: usize| c * n / columns;
    for c in 0..columns {
        let loudest = k.curve[at(c).min(n - 1)..at(c + 1).max(at(c) + 1).min(n)].iter().fold(f32::NEG_INFINITY, |m, x| m.max(*x));
        if loudest > bottom {
            let x = r.left() + c as f32 + 0.5;
            painter.vline(x, y_of(loudest)..=r.bottom(), Stroke::new(1.0, theme::faded(theme::AUDIO, 0.55)));
        }
    }
    let y = y_of(l.target).round() + 0.5;
    painter.extend(egui::Shape::dashed_line(&[pos2(r.left(), y), pos2(r.right(), y)], Stroke::new(1.0, theme::MARK), 4.0, 3.0));
    let length = Time::from_seconds(n as f64 / 10.0);
    let share = |x: f32| f64::from(((x - r.left()) / r.width()).clamp(0.0, 1.0));
    if cursor <= length {
        let x = r.left() + (cursor.seconds() / length.seconds()) as f32 * r.width();
        painter.vline(x, r.y_range(), Stroke::new(1.0, theme::CURSOR));
    }
    theme::badge(&painter, pos2(r.right() - 3.0, y + 3.0), Align2::RIGHT_TOP, &lufs(l.target), theme::MARK);
    let pointed = resp.hover_pos().or(resp.interact_pointer_pos());
    let clicked = (resp.clicked() || resp.dragged()).then_some(pointed).flatten().map(|p| length.scale(share(p.x)));
    if let Some(p) = pointed {
        let i = ((share(p.x) * n as f64) as usize).min(n - 1);
        let at = Time::from_seconds(i as f64 / 10.0);
        resp.on_hover_text_at_pointer(format!("{} · {} LUFS\n{}", crate::sound_library::length_text(at), number(k.curve[i], 1), tr!("How loud it is over three seconds. Click to go there")));
    }
    clicked
}

#[cfg(test)]
mod tests {
    use rveg_core::PluginRef;
    use rveg_core::params::values;
    use rveg_engine::{AudioEvent, Document, MediaSource, ProjectSettings};

    use super::*;

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    /// Five seconds of a tone at −12 dB.
    fn state() -> State {
        let mut p = Project::new(ProjectSettings { width: 32, height: 18, ..Default::default() });
        let tone = p.add_media("beep", MediaSource::AudioGenerator { generator: PluginRef::new("rveg.gen.tone", values([("level", 0.0.into()), ("length", 5.0.into())])) });
        p.add_audio_track("A1");
        let id = p.new_id();
        p.audio_tracks[0].add(AudioEvent { gain_db: -12.0, ..AudioEvent::new(id, tone, s(0.0), s(5.0)) });
        let mut st = State::new(Document::new(p));
        st.sync_runtime();
        st
    }

    /// Frame after frame, with the settings in sight or not, until there is nothing to find out any more.
    fn settle(st: &mut State, seen: bool) {
        let ctx = egui::Context::default();
        for _ in 0..4_000 {
            st.loudness.in_sight = seen;
            let project = Arc::new(st.doc.project.clone());
            poll(st, &ctx, &project);
            if st.loudness.job.is_none() && st.loudness.is_known(seen) {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        panic!("it never ends");
    }

    fn turn(st: &mut State, on: bool, target: f32) {
        st.doc.edit("Loudness", |p| p.loudness = Some(Loudness { on, target, ..asked(p) }));
    }

    #[test]
    fn numbers_have_a_true_minus() {
        assert_eq!([number(-14.04, 1), number(-0.04, 1), number(3.25, 0), number(f32::NEG_INFINITY, 1)], ["−14.0", "0.0", "3", "−∞"]);
        assert_eq!([lufs(-14.0), lufs(-16.5)], ["−14 LUFS", "−16.5 LUFS"]);
    }

    #[test]
    fn the_gain_goes_into_the_project_without_a_step_of_history() {
        let mut st = state();
        turn(&mut st, true, -20.0);
        let steps = st.doc.history.labels().count();
        settle(&mut st, false);
        let gain = |st: &State| st.doc.project.loudness.as_ref().unwrap().found.unwrap().gain_db;
        let known = st.loudness.known.as_ref().unwrap();
        assert!((known.before.loudness + gain(&st) + 20.0).abs() < 0.05, "{:?} {}", known.before, gain(&st));
        assert_eq!(st.doc.history.labels().count(), steps);
        // Asked for something else: answered from what was heard, at once.
        turn(&mut st, true, -26.0);
        let start = Instant::now();
        settle(&mut st, false);
        assert!((gain(&st) - (-26.0 - st.loudness.known.as_ref().unwrap().before.loudness)).abs() < 0.05);
        assert!(start.elapsed() < STILL);
        // The change is undone in one step, with the gain that goes with it.
        let there = gain(&st);
        st.doc.undo();
        settle(&mut st, false);
        assert!((gain(&st) - there - 6.0).abs() < 0.05);
    }

    #[test]
    fn off_nothing_is_listened_to_unless_it_is_looked_at_and_nothing_is_written() {
        let mut st = state();
        turn(&mut st, false, -20.0);
        let ctx = egui::Context::default();
        for _ in 0..3 {
            let project = Arc::new(st.doc.project.clone());
            poll(&mut st, &ctx, &project);
            assert!(st.loudness.job.is_none());
        }
        settle(&mut st, true);
        let known = st.loudness.known.as_ref().unwrap();
        assert!(known.before.loudness < -8.0 && known.curve.len() == 50, "{:?} {}", known.before, known.curve.len());
        assert_eq!(st.doc.project.loudness.as_ref().unwrap().found, None);
    }

    #[test]
    fn what_is_being_listened_to_goes_on_as_long_as_the_sound_is_the_same() {
        let mut st = state();
        turn(&mut st, true, -20.0);
        let ctx = egui::Context::default();
        let frame = |st: &mut State| {
            let project = Arc::new(st.doc.project.clone());
            poll(st, &ctx, &project);
            st.loudness.job.as_ref().map(|j| j.stop.clone())
        };
        let first = frame(&mut st).unwrap();
        // The settings, then what nobody hears.
        turn(&mut st, true, -18.0);
        frame(&mut st);
        st.doc.edit("Marker", |p| { p.add_marker(rveg_engine::model::Marker::new(s(1.0), "here")); });
        frame(&mut st);
        assert!(!first.load(Ordering::Relaxed));
        settle(&mut st, false);
        assert!((st.doc.project.loudness.as_ref().unwrap().found.unwrap().target + 18.0).abs() < 1e-6);
        // The sound: what was started is of no use any more.
        st.doc.edit("Volume", |p| p.audio_tracks[0].events[0].gain_db = -18.0);
        st.loudness.known = None;
        let second = frame(&mut st).unwrap();
        st.doc.edit("Volume", |p| p.audio_tracks[0].events[0].gain_db = -24.0);
        st.loudness.known = None;
        frame(&mut st);
        assert!(second.load(Ordering::Relaxed));
        settle(&mut st, false);
        let gain = st.doc.project.loudness.as_ref().unwrap().found.unwrap().gain_db;
        assert!((gain - (-18.0 - st.loudness.known.as_ref().unwrap().before.loudness)).abs() < 0.05);
    }

    #[test]
    fn the_master_is_chosen_alone_until_something_else_is() {
        let mut st = state();
        let clip = st.doc.project.audio_tracks[0].events[0].id;
        st.selection.push(clip);
        show(&mut st);
        st.settle_bus();
        assert!(st.selected_master && st.selection.is_empty());
        assert!(st.tab_requests.contains(&(Tab::Properties, false)));
        st.selection.push(clip);
        st.settle_bus();
        assert!(!st.selected_master);
    }
}
