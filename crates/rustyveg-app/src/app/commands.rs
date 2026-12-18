//! Ce que font les raccourcis clavier (la table des touches est dans `keys`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use eframe::egui::{self, Key};
use rveg_core::{FrameRate, Time};
use rveg_engine::edit::{self, Kind, Ripple};
use rveg_engine::{AudioEvent, Id, Project, VideoEvent, document};

use super::{AUDIO_EXT, App, IMAGE_EXT, Pending, State, VIDEO_EXT, pick_media, set_group};
use crate::dock::Tab;
use crate::gallery::GalleryRequest;
use crate::keys::{self, BINDINGS, Cmd, Section};
use crate::timeline::{self, snap_to_frame};

/// Texte mis dans le presse-papiers du système quand on copie des événements : un Ctrl+V ne
/// colle des événements que s'il le retrouve (sinon, c'est qu'on a copié autre chose ailleurs).
const CLIP_TEXT: &str = "Rustyveg : événements copiés";

/// Durée lue par l'aperçu du curseur (pavé 0).
const CURSOR_PREVIEW: f64 = 1.0;

/// Aperçu en RAM sans région : le passage qui suit le curseur (s).
const RAM_SPAN: f64 = 10.0;

/// Aperçu en RAM (Maj+B) en calcul : ce qu'on lira une fois prêt.
#[derive(Clone, Copy, Debug)]
pub(super) struct RamPlay {
    from: Time,
    to: Time,
    /// La région de rendu : elle se lit en boucle.
    region: bool,
}

/// Événements copiés (Ctrl+C) : leur piste, et leurs instants comptés depuis le premier.
pub(super) struct EventClip {
    video: Vec<(usize, VideoEvent)>,
    audio: Vec<(usize, AudioEvent)>,
    origin: Time,
}

/// Alt+D attend une seconde touche pendant ce temps (s).
const CHORD_DELAY: f64 = 3.0;

