//! What the keyboard shortcuts do (the key table is in `keys`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use eframe::egui::{self, Key};
use rveg_core::i18n::{self, n_};
use rveg_core::{FrameRate, Time, tr, trn};
use rveg_engine::edit::{self, Kind, Ripple};
use rveg_engine::pace::{Pace, picture_among};
use rveg_engine::{AudioEvent, Id, Project, SubtitleTrack, VideoEvent, document, subtitles};

use super::{AUDIO_EXT, App, IMAGE_EXT, Pending, State, VIDEO_EXT, gigabytes, pick_media, set_group};
use crate::dock::Tab;
use crate::gallery::GalleryRequest;
use crate::keys::{self, Cmd, Section};
use crate::memory::{Budget, Memory};
use crate::preview::Cut;
use crate::{exchange_ui, icons, outside, theme};
use crate::timeline::{self, snap_to_frame};
use crate::tools::{Mode, Tool};

/// Text put on the system clipboard when events are copied: a Ctrl+V only pastes events if it
/// finds it there (otherwise something else was copied elsewhere).
const CLIP_TEXT: &str = "Rustyveg: copied events";

/// Something of the timeline was copied: Ctrl+V is for it.
pub fn claim_clipboard(ctx: &egui::Context) {
    // Automated checks do not touch the system clipboard.
    if std::env::var_os("RUSTYVEG_CAPTURE").is_none() {
        ctx.copy_text(CLIP_TEXT.to_owned());
    }
}

/// Duration played by the cursor preview (numpad 0).
const CURSOR_PREVIEW: f64 = 1.0;

/// RAM preview without a region: the span that follows the cursor (s).
const RAM_SPAN: f64 = 10.0;

/// Less memory than this is not worth a RAM preview.
const LEAST_RAM: usize = 64 << 20;

/// RAM preview (Shift+B) being computed: what will be played once it is ready.
#[derive(Clone, Copy, Debug)]
pub(super) struct RamPlay {
    from: Time,
    to: Time,
    /// The render region: it plays in a loop.
    region: bool,
}

/// Copied events (Ctrl+C): their track, and their times counted from the first one.
#[derive(Clone)]
pub(super) struct EventClip {
    video: Vec<(usize, VideoEvent)>,
    audio: Vec<(usize, AudioEvent)>,
    origin: Time,
}

impl EventClip {
    /// How many tracks further down the copied pictures and sounds land in `p`, pasted at `at` on the
    /// track `aim`: the highest copied track of its type lands there. The sound of a clip pasted on
    /// another picture track stays on its own, or on the first one below with room for it: it does not
    /// fall on another sound (unless `insert`, which makes room).
    fn shifts(&self, p: &Project, at: Time, aim: Option<(Kind, usize)>, insert: bool) -> (isize, isize) {
        let Some((kind, track)) = aim else { return (0, 0) };
        let top = |tracks: &mut dyn Iterator<Item = usize>| tracks.min().map(|top| track as isize - top as isize);
        let dv = if kind == Kind::Video { top(&mut self.video.iter().map(|x| x.0)) } else { None };
        let da = if kind == Kind::Audio { top(&mut self.audio.iter().map(|x| x.0)) } else { None };
        let free = |by: &usize| {
            self.audio.iter().all(|(track, e)| {
                let (from, to) = (at + (e.start - self.origin), at + (e.end() - self.origin));
                p.audio_tracks.get(track + by).is_none_or(|t| t.events.iter().all(|o| o.end() <= from || o.start >= to))
            })
        };
        let room = || if insert { 0 } else { (0..).find(free).unwrap_or(0) as isize };
        (dv.unwrap_or(0), da.unwrap_or_else(room))
    }

    /// Where the last of them ends.
    fn end(&self) -> Time {
        self.video.iter().map(|(_, e)| e.end()).chain(self.audio.iter().map(|(_, e)| e.end())).max().unwrap_or(self.origin)
    }

    /// Where they go when they are asked for at `t`, or a little after so as not to come before: the
    /// first of the pictures on a frame.
    fn landing(&self, rate: FrameRate, t: Time) -> Time {
        let Some(lead) = self.video.iter().map(|(_, e)| e.start - self.origin).min() else { return t };
        let on = snap_to_frame(t + lead, rate) - lead;
        if on < Time::ZERO { on + rate.frame_duration() } else { on }
    }

    /// Where a copy of them follows them: right after the last one, its pictures on frames if it is a
    /// sound that ends last.
    fn after(&self, rate: FrameRate) -> Time {
        let end = self.end();
        if self.video.is_empty() || self.video.iter().any(|(_, e)| e.end() == end) {
            return end;
        }
        let on = self.landing(rate, end);
        if on < end { on + rate.frame_duration() } else { on }
    }

    /// Is there room for them on their tracks, at `at`?
    fn fits(&self, p: &Project, at: Time) -> bool {
        let place = |s: Time, e: Time| (at + (s - self.origin), at + (e - self.origin));
        let free = |(a, b): (Time, Time), s: Time, e: Time| e <= a || s >= b;
        self.video.iter().all(|(t, c)| p.video_tracks.get(*t).is_none_or(|t| t.events.iter().all(|o| free(place(c.start, c.end()), o.start, o.end()))))
            && self.audio.iter().all(|(t, c)| p.audio_tracks.get(*t).is_none_or(|t| t.events.iter().all(|o| free(place(c.start, c.end()), o.start, o.end()))))
    }

    /// Places copies of them in `p` at `at`, `dv` and `da` tracks further down (added if need be);
    /// returns these.
    fn place(&self, p: &mut Project, at: Time, (dv, da): (isize, isize)) -> Vec<Id> {
        let mut created = Vec::new();
        let mut groups: HashMap<Id, Id> = HashMap::new();
        for (track, mut e) in self.video.iter().cloned() {
            let track = (track as isize + dv).max(0) as usize;
            while p.video_tracks.len() <= track {
                let n = p.video_tracks.len() + 1;
                p.add_video_track(&tr!("Video {n}", n = n));
            }
            e.id = p.new_id();
            e.start = at + (e.start - self.origin);
            e.group = e.group.map(|g| *groups.entry(g).or_insert_with(|| p.new_id()));
            created.push(e.id);
            p.video_tracks[track].add(e);
        }
        for (track, mut e) in self.audio.iter().cloned() {
            let track = (track as isize + da).max(0) as usize;
            while p.audio_tracks.len() <= track {
                let n = p.audio_tracks.len() + 1;
                p.add_audio_track(&tr!("Audio {n}", n = n));
            }
            e.id = p.new_id();
            e.start = at + (e.start - self.origin);
            e.group = e.group.map(|g| *groups.entry(g).or_insert_with(|| p.new_id()));
            created.push(e.id);
            p.audio_tracks[track].add(e);
        }
        created
    }
}

/// Alt+D waits for a second key during this time (s).
const CHORD_DELAY: f64 = 3.0;

impl App {
    /// Frame shortcuts: those of the `keys::bindings` table, Cut / Copy / Paste, and the J / K
    /// / L shuttle.
    pub(super) fn shortcuts(&mut self, ctx: &egui::Context) {
        self.layout_chord(ctx);
        let typing = ctx.egui_wants_keyboard_input();
        if !typing {
            crate::masks::keys(&mut self.st, ctx);
            crate::crosses::keys(&mut self.st, ctx);
            crate::in_scene::keys(&mut self.st, ctx);
            crate::cutouts::keys(&mut self.st, ctx);
            crate::attributes_ui::keys(&mut self.st, ctx);
        }
        // Ctrl+X / C / V (and Shift+Delete, Ctrl+Insert, Shift+Insert) arrive as separate
        // events.
        if !typing {
            let clipboard: Vec<egui::Event> = ctx.input(|i| i.events.iter().filter(|e| matches!(e, egui::Event::Cut | egui::Event::Copy | egui::Event::Paste(_))).cloned().collect());
            for e in clipboard {
                match e {
                    // Windows makes Shift+Delete a "Cut": not every editor does.
                    egui::Event::Cut if ctx.input(|i| i.modifiers.shift && !i.modifiers.ctrl) => {
                        if let Some(cmd) = keys::shift_delete() {
                            self.run_cmd(cmd, ctx);
                        }
                    }
                    egui::Event::Cut => self.run_cmd(Cmd::Cut, ctx),
                    egui::Event::Copy => self.run_cmd(Cmd::Copy, ctx),
                    egui::Event::Paste(text) if text == CLIP_TEXT => self.run_cmd(Cmd::Paste, ctx),
                    _ => {}
                }
            }
        }
        let mut sounds = None;
        for &(chord, cmd) in keys::bindings().iter() {
            // Those of the source viewer are its own (it has taken them, if it is shown).
            if (typing && !cmd.global()) || cmd.section() == Section::Source {
                continue;
            }
            // Without a sound to act on, the key is left to whatever else uses it.
            if cmd.on_sounds() && !*sounds.get_or_insert_with(|| !edit::sounds_of(&self.st.doc.project, &self.st.selection).is_empty()) {
                continue;
            }
            for _ in 0..keys::pressed(ctx, chord, !cmd.keep_event(), cmd.repeats()) {
                self.run_cmd(cmd, ctx);
            }
        }
        if !typing {
            self.shuttle_keys(ctx);
        }
    }

    /// J / K / L, like Vegas: L = forward, J = backward, each new press doubles the speed;
    /// K = pause in place; K held with J or L = slow motion (×¼) while they are held.
    fn shuttle_keys(&mut self, ctx: &egui::Context) {
        let pressed = |k: Key| ctx.input(|i| i.key_pressed(k) && i.modifiers.is_none());
        let (k, j, l) = ctx.input(|i| (i.key_down(Key::K), i.key_down(Key::J), i.key_down(Key::L)));
        if k && (j || l) && ctx.input(|i| i.modifiers.is_none()) {
            let speed = if l { super::SLOW_SHUTTLE } else { -super::SLOW_SHUTTLE };
            if !self.playback.is_playing() || self.playback.speed() != speed {
                self.shuttle_at(speed);
            }
            self.slow_shuttle = true;
        } else if self.slow_shuttle {
            self.slow_shuttle = false;
            if self.playback.is_playing() {
                self.pause_here();
            }
        } else {
            if pressed(Key::L) {
                self.shuttle(1.0);
            }
            if pressed(Key::J) {
                self.shuttle(-1.0);
            }
            if pressed(Key::K) && self.playback.is_playing() {
                self.pause_here();
            }
        }
    }

    /// Alt+D, then D or V: default layout; A: mixing; C: color grading.
    fn layout_chord(&mut self, ctx: &egui::Context) {
        let Some(t0) = self.layout_chord else { return };
        if ctx.input(|i| i.time) - t0 > CHORD_DELAY {
            self.layout_chord = None;
            return;
        }
        let key = ctx.input_mut(|i| {
            let k = i.events.iter().find_map(|e| match e {
                egui::Event::Key { key, pressed: true, repeat: false, .. } => Some(*key),
                _ => None,
            })?;
            i.events.retain(|e| !matches!(e, egui::Event::Key { key, .. } if *key == k));
            Some(k)
        });
        let Some(key) = key else { return };
        self.layout_chord = None;
        match key {
            Key::D | Key::V => {
                self.dock.reset();
                self.st.status = tr!("Default window layout").into();
            }
            Key::A => {
                self.dock.show_tab(Tab::Mixer);
                self.dock.show_tab(Tab::AudioFx);
                self.st.status = tr!("Mixing layout: mixer and audio FX").into();
            }
            Key::C => {
                self.dock.show_tab(Tab::Color);
                self.dock.show_tab(Tab::Scopes);
                self.st.status = tr!("Color grading layout: color and scopes").into();
            }
            Key::Num1 | Key::Num2 | Key::Num3 | Key::Num4 | Key::Num5 => {
                let preset = crate::dock::Preset::ALL[match key {
                    Key::Num1 => 0,
                    Key::Num2 => 1,
                    Key::Num3 => 2,
                    Key::Num4 => 3,
                    _ => 4,
                }];
                self.dock.apply(preset);
                self.st.status = tr!("“{layout}” layout (Window menu → Layouts to go back to the previous one)", layout = preset.title());
            }
            _ => self.st.status.clear(),
        }
        ctx.request_repaint();
    }

