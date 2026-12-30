//! The shortcuts of the editor the user comes from, and those they change themselves.
//!
//! **A profile** gives the default keys of Premiere Pro, DaVinci Resolve or CapCut (Windows) to what
//! Rustyveg does of theirs. The other commands keep their Vegas key when that editor leaves it free;
//! when it does not, they move to a spare one ([`SPARE`]), so that everything stays at hand (the
//! tests check it). A command the profile names loses its Vegas keys, but for those of the numeric
//! keypad: a hand used to that editor does not trigger it by accident.
//!
//! What these editors have and Rustyveg does not is left without a key, rather than given
//! something else.
//!
//! **Changes** are kept for each profile, as the whole list of the keys of each command changed; a
//! key given to a command is taken from the one that had it.
//!
//! Sources: Blackmagic's own list for Resolve; for Premiere and CapCut, their help and published
//! lists that agree with one another.

use eframe::egui::Key;

use super::Cmd::*;
use super::{Chord, Cmd, Pad, Section, Table, VEGAS, k};

/// The editor whose shortcuts are used.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Profile {
    #[default]
    Vegas,
    Premiere,
    Resolve,
    CapCut,
}

impl Profile {
    pub const ALL: [Profile; 4] = [Profile::Vegas, Profile::Premiere, Profile::Resolve, Profile::CapCut];

    pub fn name(self) -> &'static str {
        match self {
            Profile::Vegas => "Vegas Pro",
            Profile::Premiere => "Premiere Pro",
            Profile::Resolve => "DaVinci Resolve",
            Profile::CapCut => "CapCut",
        }
    }

    /// Its name in the preferences.
    pub fn id(self) -> &'static str {
        match self {
            Profile::Vegas => "vegas",
            Profile::Premiere => "premiere",
            Profile::Resolve => "resolve",
            Profile::CapCut => "capcut",
        }
    }

    pub fn from_id(id: &str) -> Option<Profile> {
        Profile::ALL.into_iter().find(|p| p.id() == id)
    }

    /// Its keys, then those it leaves without a command: Vegas gives them one that would surprise.
    fn keys(self) -> (&'static [(Chord, Cmd)], &'static [Chord]) {
        match self {
            Profile::Vegas => (VEGAS, &[]),
            Profile::Premiere => (PREMIERE, &[]),
            Profile::Resolve => (RESOLVE, const { &[k(Key::D).shift()] }),
            Profile::CapCut => (CAPCUT, const { &[k(Key::V).shift(), k(Key::X)] }),
        }
    }

    /// All its shortcuts, before any change.
    fn table(self) -> Vec<(Chord, Cmd)> {
        let (own, free) = self.keys();
        let mut all = own.to_vec();
        if self == Profile::Vegas {
            return all;
        }
        let named = |cmd: Cmd| own.iter().any(|b| b.1 == cmd);
        for b in VEGAS {
            let stays = !named(b.1) || b.0.pad == Pad::Numpad || b.0.is_fixed();
            if stays && !free.contains(&b.0) && !taken(&all, *b) {
                all.push(*b);
            }
        }
        for b in SPARE {
            if !all.iter().any(|a| a.1 == b.1) && !taken(&all, *b) {
                all.push(*b);
            }
        }
        all
    }
}

/// The source viewer has its own keys: the same ones may do something else on the timeline.
fn in_viewer(cmd: Cmd) -> bool {
    cmd.section() == Section::Source
}

/// Is a key of `b` already in `all`, in the same place?
fn taken(all: &[(Chord, Cmd)], b: (Chord, Cmd)) -> bool {
    all.iter().any(|a| a.0.meets(b.0) && in_viewer(a.1) == in_viewer(b.1))
}