impl App {
    /// Raccourcis de l'image : ceux de la table `keys::BINDINGS`, Couper / Copier / Coller, et
    /// la navette J / K / L.
    pub(super) fn shortcuts(&mut self, ctx: &egui::Context) {
        self.layout_chord(ctx);
        let typing = ctx.egui_wants_keyboard_input();
        // Ctrl+X / C / V (et Maj+Suppr, Ctrl+Inser, Maj+Inser) arrivent comme événements à part.
        if !typing {
            let clipboard: Vec<egui::Event> = ctx.input(|i| i.events.iter().filter(|e| matches!(e, egui::Event::Cut | egui::Event::Copy | egui::Event::Paste(_))).cloned().collect());
            for e in clipboard {
                match e {
                    egui::Event::Cut => self.run_cmd(Cmd::Cut, ctx),
                    egui::Event::Copy => self.run_cmd(Cmd::Copy, ctx),
                    egui::Event::Paste(text) if text == CLIP_TEXT => self.run_cmd(Cmd::Paste, ctx),
                    _ => {}
                }
            }
        }
        for &(chord, cmd) in BINDINGS {
            if typing && !cmd.global() {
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

    /// J / K / L, comme Vegas : L = avant, J = arrière, chaque nouvel appui double la vitesse ;
    /// K = pause sur place ; K maintenu avec J ou L = ralenti (×¼) tant qu'on les tient.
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

    /// Alt+D, puis D ou V : disposition par défaut ; A : mixage ; C : étalonnage.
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
        let screen = ctx.viewport_rect();
        match key {
            Key::D | Key::V => {
                self.dock.reset();
                self.st.status = "Disposition des fenêtres par défaut".into();
            }
            Key::A => {
                self.dock.show_tab(Tab::Mixer, screen);
                self.dock.show_tab(Tab::AudioFx, screen);
                self.st.status = "Disposition de mixage : mixeur et effets audio".into();
            }
            Key::C => {
                self.dock.show_tab(Tab::Color, screen);
                self.dock.show_tab(Tab::Scopes, screen);
                self.st.status = "Disposition d'étalonnage : couleur et oscilloscopes".into();
            }
            Key::Num1 | Key::Num2 | Key::Num3 | Key::Num4 => {
                let preset = crate::dock::Preset::ALL[match key {
                    Key::Num1 => 0,
                    Key::Num2 => 1,
                    Key::Num3 => 2,
                    _ => 3,
                }];
                self.dock.apply(preset);
                self.st.status = format!("Disposition « {} » (menu Fenêtres → Dispositions pour revenir à celle d'avant)", preset.title());
            }
            _ => self.st.status.clear(),
        }
        ctx.request_repaint();
    }

    pub(super) fn run_cmd(&mut self, cmd: Cmd, ctx: &egui::Context) {
        let rate = self.st.doc.project.settings.frame_rate;
        let frame = rate.frame_duration();
        let cursor = self.st.cursor;
        match cmd {
            // ---- Fichier --------------------------------------------------------------------
            Cmd::NewProject => self.request(Pending::New { properties: true }, ctx),
            Cmd::NewProjectQuick | Cmd::CloseProject => self.request(Pending::New { properties: false }, ctx),
            Cmd::Open => self.open_any(ctx),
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
            Cmd::Export => self.export.open(&self.st),
            Cmd::Help => self.help ^= true,

            // ---- Fenêtres -------------------------------------------------------------------
            Cmd::ShowMixer => self.st.tab_requests.push((Tab::Mixer, true)),
            Cmd::ShowMedia => self.st.tab_requests.push((Tab::Media, true)),
            Cmd::ShowTransitions => self.st.tab_requests.push((Tab::Transitions, true)),
            Cmd::ShowVideoFx => self.st.tab_requests.push((Tab::Effects, true)),
            Cmd::ShowAudioFx => self.st.tab_requests.push((Tab::AudioFx, true)),
            Cmd::ShowScopes => self.st.tab_requests.push((Tab::Scopes, true)),
            Cmd::ShowProperties => self.st.tab_requests.push((Tab::Properties, true)),
            Cmd::ShowColor => self.st.tab_requests.push((Tab::Color, true)),
            Cmd::GalleryCapture => {
                self.st.gallery_requests.push(GalleryRequest::Capture);
                self.st.show_tab(Tab::Gallery);
            }
            Cmd::LayoutChord => {
                self.layout_chord = Some(ctx.input(|i| i.time));
                self.st.status = "Alt+D, puis : D ou V = disposition par défaut · 1 à 4 = dispositions toutes prêtes · A = mixage · C = étalonnage".into();
            }

            // ---- Affichage ------------------------------------------------------------------
            Cmd::ToggleEventButtons => {
                self.timeline.show_buttons ^= true;
                self.st.status = format!("Boutons des événements {}", if self.timeline.show_buttons { "affichés" } else { "masqués" });
            }
            Cmd::ToggleWaveforms => {
                self.timeline.show_waves ^= true;
                self.st.status = format!("Formes d'onde {}", if self.timeline.show_waves { "affichées" } else { "masquées" });
            }
            Cmd::ToggleEnvelopes => {
                self.timeline.show_envs ^= true;
                self.st.status = format!("Enveloppes {}", if self.timeline.show_envs { "affichées" } else { "masquées (elles agissent toujours)" });
            }
            Cmd::ZoomIn => self.timeline.zoom(1.5, Some(cursor.seconds())),
            Cmd::ZoomOut => self.timeline.zoom(1.0 / 1.5, Some(cursor.seconds())),
            Cmd::ZoomInLarge => match self.st.region {
                Some((a, b)) => self.timeline.zoom_to(a.seconds(), b.seconds()),
                None => self.timeline.zoom(4.0, Some(cursor.seconds())),
            },
            Cmd::ZoomOutLarge => self.timeline.zoom(0.25, Some(cursor.seconds())),
            Cmd::ZoomFrames => {
                // Une vignette (~100 px) par image.
                let target = 100.0 * rate.fps() as f32;
                self.timeline.zoom(target / self.timeline.px_per_sec, Some(cursor.seconds()));
            }
            Cmd::ZoomAll => self.fit = true,
            Cmd::CenterCursor => self.timeline.center_on(cursor.seconds()),
            Cmd::TallerTracks => self.timeline.scale_heights(&self.st.doc.project, 1.25),
            Cmd::ShorterTracks => self.timeline.scale_heights(&self.st.doc.project, 0.8),
            Cmd::MinimizeTracks => {
                let min = self.timeline.toggle_minimized(&self.st.doc.project);
                self.st.status = if min { "Pistes réduites (² pour les rétablir)".into() } else { "Hauteur des pistes rétablie".into() };
            }
            Cmd::DefaultTrackHeights => self.timeline.default_heights(),
            Cmd::WaveformsTaller | Cmd::WaveformsShorter => {
                let z = if cmd == Cmd::WaveformsTaller { self.timeline.wave_zoom * 1.5 } else { self.timeline.wave_zoom / 1.5 };
                self.timeline.wave_zoom = z.clamp(1.0, 16.0);
                self.st.status = format!("Formes d'onde agrandies ×{:.1}", self.timeline.wave_zoom);
            }
            Cmd::PrevTrack => self.focus_track(-1),
            Cmd::NextTrack => self.focus_track(1),
            Cmd::RebuildPeaks => {
                self.timeline.clear_peaks();
                self.st.status = "Formes d'onde recalculées".into();
            }

            // ---- Curseur et région ----------------------------------------------------------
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
            Cmd::JogLeft | Cmd::JogRight => {
                let dir = if cmd == Cmd::JogRight { 1 } else { -1 };
                if self.st.trim_edge.is_some() {
                    self.st.nudge_edge(frame.seconds() * dir as f64);
                } else {
                    self.step_frames(dir);
                }
            }
            // Piste choisie (clic sur son en-tête) : son volume ; sinon, les repères.
            Cmd::MarkerLeft | Cmd::MarkerRight => {
                let dir = if cmd == Cmd::MarkerRight { 1.0 } else { -1.0 };
                if self.st.selected_track.is_some() {
                    timeline::nudge_track(&mut self.st, false, dir);
                } else {
                    let points: Vec<Time> = self.st.doc.project.markers.iter().map(|m| m.time).collect();
                    self.jump(&points, dir > 0.0, "repère");
                }
            }
            Cmd::BalanceLeft => timeline::nudge_track(&mut self.st, true, -1.0),
            Cmd::BalanceRight => timeline::nudge_track(&mut self.st, true, 1.0),
            Cmd::EditPointLeft | Cmd::EditPointRight => {
                let points = edit_points(&self.st.doc.project);
                self.jump(&points, cmd == Cmd::EditPointRight, "point de montage");
            }
            Cmd::CursorToPlayback => {
                if self.playback.is_playing() {
                    let t = snap_to_frame(self.playback.position(), rate);
                    self.playback.started_at = t;
                    self.st.status = format!("Curseur d'édition posé à {} : l'arrêt y reviendra", rate.timecode(t));
                }
            }
            Cmd::GoToMarker(n) => self.go_to_marker(n),
            Cmd::RegionIn => {
                let c = snap_to_frame(cursor, rate);
                let end = match self.st.region {
                    Some((_, b)) if b > c => b,
                    _ => self.st.doc.project.duration().max(c + frame),
                };
                self.st.region = Some((c, end));
                self.st.status = format!("Région : début à {}", rate.timecode(c));
            }
            Cmd::RegionOut => {
                let c = snap_to_frame(cursor, rate);
                let start = match self.st.region {
                    Some((a, _)) if a < c => a,
                    _ => Time::ZERO,
                };
                if c > start {
                    self.st.region = Some((start, c));
                    self.st.status = format!("Région : fin à {}", rate.timecode(c));
                }
            }
            Cmd::RegionSelect => {
                if self.st.region.is_some() {
                    self.st.use_region();
                } else {
                    self.st.status = "Pas de région : tracez-en une (glisser dans la bande du haut, ou I et O)".into();
                }
            }

            // ---- Édition --------------------------------------------------------------------
            Cmd::Cut => {
                if self.copy_selection(ctx) {
                    let p = &self.st.doc.project;
                    let mut all: Vec<Id> = self.st.selection.iter().flat_map(|id| edit::with_group(p, *id)).collect();
                    all.dedup();
                    self.st.selection = all;
                    let n = self.st.selection.len();
                    self.st.delete_selection();
                    self.st.status = format!("{n} événement(s) coupé(s) : Ctrl+V pour les coller au curseur");
                }
            }
            Cmd::Copy => {
                self.copy_selection(ctx);
            }
            Cmd::Paste => self.paste(false),
            Cmd::PasteInsert => self.paste(true),
            Cmd::Undo => self.undo(),
            Cmd::Redo => self.redo(),
            Cmd::Delete => self.st.delete_selection(),
            Cmd::SelectAll => {
                let p = &self.st.doc.project;
                self.st.selection = p.video_tracks.iter().flat_map(|t| t.events.iter().map(|e| e.id)).chain(p.audio_tracks.iter().flat_map(|t| t.events.iter().map(|e| e.id))).collect();
            }
            Cmd::SelectNone => {
                self.st.selection.clear();
                self.st.trim_edge = None;
            }
            Cmd::Split => self.st.split_selection(),
            Cmd::TrimToRegion => self.trim_to_region(),
            Cmd::CursorPrevSelectedEdge | Cmd::CursorNextSelectedEdge => {
                let p = &self.st.doc.project;
                let points: Vec<Time> = self.st.selection.iter().filter_map(|id| edit::span(p, *id)).flat_map(|(s, e, _)| [s, e]).collect();
                self.jump(&points, cmd == Cmd::CursorNextSelectedEdge, "bord d'événement sélectionné");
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
                self.st.doc.edit("Sortir du groupe", |p| {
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
            Cmd::Marker => self.add_marker(),

            // ---- Événements au pavé numérique, rognage au clavier ---------------------------
            Cmd::EdgeStart => self.select_edge(false),
            Cmd::EdgeEnd => self.select_edge(true),
            Cmd::EdgeExit => {
                if self.st.trim_edge.take().is_some() {
                    self.st.status = "Rognage au clavier terminé".into();
                }
            }
            Cmd::NudgeFrameLeft | Cmd::NudgeFrameRight | Cmd::NudgePixelLeft | Cmd::NudgePixelRight => {
                let dir = if matches!(cmd, Cmd::NudgeFrameRight | Cmd::NudgePixelRight) { 1.0 } else { -1.0 };
                // Un pixel vaut au moins une image : tout reste calé sur les images.
                let frames = if matches!(cmd, Cmd::NudgePixelLeft | Cmd::NudgePixelRight) { (self.timeline.pixel() / frame.seconds()).round().max(1.0) } else { 1.0 };
                if self.st.trim_edge.is_some() {
                    self.st.nudge_edge(frame.seconds() * frames * dir);
                } else {
                    self.move_selection(frame.scale(frames * dir));
                }
            }
            Cmd::StretchFrameLeft | Cmd::StretchFrameRight => self.stretch_selection(if cmd == Cmd::StretchFrameRight { 1 } else { -1 }),
            Cmd::EventsTrackUp => self.move_to_next_track(-1),
            Cmd::EventsTrackDown => self.move_to_next_track(1),

            // ---- Pistes ---------------------------------------------------------------------
            Cmd::InsertAudioTrack | Cmd::InsertVideoTrack => {
                let kind = if cmd == Cmd::InsertVideoTrack { Kind::Video } else { Kind::Audio };
                let mut index = 0;
                self.st.doc.edit("Ajouter une piste", |p| match kind {
                    Kind::Video => {
                        index = p.video_tracks.len();
                        p.add_video_track(&format!("Vidéo {}", index + 1));
                    }
                    Kind::Audio => {
                        index = p.audio_tracks.len();
                        p.add_audio_track(&format!("Audio {}", index + 1));
                    }
                });
                self.st.selected_track = Some((kind, index));
                self.timeline.reveal_track(&self.st.doc.project, kind, index);
            }
            Cmd::Mute => self.toggle_track_flag(false, false),
            Cmd::MuteOnly => self.toggle_track_flag(false, true),
            Cmd::Solo => self.toggle_track_flag(true, false),
            Cmd::SoloOnly => self.toggle_track_flag(true, true),
            Cmd::Snapping => {
                self.st.snapping ^= true;
                self.st.status = format!("Magnétisme {}", if self.st.snapping { "activé" } else { "désactivé" });
            }
            Cmd::Ripple => self.st.toggle_ripple(),
            Cmd::VolumeEnvelope | Cmd::BalanceEnvelope => {
                self.timeline.show_envs = true;
                timeline::toggle_envelope(&mut self.st, cmd == Cmd::BalanceEnvelope);
            }
            Cmd::RemoveVolumeEnvelope => timeline::remove_envelope(&mut self.st, false),
            Cmd::RemoveBalanceEnvelope => timeline::remove_envelope(&mut self.st, true),

            // ---- Lecture --------------------------------------------------------------------
            Cmd::PlayStop | Cmd::PlayAnywhere => self.toggle_play(),
            Cmd::PlayFromStart => {
                let from = match self.st.region {
                    Some((a, _)) if self.loop_playback => a,
                    _ => Time::ZERO,
                };
                self.playback.stop();
                self.start_play(from, 1.0);
            }
            Cmd::PlayPause => {
                if self.playback.is_playing() {
                    self.pause_here();
                } else {
                    self.start_play(cursor, 1.0);
                }
            }
            Cmd::Stop => self.escape(),
            Cmd::Loop => {
                self.loop_playback ^= true;
                self.st.status = format!("Lecture en boucle {}", if self.loop_playback { "activée" } else { "désactivée" });
            }
            Cmd::PreviewCursor => {
                if self.playback.is_playing() {
                    self.toggle_play();
                }
                self.start_play(cursor, 1.0);
                self.preview_until = Some(cursor + Time::from_seconds(CURSOR_PREVIEW));
            }
            Cmd::RamPreview => self.ram_preview(),
        }
        // Le curseur déplacé reste visible.
        if self.st.cursor != cursor && !self.playback.is_playing() {
            self.timeline.follow(self.st.cursor, self.st.cursor < cursor);
        }
    }

    /// Échap : arrête la lecture ; sinon quitte le rognage au clavier, la pipette, l'aide, ou
    /// vide la sélection.
    fn escape(&mut self) {
        if self.playback.is_playing() {
            self.toggle_play();
        } else if self.st.trim_edge.take().is_some() {
            self.st.status = "Rognage au clavier terminé".into();
        } else if self.st.pick.is_some() {
            self.st.pick = None;
            self.st.status = "Pipette annulée".into();
        } else if self.help {
            self.help = false;
        } else if self.timeline_idle() && !self.st.tracking.busy() {
            self.st.selection.clear();
        }
    }

    fn step_frames(&mut self, n: i64) {
        let rate = self.st.doc.project.settings.frame_rate;
        let f = rate.frame_at(snap_to_frame(self.st.cursor, rate));
        self.st.set_cursor(rate.time_of_frame((f + n).max(0)));
    }

    /// Curseur au point suivant (ou précédent) de `points`.
    fn jump(&mut self, points: &[Time], forward: bool, what: &str) {
        let rate = self.st.doc.project.settings.frame_rate;
        let (c, eps) = (self.st.cursor, rate.frame_duration().scale(0.5));
        let target = if forward { points.iter().copied().filter(|t| *t > c + eps).min() } else { points.iter().copied().filter(|t| *t < c - eps).max() };
        match target {
            Some(t) => self.st.set_cursor(t),
            None => self.st.status = format!("Pas d'autre {what} {}", if forward { "après le curseur" } else { "avant le curseur" }),
        }
    }

    fn go_to_marker(&mut self, n: u8) {
        let markers = &self.st.doc.project.markers;
        let label = n.to_string();
        let found = markers.iter().find(|m| m.label == label).or_else(|| markers.get(n as usize - 1)).map(|m| m.time);
        match found {
            Some(t) => self.st.set_cursor(t),
            None => self.st.status = format!("Pas de repère {n} (M pour en ajouter un)"),
        }
    }

    pub(super) fn add_marker(&mut self) {
        let t = snap_to_frame(self.st.cursor, self.st.doc.project.settings.frame_rate);
        self.st.doc.edit("Ajouter un repère", |p| {
            let n = p.markers.len() + 1;
            p.markers.push(rveg_engine::Marker { time: t, label: format!("{n}") });
            p.markers.sort_by_key(|m| m.time);
        });
    }

    /// Retour arrière : la région d'avant (jusqu'à 5, en boucle).
    fn previous_region(&mut self) {
        let Some(prev) = self.regions.pop() else {
            self.st.status = "Pas de région précédente".into();
            return;
        };
        if let Some(current) = self.st.region {
            self.regions.insert(0, current);
        }
        self.st.region = Some(prev);
        self.settled_region = Some(prev);
        self.st.use_region();
        let rate = self.st.doc.project.settings.frame_rate;
        self.st.status = format!("Région précédente : {} → {}", rate.timecode(prev.0), rate.timecode(prev.1));
    }

    /// Note la région remplacée (une fois le geste fini), pour Retour arrière.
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

    /// Alt+Maj+↑ / ↓ : piste précédente ou suivante (vidéo puis audio).
    fn focus_track(&mut self, dir: isize) {
        let p = &self.st.doc.project;
        let rows: Vec<(Kind, usize)> = (0..p.video_tracks.len()).map(|t| (Kind::Video, t)).chain((0..p.audio_tracks.len()).map(|t| (Kind::Audio, t))).collect();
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

    /// Pistes visées par Z / X : la piste choisie, sinon celles des événements sélectionnés.
    fn track_targets(&self) -> Vec<(Kind, usize)> {
        if let Some(t) = self.st.selected_track {
            return vec![t];
        }
        let p = &self.st.doc.project;
        let mut v: Vec<(Kind, usize)> = self.st.selection.iter().filter_map(|id| edit::locate(p, *id)).map(|l| (l.kind, l.track)).collect();
        v.sort_by_key(|(k, t)| (*k == Kind::Audio, *t));
        v.dedup();
        v
    }

    /// Z / X (muette, solo) ; avec Maj, seulement ces pistes-là.
    fn toggle_track_flag(&mut self, solo: bool, exclusive: bool) {
        let targets = self.track_targets();
        if targets.is_empty() {
            self.st.status = "Choisissez une piste (clic sur son en-tête) ou un de ses événements".into();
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
        self.st.doc.edit(if solo { "Solo" } else { "Rendre muette" }, |p| {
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
        });
        let what = match (solo, on) {
            (true, true) => "en solo",
            (true, false) => "hors solo",
            (false, true) => "muette(s)",
            (false, false) => "audible(s)",
        };
        self.st.status = format!("{} piste(s) {what}{}", targets.len(), if exclusive { " (les autres : non)" } else { "" });
    }

    // ---- Couper, copier, coller -----------------------------------------------------------

    /// Copie la sélection (avec les membres de ses groupes). `false` si rien n'est sélectionné.
    fn copy_selection(&mut self, ctx: &egui::Context) -> bool {
        let p = &self.st.doc.project;
        let ids: Vec<Id> = self.st.selection.iter().flat_map(|id| edit::with_group(p, *id)).collect();
        if ids.is_empty() {
            self.st.status = "Rien à copier : sélectionnez des événements".into();
            return false;
        }
        let video: Vec<(usize, VideoEvent)> = p.video_tracks.iter().enumerate().flat_map(|(ti, t)| t.events.iter().filter(|e| ids.contains(&e.id)).map(move |e| (ti, e.clone()))).collect();
        let audio: Vec<(usize, AudioEvent)> = p.audio_tracks.iter().enumerate().flat_map(|(ti, t)| t.events.iter().filter(|e| ids.contains(&e.id)).map(move |e| (ti, e.clone()))).collect();
        let origin = video.iter().map(|(_, e)| e.start).chain(audio.iter().map(|(_, e)| e.start)).min().unwrap_or(Time::ZERO);
        let n = video.len() + audio.len();
        self.clipboard = Some(EventClip { video, audio, origin });
        // Les vérifications automatiques ne touchent pas au presse-papiers du système.
        if self.capture.is_none() {
            ctx.copy_text(CLIP_TEXT.to_owned());
        }
        self.st.status = format!("{n} événement(s) copié(s) : Ctrl+V pour les coller au curseur (sur la piste choisie)");
        true
    }

    /// Colle au curseur ; sur la piste choisie s'il y en a une (la plus haute piste copiée de
    /// ce type y tombe). `insert` (Ctrl+Maj+V) : la suite se décale pour faire la place.
    fn paste(&mut self, insert: bool) {
        let Some(clip) = &self.clipboard else {
            self.st.status = "Rien à coller : copiez d'abord des événements (Ctrl+C)".into();
            return;
        };
        let p = &self.st.doc.project;
        if clip.video.iter().any(|(_, e)| p.media_item(e.media).is_none()) || clip.audio.iter().any(|(_, e)| p.media_item(e.media).is_none()) {
            self.st.status = "Les médias des événements copiés ne sont pas dans ce projet".into();
            return;
        }
        let rate = p.settings.frame_rate;
        let at = snap_to_frame(self.st.cursor, rate);
        let top = |v: &[usize]| v.iter().copied().min().unwrap_or(0) as isize;
        let (dv, da) = match self.st.selected_track {
            Some((Kind::Video, t)) if !clip.video.is_empty() => (t as isize - top(&clip.video.iter().map(|x| x.0).collect::<Vec<_>>()), 0),
            Some((Kind::Audio, t)) if !clip.audio.is_empty() => (0, t as isize - top(&clip.audio.iter().map(|x| x.0).collect::<Vec<_>>())),
            _ => (0, 0),
        };
        let (video, audio, origin) = (clip.video.clone(), clip.audio.clone(), clip.origin);
        let mode = if !insert {
            Ripple::Off
        } else if self.st.ripple.is_on() {
            self.st.ripple
        } else {
            Ripple::Tracks
        };
        let mut created = Vec::new();
        self.st.doc.edit(if insert { "Coller en insérant" } else { "Coller" }, |p| {
            let mut groups: HashMap<Id, Id> = HashMap::new();
            for (track, mut e) in video {
                let track = (track as isize + dv).max(0) as usize;
                while p.video_tracks.len() <= track {
                    let n = p.video_tracks.len() + 1;
                    p.add_video_track(&format!("Vidéo {n}"));
                }
                e.id = p.new_id();
                e.start = at + (e.start - origin);
                e.group = e.group.map(|g| *groups.entry(g).or_insert_with(|| p.new_id()));
                created.push(e.id);
                p.video_tracks[track].add(e);
            }
            for (track, mut e) in audio {
                let track = (track as isize + da).max(0) as usize;
                while p.audio_tracks.len() <= track {
                    let n = p.audio_tracks.len() + 1;
                    p.add_audio_track(&format!("Audio {n}"));
                }
                e.id = p.new_id();
                e.start = at + (e.start - origin);
                e.group = e.group.map(|g| *groups.entry(g).or_insert_with(|| p.new_id()));
                created.push(e.id);
                p.audio_tracks[track].add(e);
            }
            if insert {
                edit::insert_ripple(p, &created, at, mode);
            }
        });
        self.st.status = format!("{} événement(s) collé(s){}", created.len(), if insert { " en insérant : la suite a reculé d'autant" } else { "" });
        self.st.selection = created;
        self.st.trim_edge = None;
    }

    // ---- Rognages -------------------------------------------------------------------------

    /// Ctrl+T : les événements sélectionnés gardent seulement leur partie dans la région.
    fn trim_to_region(&mut self) {
        let Some((a, b)) = self.st.region else {
            self.st.status = "Tracez d'abord une région (bande au-dessus de la règle, ou I et O)".into();
            return;
        };
        let ids = self.st.selection.clone();
        if ids.is_empty() {
            self.st.status = "Sélectionnez les événements à rogner".into();
            return;
        }
        let min = self.st.doc.project.settings.frame_rate.frame_duration();
        self.st.doc.edit("Rogner à la région", |p| {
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

    /// Alt+[ / Alt+] : début (ou fin) des événements sélectionnés au curseur.
    fn trim_to_cursor(&mut self, start: bool) {
        let rate = self.st.doc.project.settings.frame_rate;
        let t = snap_to_frame(self.st.cursor, rate);
        let p = &self.st.doc.project;
        let ids: Vec<Id> = self.st.selection.iter().copied().filter(|id| edit::span(p, *id).is_some_and(|(s, e, _)| s < t && t < e)).collect();
        if ids.is_empty() {
            self.st.status = "Placez le curseur dans un événement sélectionné".into();
            return;
        }
        let (min, ripple) = (rate.frame_duration(), self.st.ripple);
        self.st.doc.edit(if start { "Rogner le début au curseur" } else { "Rogner la fin au curseur" }, |p| {
            for id in &ids {
                if start {
                    edit::trim_start_ripple(p, *id, t, min, ripple);
                } else {
                    edit::trim_end_ripple(p, *id, t, min, false, ripple);
                }
            }
        });
    }

    /// Ctrl+Maj+[ / ] : la région devient l'événement sélectionné d'avant (ou d'après).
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
            None => self.st.status = "Pas d'autre événement sélectionné de ce côté".into(),
        }
    }

    /// Pavé 7 / [ (début) et pavé 9 / ] (fin) : rognage au clavier. Encore : bord précédent ou
    /// suivant sur la piste.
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
            self.st.status = "Sélectionnez un événement pour le rogner au clavier".into();
            return;
        };
        self.st.trim_edge = Some((id, left));
        self.st.selection = vec![id];
        self.st.selected_track = None;
        let name = event_name(&self.st.doc.project, id);
        self.st.status = format!("Rognage au clavier : {} de « {name} »  ·  pavé 1 / 3 : une image · 4 / 6 : un pixel · F3 / F9 · pavé 7 / 9 : autre bord · pavé 5 ou Échap : terminer", if left { "début" } else { "fin" });
        if let Some((s, e, _)) = edit::span(&self.st.doc.project, id) {
            let x = if left { s } else { e };
            self.timeline.follow(x, false);
        }
    }

    /// Pavé 1 / 3 / 4 / 6 hors rognage : déplace les événements sélectionnés.
    fn move_selection(&mut self, dt: Time) {
        if self.st.selection.is_empty() {
            self.st.status = "Sélectionnez les événements à déplacer".into();
            return;
        }
        let (ids, ripple) = (self.st.selection.clone(), self.st.ripple);
        self.st.doc.edit("Déplacer", |p| edit::move_ripple(p, &ids, dt, ripple));
    }

    /// Ctrl + pavé 1 / 3 : la fin des événements vidéo sélectionnés recule ou avance d'une image
    /// en gardant le même contenu (le débit change).
    fn stretch_selection(&mut self, dir: i64) {
        let p = &self.st.doc.project;
        let ids: Vec<Id> = self.st.trim_edge.map(|(id, _)| vec![id]).unwrap_or_else(|| self.st.selection.clone()).into_iter().filter(|id| edit::video_event(p, *id).is_some()).collect();
        if ids.is_empty() {
            self.st.status = "Sélectionnez des événements vidéo : leur débit change avec leur durée".into();
            return;
        }
        let frame = p.settings.frame_rate.frame_duration();
        let ripple = self.st.ripple;
        self.st.doc.edit("Changer le débit", |p| {
            for id in &ids {
                if let Some((_, e, _)) = edit::span(p, *id) {
                    let new_end = if dir > 0 { e + frame } else { e - frame };
                    edit::trim_end_ripple(p, *id, new_end, frame, true, ripple);
                }
            }
        });
    }

    /// Pavé 8 / 2 : les événements sélectionnés montent ou descendent d'une piste (même type).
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
            self.st.status = format!("Pas de piste {} pour ces événements", if dir < 0 { "au-dessus" } else { "en dessous" });
            return;
        }
        self.st.doc.edit("Changer de piste", |p| {
            for (id, t) in &plan {
                edit::move_to_track(p, *id, *t);
            }
        });
    }

    // ---- Fichiers ---------------------------------------------------------------------------

    /// Ctrl+O, comme Vegas : un projet, ou des médias à importer.
    fn open_any(&mut self, ctx: &egui::Context) {
        let media: Vec<&str> = VIDEO_EXT.iter().chain(&IMAGE_EXT).chain(&AUDIO_EXT).copied().collect();
        let mut all = vec![document::EXTENSION];
        all.extend(&media);
        let paths = rfd::FileDialog::new()
            .set_title("Ouvrir un projet ou des médias")
            .add_filter("Projets et médias", &all)
            .add_filter("Projet Rustyveg", &[document::EXTENSION])
            .add_filter("Médias", &media)
            .add_filter("Tous les fichiers", &["*"])
            .pick_files();
        if let Some(paths) = paths {
            self.import_files(paths, ctx, None);
        }
    }

    /// Ctrl+Alt+S : enregistre une nouvelle version (`projet_01.rveg`, `projet_02.rveg`…), qui
    /// devient le projet ouvert.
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

    // ---- Fenêtres de l'aide et d'« Aller à » ------------------------------------------------

    /// F1 : tous les raccourcis, par rubrique, puis la souris.
    pub(super) fn help_window(&mut self, ctx: &egui::Context) {
        if !self.help {
            return;
        }
        let mut open = true;
        let screen = ctx.viewport_rect();
        egui::Window::new("Raccourcis clavier et souris")
            .open(&mut open)
            .default_size([860.0, (screen.height() - 140.0).min(720.0)])
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(screen.center())
            .vscroll(true)
            .show(ctx, |ui| {
            ui.label("Les raccourcis de Vegas Pro, pour tout ce que Rustyveg sait faire. Pavé numérique : avec Verr Num.");
            ui.label(egui::RichText::new("Clavier AZERTY : les touches sont prises à leur place sur le clavier ; [ = ^, ] = $, \\ = *, ` = ², chiffres sans Maj.").weak());
            for section in Section::ALL {
                ui.add_space(6.0);
                ui.heading(section.title());
                egui::Grid::new(section.title()).num_columns(2).striped(true).min_col_width(190.0).show(ui, |ui| {
                    let mut seen: Vec<Cmd> = Vec::new();
                    for &(_, cmd) in BINDINGS {
                        if cmd.section() != section || seen.contains(&cmd) || matches!(cmd, Cmd::GoToMarker(n) if n != 1) {
                            continue;
                        }
                        seen.push(cmd);
                        let keys = if matches!(cmd, Cmd::GoToMarker(_)) { "1 … 9, 0 (pas le pavé)".to_owned() } else { keys::keys_of(cmd) };
                        ui.label(egui::RichText::new(keys).monospace().color(egui::Color32::from_rgb(255, 196, 110)));
                        ui.label(cmd.label());
                        ui.end_row();
                    }
                    if section == Section::Playback {
                        ui.label(egui::RichText::new("J / K / L").monospace().color(egui::Color32::from_rgb(255, 196, 110)));
                        ui.label("Navette : L = avant, J = arrière (chaque appui double la vitesse, jusqu'à ×8), K = pause ; K + J ou L maintenus = ralenti");
                        ui.end_row();
                    }
                });
            }
            ui.add_space(6.0);
            ui.heading("Souris");
            ui.label(super::MOUSE_HELP);
        });
        self.help = open;
    }

    /// Ctrl+G : aller à un instant tapé (code temporel ou secondes).
    pub(super) fn goto_window(&mut self, ctx: &egui::Context) {
        let Some((text, focused)) = &mut self.goto else { return };
        let rate = self.st.doc.project.settings.frame_rate;
        let (mut go, mut close) = (false, false);
        egui::Window::new("Aller à").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_TOP, [0.0, 90.0]).show(ctx, |ui| {
            ui.label("Code temporel (HH:MM:SS:II) ou secondes :");
            let mut out = egui::TextEdit::singleline(text).font(egui::TextStyle::Monospace).desired_width(220.0).show(ui);
            let r = out.response.response.clone();
            if !*focused {
                // Comme Vegas : l'instant affiché est tout sélectionné, ce qu'on tape le remplace.
                r.request_focus();
                let n = text.chars().count();
                out.state.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(n))));
                out.state.store(ui.ctx(), r.id);
                *focused = true;
            }
            if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                go = true;
            }
            ui.horizontal(|ui| {
                go |= ui.button("Aller").clicked();
                close |= ui.button("Annuler").clicked();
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
                    self.st.status = format!("Curseur à {}", rate.timecode(t));
                    close = true;
                }
                None => self.st.status = format!("« {text} » : tapez un code temporel (00:01:30:12) ou des secondes (90,5)"),
            }
        }
        if close {
            self.goto = None;
        }
    }