    pub(super) fn run_cmd(&mut self, cmd: Cmd, ctx: &egui::Context) {
        if crate::text_ui::command(&mut self.st, cmd, ctx) {
            return;
        }
        // What plays or stops ends the recording of a voice, and nothing else.
        let ends = matches!(cmd, Cmd::PlayStop | Cmd::PlayAnywhere | Cmd::PlayFromStart | Cmd::PlayPause | Cmd::PreviewCursor | Cmd::RamPreview) || (cmd == Cmd::Stop && !egui::Popup::is_any_open(ctx));
        if ends && self.end_recording() {
            return;
        }
        // What it opens would be under the picture.
        if self.full.is_here() && crate::full_screen::needs_the_editor(cmd) {
            self.full.leave();
        }
        let rate = self.st.doc.project.settings.frame_rate;
        let frame = rate.frame_duration();
        let cursor = self.st.cursor;
        match cmd {
            // ---- File -----------------------------------------------------------------------
            Cmd::NewProject => self.request(Pending::New { properties: true }, ctx),
            Cmd::NewProjectQuick | Cmd::CloseProject => self.request(Pending::New { properties: false }, ctx),
            Cmd::Open => self.open_any(ctx),
            Cmd::OpenEdit => {
                if let Some(path) = exchange_ui::pick() {
                    self.exchange.open(path, ctx);
                }
            }
            Cmd::Save => {
                self.save(false);
            }
            Cmd::SaveAs => {
                self.save(true);
            }
            Cmd::SaveVersion => self.save_version(),
            Cmd::ProjectProperties => self.st.tab_requests.push((Tab::Project, true)),
            Cmd::Import => {
                if let Some(paths) = pick_media() {
                    self.import_files(paths, ctx, None);
                }
            }
            Cmd::ImportSequence => {
                let pictures = rveg_media::numbered::EXTENSIONS;
                if let Some(path) = outside::pick_file(rfd::FileDialog::new().set_title(tr!("One of the pictures of the sequence")).add_filter(tr!("Image files"), &pictures)) {
                    self.import_sequence(&path);
                }
            }
            Cmd::Export => self.export.open(ctx, &self.st),
            Cmd::ImportSubtitles => self.import_subtitles(None),
            Cmd::ExportSubtitles => self.export_subtitles(),
            Cmd::ExportEdit => self.send_edit(),
            Cmd::GatherProject => self.gather_project(ctx),
            Cmd::EarlierVersions => {
                self.st.doc.view = self.st.view();
                self.versions.open(&self.st, &self.autosaves);
            }
            Cmd::AutoSubtitles => {
                // Several clips chosen: for them; a single one may be selected by chance.
                let clips = if self.st.selection.len() > 1 { self.st.selection.clone() } else { Vec::new() };
                self.captions.show_for(&mut self.st, clips);
            }
            Cmd::FindHighlights => {
                // Those of the clips or of the media that are chosen; otherwise the panel says how to begin.
                let p = &self.st.doc.project;
                let of = |id: &Id| edit::video_event(p, *id).map(|e| e.media).or_else(|| edit::audio_event(p, *id).map(|e| e.media));
                let mut media: Vec<Id> = self.st.selection.iter().filter_map(of).collect();
                if media.is_empty() {
                    media = self.st.media.picked.iter().filter_map(|i| crate::media_ui::describe(p, *i)).map(|d| d.0).collect();
                }
                media.sort_unstable();
                media.dedup();
                crate::highlights_ui::find(&mut self.st, &media);
            }
            Cmd::NewFromTemplate => crate::templates_ui::browse(&mut self.st),
            Cmd::SaveTemplate => crate::templates_ui::save_as(&mut self.st),
            Cmd::VerticalVersion => self.vertical.show_for(&self.st, self.st.selection.clone()),
            Cmd::Help => {
                if !self.keys.escape(ctx) {
                    self.keys.open = true;
                }
            }

            // ---- Windows --------------------------------------------------------------------
            Cmd::ShowMixer => self.st.tab_requests.push((Tab::Mixer, true)),
            Cmd::ShowMedia => self.st.tab_requests.push((Tab::Media, true)),
            Cmd::ShowTransitions => self.st.tab_requests.push((Tab::Transitions, true)),
            Cmd::ShowVideoFx => self.st.tab_requests.push((Tab::Effects, true)),
            Cmd::ShowAudioFx => self.st.tab_requests.push((Tab::AudioFx, true)),
            Cmd::ShowSounds => self.st.tab_requests.push((Tab::Sounds, true)),
            Cmd::ShowTranscript => self.st.tab_requests.push((Tab::Text, true)),
            Cmd::ShowHighlights => self.st.tab_requests.push((Tab::Highlights, true)),
            Cmd::ShowMarkers => self.st.tab_requests.push((Tab::Markers, true)),
            Cmd::ShowTemplates => self.st.tab_requests.push((Tab::Templates, true)),
            Cmd::ShowFlare => self.st.tab_requests.push((Tab::Flare, true)),
            Cmd::ShowScopes => self.st.tab_requests.push((Tab::Scopes, true)),
            Cmd::ShowProperties => self.st.tab_requests.push((Tab::Properties, true)),
            Cmd::ShowColor => self.st.tab_requests.push((Tab::Color, true)),
            Cmd::FullScreen => self.full.toggle(ctx, crate::full_screen::Place::Here),
            Cmd::OtherScreen => {
                if !self.full.toggle_other(ctx) && self.full.is_here() {
                    let text = tr!("There is no other screen: the picture covers this one (Esc to come back)");
                    self.full.say(ctx, text);
                    self.st.status = text.into();
                }
            }
            Cmd::SavePhoto => self.take_photo(false, ctx),
            Cmd::CopyPhoto => self.take_photo(true, ctx),
            Cmd::GalleryCapture => {
                self.st.gallery_requests.push(GalleryRequest::Capture);
                self.st.show_tab(Tab::Gallery);
            }
            Cmd::LayoutChord => {
                self.layout_chord = Some(ctx.input(|i| i.time));
                self.st.status = tr!("{key}, then: D or V = default layout · 1 to 5 = ready-made layouts · A = mixing · C = color grading", key = keys::said(Cmd::LayoutChord));
            }

            // ---- View -----------------------------------------------------------------------
            Cmd::ToggleEventButtons => {
                self.timeline.show_buttons ^= true;
                self.st.status = if self.timeline.show_buttons { tr!("Event buttons shown") } else { tr!("Event buttons hidden") }.into();
            }
            Cmd::ToggleWaveforms => {
                self.timeline.show_waves ^= true;
                self.st.status = if self.timeline.show_waves { tr!("Waveforms shown") } else { tr!("Waveforms hidden") }.into();
            }
            Cmd::ToggleEnvelopes => {
                self.timeline.show_envs ^= true;
                self.st.status = if self.timeline.show_envs { tr!("Envelopes shown") } else { tr!("Envelopes hidden (they still apply)") }.into();
            }
            Cmd::ToggleBuses => {
                let on = !(self.timeline.show_envs && timeline::buses_shown(&self.st));
                self.timeline.show_envs |= on;
                timeline::show_buses(&mut self.st, on);
            }
            Cmd::ZoomIn => self.timeline.zoom(1.5, Some(cursor.seconds())),
            Cmd::ZoomOut => self.timeline.zoom(1.0 / 1.5, Some(cursor.seconds())),
            Cmd::ZoomInLarge => match self.st.region {
                Some((a, b)) => self.timeline.zoom_to(a.seconds(), b.seconds()),
                None => self.timeline.zoom(4.0, Some(cursor.seconds())),
            },
            Cmd::ZoomOutLarge => self.timeline.zoom(0.25, Some(cursor.seconds())),
            Cmd::ZoomFrames => {
                // One thumbnail (~100 px) per frame.
                let target = 100.0 * rate.fps() as f32;
                self.timeline.zoom(target / self.timeline.px_per_sec, Some(cursor.seconds()));
            }
            Cmd::ZoomAll => self.fit = true,
            Cmd::CenterCursor => self.timeline.center_on(cursor.seconds()),
            Cmd::TallerTracks => self.timeline.scale_heights(&self.st.doc.project, 1.25),
            Cmd::ShorterTracks => self.timeline.scale_heights(&self.st.doc.project, 0.8),
            Cmd::MinimizeTracks => {
                let min = self.timeline.toggle_minimized(&self.st.doc.project);
                self.st.status = if min { tr!("Tracks minimized ({key} to restore them)", key = keys::key_name(egui::Key::Backtick)) } else { tr!("Track height restored").into() };
            }
            Cmd::DefaultTrackHeights => self.timeline.default_heights(),
            Cmd::WaveformsTaller | Cmd::WaveformsShorter => {
                let z = if cmd == Cmd::WaveformsTaller { self.timeline.wave_zoom * 1.5 } else { self.timeline.wave_zoom / 1.5 };
                self.timeline.wave_zoom = z.clamp(1.0, 16.0);
                self.st.status = tr!("Waveforms enlarged ×{zoom}", zoom = i18n::decimal(f64::from(self.timeline.wave_zoom), 1));
            }
            Cmd::PrevTrack => self.focus_track(-1),
            Cmd::NextTrack => self.focus_track(1),
            Cmd::RebuildPeaks => {
                crate::waves::rebuild(ctx);
                self.st.status = tr!("Waveforms rebuilt").into();
            }

            // ---- Cursor and region ----------------------------------------------------------
            Cmd::Find => crate::search_ui::open(&mut self.st),
            Cmd::GoTo => self.goto = Some((rate.timecode(cursor), false)),
            Cmd::SelectionStart => {
                let t = self.st.region.map_or(Time::from_seconds(self.timeline.visible_span().0), |r| r.0);
                self.st.set_cursor(snap_to_frame(t, rate));
            }
            Cmd::SelectionEnd => {
                let t = self.st.region.map_or(Time::from_seconds(self.timeline.visible_span().1), |r| r.1);
                self.st.set_cursor(snap_to_frame(t, rate));
            }
            Cmd::ProjectStart => self.st.set_cursor(Time::ZERO),
            Cmd::ProjectEnd => self.st.set_cursor(self.st.doc.project.duration()),
            Cmd::PreviousRegion => self.previous_region(),
            Cmd::GridLeft | Cmd::GridRight => {
                let step = self.timeline.grid_step(rate);
                let c = cursor.seconds() / step;
                let k = if cmd == Cmd::GridRight { (c + 1e-6).floor() + 1.0 } else { (c - 1e-6).ceil() - 1.0 };
                self.st.set_cursor(snap_to_frame(Time::from_seconds((k * step).max(0.0)), rate));
            }
            Cmd::FrameLeft => self.step_frames(-1),
            Cmd::FrameRight => self.step_frames(1),
            Cmd::FiveFramesLeft => self.step_frames(-5),
            Cmd::FiveFramesRight => self.step_frames(5),
            Cmd::SecondLeft => self.step_frames(-(rate.fps().round() as i64)),
            Cmd::SecondRight => self.step_frames(rate.fps().round() as i64),
            Cmd::JogLeft | Cmd::JogRight => {
                let dir = if cmd == Cmd::JogRight { 1 } else { -1 };
                if self.st.trim_edge.is_some() {
                    self.st.nudge_edge(frame.seconds() * dir as f64);
                } else {
                    self.step_frames(dir);
                }
            }
            // Chosen track (click on its header): its volume; otherwise, the markers.
            Cmd::MarkerLeft | Cmd::MarkerRight => {
                let dir = if cmd == Cmd::MarkerRight { 1.0 } else { -1.0 };
                if self.st.selected_track.is_some() {
                    timeline::nudge_track(&mut self.st, false, dir);
                } else {
                    let points: Vec<Time> = self.st.doc.project.markers.iter().map(|m| m.time).collect();
                    self.jump(&points, dir > 0.0, (tr!("No other marker before the cursor"), tr!("No other marker after the cursor")));
                }
            }
            Cmd::BalanceLeft => timeline::nudge_track(&mut self.st, true, -1.0),
            Cmd::BalanceRight => timeline::nudge_track(&mut self.st, true, 1.0),
            Cmd::EditPointLeft | Cmd::EditPointRight => {
                let points = edit_points(&self.st.doc.project);
                self.jump(&points, cmd == Cmd::EditPointRight, (tr!("No other edit point before the cursor"), tr!("No other edit point after the cursor")));
            }
            Cmd::CursorToPlayback => {
                if self.playback.is_playing() {
                    let t = snap_to_frame(self.playback.position(), rate);
                    self.playback.started_at = t;
                    self.st.status = tr!("Edit cursor set at {time}: stopping will return here", time = rate.timecode(t));
                }
            }
            Cmd::GoToMarker(n) => {
                if !crate::cameras_ui::key(&mut self.st, n as usize) {
                    self.go_to_marker(n);
                }
            }
            Cmd::Cameras => crate::cameras_ui::toggle(&mut self.st),
            Cmd::RegionIn => {
                let c = snap_to_frame(cursor, rate);
                let end = match self.st.region {
                    Some((_, b)) if b > c => b,
                    _ => self.st.doc.project.duration().max(c + frame),
                };
                self.st.region = Some((c, end));
                self.st.status = tr!("Region: start at {time}", time = rate.timecode(c));
            }
            Cmd::RegionOut => {
                let c = snap_to_frame(cursor, rate);
                let start = match self.st.region {
                    Some((a, _)) if a < c => a,
                    _ => Time::ZERO,
                };
                if c > start {
                    self.st.region = Some((start, c));
                    self.st.status = tr!("Region: end at {time}", time = rate.timecode(c));
                }
            }
            Cmd::RegionSelect => {
                if self.st.region.is_some() {
                    self.st.use_region();
                } else {
                    self.st.status = tr!("No region: draw one (drag in the top strip, or I and O)").into();
                }
            }
            Cmd::RegionOnClips => self.region_on_clips(),
            Cmd::RegionClear => self.st.region = None,

            // ---- Edit -----------------------------------------------------------------------
            // The keyframes selected in the Curves, the Pan/Crop or the Effects panel come first: they are let go
            // by a click anywhere else.
            Cmd::Cut if self.copy_keys(ctx) => {
                let _ = self.delete_keys();
            }
            Cmd::Copy if self.copy_keys(ctx) => {}
            Cmd::Cut if !self.st.transitions.ids.is_empty() => {
                self.copy_transition(ctx);
                let picked = self.st.picked_transitions();
                crate::transition_ui::remove(&mut self.st, &picked);
            }
            Cmd::Cut => {
                if self.copy_selection(ctx) {
                    let p = &self.st.doc.project;
                    let mut all: Vec<Id> = self.st.selection.iter().flat_map(|id| edit::with_group(p, *id)).collect();
                    all.dedup();
                    self.st.selection = all;
                    let n = self.st.selection.len();
                    self.st.delete_selection();
                    self.st.status = trn!("{n} event cut: Ctrl+V to paste it at the cursor", "{n} events cut: Ctrl+V to paste them at the cursor", n);
                }
            }
            Cmd::Copy if !self.st.transitions.ids.is_empty() => self.copy_transition(ctx),
            Cmd::Copy => {
                self.copy_selection(ctx);
            }
            Cmd::Paste | Cmd::PasteInsert if self.st.transitions.paste => crate::transition_ui::paste(&mut self.st),
            Cmd::Paste | Cmd::PasteInsert if self.st.keys_clip.paste => {
                let place = crate::keys_clip::Place::Usual;
                if self.st.keys_clip.holds_line() {
                    crate::curves_ui::paste(&mut self.st, place);
                } else if self.st.keys_clip.holds(true) {
                    self.pancrop.paste(&mut self.st, place);
                } else {
                    crate::fx_keys::paste(&mut self.st, place);
                }
            }
            Cmd::Paste => self.paste(false),
            Cmd::PasteInsert => self.paste(true),
            Cmd::PasteSettings => crate::attributes_ui::choose(&mut self.st),
            Cmd::RemoveSettings => crate::attributes_ui::choose_removed(&mut self.st),
            Cmd::TurnOff => {
                let ids = if self.st.selection.is_empty() { self.clip_here().into_iter().collect() } else { self.st.selection.clone() };
                if ids.is_empty() {
                    self.st.status = tr!("No clip under the cursor").into();
                } else {
                    self.st.turn_clips(&ids);
                }
            }
            Cmd::Undo => self.undo(),
            Cmd::Redo => self.redo(),
            Cmd::Delete if !self.st.markers.chosen.is_empty() => crate::markers_ui::remove(&mut self.st),
            // Envelope tool: the events stay locked, the selected points go.
            Cmd::Delete if self.st.tool == Tool::Envelope => self.timeline.delete_env_points(&mut self.st),
            // The keyframes selected in the Curves, the Pan/Crop or the Effects panel, if they show some; else
            // the clips.
            // The points chosen on a free shape of the preview.
            Cmd::Delete if self.st.masks.points.delete_key(ctx) => {}
            Cmd::Delete => {
                if self.delete_keys() {
                    return;
                }
                // The transitions picked on the timeline: cuts again.
                let picked = self.st.picked_transitions();
                if !picked.is_empty() {
                    crate::transition_ui::remove(&mut self.st, &picked);
                    return;
                }
                if let Some(bus) = self.st.selected_bus {
                    crate::buses_ui::remove(&mut self.st, bus);
                    return;
                }
                // No clip selected, but tiles of the media panel: those.
                let picked = self.st.media.picked.clone();
                if self.st.selection.is_empty() && self.st.selected_media.is_some() && !picked.is_empty() {
                    crate::media_ui::remove(&mut self.st, &picked, false);
                } else {
                    self.st.delete_selection();
                }
            }
            // What Delete does, whatever is chosen, with the gap closed.
            Cmd::RippleDelete => {
                let ripple = self.st.ripple;
                if !ripple.is_on() {
                    self.st.ripple = self.st.ripple_scope;
                }
                self.run_cmd(Cmd::Delete, ctx);
                self.st.ripple = ripple;
            }
            Cmd::Duplicate => self.duplicate(),
            Cmd::SelectUnderCursor => match self.clip_here() {
                Some(id) => {
                    self.st.selection = vec![id];
                    self.st.trim_edge = None;
                }
                None => self.st.status = tr!("No clip under the cursor").into(),
            },
            Cmd::SelectForward | Cmd::SelectForwardAll => self.select_forward(cmd == Cmd::SelectForwardAll),
            Cmd::SelectAll if self.st.tool == Tool::Envelope => self.timeline.select_all_env_points(&mut self.st),
            Cmd::SelectAll => {
                let p = &self.st.doc.project;
                self.st.selection = p.video_tracks.iter().flat_map(|t| t.events.iter().map(|e| e.id)).chain(p.audio_tracks.iter().flat_map(|t| t.events.iter().map(|e| e.id))).collect();
            }
            Cmd::SelectNone => {
                self.st.selection.clear();
                self.st.transitions.ids.clear();
                self.st.markers.chosen.clear();
                self.st.trim_edge = None;
                self.timeline.clear_env_points();
            }
            Cmd::Split => self.st.split_selection(),
            Cmd::SplitAll => self.st.split_all_tracks(),
            Cmd::CutBefore | Cmd::CutAfter => self.cut_away(cmd == Cmd::CutBefore),
            Cmd::AddTransition => crate::library::add_default(&mut self.st),
            Cmd::TrimToRegion => self.trim_to_region(),
            Cmd::CursorPrevSelectedEdge | Cmd::CursorNextSelectedEdge => {
                let p = &self.st.doc.project;
                let points: Vec<Time> = self.st.selection.iter().filter_map(|id| edit::span(p, *id)).flat_map(|(s, e, _)| [s, e]).collect();
                self.jump(&points, cmd == Cmd::CursorNextSelectedEdge, (tr!("No other selected event edge before the cursor"), tr!("No other selected event edge after the cursor")));
            }
            Cmd::TrimStartToCursor | Cmd::TrimEndToCursor => self.trim_to_cursor(cmd == Cmd::TrimStartToCursor),
            Cmd::RegionPrevSelected | Cmd::RegionNextSelected => self.region_on_selected(cmd == Cmd::RegionNextSelected),
            Cmd::Group => {
                if self.st.selection.len() > 1 {
                    self.st.group_selection();
                }
            }
            Cmd::Ungroup => {
                let ids = self.st.selection.clone();
                self.st.doc.edit(n_("Remove from group"), |p| {
                    for id in &ids {
                        set_group(p, *id, None);
                    }
                });
            }
            Cmd::ClearGroup => self.st.ungroup_selection(),
            Cmd::SelectGroup => {
                let p = &self.st.doc.project;
                let mut all: Vec<Id> = self.st.selection.iter().flat_map(|id| edit::with_group(p, *id)).collect();
                all.dedup();
                self.st.selection = all;
            }
            Cmd::NextTake | Cmd::PrevTake => {
                let here = self.clip_here();
                crate::takes_ui::next(&mut self.st, here, cmd == Cmd::PrevTake);
            }
            Cmd::Marker => {
                let at = self.st.cursor;
                crate::markers_ui::add(&mut self.st, at);
            }
            Cmd::NextTool => self.st.set_tool(self.st.tool.cycle(1), self.st.mode),
            Cmd::PrevTool => self.st.set_tool(self.st.tool.cycle(-1), self.st.mode),
            Cmd::NormalTool => self.st.set_tool(Tool::Normal, Mode::Normal),
            Cmd::ToolShuffle => self.st.set_tool(Tool::Normal, Mode::Shuffle),
            Cmd::ToolSlip => self.st.set_tool(Tool::Normal, Mode::Slip),
            Cmd::ToolSlide => self.st.set_tool(Tool::Normal, Mode::Slide),
            Cmd::ToolStretch => self.st.set_tool(Tool::Normal, Mode::Stretch),
            Cmd::ToolRazor => self.st.set_tool(Tool::Normal, Mode::SplitTrim),
            Cmd::ToolEnvelope => self.st.set_tool(Tool::Envelope, self.st.mode),
            Cmd::ToolSelection => self.st.set_tool(Tool::Selection, self.st.mode),
            Cmd::ToolZoom => self.st.set_tool(Tool::Zoom, self.st.mode),

            // ---- Numpad events, keyboard trimming -------------------------------------------
            Cmd::EdgeStart => self.select_edge(false),
            Cmd::EdgeEnd => self.select_edge(true),
            Cmd::EdgeNearest => match self.nearest_edge(self.st.selected_track.map(|t| self.clips_from(None, Some(t)))) {
                Some((id, left)) => self.aim_edge(id, left),
                None => self.st.status = tr!("Select an event to trim it with the keyboard").into(),
            },
            Cmd::EdgeToCursor => self.edge_to_cursor(),
            Cmd::EdgeExit => {
                if self.st.trim_edge.take().is_some() {
                    self.st.status = tr!("Keyboard trimming finished").into();
                }
            }
            Cmd::NudgeFrameLeft | Cmd::NudgeFrameRight | Cmd::NudgeFiveLeft | Cmd::NudgeFiveRight | Cmd::NudgePixelLeft | Cmd::NudgePixelRight => {
                let dir = if matches!(cmd, Cmd::NudgeFrameRight | Cmd::NudgeFiveRight | Cmd::NudgePixelRight) { 1.0 } else { -1.0 };
                // For a picture, a pixel is worth at least one frame ([`Pace::step`]).
                let step = match cmd {
                    Cmd::NudgePixelLeft | Cmd::NudgePixelRight => self.timeline.pixel(),
                    Cmd::NudgeFiveLeft | Cmd::NudgeFiveRight => 5.0 * frame.seconds(),
                    _ => frame.seconds(),
                };
                if self.st.trim_edge.is_some() {
                    self.st.nudge_edge(step * dir);
                } else if !self.st.markers.chosen.is_empty() {
                    crate::markers_ui::nudge(&mut self.st, Time::from_seconds(step * dir));
                } else {
                    self.move_selection(step * dir);
                }
            }
            Cmd::StretchFrameLeft | Cmd::StretchFrameRight => self.stretch_selection(if cmd == Cmd::StretchFrameRight { 1 } else { -1 }),
            Cmd::EventsTrackUp => self.move_to_next_track(-1),
            Cmd::EventsTrackDown => self.move_to_next_track(1),
            Cmd::PitchUp => crate::pitch::nudge(&mut self.st, 1.0),
            Cmd::PitchDown => crate::pitch::nudge(&mut self.st, -1.0),
            Cmd::PitchCentUp => crate::pitch::nudge(&mut self.st, 0.01),
            Cmd::PitchCentDown => crate::pitch::nudge(&mut self.st, -0.01),
            Cmd::PitchOctaveUp => crate::pitch::nudge(&mut self.st, 12.0),
            Cmd::PitchOctaveDown => crate::pitch::nudge(&mut self.st, -12.0),
            Cmd::PitchReset => crate::pitch::reset(&mut self.st),

            // ---- Tracks ---------------------------------------------------------------------
            Cmd::InsertAudioTrack | Cmd::InsertVideoTrack => {
                let kind = if cmd == Cmd::InsertVideoTrack { Kind::Video } else { Kind::Audio };
                self.timeline.add_track(&mut self.st, kind);
            }
            Cmd::InsertBus => crate::buses_ui::create(&mut self.st),
            Cmd::InsertAdjustment => self.insert_adjustment(),
            Cmd::InsertTitle => self.insert_title(),
            Cmd::NewTimeline => crate::timelines_ui::create(&mut self.st),
            Cmd::Nest => {
                let ids = self.st.selection.clone();
                crate::timelines_ui::nest(&mut self.st, &ids);
            }
            Cmd::AlignSounds => {
                let ids = self.st.selection.clone();
                crate::align_ui::align(&mut self.st, &ids, None);
            }
            Cmd::PrevTimeline | Cmd::NextTimeline => crate::timelines_ui::next(&mut self.st, cmd == Cmd::NextTimeline),
            Cmd::FolderTracks => self.timeline.put_in_folder(&mut self.st),
            Cmd::ToggleFolders => self.timeline.toggle_folders(&mut self.st),
            Cmd::Mute => self.toggle_track_flag(false, false),
            Cmd::MuteOnly => self.toggle_track_flag(false, true),
            Cmd::Solo => self.toggle_track_flag(true, false),
            Cmd::SoloOnly => self.toggle_track_flag(true, true),
            Cmd::Snapping => {
                self.st.snapping ^= true;
                self.st.status = if self.st.snapping { tr!("Snapping on") } else { tr!("Snapping off") }.into();
            }
            Cmd::Ripple => self.st.toggle_ripple(),
            Cmd::VolumeEnvelope | Cmd::BalanceEnvelope => {
                self.timeline.show_envs = true;
                timeline::toggle_envelope(&mut self.st, cmd == Cmd::BalanceEnvelope);
            }
            Cmd::RemoveVolumeEnvelope => timeline::remove_envelope(&mut self.st, false),
            Cmd::RemoveBalanceEnvelope => timeline::remove_envelope(&mut self.st, true),

            // ---- Playback -------------------------------------------------------------------
            Cmd::PlayStop => self.toggle_play(),
            Cmd::PlayAnywhere => self.play_like_space(),
            Cmd::PlayFromStart => {
                let from = match self.st.region {
                    Some((a, _)) if self.loop_playback => a,
                    _ => Time::ZERO,
                };
                self.playback.stop();
                self.start_play(from, 1.0);
            }
            Cmd::PlayPause => self.play_pause(),
            Cmd::SpacePauses => self.switch_pause(),
            Cmd::Record => self.recorder.press(&mut self.st, &mut self.playback),
            // An open menu closes, and nothing else happens.
            Cmd::Stop if egui::Popup::is_any_open(ctx) => {}
            Cmd::Stop => self.escape(ctx),
            Cmd::Loop => {
                self.loop_playback ^= true;
                self.st.status = if self.loop_playback { tr!("Loop playback on") } else { tr!("Loop playback off") }.into();
            }
            Cmd::PreviewCursor => {
                if self.playback.is_playing() {
                    self.toggle_play();
                }
                self.start_play(cursor, 1.0);
                self.preview_until = Some(cursor + Time::from_seconds(CURSOR_PREVIEW));
            }
            Cmd::RamPreview => self.ram_preview(),
            // The source viewer takes them itself.
            Cmd::SourcePlace | Cmd::SourceInsert | Cmd::SourceEnd | Cmd::SourceKeep => {}
            Cmd::ClearRamPreview => self.clear_ram_preview(),
        }
        // The moved cursor stays visible.
        if self.st.cursor != cursor && !self.playback.is_playing() {
            self.timeline.follow(self.st.cursor, self.st.cursor < cursor);
        }
    }