const PREMIERE: &[(Chord, Cmd)] = &[
    (k(Key::Space), PlayPause),
    (k(Key::K).shift(), PreviewCursor),
    (k(Key::Enter), RamPreview),
    (k(Key::ArrowLeft).shift(), FiveFramesLeft),
    (k(Key::ArrowRight).shift(), FiveFramesRight),
    (k(Key::ArrowUp), EditPointLeft),
    (k(Key::ArrowDown), EditPointRight),
    (k(Key::Home), ProjectStart),
    (k(Key::End), ProjectEnd),
    (k(Key::I).shift(), SelectionStart),
    (k(Key::O).shift(), SelectionEnd),
    (k(Key::M).shift(), MarkerRight),
    (k(Key::M).ctrl().shift(), MarkerLeft),
    (k(Key::X), RegionOnClips),
    (k(Key::Slash), RegionOnClips),
    (k(Key::X).ctrl().shift(), RegionClear),
    // Cuts
    (k(Key::K).ctrl(), Split),
    (k(Key::K).ctrl().shift(), SplitAll),
    (k(Key::Q), CutBefore),
    (k(Key::W), CutAfter),
    (k(Key::Q).ctrl().alt(), TrimStartToCursor),
    (k(Key::W).ctrl().alt(), TrimEndToCursor),
    (k(Key::E), EdgeToCursor),
    (k(Key::T).shift(), EdgeNearest),
    (k(Key::Delete), Delete),
    (k(Key::Backspace), Delete),
    (k(Key::Delete).shift(), RippleDelete),
    (k(Key::Backspace).alt(), RippleDelete),
    (k(Key::Slash).ctrl().shift(), Duplicate),
    (k(Key::V).ctrl().alt(), PasteSettings),
    (k(Key::E).shift(), TurnOff),
    (k(Key::D), SelectUnderCursor),
    (k(Key::A), SelectForwardAll),
    (k(Key::D).ctrl(), AddTransition),
    (k(Key::D).shift(), AddTransition),
    (k(Key::G).ctrl(), Group),
    (k(Key::G).ctrl().shift(), Ungroup),
    (k(Key::R).ctrl(), ShowProperties),
    (k(Key::Num5).shift().main(), ShowProperties),
    (k(Key::ArrowLeft).alt(), NudgeFrameLeft),
    (k(Key::ArrowRight).alt(), NudgeFrameRight),
    (k(Key::ArrowLeft).alt().shift(), NudgeFiveLeft),
    (k(Key::ArrowRight).alt().shift(), NudgeFiveRight),
    (k(Key::ArrowUp).alt(), EventsTrackUp),
    (k(Key::ArrowDown).alt(), EventsTrackDown),
    // Tools
    (k(Key::V), NormalTool),
    (k(Key::C), ToolRazor),
    (k(Key::B), Ripple),
    (k(Key::N), ToolSlide),
    (k(Key::U), ToolSlide),
    (k(Key::Y), ToolSlip),
    (k(Key::R), ToolStretch),
    (k(Key::P), ToolEnvelope),
    (k(Key::Z), ToolZoom),
    (k(Key::T), InsertTitle),
    (k(Key::S), Snapping),
    // View
    (k(Key::Equals), ZoomIn),
    (k(Key::Minus), ZoomOut),
    (k(Key::Backslash), ZoomAll),
    (k(Key::Equals).ctrl(), TallerTracks),
    (k(Key::Minus).ctrl(), ShorterTracks),
    (k(Key::Equals).shift(), DefaultTrackHeights),
    (k(Key::Backtick).ctrl(), FullScreen),
    (k(Key::F11), FullScreen),
    (k(Key::E).ctrl().shift(), SavePhoto),
    (k(Key::Minus).shift(), MinimizeTracks),
    (k(Key::Num0).shift().main(), Cameras),
    (k(Key::Num1).shift().main(), ShowMedia),
    (k(Key::Num6).shift().main(), ShowMixer),
    (k(Key::Num9).shift().main(), ShowMixer),
    (k(Key::Num7).shift().main(), ShowVideoFx),
    // File
    (k(Key::N).ctrl().alt(), NewProject),
    (k(Key::N).ctrl(), NewTimeline),
    (k(Key::W).ctrl().shift(), CloseProject),
    (k(Key::M).ctrl(), Export),
    (k(Key::K).ctrl().alt(), Help),
    // Source viewer
    (k(Key::Comma), SourceInsert),
    (k(Key::Period), SourcePlace),
];