    /// Maj+B : calcule en mémoire toutes les images de la région (sans région : les
    /// [`RAM_SPAN`] secondes qui suivent le curseur), à la qualité de l'aperçu, puis les lit
    /// sans à-coups. Pendant le calcul, Maj+B l'arrête et lit ce qui est prêt.
    fn ram_preview(&mut self) {
        let rate = self.st.doc.project.settings.frame_rate;
        if self.preview.ram_status().is_some_and(|s| s.building) {
            // La suite (lecture de ce qui est prêt) se fait dans `ram_preview_poll`.
            self.preview.stop_ram();
            return;
        }
        let end = self.st.doc.project.duration();
        if end <= Time::ZERO {
            self.st.status = "Aperçu RAM : le projet est vide".into();
            return;
        }
        let (from, to, region) = match self.st.region {
            Some((a, b)) if a < end => (a, b.min(end), true),
            _ => {
                let from = if self.st.cursor >= end { Time::ZERO } else { snap_to_frame(self.st.cursor, rate) };
                (from, (from + Time::from_seconds(RAM_SPAN)).min(end), false)
            }
        };
        if self.playback.is_playing() {
            self.playback.stop();
        }
        self.preview_until = None;
        let first = rate.frame_at(from);
        let last = (rate.frame_at(to) - i64::from(rate.time_of_frame(rate.frame_at(to)) >= to)).max(first);
        self.preview.build_ram(first, last, super::preview_step(rate, 1.0), crate::preview::ram_budget());
        self.ram_play = Some(RamPlay { from, to, region });
        self.st.set_cursor(from);
        if region {
            self.st.use_region();
        }
        self.ram_preview_status();
    }