    /// Esc: stops playback; otherwise leaves keyboard trimming, the eyedropper, help, or
    /// clears the selection.
    fn escape(&mut self, ctx: &egui::Context) {
        if self.playback.is_playing() {
            self.toggle_play();
        } else if self.st.trim_edge.take().is_some() {
            self.st.status = tr!("Keyboard trimming finished").into();
        } else if self.st.pick.is_some() {
            self.st.pick = None;
            self.st.status = tr!("Eyedropper canceled").into();
        } else if self.st.masks.points.escape_key(ctx) {
            // The points chosen on a free shape: none any more.
        } else if self.keys.escape(ctx) {
            // The window of the shortcuts.
        } else if self.timeline_idle() {
            self.st.selection.clear();
            self.st.transitions.ids.clear();
            self.timeline.clear_env_points();
        }
    }

    fn step_frames(&mut self, n: i64) {
        let rate = self.st.doc.project.settings.frame_rate;
        let f = rate.frame_at(snap_to_frame(self.st.cursor, rate));
        self.st.set_cursor(rate.time_of_frame((f + n).max(0)));
    }

    /// Cursor to the next (or previous) point of `points`.
    fn jump(&mut self, points: &[Time], forward: bool, (none_before, none_after): (&str, &str)) {
        let rate = self.st.doc.project.settings.frame_rate;
        let (c, eps) = (self.st.cursor, rate.frame_duration().scale(0.5));
        let target = if forward { points.iter().copied().filter(|t| *t > c + eps).min() } else { points.iter().copied().filter(|t| *t < c - eps).max() };
        match target {
            Some(t) => self.st.set_cursor(t),
            None => self.st.status = if forward { none_after } else { none_before }.to_owned(),
        }
    }

