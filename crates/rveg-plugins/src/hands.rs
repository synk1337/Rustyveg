//! A setting may be moved from two places at once: by hand in the window of the plug-in, and by the editor,
//! that plays an animation or sends back, a moment later, what the hand has just done. The hand wins until it
//! lets go ([`Hands`]); then the editor has the last word.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use rveg_core::Chunk;

use crate::serve::lock;
use crate::wire::Change;

/// A setting that moves without anyone having taken it is let go of after that long.
const CALM: Duration = Duration::from_millis(500);
/// How long the editor has to send back the value that the hand left.
const ECHO: Duration = Duration::from_millis(300);
/// What the editor changed may take that long to be seen in the plug-in.
const SEEN: Duration = Duration::from_millis(500);

/// A hand that moves a setting less than that after the editor did may have come first.
const CROSSED: Duration = Duration::from_millis(100);
/// A hand is still after that long without moving.
const STILL: Duration = Duration::from_millis(50);

/// What a plug-in says while its window is open.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Said {
    /// Someone takes a setting.
    Begin(u32),
    Value(u32, f64),
    /// `took`: it had said that someone took it.
    End { setting: u32, took: bool },
    /// Something else than a setting changed, or many of them at once.
    Dirty,
}

/// Whether two values are the same, one having gone through the numbers of a project.
pub fn same(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-5 * a.abs().max(b.abs()).max(1e-2)
}

/// A setting in someone's hand.
struct Grip {
    value: f64,
    took: bool,
    moved: Instant,
    let_go: Option<Instant>,
    /// What the editor wanted meanwhile.
    withheld: Option<f64>,
    /// It crossed a value of the editor: which of the two the plug-in has is not known. It is told the one of
    /// the hand, once that one is still.
    doubt: bool,
}

#[derive(Default)]
struct Inside {
    said: Vec<Said>,
    held: HashMap<u32, Grip>,
    /// The values it has, as far as is known, and since when.
    now: HashMap<u32, (f64, Option<Instant>)>,
    /// Values that the window gave, for the half that makes the sound.
    asides: Vec<(u32, f64)>,
    /// Values that the sound gave, for the window.
    shown: HashMap<u32, f64>,
}

/// What the threads of a plug-in, and its window, tell each other about its settings.
#[derive(Default)]
pub struct Hands {
    watched: AtomicBool,
    inside: Mutex<Inside>,
    /// What it was given to keep besides its settings, or gave. `None`: nothing yet.
    pub keeps: Mutex<Option<Chunk>>,
}

impl Hands {
    /// Its window opens, or closes.
    pub fn watch(&self, yes: bool) {
        self.watched.store(yes, Ordering::Release);
        let mut i = lock(&self.inside);
        i.said.clear();
        i.held.clear();
        i.shown.clear();
    }

    pub fn is_watched(&self) -> bool {
        self.watched.load(Ordering::Acquire)
    }

    // ---- By the plug-in -------------------------------------------------------------------------

    pub fn begin(&self, setting: u32) {
        if self.is_watched() {
            let mut i = lock(&self.inside);
            let value = i.now.get(&setting).map_or(f64::NAN, |v| v.0);
            i.take(setting, value, true);
        }
    }

    pub fn value(&self, setting: u32, value: f64) {
        if !self.is_watched() || !value.is_finite() {
            return;
        }
        let mut i = lock(&self.inside);
        // Some repeat what they have just been told.
        let echo = i.now.get(&setting).is_some_and(|v| same(v.0, value));
        if echo && !i.held.contains_key(&setting) {
            return;
        }
        i.take(setting, value, false);
        let crossed = !echo && i.now.get(&setting).is_some_and(|v| v.1.is_some_and(|t| t.elapsed() < CROSSED));
        i.held.get_mut(&setting).expect("just taken").doubt |= crossed;
        i.now.insert(setting, (value, None));
        if !echo {
            i.said.push(Said::Value(setting, value));
        }
    }

    pub fn end(&self, setting: u32) {
        let mut i = lock(&self.inside);
        if let Some(g) = i.held.get_mut(&setting).filter(|g| g.let_go.is_none()) {
            g.let_go = Some(Instant::now());
            let took = g.took;
            i.said.push(Said::End { setting, took });
        }
    }

    pub fn dirty(&self) {
        if self.is_watched() {
            lock(&self.inside).said.push(Said::Dirty);
        }
    }

    /// A value from the window, that its other half does not have.
    pub fn aside(&self, setting: u32, value: f64) {
        if value.is_finite() {
            lock(&self.inside).asides.push((setting, value));
        }
    }