    /// État du calcul de l'aperçu en RAM dans la barre d'état.
    fn ram_preview_status(&mut self) {
        if let Some(s) = self.preview.ram_status() {
            self.st.status = format!("Aperçu RAM : {} / {} images en mémoire ({} Mo)… Maj+B : arrêter et lire", s.ready, s.total, s.bytes >> 20);
        }
    }

    /// Chaque image : suit le calcul de l'aperçu en RAM, et le lit dès qu'il est prêt.
    pub(super) fn ram_preview_poll(&mut self) {
        let Some(play) = self.ram_play else { return };
        let Some(s) = self.preview.ram_status() else {
            // Projet ou qualité changés pendant le calcul : l'aperçu est effacé.
            self.ram_play = None;
            self.st.status = "Aperçu RAM abandonné : le projet a changé".into();
            return;
        };
        if s.building {
            self.ram_preview_status();
            return;
        }
        self.ram_play = None;
        if s.ready == 0 {
            self.preview.clear_ram();
            self.st.status = "Aperçu RAM : aucune image prête (mémoire insuffisante ?)".into();
            return;
        }
        let rate = self.st.doc.project.settings.frame_rate;
        // Passage entier en mémoire : la région se lit en boucle ; sinon, jusqu'à ce qui est prêt.
        let complete = !s.cut;
        let until = if complete { play.to } else { rate.time_of_frame(s.last + 1).min(play.to) };
        self.start_play(play.from, 1.0);
        if play.region && complete {
            self.loop_playback = true;
        } else {
            self.preview_until = Some(until);
        }
        self.st.status = format!(
            "Aperçu RAM prêt : {} images, {} Mo{} · {} · une modification du projet l'efface",
            s.ready,
            s.bytes >> 20,
            if s.full { " (mémoire pleine : passage raccourci)" } else if !complete { " (arrêté avant la fin)" } else { "" },
            if play.region && complete { "lecture de la région en boucle" } else { "lecture" }
        );
    }