    fn go_to_marker(&mut self, n: u8) {
        match self.st.doc.project.markers.get(n as usize - 1).map(|m| m.time) {
            Some(t) => self.st.set_cursor(t),
            None => self.st.status = tr!("No marker {n} ({key} to add one)", n = n, key = keys::said(Cmd::Marker)),
        }
    }

    /// An adjustment clip over the region (5 s from the cursor without one), above the selected
    /// video track: on the adjustments track just above it if that one is free there, otherwise
    /// on a new track. Its effects, grade and Pan/Crop change every track beneath it.
    pub(super) fn insert_adjustment(&mut self) {
        let rate = self.st.doc.project.settings.frame_rate;
        let (start, end) = match self.st.region {
            Some((a, b)) if b > a => (a, b),
            _ => {
                let t = snap_to_frame(self.st.cursor, rate);
                (t, t + Time::from_seconds(5.0))
            }
        };
        let selected = match self.st.selected_track {
            Some((Kind::Video, i)) => i,
            _ => 0,
        };
        let (name, track_name) = (tr!("Adjustment clip"), tr!("Adjustments"));
        let (mut event, mut index) = (None, selected);
        self.st.doc.edit(n_("Add adjustment clip"), |p| {
            let media = match p.media.iter().map(|m| m.id).find(|id| p.is_adjustment(*id)) {
                Some(id) => id,
                None => {
                    let (width, height) = (p.settings.width, p.settings.height);
                    let generator = rveg_core::PluginRef::new(rveg_video::generator::ADJUSTMENT_ID, Default::default());
                    p.add_media(name, rveg_engine::MediaSource::VideoGenerator { generator, width, height })
                }
            };
            let id = p.new_id();
            let e = VideoEvent::new(id, media, start, end - start);
            let reuse = selected.checked_sub(1).filter(|&i| {
                let events = &p.video_tracks[i].events;
                events.iter().all(|x| p.is_adjustment(x.media) && (x.end() <= start || x.start >= end))
            });
            match reuse {
                Some(i) => {
                    p.video_tracks[i].add(e);
                    index = i;
                }
                None => {
                    let tid = p.new_id();
                    let mut track = rveg_engine::VideoTrack::new(tid, track_name);
                    track.add(e);
                    index = selected.min(p.video_tracks.len());
                    p.video_tracks.insert(index, track);
                }
            }
            event = Some(id);
        });
        self.st.selection = event.into_iter().collect();
        self.st.selected_track = Some((Kind::Video, index));
        self.timeline.reveal_track(&self.st.doc.project, Kind::Video, index);
    }

    /// A title at the cursor (over the region, if there is one), as long as a still: a clip of
    /// its own, transparent but for its words, on the track of titles above the selected track
    /// (made if there is none with room), selected with its effect shown, ready to be typed.
    pub(super) fn insert_title(&mut self) {
        let rate = self.st.doc.project.settings.frame_rate;
        let (start, end) = match self.st.region {
            Some((a, b)) if b > a => (a, b),
            _ => {
                let t = snap_to_frame(self.st.cursor, rate);
                (t, t + edit::DEFAULT_STILL_LENGTH)
            }
        };
        let selected = match self.st.selected_track {
            Some((Kind::Video, i)) => i,
            _ => 0,
        };
        let Some(info) = self.st.rt.registry.video_fx("rveg.title").map(|f| f.info()) else { return };
        let mut title = rveg_video::fx::ready_plugin(info);
        let (name, track_name) = (tr!("Title"), tr!("Titles"));
        title.params.insert("draw".to_owned(), rveg_core::ParamValue::Choice(1));
        let (mut event, mut index) = (None, selected);
        self.st.doc.edit(n_("Add title"), |p| {
            // One transparent picture the size of the project, shared by every title.
            let media = subtitles::title_picture(p, name);
            let id = p.new_id();
            let mut e = VideoEvent::new(id, media, start, end - start);
            e.fx = vec![title];
            let reuse = selected.checked_sub(1).filter(|&i| {
                let events = &p.video_tracks[i].events;
                !events.is_empty() && events.iter().all(|x| subtitles::is_title_clip(p, x) && (x.end() <= start || x.start >= end))
            });
            match reuse {
                Some(i) => {
                    p.video_tracks[i].add(e);
                    index = i;
                }
                None => {
                    let tid = p.new_id();
                    let mut track = rveg_engine::VideoTrack::new(tid, track_name);
                    track.add(e);
                    index = selected.min(p.video_tracks.len());
                    p.video_tracks.insert(index, track);
                }
            }
            event = Some(id);
        });
        if let Some(id) = event {
            self.st.selection = vec![id];
            self.st.fx_target = Some(super::FxTarget::Event(id));
            self.st.show_tab(Tab::Fx);
            self.st.status = tr!("Title added: double-click it in the preview to type its words, drag it to move it").into();
        }
        self.st.selected_track = Some((Kind::Video, index));
        self.timeline.reveal_track(&self.st.doc.project, Kind::Video, index);
    }

    /// File → Import subtitles…: a SubRip or WebVTT file (`path`, else one chosen) as title clips
    /// in the subtitle style, on a track of their own at the top, in one undo step.
    pub(super) fn import_subtitles(&mut self, path: Option<PathBuf>) {
        let path = match path {
            Some(p) => p,
            None => {
                let dialog = rfd::FileDialog::new().set_title(tr!("Import subtitles")).add_filter(tr!("Subtitles"), &subtitles::EXTENSIONS).add_filter(tr!("All files"), &["*"]);
                let Some(p) = outside::pick_file(dialog) else { return };
                p
            }
        };
        let name = path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let cues = match std::fs::read(&path) {
            Ok(bytes) => subtitles::parse(&subtitles::decode(&bytes)),
            Err(e) => {
                self.st.status = tr!("Could not open {path}: {error}", path = path.display(), error = e);
                return;
            }
        };
        if cues.is_empty() {
            self.st.status = tr!("No subtitles found in “{name}”", name = name);
            return;
        }
        let style = subtitle_style();
        let chain = |_: usize, text: &str| subtitle_chain(&style, text);
        let rate = self.st.doc.project.settings.frame_rate;
        let (picture, track) = (tr!("Title"), tr!("Subtitles"));
        let mut index = 0;
        self.st.doc.edit(n_("Import subtitles"), |p| {
            index = subtitles::place(p, &cues, rate, picture, track, chain);
            p.video_tracks[index].subtitles = Some(SubtitleTrack { on: true, language: subtitles::language_of(&name) });
        });
        self.st.selection.clear();
        self.st.selected_track = Some((Kind::Video, index));
        self.timeline.reveal_track(&self.st.doc.project, Kind::Video, index);
        self.st.status = trn!("{n} subtitle imported from “{name}”", "{n} subtitles imported from “{name}”", cues.len(), name = name);
    }

    /// File → Export subtitles…: the title clips of the selected video track (if it has any, else
    /// of every track) as a SubRip file.
    pub(super) fn export_subtitles(&mut self) {
        let p = &self.st.doc.project;
        let selected = match self.st.selected_track {
            Some((Kind::Video, i)) => subtitles::cues_of(p, &[i]),
            _ => Vec::new(),
        };
        let cues = if selected.is_empty() { subtitles::cues_of(p, &(0..p.video_tracks.len()).collect::<Vec<_>>()) } else { selected };
        if cues.is_empty() {
            self.st.status = tr!("No title clips to export as subtitles").into();
            return;
        }
        let stem = self.st.doc.path.as_ref().and_then(|p| p.file_stem()).map_or_else(|| tr!("Subtitles").to_owned(), |s| s.to_string_lossy().into_owned());
        let dialog = rfd::FileDialog::new().set_title(tr!("Export subtitles")).add_filter("SubRip", &["srt"]).set_file_name(format!("{stem}.srt"));
        let Some(path) = outside::save_file(dialog, "srt") else { return };
        let name = path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        self.st.status = match std::fs::write(&path, subtitles::to_srt(&cues)) {
            Ok(()) => trn!("{n} subtitle exported to “{name}”", "{n} subtitles exported to “{name}”", cues.len(), name = name),
            Err(e) => tr!("Could not write {path}: {error}", path = path.display(), error = e),
        };
    }

    /// Backspace: the previous region (up to 5, cycling).
    fn previous_region(&mut self) {
        let Some(prev) = self.regions.pop() else {
            self.st.status = tr!("No previous region").into();
            return;
        };
        if let Some(current) = self.st.region {
            self.regions.insert(0, current);
        }
        self.st.region = Some(prev);
        self.settled_region = Some(prev);
        self.st.use_region();
        let rate = self.st.doc.project.settings.frame_rate;
        self.st.status = tr!("Previous region: {start} → {end}", start = rate.timecode(prev.0), end = rate.timecode(prev.1));
    }

    /// Records the replaced region (once the gesture is over), for Backspace.
    pub(super) fn remember_region(&mut self) {
        if self.st.region == self.settled_region {
            return;
        }
        if let Some(old) = self.settled_region {
            self.regions.retain(|r| *r != old);
            self.regions.push(old);
            if self.regions.len() > 5 {
                self.regions.remove(0);
            }
        }
        self.settled_region = self.st.region;
    }

