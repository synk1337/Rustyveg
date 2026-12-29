//! # rveg-plugins
//!
//! The audio plug-ins of others in Rustyveg: CLAP and VST 3.
//!
//! None of them is ever loaded in the editor. The library of each has a program of its own ([`serve`]): the
//! editor started again with a word before it, as for the AI engine. One that falls, or that no longer
//! answers, takes nothing with it: the sound goes on without it, and the editor says so.
//!
//! - [`clap`], [`vst3`]: the two interfaces, as they are in memory;
//! - [`clap_host`], [`vst3_host`]: what each of them expects from a host;
//! - [`wire`]: what goes through the pipe between the editor and the program;
//! - [`wiring`]: how the channels of the project meet those of a plug-in;
//! - [`client`]: the programs, started, asked and started again;
//! - [`window`]: the frame around what a plug-in draws, and [`hands`]: what is moved there by hand;
//! - [`seats`]: the windows as the editor sees them;
//! - [`scan`]: the plug-ins of the computer;
//! - [`fx`]: a plug-in as an effect of the editor;
//! - [`toy`]: plug-ins that do little or do wrong, for the tests.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use rveg_audio::AudioFx;

mod clap;
mod clap_host;
mod client;
mod com;
mod fx;
mod hands;
mod pump;
mod scan;
pub mod seats;
mod serve;
mod toy;
mod toy_panel;
mod vst3;
mod vst3_host;
mod vst3_objects;
mod window;
mod wire;
mod wiring;

pub use client::{Place, set_place, tidy};
pub use fx::{Event, Found, Moved, forgive, given_up_since, text, trouble, troubles_since, value};
pub use scan::{Known, Library, Progress, find, format_of, search, usual_folders};
pub use serve::serve_if_asked;
pub use toy::{ONCE, PATIENT, RESTLESS, TELLS, TOY};
pub use window::UNSEEN;
pub use wire::{Card, Format, Key, Setting};

use serve::lock;

/// The plug-ins that may be used, in the order of their names.
#[derive(Default)]
struct Shelf {
    all: Vec<&'static Found>,
    by_id: HashMap<&'static str, (&'static Found, &'static Arc<dyn AudioFx>)>,
}

static SHELF: RwLock<Option<Shelf>> = RwLock::new(None);
/// Those that were ever on the shelf: they stay, for the project may use them.
static MADE: Mutex<Vec<(&'static Found, &'static Arc<dyn AudioFx>)>> = Mutex::new(Vec::new());

fn shelf<R>(read: impl FnOnce(&Shelf) -> R) -> Option<R> {
    SHELF.read().unwrap_or_else(|e| e.into_inner()).as_ref().map(read)
}

/// Puts on the shelf the plug-ins that were found. The same one in two places is there once.
pub fn publish(known: &Known) {
    let (mut shelf, mut made) = (Shelf::default(), lock(&MADE));
    for library in &known.libraries {
        let Some(format) = scan::format_of(&library.path) else { continue };
        for card in &library.cards {
            let old = made.iter().find(|(f, _)| f.library == library.path && f.card == *card).copied();
            let one = old.unwrap_or_else(|| {
                let found = Found::new(format, library.path.clone(), card.clone());
                let effect: Arc<dyn AudioFx> = Arc::new(fx::Fx(found));
                made.push((found, Box::leak(Box::new(effect))));
                made[made.len() - 1]
            });
            if let std::collections::hash_map::Entry::Vacant(e) = shelf.by_id.entry(one.0.info.id) {
                e.insert(one);
                shelf.all.push(one.0);
            }
        }
    }
    shelf.all.sort_by_key(|f| (f.info.name.to_lowercase(), f.format));
    *SHELF.write().unwrap_or_else(|e| e.into_inner()) = Some(shelf);
    EDITION.fetch_add(1, Ordering::Release);
}

static EDITION: AtomicU64 = AtomicU64::new(0);

/// How many times the shelf was filled: what was not there may be now.
pub fn edition() -> u64 {
    EDITION.load(Ordering::Acquire)
}

/// The plug-ins that may be used, in the order of their names.
pub fn all() -> Vec<&'static Found> {
    shelf(|s| s.all.clone()).unwrap_or_default()
}

/// One of them, by its name in a project.
pub fn found(id: &str) -> Option<&'static Found> {
    shelf(|s| s.by_id.get(id).map(|f| f.0)).flatten()
}

/// The same as an effect.
pub fn effect(id: &str) -> Option<&'static Arc<dyn AudioFx>> {
    shelf(|s| s.by_id.get(id).map(|f| f.1)).flatten()
}

/// Whether an effect of a project is a plug-in of others, here or not.
pub fn is_plugin(id: &str) -> bool {
    [Format::Clap, Format::Vst3].iter().any(|f| id.starts_with(f.prefix()))
}

/// Starts the programs of the plug-ins that a project uses, for them to be ready when it plays.
pub fn get_ready<'a>(ids: impl Iterator<Item = &'a str>) {
    ids.filter_map(found).for_each(|f| f.door().open());
}

/// The file where what is known of the plug-ins is kept, in the folder of the settings.
pub const KNOWN_FILE: &str = "plugins.json";

static WAKE: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

/// What to call when something is known that was not: a text that was asked for, a plug-in that fell.
pub fn on_news(call: impl Fn() + Send + Sync + 'static) {
    let _ = WAKE.set(Box::new(call));
}

fn wake() {
    if let Some(call) = WAKE.get() {
        call();
    }
}