    /// Fin de l'aperçu du curseur (pavé 0) : arrêt et retour au départ.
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
    /// Rognage au clavier : le bord choisi avance (ou recule) de `dt` secondes, d'au moins une
    /// image. Le curseur le suit, pour voir l'image du bord.
    pub fn nudge_edge(&mut self, dt: f64) {
        let Some((id, left)) = self.trim_edge else { return };
        let rate = self.doc.project.settings.frame_rate;
        let Some((s, e, _)) = edit::span(&self.doc.project, id) else {
            self.trim_edge = None;
            return;
        };
        let frames = (dt / rate.frame_duration().seconds()).round() as i64;
        let frames = if frames == 0 { dt.signum() as i64 } else { frames };
        let edge = snap_to_frame(if left { s } else { e }, rate);
        let t = rate.time_of_frame(rate.frame_at(edge) + frames).max(Time::ZERO);
        let (min, ripple) = (rate.frame_duration(), self.ripple);
        self.doc.edit("Rogner au clavier", |p| {
            if left {
                edit::trim_start_ripple(p, id, t, min, ripple);
            } else {
                edit::trim_end_ripple(p, id, t, min, false, ripple);
            }
        });
        if let Some((s, e, _)) = edit::span(&self.doc.project, id) {
            self.set_cursor(if left { s } else { (e - min).max(s) });
        }
    }
}