    /// Alt+Shift+↑ / ↓: previous or next track (video then audio).
    fn focus_track(&mut self, dir: isize) {
        let p = &self.st.doc.project;
        // Not those of a closed folder.
        let seen = |kind| rveg_engine::folders::lanes(p, kind).into_iter().enumerate().filter(|(_, l)| l.1.is_none_or(|f| !self.st.doc.view.closed.contains(&f))).map(move |(i, _)| (kind, i));
        let rows: Vec<(Kind, usize)> = seen(Kind::Video).chain(seen(Kind::Audio)).collect();
        if rows.is_empty() {
            return;
        }
        let i = match self.st.selected_track.and_then(|t| rows.iter().position(|r| *r == t)) {
            Some(i) => (i as isize + dir).clamp(0, rows.len() as isize - 1) as usize,
            None if dir > 0 => 0,
            None => rows.len() - 1,
        };
        let (kind, track) = rows[i];
        self.st.selected_track = Some((kind, track));
        self.timeline.reveal_track(&self.st.doc.project, kind, track);
    }

    /// Tracks targeted by Z / X: the chosen track, otherwise those of the selected events.
    fn track_targets(&self) -> Vec<(Kind, usize)> {
        let p = &self.st.doc.project;
        if self.st.selected_track.is_some() {
            let picked = self.st.picked_tracks();
            let of = |kind| rveg_engine::folders::lanes(p, kind).into_iter().enumerate().map(move |(i, l)| (l.0, (kind, i)));
            return of(Kind::Video).chain(of(Kind::Audio)).filter(|(id, _)| picked.contains(id)).map(|(_, t)| t).collect();
        }
        let mut v: Vec<(Kind, usize)> = self.st.selection.iter().filter_map(|id| edit::locate(p, *id)).map(|l| (l.kind, l.track)).collect();
        v.sort_by_key(|(k, t)| (*k == Kind::Audio, *t));
        v.dedup();
        v
    }

    /// Z / X (mute, solo); with Shift, only those tracks.
    fn toggle_track_flag(&mut self, solo: bool, exclusive: bool) {
        if let Some(bus) = self.st.selected_bus {
            crate::buses_ui::toggle(&mut self.st, bus, solo, exclusive);
            return;
        }
        let targets = self.track_targets();
        if targets.is_empty() {
            self.st.status = tr!("Choose a track (click its header) or one of its events").into();
            return;
        }
        let flag = |p: &Project, (k, t): (Kind, usize)| match k {
            Kind::Video => p.video_tracks.get(t).is_some_and(|x| if solo { x.solo } else { x.muted }),
            Kind::Audio => p.audio_tracks.get(t).is_some_and(|x| if solo { x.solo } else { x.muted }),
        };
        let p = &self.st.doc.project;
        let all_on = targets.iter().all(|t| flag(p, *t));
        let others_on = (0..p.video_tracks.len()).map(|t| (Kind::Video, t)).chain((0..p.audio_tracks.len()).map(|t| (Kind::Audio, t))).any(|t| !targets.contains(&t) && flag(p, t));
        let on = if exclusive { !(all_on && !others_on) } else { !all_on };
        self.st.doc.edit(if solo { n_("Solo") } else { n_("Mute track") }, |p| {
            for (i, t) in p.video_tracks.iter_mut().enumerate() {
                let f = if solo { &mut t.solo } else { &mut t.muted };
                if targets.contains(&(Kind::Video, i)) {
                    *f = on;
                } else if exclusive {
                    *f = false;
                }
            }
            for (i, t) in p.audio_tracks.iter_mut().enumerate() {
                let f = if solo { &mut t.solo } else { &mut t.muted };
                if targets.contains(&(Kind::Audio, i)) {
                    *f = on;
                } else if exclusive {
                    *f = false;
                }
            }
            // A bus soloed would still be heard beside them.
            if exclusive && solo {
                p.buses.iter_mut().for_each(|b| b.solo = false);
            }
        });
        let others = if exclusive { tr!(" (others off)") } else { "" };
        self.st.status = match (solo, on) {
            (true, true) => trn!("{n} track soloed{others}", "{n} tracks soloed{others}", targets.len(), others = others),
            (true, false) => trn!("{n} track unsoloed{others}", "{n} tracks unsoloed{others}", targets.len(), others = others),
            (false, true) => trn!("{n} track muted{others}", "{n} tracks muted{others}", targets.len(), others = others),
            (false, false) => trn!("{n} track unmuted{others}", "{n} tracks unmuted{others}", targets.len(), others = others),
        };
    }

    // ---- Cut, copy, paste -----------------------------------------------------------------

    /// These events (with the members of their groups), to be placed elsewhere.
    fn clip_of(&self, ids: &[Id]) -> Option<EventClip> {
        let p = &self.st.doc.project;
        let ids: Vec<Id> = ids.iter().flat_map(|id| edit::with_group(p, *id)).collect();
        let video: Vec<(usize, VideoEvent)> = p.video_tracks.iter().enumerate().flat_map(|(ti, t)| t.events.iter().filter(|e| ids.contains(&e.id)).map(move |e| (ti, e.clone()))).collect();
        let audio: Vec<(usize, AudioEvent)> = p.audio_tracks.iter().enumerate().flat_map(|(ti, t)| t.events.iter().filter(|e| ids.contains(&e.id)).map(move |e| (ti, e.clone()))).collect();
        let origin = video.iter().map(|(_, e)| e.start).chain(audio.iter().map(|(_, e)| e.start)).min()?;
        Some(EventClip { video, audio, origin })
    }

    /// The selection (or the clip under the cursor) once more, right after it: in the room there
    /// is, otherwise what follows moves.
    fn duplicate(&mut self) {
        let here = || self.clip_here().and_then(|id| self.clip_of(&[id]));
        let Some(clip) = self.clip_of(&self.st.selection).or_else(here) else {
            self.st.status = tr!("Nothing to copy: select events").into();
            return;
        };
        let at = clip.after(self.st.doc.project.settings.frame_rate);
        let mode = match self.st.ripple {
            _ if clip.fits(&self.st.doc.project, at) => Ripple::Off,
            Ripple::Off => Ripple::Tracks,
            on => on,
        };
        let from: Vec<Id> = clip.video.iter().map(|(_, e)| e.id).chain(clip.audio.iter().map(|(_, e)| e.id)).collect();
        let mut created = Vec::new();
        self.st.doc.edit(n_("Duplicate"), |p| {
            edit::room_after(p, &from, at, at - clip.origin, mode);
            created = clip.place(p, at, (0, 0));
        });
        self.st.selection = created;
        self.st.trim_edge = None;
    }

    /// Copies the selection (with the members of its groups). `false` if nothing is selected.
    fn copy_selection(&mut self, ctx: &egui::Context) -> bool {
        let Some(clip) = self.clip_of(&self.st.selection) else {
            self.st.status = tr!("Nothing to copy: select events").into();
            return false;
        };
        let n = clip.video.len() + clip.audio.len();
        self.clipboard = Some(clip);
        let ids = self.st.selection.clone();
        crate::attributes_ui::Settings::copy(&mut self.st, &ids);
        // Without another click, the paste goes to the same tracks.
        if let Some(aimed) = &mut self.st.aimed {
            aimed.since_copy = false;
        }
        self.st.transitions.paste = false;
        self.st.keys_clip.paste = false;
        claim_clipboard(ctx);
        self.st.status = trn!("{n} event copied: click a track, then Ctrl+V to paste it there", "{n} events copied: click a track, then Ctrl+V to paste them there", n);
        true
    }

    /// Deletes the keyframes selected in a panel. `false`: there are none.
    fn delete_keys(&mut self) -> bool {
        crate::curves_ui::delete_selected(&mut self.st) || self.pancrop.delete_selected_keys(&mut self.st) || crate::fx_keys::delete_selected(&mut self.st)
    }

    /// Copies the keyframes selected in a panel. `false`: there are none.
    fn copy_keys(&mut self, ctx: &egui::Context) -> bool {
        crate::curves_ui::copy_selected(&mut self.st, ctx) || self.pancrop.copy_selected_keys(&mut self.st, ctx) || crate::fx_keys::copy_selected(&mut self.st, ctx)
    }

    /// Copies the first of the transitions picked.
    fn copy_transition(&mut self, ctx: &egui::Context) {
        if let Some(o) = self.st.picked_transitions().first() {
            crate::transition_ui::copy(&mut self.st, ctx, o);
        }
    }

    /// Pastes at the cursor, on the track chosen or clicked since the copy (see [`EventClip::shifts`]),
    /// otherwise on those of the copy. `insert` (Ctrl+Shift+V): what follows shifts to make room.
    fn paste(&mut self, insert: bool) {
        let Some(clip) = &self.clipboard else {
            self.st.status = tr!("Nothing to paste: copy events first (Ctrl+C)").into();
            return;
        };
        let p = &self.st.doc.project;
        if clip.video.iter().any(|(_, e)| p.media_item(e.media).is_none()) || clip.audio.iter().any(|(_, e)| p.media_item(e.media).is_none()) {
            self.st.status = tr!("The media of the copied events are not in this project").into();
            return;
        }
        let media: Vec<Id> = clip.video.iter().map(|(_, e)| e.media).chain(clip.audio.iter().map(|(_, e)| e.media)).collect();
        if crate::timelines_ui::refused(&mut self.st, media) {
            return;
        }
        let p = &self.st.doc.project;
        let mode = if !insert {
            Ripple::Off
        } else if self.st.ripple.is_on() {
            self.st.ripple
        } else {
            Ripple::Tracks
        };
        let pace = Pace::placing(p, clip.video.is_empty(), mode, self.st.cursor);
        let at = clip.landing(p.settings.frame_rate, self.st.cursor_at(pace));
        let clicked = self.st.aimed.filter(|a| a.since_copy).and_then(|a| {
            let track = match a.kind {
                Kind::Video => p.video_tracks.iter().position(|t| t.id == a.track),
                Kind::Audio => p.audio_tracks.iter().position(|t| t.id == a.track),
            };
            Some((a.kind, track?))
        });
        let (dv, da) = clip.shifts(p, at, self.st.selected_track.or(clicked), insert);
        let clip = clip.clone();
        let mut created = Vec::new();
        self.st.doc.edit(if insert { n_("Paste insert") } else { n_("Paste") }, |p| {
            created = clip.place(p, at, (dv, da));
            if insert {
                edit::insert_ripple(p, &created, at, mode);
            }
        });
        self.st.status = if insert { trn!("{n} event inserted: what follows shifted to make room", "{n} events inserted: what follows shifted to make room", created.len()) } else { trn!("{n} event pasted", "{n} events pasted", created.len()) };
        self.st.selection = created;
        self.st.trim_edge = None;
    }

    // ---- Trimming -------------------------------------------------------------------------

    /// Ctrl+T: the selected events keep only their part inside the region.
    fn trim_to_region(&mut self) {
        let Some((a, b)) = self.st.region else {
            self.st.status = tr!("Draw a region first (strip above the ruler, or I and O)").into();
            return;
        };
        let ids = self.st.selection.clone();
        if ids.is_empty() {
            self.st.status = tr!("Select the events to trim").into();
            return;
        }
        let min = self.st.doc.project.settings.frame_rate.frame_duration();
        self.st.trim(n_("Trim to region"), |p| {
            for id in &ids {
                let Some((s, e, _)) = edit::span(p, *id) else { continue };
                if e <= a || s >= b {
                    continue;
                }
                if s < a {
                    edit::trim_start(p, *id, a, min);
                }
                if edit::span(p, *id).is_some_and(|(_, e, _)| e > b) {
                    edit::trim_end(p, *id, b, min);
                }
            }
        });
    }

    /// Alt+[ / Alt+]: start (or end) of the selected events at the cursor.
    fn trim_to_cursor(&mut self, start: bool) {
        let t = self.st.cursor_for(&self.st.selection);
        let p = &self.st.doc.project;
        let ids: Vec<Id> = self.st.selection.iter().copied().filter(|id| edit::span(p, *id).is_some_and(|(s, e, _)| s < t && t < e)).collect();
        if ids.is_empty() {
            self.st.status = tr!("Place the cursor inside a selected event").into();
            return;
        }
        let (min, ripple) = (shortest(p, &ids), self.st.ripple);
        self.st.trim(if start { n_("Trim start to cursor") } else { n_("Trim end to cursor") }, |p| {
            edit::cut_away(p, &ids, t, start, min, ripple);
        });
    }