const RESOLVE: &[(Chord, Cmd)] = &[
    (k(Key::Space), PlayPause),
    (k(Key::Slash), PreviewCursor),
    (k(Key::Slash).alt(), PlayFromStart),
    (k(Key::Slash).ctrl(), Loop),
    (k(Key::ArrowLeft).shift(), SecondLeft),
    (k(Key::ArrowRight).shift(), SecondRight),
    (k(Key::ArrowUp), EditPointLeft),
    (k(Key::ArrowDown), EditPointRight),
    (k(Key::ArrowUp).shift(), MarkerLeft),
    (k(Key::ArrowDown).shift(), MarkerRight),
    (k(Key::Home), ProjectStart),
    (k(Key::End), ProjectEnd),
    (k(Key::I).shift(), SelectionStart),
    (k(Key::O).shift(), SelectionEnd),
    (k(Key::X), RegionOnClips),
    (k(Key::A).shift(), RegionOnClips),
    (k(Key::X).alt(), RegionClear),
    // Cuts
    (k(Key::B).ctrl(), Split),
    (k(Key::Backslash).ctrl(), Split),
    (k(Key::OpenBracket).ctrl().shift(), CutBefore),
    (k(Key::CloseBracket).ctrl().shift(), CutAfter),
    (k(Key::OpenBracket).shift(), TrimStartToCursor),
    (k(Key::CloseBracket).shift(), TrimEndToCursor),
    (k(Key::V), EdgeNearest),
    (k(Key::E), EdgeToCursor),
    (k(Key::Backspace), Delete),
    (k(Key::Delete), RippleDelete),
    (k(Key::Backspace).shift(), RippleDelete),
    (k(Key::V).alt(), PasteSettings),
    (k(Key::D), TurnOff),
    (k(Key::V).shift(), SelectUnderCursor),
    (k(Key::Y), SelectForward),
    (k(Key::Y).alt(), SelectForwardAll),
    (k(Key::T).ctrl(), AddTransition),
    (k(Key::D).ctrl(), ShowProperties),
    (k(Key::R).ctrl(), ShowProperties),
    (k(Key::Num9).ctrl(), ShowProperties),
    (k(Key::Comma), NudgeFrameLeft),
    (k(Key::Period), NudgeFrameRight),
    (k(Key::Comma).shift(), NudgeFiveLeft),
    (k(Key::Period).shift(), NudgeFiveRight),
    (k(Key::ArrowUp).alt(), EventsTrackUp),
    (k(Key::ArrowDown).alt(), EventsTrackDown),
    // Tools
    (k(Key::A), NormalTool),
    (k(Key::B), ToolRazor),
    (k(Key::T), Ripple),
    (k(Key::S), ToolSlip),
    (k(Key::S).shift(), ToolSlide),
    (k(Key::R), ToolSelection),
    (k(Key::N), Snapping),
    // View
    (k(Key::Equals).ctrl(), ZoomIn),
    (k(Key::Minus).ctrl(), ZoomOut),
    (k(Key::Z).shift(), ZoomAll),
    (k(Key::Num2).shift().main(), ShowMedia),
    (k(Key::Num6).ctrl(), ShowVideoFx),
    (k(Key::Num6).shift().main(), ShowColor),
    (k(Key::Num7).shift().main(), ShowMixer),
    (k(Key::F).ctrl(), FullScreen),
    (k(Key::W).ctrl().shift(), ShowScopes),
    // File
    (k(Key::N).ctrl(), NewTimeline),
    (k(Key::Num9).shift().main(), ProjectProperties),
    (k(Key::E).ctrl(), Export),
    (k(Key::Num8).shift().main(), Export),
    (k(Key::K).ctrl().alt(), Help),
    // Source viewer
    (k(Key::F9), SourceInsert),
    (k(Key::F10), SourcePlace),
    (k(Key::F12).shift(), SourceEnd),
];

const CAPCUT: &[(Chord, Cmd)] = &[
    (k(Key::Space), PlayPause),
    (k(Key::ArrowLeft).shift(), FiveFramesLeft),
    (k(Key::ArrowRight).shift(), FiveFramesRight),
    (k(Key::ArrowUp), EditPointLeft),
    (k(Key::ArrowDown), EditPointRight),
    (k(Key::Home), ProjectStart),
    (k(Key::End), ProjectEnd),
    (k(Key::X).shift(), RegionOnClips),
    (k(Key::X).alt(), RegionClear),
    // Cuts
    (k(Key::B).ctrl(), Split),
    (k(Key::B).ctrl().shift(), SplitAll),
    (k(Key::Q), CutBefore),
    (k(Key::W), CutAfter),
    (k(Key::Delete), Delete),
    (k(Key::Backspace), Delete),
    (k(Key::D).ctrl().shift(), RippleDelete),
    (k(Key::D).ctrl(), Duplicate),
    (k(Key::V), TurnOff),
    (k(Key::G).ctrl(), Group),
    (k(Key::G).ctrl().shift(), Ungroup),
    (k(Key::G).alt(), Nest),
    (k(Key::R).ctrl(), ShowProperties),
    (k(Key::ArrowLeft).alt(), NudgeFrameLeft),
    (k(Key::ArrowRight).alt(), NudgeFrameRight),
    (k(Key::ArrowUp).ctrl(), EventsTrackUp),
    (k(Key::ArrowDown).ctrl(), EventsTrackDown),
    // Tools
    (k(Key::A), NormalTool),
    (k(Key::B), ToolRazor),
    (k(Key::P), Ripple),
    (k(Key::N), Snapping),
    (k(Key::T).ctrl(), InsertTitle),
    (k(Key::M), Mute),
    // View
    (k(Key::Equals).ctrl(), ZoomIn),
    (k(Key::Minus).ctrl(), ZoomOut),
    (k(Key::Z).shift(), ZoomAll),
    (k(Key::F).ctrl().shift(), FullScreen),
    (k(Key::F11), FullScreen),
];