    // ---- By the sound ---------------------------------------------------------------------------

    pub fn asides(&self) -> Vec<(u32, f64)> {
        std::mem::take(&mut lock(&self.inside).asides)
    }

    /// What is left of the changes that the editor wants: those that a hand holds wait, and those that it
    /// already has are nothing new. What had to wait too long comes first.
    pub fn sift(&self, changes: &[Change]) -> Vec<Change> {
        let (mut i, now) = (lock(&self.inside), Instant::now());
        let Inside { held, now: known, .. } = &mut *i;
        let mut all = Vec::new();
        if !held.is_empty() {
            held.retain(|setting, g| {
                let over = g.let_go.is_some_and(|t| now - t > ECHO);
                let sure = (g.doubt && now - g.moved > STILL).then_some(g.value);
                if let Some(value) = g.withheld.filter(|_| over).or(sure) {
                    g.doubt = false;
                    known.insert(*setting, (value, Some(now)));
                    all.push(Change { at: 0, setting: *setting, value });
                }
                !over
            });
        }
        for c in changes {
            if let Some(g) = held.get_mut(&c.setting) {
                let back = same(c.value, g.value);
                g.withheld = (!back).then_some(c.value);
                if back && g.let_go.is_some() {
                    if g.doubt {
                        known.insert(c.setting, (c.value, Some(now)));
                        all.push(*c);
                    }
                    held.remove(&c.setting);
                }
                continue;
            }
            if known.insert(c.setting, (c.value, Some(now))).is_none_or(|v| v.0 != c.value) {
                all.push(*c);
            }
        }
        all
    }

    /// It has these values, given before the sound.
    pub fn has(&self, values: &[(u32, f64)]) {
        let now = Instant::now();
        lock(&self.inside).now.extend(values.iter().map(|(s, v)| (*s, (*v, Some(now)))));
    }

    /// The window has to show this value, that came with the sound.
    pub fn show(&self, setting: u32, value: f64) {
        if self.is_watched() && value.is_finite() {
            lock(&self.inside).shown.insert(setting, value);
        }
    }

    // ---- By the first thread --------------------------------------------------------------------

    /// The values it was given, or gave.
    pub fn known(&self) -> Vec<(u32, f64)> {
        lock(&self.inside).now.iter().map(|(s, v)| (*s, v.0)).collect()
    }

    pub fn shown(&self) -> Vec<(u32, f64)> {
        let i = &mut *lock(&self.inside);
        let held = &i.held;
        i.shown.drain().filter(|(s, _)| !held.contains_key(s)).collect()
    }

    /// What was said since the last time, but the values that others came after.
    pub fn said(&self) -> Vec<Said> {
        let i = &mut *lock(&self.inside);
        for (setting, g) in i.held.iter_mut().filter(|(_, g)| !g.took && g.let_go.is_none() && g.moved.elapsed() > CALM) {
            g.let_go = Some(Instant::now());
            i.said.push(Said::End { setting: *setting, took: false });
        }
        let all = std::mem::take(&mut i.said);
        let later = |k: usize, s: u32| all[k + 1..].iter().find_map(|o| match o {
            Said::Value(o, _) if *o == s => Some(true),
            Said::End { setting, .. } if *setting == s => Some(false),
            _ => None,
        });
        all.iter().enumerate().filter(|(k, one)| !matches!(one, Said::Value(s, _) if later(*k, *s) == Some(true))).map(|(_, one)| *one).collect()
    }

    /// Someone holds one of its settings.
    pub fn busy(&self) -> bool {
        lock(&self.inside).held.values().any(|g| g.let_go.is_none())
    }

    /// A hand holds this setting, or has just left it.
    pub fn holds(&self, setting: u32) -> bool {
        lock(&self.inside).held.contains_key(&setting)
    }

    /// Of the values it has, those that nobody told: it changed them itself.
    pub fn moved(&self, values: &[(u32, f64)]) -> Vec<(u32, f64)> {
        let i = &mut *lock(&self.inside);
        let mut all = Vec::new();
        for (setting, value) in values {
            let known = i.now.get(setting);
            let sure = known.is_none_or(|v| v.1.is_none_or(|t| t.elapsed() > SEEN)) && !i.held.contains_key(setting);
            if sure && known.is_none_or(|v| !same(v.0, *value)) {
                all.push((*setting, *value));
                i.now.insert(*setting, (*value, None));
            }
        }
        all
    }
}