    /// Q / W of Premiere and CapCut: what the clip has before (or after) the cursor goes and the gap
    /// closes, whether ripple editing is on or not. The selection, otherwise [`App::clip_here`].
    fn cut_away(&mut self, before: bool) {
        let inside = |id: &Id, t: Time| edit::span(&self.st.doc.project, *id).is_some_and(|(s, e, _)| s < t && t < e);
        let mut t = self.st.cursor_for(&self.st.selection);
        let mut ids: Vec<Id> = self.st.selection.iter().copied().filter(|id| inside(id, t)).collect();
        if let Some(id) = self.clip_here().filter(|_| ids.is_empty()) {
            t = self.st.cursor_for(&[id]);
            ids.extend(Some(id).filter(|id| inside(id, t)));
        }
        if ids.is_empty() {
            self.st.status = tr!("Place the cursor inside a clip").into();
            return;
        }
        let ripple = if self.st.ripple.is_on() { self.st.ripple } else { self.st.ripple_scope };
        let (mut at, min) = (None, shortest(&self.st.doc.project, &ids));
        self.st.trim(if before { n_("Remove what is before the cursor") } else { n_("Remove what is after the cursor") }, |p| {
            at = edit::cut_away(p, &ids, t, before, min, ripple);
        });
        // The picture of the cursor is now where the clip begins.
        if let Some(at) = at.filter(|_| before) {
            self.st.set_cursor(at);
        }
    }

    /// The clip a command is for when none is selected: under the cursor, the one of the selected
    /// track; otherwise the picture on top, then the first sound.
    fn clip_here(&self) -> Option<Id> {
        let p = &self.st.doc.project;
        let (t, heard) = (snap_to_frame(self.st.cursor, p.settings.frame_rate), self.st.cursor);
        // Where two of them overlap, the one that begins last. Those that are off only where there is
        // nothing else: they are not what is seen.
        let find = |off: bool| {
            let video = |i: usize| p.video_tracks.get(i)?.events.iter().rev().find(|e| e.off == off && e.start <= t && t < e.end()).map(|e| e.id);
            let audio = |i: usize| p.audio_tracks.get(i)?.events.iter().rev().find(|e| e.off == off && e.start <= heard && heard < e.end()).map(|e| e.id);
            let chosen = self.st.selected_track.and_then(|(kind, i)| if kind == Kind::Video { video(i) } else { audio(i) });
            chosen.or_else(|| (0..p.video_tracks.len()).find_map(video)).or_else(|| (0..p.audio_tracks.len()).find_map(audio))
        };
        find(false).or_else(|| find(true))
    }

    /// The events that end after `from`, on a track or on all of them.
    fn clips_from(&self, from: Option<Time>, track: Option<(Kind, usize)>) -> Vec<Id> {
        let p = &self.st.doc.project;
        let video = p.video_tracks.iter().enumerate().flat_map(|(i, t)| t.events.iter().map(move |e| (Kind::Video, i, e.end(), e.id)));
        let audio = p.audio_tracks.iter().enumerate().flat_map(|(i, t)| t.events.iter().map(move |e| (Kind::Audio, i, e.end(), e.id)));
        let wanted = |x: &(Kind, usize, Time, Id)| from.is_none_or(|t| x.2 > t) && track.is_none_or(|t| t == (x.0, x.1));
        video.chain(audio).filter(wanted).map(|x| x.3).collect()
    }

    /// Selects what is under the cursor and all that follows, on a track (the selected one, or the
    /// one of the clip chosen) or on all of them.
    fn select_forward(&mut self, all: bool) {
        let p = &self.st.doc.project;
        let clip = || self.st.selection.first().copied().or_else(|| self.clip_here());
        let track = self.st.selected_track.or_else(|| edit::locate(p, clip()?).map(|l| (l.kind, l.track)));
        let ids = if all || track.is_some() { self.clips_from(Some(snap_to_frame(self.st.cursor, p.settings.frame_rate)), track.filter(|_| !all)) } else { Vec::new() };
        if ids.is_empty() {
            self.st.status = tr!("No clip from the cursor on").into();
        } else {
            self.st.trim_edge = None;
            self.st.selection = ids;
        }
    }

    /// The region over the selected events, otherwise over the clip under the cursor.
    fn region_on_clips(&mut self) {
        let p = &self.st.doc.project;
        let spans = |ids: &[Id]| ids.iter().filter_map(|id| edit::span(p, *id)).map(|(s, e, _)| (s, e)).reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)));
        match spans(&self.st.selection).or_else(|| spans(&self.clip_here().into_iter().collect::<Vec<_>>())).filter(|(a, b)| a < b) {
            Some(region) => {
                self.st.region = Some(region);
                self.st.use_region();
            }
            None => self.st.status = tr!("No clip under the cursor").into(),
        }
    }

    /// The edge nearest to the cursor, among these events or all of them: `(event, start?)`.
    fn nearest_edge(&self, among: Option<Vec<Id>>) -> Option<(Id, bool)> {
        let p = &self.st.doc.project;
        let ids = among.unwrap_or_else(|| self.clips_from(None, None));
        let edges = ids.into_iter().filter_map(|id| edit::span(p, id).map(|(s, e, _)| [(s, id, true), (e, id, false)])).flatten();
        edges.min_by_key(|(t, ..)| (self.st.cursor - *t).0.abs()).map(|(_, id, left)| (id, left))
    }

    /// E of Premiere and Resolve: the edge being trimmed, otherwise the nearest one of the selection
    /// (or of the clip under the cursor), comes to the cursor.
    fn edge_to_cursor(&mut self) {
        let p = &self.st.doc.project;
        let clips = Some(self.st.selection.clone()).filter(|s| !s.is_empty()).or_else(|| self.clip_here().map(|id| vec![id]));
        let edge = self.st.trim_edge.filter(|(id, _)| edit::locate(p, *id).is_some()).or_else(|| self.nearest_edge(Some(clips?)));
        let Some((id, left)) = edge else {
            self.st.status = tr!("Select an event to trim it with the keyboard").into();
            return;
        };
        let ripple = self.st.ripple;
        let (t, min) = (self.st.cursor_for(&[id]), shortest(p, &[id]));
        self.st.trim(if left { n_("Trim start to cursor") } else { n_("Trim end to cursor") }, |p| {
            if left {
                edit::trim_start_ripple(p, id, t, min, ripple);
            } else {
                edit::trim_end_ripple(p, id, t, min, false, ripple);
            }
        });
    }

    /// Ctrl+Shift+[ / ]: the region becomes the previous (or next) selected event.
    fn region_on_selected(&mut self, next: bool) {
        let p = &self.st.doc.project;
        let mut spans: Vec<(Time, Time)> = self.st.selection.iter().filter_map(|id| edit::span(p, *id)).map(|(s, e, _)| (s, e)).collect();
        spans.sort();
        spans.dedup();
        let target = match (self.st.region, next) {
            (Some((a, _)), true) => spans.iter().find(|s| s.0 > a),
            (None, true) => spans.iter().find(|s| s.0 >= self.st.cursor),
            (Some((a, _)), false) => spans.iter().rev().find(|s| s.0 < a),
            (None, false) => spans.iter().rev().find(|s| s.0 < self.st.cursor),
        };
        match target.copied() {
            Some((a, b)) => {
                self.st.region = Some((a, b));
                self.st.use_region();
            }
            None => self.st.status = tr!("No other selected event on that side").into(),
        }
    }

    /// Numpad 7 / [ (start) and numpad 9 / ] (end): keyboard trimming. Again: previous or next
    /// edge on the track.
    fn select_edge(&mut self, end: bool) {
        let p = &self.st.doc.project;
        let current = self.st.trim_edge.filter(|(id, _)| edit::locate(p, *id).is_some());
        let target = match current {
            Some((id, left)) => {
                let edges = track_edges(p, id);
                let i = edges.iter().position(|e| (e.1, e.2) == (id, left)).unwrap_or(0);
                let j = if end { i + 1 } else { i.wrapping_sub(1) };
                edges.get(j).map(|e| (e.1, e.2)).or(Some((id, left)))
            }
            None => {
                let rate = p.settings.frame_rate;
                let t = snap_to_frame(self.st.cursor, rate);
                let under = |id: &Id| edit::span(p, *id).is_some_and(|(s, e, _)| s <= t && t < e);
                let all = p.video_tracks.iter().flat_map(|t| t.events.iter().map(|e| e.id)).chain(p.audio_tracks.iter().flat_map(|t| t.events.iter().map(|e| e.id)));
                self.st.selection.first().copied().or_else(|| all.into_iter().find(under)).map(|id| (id, !end))
            }
        };
        let Some((id, left)) = target else {
            self.st.status = tr!("Select an event to trim it with the keyboard").into();
            return;
        };
        self.aim_edge(id, left);
    }

    /// This edge is the one the keyboard trims.
    fn aim_edge(&mut self, id: Id, left: bool) {
        self.st.trim_edge = Some((id, left));
        self.st.trim_from = Some(self.st.cursor);
        self.st.selection = vec![id];
        self.st.selected_track = None;
        let name = event_name(&self.st.doc.project, id);
        self.st.status = if left {
            tr!("Keyboard trimming: start of “{name}”  ·  Numpad 1 / 3: one frame · 4 / 6: one pixel · F3 / F9 · Numpad 7 / 9: other edge · Numpad 5 or Esc: finish", name = name)
        } else {
            tr!("Keyboard trimming: end of “{name}”  ·  Numpad 1 / 3: one frame · 4 / 6: one pixel · F3 / F9 · Numpad 7 / 9: other edge · Numpad 5 or Esc: finish", name = name)
        };
        if let Some((s, e, _)) = edit::span(&self.st.doc.project, id) {
            let x = if left { s } else { e };
            self.timeline.follow(x, false);
        }
    }

    /// Numpad 1 / 3 / 4 / 6 outside trimming: moves the selected events by `dt` seconds, at their pace.
    fn move_selection(&mut self, dt: f64) {
        let (ids, ripple) = (self.st.selection.clone(), self.st.ripple);
        let Some(first) = ids.first() else {
            self.st.status = tr!("Select the events to move").into();
            return;
        };
        let p = &self.st.doc.project;
        let dt = Pace::moving(p, &ids, *first, ripple).step(&p.settings, Time::from_seconds(dt));
        self.st.doc.edit(n_("Move"), |p| edit::move_ripple(p, &ids, dt, ripple));
    }

    /// Ctrl + numpad 1 / 3: the end of the selected events moves back or forward by one frame
    /// keeping the same content (the rate changes); a group stretches once, picture and sound
    /// together.
    fn stretch_selection(&mut self, dir: i64) {
        let p = &self.st.doc.project;
        let mut ids: Vec<Id> = Vec::new();
        for id in self.st.trim_edge.map(|(id, _)| vec![id]).unwrap_or_else(|| self.st.selection.clone()) {
            if edit::span(p, id).is_some() && !ids.iter().any(|done| edit::with_group(p, *done).contains(&id)) {
                ids.push(id);
            }
        }
        if ids.is_empty() {
            self.st.status = tr!("Select events: their playback rate changes with their length").into();
            return;
        }
        let frame = p.settings.frame_rate.frame_duration();
        let ripple = self.st.ripple;
        self.st.doc.edit(n_("Change playback rate"), |p| {
            for id in &ids {
                if let Some((_, e, _)) = edit::span(p, *id) {
                    let new_end = if dir > 0 { e + frame } else { e - frame };
                    edit::trim_end_ripple(p, *id, new_end, frame, true, ripple);
                }
            }
        });
    }

    /// Numpad 8 / 2: the selected events move up or down one track (same type).
    fn move_to_next_track(&mut self, dir: isize) {
        let p = &self.st.doc.project;
        let plan: Vec<(Id, usize)> = self
            .st
            .selection
            .iter()
            .filter_map(|id| {
                let l = edit::locate(p, *id)?;
                let n = match l.kind {
                    Kind::Video => p.video_tracks.len(),
                    Kind::Audio => p.audio_tracks.len(),
                };
                let t = l.track as isize + dir;
                (t >= 0 && (t as usize) < n).then_some((*id, t as usize))
            })
            .collect();
        if plan.is_empty() || plan.len() < self.st.selection.len() {
            self.st.status = if dir < 0 { tr!("No track above for these events") } else { tr!("No track below for these events") }.into();
            return;
        }
        self.st.doc.edit(n_("Change track"), |p| {
            for (id, t) in &plan {
                edit::move_to_track(p, *id, *t);
            }
        });
    }

    // ---- Files ------------------------------------------------------------------------------

    /// Ctrl+O, like Vegas: a project, or media to import.
    fn open_any(&mut self, ctx: &egui::Context) {
        let media: Vec<&str> = VIDEO_EXT.iter().chain(&IMAGE_EXT).chain(&AUDIO_EXT).copied().collect();
        let mut all = vec![document::EXTENSION];
        all.extend(&media);
        all.extend(rveg_engine::exchange::EXTENSIONS);
        let dialog = rfd::FileDialog::new()
            .set_title(tr!("Open a project or media"))
            .add_filter(tr!("Projects and media"), &all)
            .add_filter(tr!("Rustyveg project"), &[document::EXTENSION])
            .add_filter(tr!("Media files"), &media)
            .add_filter(tr!("Edits of other programs (XML, OTIO, EDL, CapCut)"), &exchange_ui::extensions())
            .add_filter(tr!("Rustyveg template"), &[rveg_engine::template::EXTENSION])
            .add_filter(tr!("All files"), &["*"]);
        if let Some(paths) = outside::pick_files(dialog) {
            self.import_files(paths, ctx, None);
        }
    }

    /// Ctrl+Alt+S: saves a new version (`projet_01.rveg`, `projet_02.rveg`…), which becomes the
    /// open project.
    fn save_version(&mut self) {
        match self.st.doc.path.clone() {
            Some(path) => {
                self.save_to(next_version(&path));
            }
            None => {
                self.save(true);
            }
        }
    }

    // ---- Help and "Go to" windows -----------------------------------------------------------

    /// The windows of the shortcuts: that of F1, and the question of the first start.
    pub(super) fn keys_windows(&mut self, ctx: &egui::Context) {
        let now = self.updater.prefs().keys.clone().unwrap_or_default();
        let asked = self.keys.welcome(ctx);
        let changed = self.keys.show(ctx, &now, super::mouse_help);
        if let Some(choice) = asked.or(changed) {
            self.updater.set_keys(choice);
        }
    }

    /// Ctrl+G: go to a typed time (timecode or seconds).
    pub(super) fn goto_window(&mut self, ctx: &egui::Context) {
        let Some((text, focused)) = &mut self.goto else { return };
        let rate = self.st.doc.project.settings.frame_rate;
        let (mut go, mut close) = (false, false);
        egui::Window::new(tr!("Go to")).title_bar(false).resizable(false).anchor(egui::Align2::CENTER_TOP, [0.0, 90.0]).show(ctx, |ui| {
            ui.set_width(280.0);
            close = theme::window_head(ui, icons::ARROW_RIGHT, tr!("Go to"), true);
            ui.label(tr!("Timecode (HH:MM:SS:FF) or seconds:"));
            let mut out = egui::TextEdit::singleline(text).font(egui::TextStyle::Monospace).desired_width(f32::INFINITY).show(ui);
            let r = out.response.response.clone();
            if !*focused {
                // Like Vegas: the displayed time is fully selected, what is typed replaces it.
                r.request_focus();
                let n = text.chars().count();
                out.state.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(n))));
                out.state.store(ui.ctx(), r.id);
                *focused = true;
            }
            if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                go = true;
            }
            theme::buttons(ui, |ui| {
                go |= theme::main_button(ui, true, tr!("Go")).clicked();
                close |= theme::other_button(ui, tr!("Cancel")).clicked();
            });
        });
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            close = true;
        }
        if go {
            match parse_time(text, rate) {
                Some(t) => {
                    self.st.set_cursor(t);
                    self.timeline.follow(t, false);
                    self.st.status = tr!("Cursor at {time}", time = rate.timecode(t));
                    close = true;
                }
                None => self.st.status = tr!("“{text}”: type a timecode (00:01:30:12) or seconds (90.5)", text = text),
            }
        }
        if close {
            self.goto = None;
        }
    }

    /// Shift+B: computes in memory all the frames of the region (without a region: the next
    /// [`RAM_SPAN`] seconds after the cursor), at preview quality, then plays them back
    /// smoothly. While computing, Shift+B stops it and plays what is ready.
    fn ram_preview(&mut self) {
        let rate = self.st.doc.project.settings.frame_rate;
        if self.preview.ram_status().is_some_and(|s| s.building) {
            // The rest (playing what is ready) happens in `ram_preview_poll`.
            self.preview.stop_ram();
            return;
        }
        let end = self.st.doc.project.duration();
        if end <= Time::ZERO {
            self.st.status = tr!("RAM preview: the project is empty").into();
            return;
        }
        let (from, to, region) = match self.st.region {
            Some((a, b)) if a < end => (a, b.min(end), true),
            _ => {
                let from = if self.st.cursor >= end { Time::ZERO } else { snap_to_frame(self.st.cursor, rate) };
                (from, (from + Time::from_seconds(RAM_SPAN)).min(end), false)
            }
        };
        let memory = Memory::now();
        let budget = Budget::of(self.updater.prefs().ram_mb, self.preview.ram_status().map_or(0, |s| s.bytes), memory);
        if let Some(m) = memory.filter(|_| budget.now < LEAST_RAM) {
            self.st.status = tr!("RAM preview: not enough free memory ({free} GB, and {spare} GB must stay free)", free = gigabytes(m.free), spare = gigabytes(m.spare));
            return;
        }
        if self.playback.is_playing() {
            self.playback.stop();
        }
        self.preview_until = None;
        let first = rate.frame_at(from);
        let last = (rate.frame_at(to) - i64::from(rate.time_of_frame(rate.frame_at(to)) >= to)).max(first);
        self.preview.build_ram(first, last, super::preview_step(rate, 1.0), budget);
        self.ram_play = Some(RamPlay { from, to, region });
        self.st.set_cursor(from);
        if region {
            self.st.use_region();
        }
        self.ram_preview_status();
    }

    /// Ctrl+Shift+B: frees the memory of the RAM preview.
    fn clear_ram_preview(&mut self) {
        self.ram_play = None;
        self.st.status = match self.preview.ram_status() {
            Some(s) => tr!("RAM preview removed: {mb} MB freed", mb = s.bytes >> 20),
            None => tr!("No RAM preview ({key} makes one)", key = keys::said(Cmd::RamPreview)),
        };
        self.preview.clear_ram();
    }

    /// State of the RAM preview computation in the status bar.
    fn ram_preview_status(&mut self) {
        if let Some(s) = self.preview.ram_status() {
            self.st.status = trn!("RAM preview: {ready} / {total} frame in memory ({mb} MB)… {key}: stop and play", "RAM preview: {ready} / {total} frames in memory ({mb} MB)… {key}: stop and play", s.total, ready = s.ready, total = s.total, mb = s.bytes >> 20, key = keys::said(Cmd::RamPreview));
        }
    }

    /// Every frame: follows the RAM preview computation, and plays it as soon as it is ready.
    pub(super) fn ram_preview_poll(&mut self) {
        if let Some(bytes) = self.preview.take_given() {
            let mb = bytes >> 20;
            self.st.status = if self.preview.ram_status().is_some() {
                tr!("The other programs need memory: the RAM preview gave {mb} MB back", mb = mb)
            } else {
                tr!("The other programs need memory: the RAM preview is removed ({mb} MB)", mb = mb)
            };
        }
        let Some(play) = self.ram_play else { return };
        let Some(s) = self.preview.ram_status() else {
            // No memory is left for a single frame, or the project's frame rate has changed.
            self.ram_play = None;
            if Memory::now().is_some_and(|m| m.room() == 0) {
                self.st.status = tr!("RAM preview: no frames ready (not enough memory?)").into();
            }
            return;
        };
        if s.building {
            self.ram_preview_status();
            return;
        }
        self.ram_play = None;
        if s.ready == 0 {
            self.preview.clear_ram();
            self.st.status = tr!("RAM preview: no frames ready (not enough memory?)").into();
            return;
        }
        let rate = self.st.doc.project.settings.frame_rate;
        // Whole span in memory: the region plays in a loop; otherwise, up to what is ready.
        let complete = s.cut.is_none();
        let until = if complete { play.to } else { rate.time_of_frame(s.last + 1).min(play.to) };
        self.start_play(play.from, 1.0);
        if play.region && complete {
            self.loop_playback = true;
        } else {
            self.preview_until = Some(until);
        }
        self.st.status = trn!(
            "RAM preview ready: {n} frame, {mb} MB{note} · {playback}",
            "RAM preview ready: {n} frames, {mb} MB{note} · {playback}",
            s.ready,
            mb = s.bytes >> 20,
            note = match s.cut {
                None => "",
                Some(Cut::Stopped) => tr!(" (stopped before the end)"),
                Some(Cut::Most) => tr!(" (memory full: shortened)"),
                Some(Cut::Free) => tr!(" (shortened: little free memory)"),
            },
            playback = if play.region && complete { tr!("looped region playback") } else { tr!("playback") }
        );
    }

    /// End of the cursor preview (numpad 0): stop and return to the start.
    pub(super) fn cursor_preview(&mut self) {
        let Some(end) = self.preview_until else { return };
        if !self.playback.is_playing() {
            self.preview_until = None;
        } else if self.playback.position() >= end {
            self.preview_until = None;
            self.toggle_play();
        }
    }
}