/// Where a command goes when the profile takes its Vegas keys: with Alt when it can.
const SPARE: &[(Chord, Cmd)] = &[
    (k(Key::Enter).shift(), PlayStop),
    (k(Key::B).ctrl().alt(), ClearRamPreview),
    (k(Key::Backspace).ctrl(), PreviousRegion),
    (k(Key::J).ctrl(), GoTo),
    (k(Key::I).shift(), SelectionStart),
    (k(Key::O).shift(), SelectionEnd),
    (k(Key::ArrowDown).ctrl().alt(), CursorToPlayback),
    (k(Key::M).shift(), Marker),
    (k(Key::T).ctrl().alt(), TrimToRegion),
    (k(Key::OpenBracket).ctrl().alt(), RegionPrevSelected),
    (k(Key::CloseBracket).ctrl().alt(), RegionNextSelected),
    (k(Key::Equals).alt().shift(), PitchUp),
    (k(Key::Minus).alt().shift(), PitchDown),
    (k(Key::Equals).ctrl().alt(), PitchCentUp),
    (k(Key::Minus).ctrl().alt(), PitchCentDown),
    (k(Key::Equals).ctrl().alt().shift(), PitchOctaveUp),
    (k(Key::Minus).ctrl().alt().shift(), PitchOctaveDown),
    (k(Key::Z).alt(), Mute),
    (k(Key::Z).alt().shift(), MuteOnly),
    (k(Key::S).alt(), Solo),
    (k(Key::S).alt().shift(), SoloOnly),
    (k(Key::V).alt(), VolumeEnvelope),
    (k(Key::V).ctrl().alt(), VolumeEnvelope),
    (k(Key::V).alt().shift(), RemoveVolumeEnvelope),
    (k(Key::P).alt(), BalanceEnvelope),
    (k(Key::P).alt().shift(), RemoveBalanceEnvelope),
    (k(Key::C).ctrl().alt(), Cameras),
    (k(Key::ArrowUp).ctrl().alt(), ZoomInLarge),
    (k(Key::ArrowDown).ctrl().alt(), ZoomOutLarge),
    (k(Key::Backslash).alt(), ZoomFrames),
    (k(Key::Backslash).ctrl(), CenterCursor),
    (k(Key::ArrowUp).ctrl().alt().shift(), WaveformsTaller),
    (k(Key::ArrowDown).ctrl().alt().shift(), WaveformsShorter),
    (k(Key::W).alt(), ToggleWaveforms),
    (k(Key::Num3).ctrl().alt(), ShowColor),
    (k(Key::N).ctrl().alt(), NewProject),
    (k(Key::T).alt().shift(), NextTake),
    (k(Key::R).ctrl().alt(), Record),
    (k(Key::F).ctrl().alt(), Find),
    (k(Key::F).ctrl().alt(), FolderTracks),
    (k(Key::E).alt().shift(), ToggleEnvelopes),
    (k(Key::B).alt(), ToggleBuses),
];

/// The profile, and what was changed in each.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Choice {
    pub profile: Profile,
    changes: Vec<(Profile, Cmd, Vec<Chord>)>,
}

impl Choice {
    /// Those of a profile, as they are.
    pub fn of(profile: Profile) -> Choice {
        Choice { profile, ..Default::default() }
    }

