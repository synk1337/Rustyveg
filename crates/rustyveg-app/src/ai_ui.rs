//! View → AI engine: the program that runs the AI tools on this computer ([`rveg_ai`]). Where it works,
//! and whether it works here. A second one makes the frames that slowed-down clips lack: these are waited
//! for, while the works of the first one are long.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Duration;

use eframe::egui;
use rveg_ai::between::{Finder, looked_at};
use rveg_ai::{Checked, Device, Engine, Trouble, check};
use rveg_core::tr;
use rveg_video::between::Ways;
use serde_json::{Value, json};

use crate::{icons, theme, user_file};

const FILE: &str = "ai.json";

/// The engine being tried.
struct Trial {
    rx: Receiver<Result<Checked, Trouble>>,
    stop: Arc<AtomicBool>,
}

impl Drop for Trial {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// The engine of the editor, and its settings.
pub struct Ai {
    pub engine: Arc<Engine>,
    /// The one of the slow motion ([`rveg_engine::between`]).
    pub frames: Arc<Finder>,
    trial: Option<Trial>,
    /// What the last trial found.
    found: Option<Result<Checked, Trouble>>,
}

impl Default for Ai {
    fn default() -> Ai {
        let (engine, frames) = (here(), Finder::new(here()));
        let kept: Option<Value> = user_file::read(FILE).and_then(|t| serde_json::from_str(&t).ok());
        if kept.is_some_and(|v| v.get("processor").and_then(Value::as_bool) == Some(true)) {
            engine.set_device(Device::Processor);
            frames.engine().set_device(Device::Processor);
        }
        if frames.is_ready() {
            let frames = frames.clone();
            rveg_engine::between::make_with(looked_at, move |pair, t| {
                let [a, b] = &pair.pictures;
                let found = frames.find((pair.width as usize, pair.height as usize), [a, b], t)?;
                Ways::new(found.width, found.height, found.covered, found.places)
            });
        }
        Ai { engine: Arc::new(engine), frames, trial: None, found: None }
    }
}

fn here() -> Engine {
    Engine::beside(std::env::current_exe().unwrap_or_default())
}

/// `rustyveg --try-ai`: says whether the engine works on this computer, for the tests of the installer
/// and for whoever reports a problem.
pub fn try_from_command_line() -> i32 {
    match check(&here(), &AtomicBool::new(false)) {
        Ok(Checked { about, took }) => {
            println!("The AI engine works, on {} ({} ms)", about.card.as_deref().unwrap_or("the processor"), took.as_millis());
            0
        }
        Err(e) => {
            println!("The AI engine does not work: {e}");
            1
        }
    }
}

impl Ai {
    /// Something goes on in the background.
    pub fn busy(&self) -> bool {
        self.trial.is_some()
    }

    /// Follows what goes on in the background. Called at every frame.
    pub fn poll(&mut self, ctx: &egui::Context, playing: bool) {
        // The preview first, as long as someone watches it or edits.
        const HANDS_OFF: Duration = Duration::from_millis(1500);
        if playing || ctx.input(|i| i.pointer.any_down() || !i.events.is_empty()) {
            self.engine.give_way(HANDS_OFF);
        }
        match self.trial.as_ref().map(|t| t.rx.try_recv()) {
            None => {}
            Some(Err(TryRecvError::Empty)) => ctx.request_repaint_after(Duration::from_millis(100)),
            Some(Err(TryRecvError::Disconnected)) => self.trial = None,
            Some(Ok(found)) => {
                self.trial = None;
                self.found = Some(found);
            }
        }
    }

    fn try_it(&mut self, ctx: &egui::Context) {
        let (tx, rx) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        self.found = None;
        self.trial = Some(Trial { rx, stop: stop.clone() });
        let (engine, ctx) = (self.engine.clone(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(check(&engine, &stop));
            ctx.request_repaint();
        });
    }

    fn set_device(&mut self, device: Device, ctx: &egui::Context) {
        self.engine.set_device(device);
        self.frames.engine().set_device(device);
        self.frames.forgive();
        user_file::save(FILE, &json!({ "processor": device == Device::Processor }).to_string());
        self.try_it(ctx);
    }

    pub fn menu(&mut self, ui: &mut egui::Ui) {
        ui.set_max_width(320.0);
        // Menus stretch their lines from edge to edge, and their buttons have no frame.
        ui.reset_style();
        ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| self.settings(ui));
    }

    fn settings(&mut self, ui: &mut egui::Ui) {
        ui.add(egui::Label::new(theme::note(tr!("It runs the AI tools on this computer: your pictures and sounds stay on it. It is a program of its own: if it fails, your edit goes on."))).wrap());
        ui.add_space(2.0);
        if !self.engine.ready() {
            ui.add(egui::Label::new(theme::note(tr!("This copy of Rustyveg came without it.")).color(theme::WARN)).wrap());
            return;
        }
        let device = self.engine.device();
        let choices = [
            (Device::Automatic, tr!("On the graphics card"), tr!("On the processor when the card cannot")),
            (Device::Processor, tr!("On the processor"), tr!("Much slower; it leaves the graphics card alone")),
        ];
        ui.add_enabled_ui(self.trial.is_none(), |ui| {
            for (d, name, about) in choices {
                if ui.radio(device == d, name).on_hover_text(about).clicked() && device != d {
                    self.set_device(d, &ui.ctx().clone());
                }
            }
        });
        ui.separator();
        ui.horizontal(|ui| {
            // The height of the button, for the text before it.
            ui.set_min_height(26.0);
            if self.trial.is_some() {
                ui.spinner();
                ui.label(theme::note(tr!("Trying it…")));
                return;
            }
            let (text, color) = self.verdict();
            if !text.is_empty() {
                ui.add(egui::Label::new(theme::note(text).color(color)).wrap());
            }
            if theme::other_button(ui, tr!("Try it")).on_hover_text(tr!("Gives it a small sum whose answer is known")).clicked() {
                self.try_it(&ui.ctx().clone());
            }
        });
    }

    /// What the last trial says, and in which colour.
    fn verdict(&self) -> (String, egui::Color32) {
        match &self.found {
            None => (String::new(), theme::DIM),
            Some(Ok(Checked { about, .. })) => match &about.card {
                Some(card) => (icons::with(icons::CHECK, tr!("It works, on {card}", card = card)), theme::GOOD),
                None if self.engine.device() == Device::Processor => (icons::with(icons::CHECK, tr!("It works, on the processor")), theme::GOOD),
                None => (tr!("The graphics card cannot run it: the processor does").into(), theme::WARN),
            },
            Some(Err(e)) => (tr!("It does not work here: {error}", error = e), theme::WARN),
        }
    }
}