impl State {
    /// Keyboard trimming: the chosen edge moves forward (or back) by `dt` seconds, by at least one
    /// frame; that of a sound alone, by exactly that. The cursor follows it, to see the edge's frame.
    pub fn nudge_edge(&mut self, dt: f64) {
        let Some((id, left)) = self.trim_edge else { return };
        let p = &self.doc.project;
        let Some((s, e, _)) = edit::span(p, id) else {
            self.trim_edge = None;
            return;
        };
        let (edge, ripple) = (if left { s } else { e }, self.ripple);
        let pace = Pace::edge(p, &[id], edge, ripple, e);
        let t = pace.land(&p.settings, edge, edge + pace.step(&p.settings, Time::from_seconds(dt)), true).max(Time::ZERO);
        let (min, seen) = (pace.least(&p.settings), picture_among(p, &[id]).is_some());
        self.trim(n_("Keyboard trim"), |p| {
            if left {
                edit::trim_start_ripple(p, id, t, min, ripple);
            } else {
                edit::trim_end_ripple(p, id, t, min, false, ripple);
            }
        });
        if let Some((s, e, _)) = edit::span(&self.doc.project, id) {
            self.set_cursor(if left { s } else if seen { (e - min).max(s) } else { e });
        }
    }
}

/// The shortest these clips get, cut at the cursor.
fn shortest(p: &Project, ids: &[Id]) -> Time {
    Pace::edge(p, ids, Time::ZERO, Ripple::Off, Time::ZERO).least(&p.settings)
}

/// Edges of the events of `id`'s track, in time order: (time, event, start?).
fn track_edges(p: &Project, id: Id) -> Vec<(Time, Id, bool)> {
    let Some(l) = edit::locate(p, id) else { return Vec::new() };
    let spans: Vec<(Id, Time, Time)> = match l.kind {
        Kind::Video => p.video_tracks[l.track].events.iter().map(|e| (e.id, e.start, e.end())).collect(),
        Kind::Audio => p.audio_tracks[l.track].events.iter().map(|e| (e.id, e.start, e.end())).collect(),
    };
    let mut edges: Vec<(Time, Id, bool)> = spans.iter().flat_map(|&(id, s, e)| [(s, id, true), (e, id, false)]).collect();
    // At the same time, an event's end comes before the next one's start.
    edges.sort_by_key(|&(t, _, start)| (t, start));
    edges
}

/// Edit points: edges of events and fades.
fn edit_points(p: &Project) -> Vec<Time> {
    let mut v = Vec::new();
    for e in p.video_tracks.iter().flat_map(|t| &t.events) {
        v.extend([e.start, e.end(), e.start + e.fade_in.length, e.end() - e.fade_out.length]);
    }
    for e in p.audio_tracks.iter().flat_map(|t| &t.events) {
        v.extend([e.start, e.end(), e.start + e.fade_in.length, e.end() - e.fade_out.length]);
    }
    v
}

pub fn event_name(p: &Project, id: Id) -> String {
    let media = edit::video_event(p, id).map(|e| e.media).or_else(|| edit::audio_event(p, id).map(|e| e.media));
    media.and_then(|m| p.media_item(m)).map_or("?".to_owned(), |m| m.name.clone())
}

/// Next version of a project: `film.rveg` → `film_01.rveg`, `film_01.rveg` → `film_02.rveg`
/// (without overwriting an existing file).
pub(super) fn next_version(path: &Path) -> PathBuf {
    let stem = path.file_stem().map_or("projet".into(), |s| s.to_string_lossy().into_owned());
    let ext = path.extension().map_or(document::EXTENSION.into(), |e| e.to_string_lossy().into_owned());
    let (base, n) = match stem.rsplit_once('_') {
        Some((b, n)) if !b.is_empty() && (1..=3).contains(&n.len()) && n.chars().all(|c| c.is_ascii_digit()) => (b.to_owned(), n.parse::<u32>().unwrap_or(0) + 1),
        _ => (stem.clone(), 1),
    };
    (n..)
        .map(|k| path.with_file_name(format!("{base}_{k:02}.{ext}")))
        .find(|p| !p.exists())
        .expect("a free version number")
}