    /// The shortcuts it gives: those of the profile, with its changes.
    pub fn table(&self) -> Table {
        let mut all: Vec<(Chord, Cmd)> = Vec::new();
        for (_, cmd, keys) in self.changes.iter().filter(|c| c.0 == self.profile) {
            for key in keys {
                if !taken(&all, (*key, *cmd)) {
                    all.push((*key, *cmd));
                }
            }
        }
        let rest = self.profile.table().into_iter().filter(|b| b.0.is_fixed() || !(self.changed(b.1) || taken(&all, *b)));
        let rest: Vec<_> = rest.collect();
        all.extend(rest);
        Table::new(all)
    }

    /// The keys of a command, the fixed ones last.
    pub fn keys(&self, cmd: Cmd) -> Vec<Chord> {
        self.table().iter().filter(|b| b.1 == cmd).map(|b| b.0).collect()
    }

    pub fn changed(&self, cmd: Cmd) -> bool {
        self.changes.iter().any(|c| (c.0, c.1) == (self.profile, cmd))
    }

    /// How many commands were changed in this profile.
    pub fn count(&self) -> usize {
        self.changes.iter().filter(|c| c.0 == self.profile).count()
    }

    /// Who has this key, for what `cmd` is used in.
    pub fn owner(&self, chord: Chord, cmd: Cmd) -> Option<Cmd> {
        self.table().iter().find(|b| b.0.meets(chord) && in_viewer(b.1) == in_viewer(cmd)).map(|b| b.1)
    }

    fn set(&mut self, cmd: Cmd, mut keys: Vec<Chord>) {
        keys.retain(|c| !c.is_fixed());
        self.changes.retain(|c| (c.0, c.1) != (self.profile, cmd));
        let first: Vec<Chord> = self.profile.table().iter().filter(|b| b.1 == cmd && !b.0.is_fixed()).map(|b| b.0).collect();
        if keys != first {
            self.changes.push((self.profile, cmd, keys));
        }
    }

    /// Gives `chord` to `cmd`, in place of `old` or beside its other keys. Another command that had
    /// it loses it.
    pub fn give(&mut self, cmd: Cmd, chord: Chord, old: Option<Chord>) {
        let mut keys = self.keys(cmd);
        if let Some(other) = self.owner(chord, cmd)
            && other != cmd
        {
            let left = self.keys(other).into_iter().filter(|c| !c.meets(chord)).collect();
            self.set(other, left);
        }
        keys.retain(|c| Some(*c) == old || !c.meets(chord));
        match keys.iter_mut().find(|c| Some(**c) == old) {
            Some(place) => *place = chord,
            None => keys.push(chord),
        }
        self.set(cmd, keys);
    }

    /// What Space does when it stops playback: stays there, or goes back to where playback started.
    pub fn set_pause(&mut self, stays: bool) {
        let (cmd, space) = (if stays { PlayPause } else { PlayStop }, k(Key::Space));
        self.give(cmd, space, None);
        // First: it is the key menus show.
        let mut keys = self.keys(cmd);
        keys.sort_by_key(|c| *c != space);
        self.set(cmd, keys);
    }

    pub fn remove(&mut self, cmd: Cmd, chord: Chord) {
        let left = self.keys(cmd).into_iter().filter(|c| *c != chord).collect();
        self.set(cmd, left);
    }

    /// The keys of the profile again: for a command (what took them loses them), or for all of them.
    pub fn reset(&mut self, cmd: Option<Cmd>) {
        let Some(cmd) = cmd else {
            self.changes.retain(|c| c.0 != self.profile);
            return;
        };
        self.changes.retain(|c| (c.0, c.1) != (self.profile, cmd));
        for (chord, _) in self.profile.table().into_iter().filter(|b| b.1 == cmd && !b.0.is_fixed()) {
            if let Some(other) = self.owner(chord, cmd).filter(|o| *o != cmd) {
                self.remove_from(other, chord);
            }
        }
    }

    fn remove_from(&mut self, other: Cmd, chord: Chord) {
        let left = self.keys(other).into_iter().filter(|c| !c.meets(chord)).collect();
        self.set(other, left);
    }

    /// The lines of the preferences.
    pub fn write(&self) -> String {
        let mut text = format!("touches={}\n", self.profile.id());
        for profile in Profile::ALL {
            let changes = self.changes.iter().filter(|c| c.0 == profile);
            let changes: Vec<String> = changes.map(|(_, cmd, keys)| format!("{}:{}", cmd.id(), keys.iter().map(|c| c.write()).collect::<Vec<_>>().join(","))).collect();
            if !changes.is_empty() {
                text += &format!("touches_{}={}\n", profile.id(), changes.join(";"));
            }
        }
        text
    }