impl Inside {
    fn take(&mut self, setting: u32, value: f64, took: bool) {
        let now = Instant::now();
        match self.held.get_mut(&setting).filter(|g| g.let_go.is_none()) {
            Some(g) => {
                (g.value, g.moved) = (value, now);
                g.took |= took;
            }
            None => {
                self.held.insert(setting, Grip { value, took, moved: now, let_go: None, withheld: None, doubt: false });
                self.said.push(Said::Begin(setting));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(setting: u32, value: f64) -> Change {
        Change { at: 5, setting, value }
    }

    #[test]
    fn a_hand_wins_until_the_editor_has_understood() {
        let h = Hands::default();
        h.value(1, 0.5);
        assert!(h.said().is_empty(), "nobody looks");
        h.watch(true);
        h.has(&[(1, 0.0)]);
        std::thread::sleep(CROSSED + Duration::from_millis(20));
        h.begin(1);
        h.value(1, 0.25);
        h.value(1, 0.5);
        assert_eq!(h.said(), [Said::Begin(1), Said::Value(1, 0.5)], "the last one only");
        // The editor answers late, about what was there a moment ago.
        assert!(h.sift(&[change(1, 0.25), change(2, 7.0)]) == [change(2, 7.0)] && h.busy());
        h.end(1);
        assert_eq!(h.said(), [Said::End { setting: 1, took: true }]);
        assert!(h.sift(&[change(1, f64::from(0.5f32))]).is_empty() && !h.holds(1));
        assert_eq!(h.sift(&[change(1, 0.75)]), [change(1, 0.75)], "nobody holds it any more");
        assert!(h.sift(&[change(1, 0.75)]).is_empty(), "it has it");
    }

    #[test]
    fn an_animation_takes_over_again_after_the_hand() {
        let h = Hands::default();
        h.watch(true);
        h.begin(1);
        h.value(1, 0.5);
        h.end(1);
        assert!(h.sift(&[change(1, 0.1)]).is_empty() && h.sift(&[change(1, 0.2)]).is_empty());
        std::thread::sleep(ECHO + Duration::from_millis(50));
        assert_eq!(h.sift(&[]), [Change { at: 0, setting: 1, value: 0.2 }]);
        assert!(h.sift(&[]).is_empty());
    }

    #[test]
    fn a_hand_that_crosses_the_editor_has_the_last_word() {
        let h = Hands::default();
        h.watch(true);
        // The plug-in takes the value of the hand, then that of the editor, and only then says the first.
        assert_eq!(h.sift(&[change(1, 0.1)]).len(), 1);
        h.begin(1);
        h.value(1, 0.5);
        assert!(h.sift(&[]).is_empty(), "it may still be moving");
        std::thread::sleep(STILL + Duration::from_millis(20));
        let again = [Change { at: 0, setting: 1, value: 0.5 }];
        assert_eq!(h.sift(&[change(1, 0.2)]), again);
        assert!(h.sift(&[]).is_empty(), "once");
        // Let go of at once: the project gives it back, and it goes through.
        h.value(1, 0.7);
        h.end(1);
        assert_eq!(h.sift(&[change(1, 0.7)]), [change(1, 0.7)]);
        assert!(h.sift(&[change(1, 0.7)]).is_empty() && !h.holds(1));
        // Nothing crossed: nothing to say again.
        std::thread::sleep(CROSSED + Duration::from_millis(20));
        h.value(1, 0.9);
        std::thread::sleep(STILL + Duration::from_millis(20));
        assert!(h.sift(&[]).is_empty() && h.holds(1));
    }

    #[test]
    fn what_moves_on_its_own_is_told_once() {
        let h = Hands::default();
        h.watch(true);
        // Without a word before: let go of when it is calm again.
        h.value(3, 1.0);
        h.value(4, 1.0);
        assert_eq!(h.said().len(), 4);
        std::thread::sleep(CALM + Duration::from_millis(50));
        assert_eq!(h.said().len(), 2);
        assert!(h.said().is_empty() && !h.busy());
        // It repeats what it was told: that is nobody's doing.
        h.sift(&[change(5, 2.0)]);
        h.value(5, 2.0);
        assert!(h.said().is_empty());
        // A whole set of values, that it took without telling.
        assert_eq!(h.moved(&[(5, 9.0), (6, 1.0)]), [(6, 1.0)], "the editor has just changed the other one");
        std::thread::sleep(SEEN + Duration::from_millis(50));
        assert_eq!(h.moved(&[(5, 9.0), (6, 1.0)]), [(5, 9.0)]);
        assert!(h.moved(&[(5, 9.0), (6, 1.0)]).is_empty());
    }
}