/// Time typed in "Go to": `HH:MM:SS:FF` (like the display), or hours, minutes and seconds
/// (`1:30`, `90`, `12,5`).
pub(crate) fn parse_time(text: &str, rate: FrameRate) -> Option<Time> {
    let t = text.trim().replace(',', ".");
    if t.is_empty() {
        return None;
    }
    let parts: Vec<&str> = t.split(':').map(str::trim).collect();
    if parts.len() > 4 {
        return None;
    }
    if parts.len() == 4 {
        let nominal = rate.fps().round().max(1.0) as i64;
        let mut secs: i64 = 0;
        for p in &parts[..3] {
            let v: i64 = p.parse().ok()?;
            if v < 0 {
                return None;
            }
            secs = secs * 60 + v;
        }
        let ff: i64 = parts[3].parse().ok()?;
        if ff < 0 || ff >= nominal {
            return None;
        }
        return Some(rate.time_of_frame(secs * nominal + ff));
    }
    let mut secs = 0.0;
    for p in &parts {
        let v: f64 = p.parse().ok()?;
        if !v.is_finite() || v < 0.0 {
            return None;
        }
        secs = secs * 60.0 + v;
    }
    Some(snap_to_frame(Time::from_seconds(secs), rate))
}

/// The effects of an imported subtitle: those of the "Subtitle" preset.
fn subtitle_style() -> Vec<rveg_core::PluginRef> {
    rveg_video::fx::FX_PRESETS.iter().find(|p| p.id == "fxpreset.subtitle").map(|p| p.plugins()).unwrap_or_default()
}

/// The `style` of a subtitle with its title showing `text`.
fn subtitle_chain(style: &[rveg_core::PluginRef], text: &str) -> Vec<rveg_core::PluginRef> {
    let mut chain = style.to_vec();
    if let Some(f) = chain.iter_mut().find(|f| f.plugin == subtitles::TITLE) {
        f.params.insert("text".to_owned(), rveg_core::ParamValue::Text(text.to_owned()));
    }
    chain
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The copy lands on the track aimed at; its sound finds room.
    #[test]
    fn what_is_copied_goes_to_the_track_clicked() {
        let s = Time::from_seconds;
        let mut p = Project::new(Default::default());
        for _ in 0..3 {
            p.add_video_track("V");
            p.add_audio_track("A");
        }
        let ids = [0; 4].map(|_| p.new_id());
        let media = p.new_id();
        let sound = |id, from: f64| AudioEvent::new(id, media, s(from), s(2.0));
        let clip = EventClip { video: vec![(1, VideoEvent::new(ids[0], media, s(4.0), s(2.0)))], audio: vec![(0, sound(ids[1], 4.0))], origin: s(4.0) };
        // No track clicked since the copy: the same ones.
        assert_eq!(clip.shifts(&p, s(10.0), None, false), (0, 0));
        assert_eq!(clip.shifts(&p, s(10.0), Some((Kind::Video, 0)), false), (-1, 0));
        assert_eq!(clip.shifts(&p, s(10.0), Some((Kind::Audio, 2)), false), (0, 2));
        // Another sound on its track there: the first one below that has room, past the last if need be.
        p.audio_tracks[0].add(sound(ids[2], 11.0));
        assert_eq!(clip.shifts(&p, s(10.0), Some((Kind::Video, 2)), false), (1, 1));
        p.audio_tracks[1].add(sound(ids[3], 9.0));
        p.audio_tracks[2].add(sound(ids[3], 9.0));
        assert_eq!(clip.shifts(&p, s(10.0), Some((Kind::Video, 2)), false), (1, 3));
        assert_eq!(clip.shifts(&p, s(10.0), Some((Kind::Video, 2)), true), (1, 0), "what follows makes room");
        // Several tracks: the highest one lands on the track clicked.
        let two = EventClip { audio: vec![(2, sound(ids[1], 4.0)), (1, sound(ids[2], 4.0))], video: Vec::new(), origin: s(4.0) };
        assert_eq!(two.shifts(&p, s(20.0), Some((Kind::Audio, 0)), false), (0, -1));
    }

    /// Imported subtitles are titles in the subtitle style, on frames, and export as they came.
    #[test]
    fn subtitles_come_in_as_styled_titles_and_go_out_as_they_came() {
        let srt = "1\r\n00:00:01,000 --> 00:00:02,480\r\nHello <i>there</i>\r\n\r\n2\r\n00:00:03,000 --> 00:00:04,000\r\nTwo\r\nlines\r\n";
        let cues = subtitles::parse(&subtitles::decode(srt.as_bytes()));
        assert_eq!(cues.len(), 2);
        let mut p = Project::new(Default::default());
        p.add_video_track("Video");
        let style = subtitle_style();
        assert!(style.iter().any(|f| f.plugin == subtitles::TITLE), "the subtitle preset has a title");
        let index = subtitles::place(&mut p, &cues, FrameRate::FPS_25, "Title", "Subtitles", |_, t| subtitle_chain(&style, t));
        assert_eq!(index, 0);
        assert_eq!(p.video_tracks.len(), 2);
        let track = &p.video_tracks[0];
        assert_eq!(track.name, "Subtitles");
        assert_eq!(track.events.len(), 2);
        let e = &track.events[1];
        assert!(subtitles::is_title_clip(&p, e));
        assert_eq!(e.fx.len(), style.len());
        assert_eq!(e.fx.iter().find(|f| f.plugin == subtitles::TITLE).and_then(|f| f.params.get("text")), Some(&rveg_core::ParamValue::Text("Two\nlines".into())));
        let back = subtitles::to_srt(&subtitles::cues_of(&p, &[0]));
        assert_eq!(back, "1\r\n00:00:01,000 --> 00:00:02,480\r\nHello there\r\n\r\n2\r\n00:00:03,000 --> 00:00:04,000\r\nTwo\r\nlines\r\n\r\n");
    }

    #[test]
    fn go_to_reads_timecode_and_seconds() {
        let rate = FrameRate::FPS_25;
        assert_eq!(parse_time("00:01:30:12", rate), Some(rate.time_of_frame(90 * 25 + 12)));
        assert_eq!(parse_time("1:30", rate), Some(Time::from_seconds(90.0)));
        assert_eq!(parse_time(" 12,4 ", rate), Some(rate.time_of_frame(310)));
        // Between two frames: the nearest.
        assert_eq!(parse_time("12.5", rate), Some(rate.time_of_frame(313)));
        assert_eq!(parse_time("00:00:01:25", rate), None);
        assert_eq!(parse_time("abc", rate), None);
        assert_eq!(parse_time("", rate), None);
        // The display reads back as is, even at 29.97.
        let ntsc = FrameRate::FPS_29_97;
        let t = ntsc.time_of_frame(12_345);
        assert_eq!(parse_time(&ntsc.timecode(t), ntsc), Some(t));
    }

    /// New clips show sharp frames when slowed down or at another frame rate (no double images).
    #[test]
    fn new_clips_do_not_blend_frames() {
        let mut p = Project::new(Default::default());
        let m = p.add_media("m", rveg_engine::MediaSource::File { path: "m.mp4".into() });
        assert_eq!(VideoEvent::new(p.new_id(), m, Time::ZERO, Time::from_seconds(1.0)).resample, rveg_engine::Resample::Nearest);
    }

    /// Double-clicking a clip makes it the render region, like a selection: it goes away once the
    /// clip is let go or the cursor is placed outside it, unless it was changed by hand.
    #[test]
    fn a_clip_region_goes_away_when_the_clip_is_let_go() {
        let mut st = crate::app::State::new(rveg_engine::Document::new(rveg_engine::demo::build()));
        let id = st.doc.project.video_tracks[1].events[0].id;
        let (a, b, _) = edit::span(&st.doc.project, id).unwrap();
        let double_click = |st: &mut crate::app::State| {
            st.selection = vec![id];
            st.region = Some((a, b));
            st.use_region();
            st.region_of_clip = Some(id);
        };
        double_click(&mut st);
        assert_eq!(st.cursor, a);
        // Inside the clip, still selected: it stays.
        st.set_cursor(a + (b - a).scale(0.9));
        st.settle_clip_region();
        assert_eq!(st.region, Some((a, b)));
        // Clicked elsewhere: the clip let go, the region too.
        st.selection.clear();
        st.settle_clip_region();
        assert_eq!(st.region, None);
        // The cursor placed after it.
        double_click(&mut st);
        st.set_cursor(b + Time::from_seconds(1.0));
        assert_eq!(st.region, None);
        // Changed by hand: an ordinary region, which stays.
        double_click(&mut st);
        st.region = Some((a, b + Time::from_seconds(1.0)));
        st.settle_clip_region();
        st.selection.clear();
        st.settle_clip_region();
        assert!(st.region.is_some());
    }

    /// From the keyboard: a sound alone by what is asked for, a picture by whole frames.
    #[test]
    fn a_sound_is_trimmed_and_cut_where_it_is_asked() {
        let mut st = crate::app::State::new(rveg_engine::Document::new(rveg_engine::demo::build()));
        let (sound, picture) = (st.doc.project.audio_tracks[1].events[0].id, st.doc.project.video_tracks[1].events[0].id);
        let end = |st: &State, id: Id| edit::span(&st.doc.project, id).unwrap().1;
        let was = (end(&st, sound), end(&st, picture));
        let frame = st.doc.project.settings.frame_rate.frame_duration();
        for (id, was, step) in [(sound, was.0, Time::from_millis(2)), (picture, was.1, frame)] {
            st.trim_edge = Some((id, false));
            st.nudge_edge(-0.002);
            assert_eq!(was - end(&st, id), step);
            st.nudge_edge(-frame.seconds());
            assert_eq!(was - end(&st, id), step + frame, "a frame, wherever it was");
        }
        // The cursor between two frames, as on the edge of a sound.
        let at = Time::from_millis(517);
        st.selection = vec![sound];
        st.set_cursor(at);
        st.split_at_cursor(false);
        assert_eq!(end(&st, sound), at);
        // With pictures, everything is cut on the frame.
        st.doc.undo();
        st.selection.clear();
        st.set_cursor(at);
        st.split_all_tracks();
        assert_eq!((end(&st, sound), end(&st, picture)), (snap_to_frame(at, FrameRate::FPS_30), snap_to_frame(at, FrameRate::FPS_30)));
    }

    /// Clips copied keep their gaps, and their first picture lands on a frame.
    #[test]
    fn pasted_pictures_land_on_frames() {
        let mut p = rveg_engine::demo::build();
        let rate = p.settings.frame_rate;
        // A sound just before its picture, by a third of a frame.
        p.audio_tracks[1].events[0].start = Time::from_millis(989);
        let copied = |video: &[VideoEvent]| EventClip { video: video.iter().map(|e| (1, e.clone())).collect(), audio: vec![(1, p.audio_tracks[1].events[0].clone())], origin: Time::from_millis(989) };
        let mut picture = p.video_tracks[1].events[0].clone();
        (picture.start, picture.length) = (Time::from_seconds(1.0), Time::from_seconds(1.0));
        let both = copied(std::slice::from_ref(&picture));
        for t in [0.0, 0.001, 1.017, 2.0, 7.49] {
            let t = Time::from_seconds(t);
            let first = both.landing(rate, t) + Time::from_millis(11);
            assert_eq!(snap_to_frame(first, rate), first, "at {t}");
            assert!((both.landing(rate, t) - t).0.abs() <= rate.frame_duration().0 && both.landing(rate, t) >= Time::ZERO, "at {t}");
        }
        // Once more after itself: never over it, and the pictures on frames.
        let after = both.after(rate);
        assert!(after >= both.end() && after - both.end() <= rate.frame_duration());
        assert_eq!(snap_to_frame(after + Time::from_millis(11), rate), after + Time::from_millis(11));
        let alone = copied(&[]);
        assert_eq!((alone.landing(rate, Time::from_millis(517)), alone.after(rate)), (Time::from_millis(517), alone.end()));
    }

    #[test]
    fn versions_count_up_without_overwriting() {
        let dir = std::env::temp_dir().join(format!("rustyveg-versions-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let film = dir.join("film.rveg");
        assert_eq!(next_version(&film), dir.join("film_01.rveg"));
        assert_eq!(next_version(&dir.join("film_01.rveg")), dir.join("film_02.rveg"));
        std::fs::write(dir.join("film_02.rveg"), "").unwrap();
        assert_eq!(next_version(&dir.join("film_01.rveg")), dir.join("film_03.rveg"));
        assert_eq!(next_version(&dir.join("plan_2024_final.rveg")), dir.join("plan_2024_final_01.rveg"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn edges_of_a_track_are_in_time_order() {
        let mut p = Project::new(Default::default());
        p.add_video_track("V");
        let m = p.add_media("m", rveg_engine::MediaSource::File { path: "m.mp4".into() });
        let (a, b) = (p.new_id(), p.new_id());
        p.video_tracks[0].add(VideoEvent::new(a, m, Time::from_seconds(0.0), Time::from_seconds(2.0)));
        p.video_tracks[0].add(VideoEvent::new(b, m, Time::from_seconds(2.0), Time::from_seconds(3.0)));
        let edges: Vec<(Id, bool)> = track_edges(&p, b).into_iter().map(|e| (e.1, e.2)).collect();
        assert_eq!(edges, vec![(a, true), (a, false), (b, true), (b, false)]);
    }
}