    /// Reads one of these lines, cut at its `=`: whether it was one. What this version does not know
    /// is left out.
    pub fn read(&mut self, name: &str, value: &str) -> bool {
        if name == "touches" {
            self.profile = Profile::from_id(value.trim()).unwrap_or_default();
            return true;
        }
        let Some(profile) = name.strip_prefix("touches_").and_then(Profile::from_id) else { return false };
        for change in value.trim().split(';') {
            let Some((id, keys)) = change.split_once(':') else { continue };
            let Some(cmd) = Cmd::ALL.iter().copied().find(|c| c.id() == id) else { continue };
            let keys = keys.split(',').filter_map(Chord::read).filter(|c| !c.is_fixed()).collect();
            self.changes.retain(|c| (c.0, c.1) != (profile, cmd));
            self.changes.push((profile, cmd, keys));
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_key_is_given_twice_and_none_is_lost() {
        for profile in Profile::ALL {
            let all = profile.table();
            for (i, a) in all.iter().enumerate() {
                assert!(!taken(&all[i + 1..], *a), "{profile:?}: {} is given twice, once to {:?}", a.0.label(), a.1);
            }
            // The tables themselves hold no key twice either: one of the two would be ignored.
            for (i, a) in profile.keys().0.iter().enumerate() {
                assert!(!taken(&profile.keys().0[i + 1..], *a), "{profile:?}: {} is written twice", a.0.label());
            }
            // What Vegas has on the keyboard stays there, but the next and the previous tool: the
            // tools have keys of their own.
            let lost: Vec<Cmd> = VEGAS.iter().map(|b| b.1).filter(|c| !all.iter().any(|b| b.1 == *c)).collect();
            assert!(lost.iter().all(|c| matches!(c, NextTool | PrevTool)), "{profile:?}: no key for {lost:?}");
            // Those that mean the same everywhere.
            for b in VEGAS.iter().filter(|b| b.0.is_fixed()) {
                assert!(all.contains(b), "{profile:?}: {} moved", b.0.label());
            }
            assert!(all.iter().filter(|b| b.0.is_fixed()).all(|b| VEGAS.contains(b)), "{profile:?} moves a fixed key");
        }
    }

    #[test]
    fn each_profile_answers_as_its_editor_does() {
        let does = |profile: Profile, chord: Chord| profile.table().into_iter().find(|b| b.0.meets(chord) && !in_viewer(b.1)).map(|b| b.1);
        let split = [k(Key::S), k(Key::K).ctrl(), k(Key::B).ctrl(), k(Key::B).ctrl()];
        for (profile, chord) in Profile::ALL.into_iter().zip(split) {
            assert_eq!(does(profile, chord), Some(Split), "{profile:?}");
        }
        use Profile::*;
        assert_eq!((does(Vegas, k(Key::Space)), does(Premiere, k(Key::Space))), (Some(PlayStop), Some(PlayPause)));
        assert_eq!((does(Premiere, k(Key::Q)), does(CapCut, k(Key::W)), does(Vegas, k(Key::Q))), (Some(CutBefore), Some(CutAfter), Some(Loop)));
        assert_eq!((does(Resolve, k(Key::Delete)), does(Resolve, k(Key::Backspace)), does(Premiere, k(Key::Delete))), (Some(RippleDelete), Some(Delete), Some(Delete)));
        assert_eq!((does(Premiere, k(Key::Delete).shift()), does(Vegas, k(Key::Delete).shift())), (Some(RippleDelete), Some(Cut)));
        // A clip turned off, and only some settings pasted.
        let off = [k(Key::E).shift(), k(Key::E).shift(), k(Key::D), k(Key::V)];
        let settings = [k(Key::V).ctrl().alt(), k(Key::V).ctrl().alt(), k(Key::V).alt(), k(Key::V).ctrl().alt()];
        for (profile, (off, settings)) in Profile::ALL.into_iter().zip(off.into_iter().zip(settings)) {
            assert_eq!((does(profile, off), does(profile, settings)), (Some(TurnOff), Some(PasteSettings)), "{profile:?}");
        }
        // Keys these editors use for what Rustyveg does not do: nothing happens.
        assert_eq!((does(Resolve, k(Key::D).shift()), does(CapCut, k(Key::X)), does(CapCut, k(Key::S))), (None, None, None));
        // The numeric keypad moves the clips in all of them.
        assert!(Profile::ALL.iter().all(|p| does(*p, k(Key::Num1).pad()) == Some(NudgeFrameLeft)));
    }

    #[test]
    fn a_key_given_is_taken_from_the_one_that_had_it() {
        let mut c = Choice::of(Profile::Vegas);
        c.give(Split, k(Key::M), None);
        assert_eq!((c.keys(Split), c.keys(Marker), c.count()), (vec![k(Key::S), k(Key::M)], vec![], 2));
        // In place of another.
        c.give(Split, k(Key::B), Some(k(Key::S)));
        assert_eq!(c.keys(Split), [k(Key::B), k(Key::M)]);
        // The marker takes its key back; the cut keeps the other.
        c.reset(Some(Marker));
        assert_eq!((c.keys(Split), c.keys(Marker), c.changed(Marker)), (vec![k(Key::B)], vec![k(Key::M)], false));
        // A key given twice to the same command is there once.
        c.give(Split, k(Key::B), None);
        assert_eq!(c.keys(Split), [k(Key::B)]);
        // The source viewer has its own: M stays the marker's on the timeline.
        c.give(SourcePlace, k(Key::S), Some(k(Key::A)));
        assert_eq!((c.keys(SourcePlace), c.keys(SourceKeep), c.keys(Marker)), (vec![k(Key::S)], vec![k(Key::M)], vec![k(Key::M)]));
        // Without a key, then as at first.
        c.remove(Split, k(Key::B));
        assert!(c.keys(Split).is_empty() && c.changed(Split));
        c.reset(None);
        assert_eq!(c, Choice::of(Profile::Vegas));
        // The fixed keys of a command stay beside those it is given.
        c.give(Undo, k(Key::U).ctrl(), None);
        assert!(c.keys(Undo).contains(&k(Key::Z).ctrl()) && c.keys(ClearGroup).is_empty());
        // Each profile has its own changes.
        c.profile = Profile::Premiere;
        assert_eq!((c.count(), c.keys(Split)), (0, vec![k(Key::K).ctrl()]));
    }

    #[test]
    fn space_stays_or_goes_back() {
        for profile in Profile::ALL {
            let first = Choice::of(profile);
            let stayed = profile != Profile::Vegas;
            let mut c = first.clone();
            c.set_pause(stayed);
            assert_eq!(c, first, "{profile:?}: as it already was");
            c.set_pause(!stayed);
            let (now, not) = if stayed { (PlayStop, PlayPause) } else { (PlayPause, PlayStop) };
            assert_eq!((c.keys(now)[0], c.keys(not).contains(&k(Key::Space))), (k(Key::Space), false), "{profile:?}");
            // Its other keys stay.
            assert!(first.keys(now).iter().all(|key| c.keys(now).contains(key)));
            c.set_pause(stayed);
            assert_eq!(c, first, "{profile:?}: and back");
        }
        // Space was given to something else: it comes back to playback.
        let mut c = Choice::of(Profile::Vegas);
        c.give(Marker, k(Key::Space), None);
        c.set_pause(true);
        assert_eq!((c.keys(Marker), c.keys(PlayPause)[0]), (vec![k(Key::M)], k(Key::Space)));
    }

    #[test]
    fn the_changes_are_kept_and_read_again() {
        let mut c = Choice::of(Profile::Vegas);
        c.give(Loop, k(Key::Num4).pad().ctrl(), None);
        c.remove(Split, k(Key::S));
        c.profile = Profile::CapCut;
        c.give(Marker, k(Key::F6), Some(k(Key::M).shift()));
        let read = |text: &str| {
            let mut c = Choice::default();
            for (name, value) in text.lines().filter_map(|l| l.split_once('=')) {
                assert!(c.read(name, value));
            }
            c
        };
        assert_eq!(read(&c.write()), c);
        assert_eq!(read(&Choice::of(Profile::Resolve).write()), Choice::of(Profile::Resolve));
        // From another version, or damaged: what is known is kept.
        let odd = read("touches=avid\ntouches_vegas=Teleport:X;Split:hyper+Q,B,ctrl+C;;Loop\n");
        assert_eq!((odd.profile, odd.keys(Split), odd.keys(Copy).len()), (Profile::Vegas, vec![k(Key::B)], 2));
        assert!(!Choice::default().read("touches_avid", "Split:B") && !Choice::default().read("proxys", "1"));
    }
}