/// Bords des événements de la piste de `id`, dans l'ordre du temps : (instant, événement, début ?).
fn track_edges(p: &Project, id: Id) -> Vec<(Time, Id, bool)> {
    let Some(l) = edit::locate(p, id) else { return Vec::new() };
    let spans: Vec<(Id, Time, Time)> = match l.kind {
        Kind::Video => p.video_tracks[l.track].events.iter().map(|e| (e.id, e.start, e.end())).collect(),
        Kind::Audio => p.audio_tracks[l.track].events.iter().map(|e| (e.id, e.start, e.end())).collect(),
    };
    let mut edges: Vec<(Time, Id, bool)> = spans.iter().flat_map(|&(id, s, e)| [(s, id, true), (e, id, false)]).collect();
    // À un même instant, la fin d'un événement vient avant le début du suivant.
    edges.sort_by_key(|&(t, _, start)| (t, start));
    edges
}

/// Points de montage : bords des événements et des fondus.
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

fn event_name(p: &Project, id: Id) -> String {
    let media = edit::video_event(p, id).map(|e| e.media).or_else(|| edit::audio_event(p, id).map(|e| e.media));
    media.and_then(|m| p.media_item(m)).map_or("?".to_owned(), |m| m.name.clone())
}

/// Version suivante d'un projet : `film.rveg` → `film_01.rveg`, `film_01.rveg` → `film_02.rveg`
/// (sans écraser un fichier qui existe).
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
        .expect("une version libre")
}

/// Instant tapé dans « Aller à » : `HH:MM:SS:II` (comme l'affichage), ou des heures, minutes et
/// secondes (`1:30`, `90`, `12,5`).
pub(super) fn parse_time(text: &str, rate: FrameRate) -> Option<Time> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn go_to_reads_timecode_and_seconds() {
        let rate = FrameRate::FPS_25;
        assert_eq!(parse_time("00:01:30:12", rate), Some(rate.time_of_frame(90 * 25 + 12)));
        assert_eq!(parse_time("1:30", rate), Some(Time::from_seconds(90.0)));
        assert_eq!(parse_time(" 12,4 ", rate), Some(rate.time_of_frame(310)));
        // Entre deux images : la plus proche.
        assert_eq!(parse_time("12.5", rate), Some(rate.time_of_frame(313)));
        assert_eq!(parse_time("00:00:01:25", rate), None);
        assert_eq!(parse_time("abc", rate), None);
        assert_eq!(parse_time("", rate), None);
        // L'affichage se relit tel quel, même en 29,97.
        let ntsc = FrameRate::FPS_29_97;
        let t = ntsc.time_of_frame(12_345);
        assert_eq!(parse_time(&ntsc.timecode(t), ntsc), Some(t));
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
