//! What an edit made elsewhere had that did not come along.

use std::collections::BTreeMap;

use rveg_core::{tr, trn};

/// What was left out or replaced, and how many times.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Report {
    /// By their names, in the language of the program they come from.
    pub effects: BTreeMap<String, usize>,
    pub transitions: BTreeMap<String, usize>,
    pub generators: BTreeMap<String, usize>,
    /// Files that are nowhere to be found.
    pub missing: usize,
    /// Titles whose words could not be read.
    pub wordless: usize,
    /// Titles whose words are there, not their look.
    pub titles: usize,
    /// Pictures larger than the output, shown whole for want of knowing better.
    pub fitted: usize,
    /// Clips that played one side of a stereo sound.
    pub sides: usize,
    /// The number of frames per second had to be guessed.
    pub guessed_rate: Option<f64>,
}

/// Counts one more `name`.
pub fn count(of: &mut BTreeMap<String, usize>, name: &str) {
    let name = name.trim();
    *of.entry(if name.is_empty() { "?".to_owned() } else { name.chars().take(60).collect() }).or_default() += 1;
}

/// "Glow (3), Lumetri Color": the most used first.
fn listed(of: &BTreeMap<String, usize>) -> String {
    const MOST: usize = 12;
    let mut names: Vec<(&String, usize)> = of.iter().map(|(name, n)| (name, *n)).collect();
    names.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    let mut out: Vec<String> = names.iter().take(MOST).map(|(name, n)| if *n > 1 { format!("{name} ({n})") } else { (*name).clone() }).collect();
    if names.len() > MOST {
        out.push("…".to_owned());
    }
    out.join(", ")
}

impl Report {
    pub fn is_empty(&self) -> bool {
        *self == Report::default()
    }

    /// One sentence for each thing to know, what needs a hand first.
    pub fn lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut say = |n: usize, line: &dyn Fn(usize) -> String| {
            if n > 0 {
                out.push(line(n));
            }
        };
        say(self.missing, &|n| trn!("{n} file was not found: its clips are in place and wait for it.", "{n} files were not found: their clips are in place and wait for them.", n));
        say(self.effects.len(), &|_| tr!("Effects left out, they belong to the other program: {names}", names = listed(&self.effects)));
        say(self.transitions.len(), &|_| tr!("Transitions replaced by a crossfade: {names}", names = listed(&self.transitions)));
        say(self.generators.len(), &|_| tr!("Pictures made by the other program, left empty: {names}", names = listed(&self.generators)));
        say(self.titles, &|n| trn!("{n} title has its words, not its look.", "{n} titles have their words, not their look.", n));
        say(self.wordless, &|n| trn!("{n} title is only marked: its words are not written in this file.", "{n} titles are only marked: their words are not written in this file.", n));
        say(self.fitted, &|n| trn!("{n} clip larger than the picture is shown whole: this file does not say whether it was.", "{n} clips larger than the picture are shown whole: this file does not say whether they were.", n));
        say(self.sides, &|n| trn!("{n} clip played one side of a stereo sound: both are heard, in the middle.", "{n} clips played one side of a stereo sound: both are heard, in the middle.", n));
        if let Some(fps) = self.guessed_rate {
            out.push(tr!("This file does not say how many frames per second it counts in: {fps} were assumed.", fps = rveg_core::i18n::decimal(fps, if fps.fract() == 0.0 { 0 } else { 2 })));
        }
        out
    }
}

/// What an edit written for other programs could not say of the project.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Left {
    /// By their names here.
    pub effects: BTreeMap<String, usize>,
    /// Those that no other program has.
    pub transitions: BTreeMap<String, usize>,
    /// Pictures and sounds that are not in a file.
    pub generators: BTreeMap<String, usize>,
    /// Texts, whose words are there.
    pub titles: usize,
    /// Files that were not found: nothing is said of their size nor of their length.
    pub missing: usize,
    /// Numbered pictures, of which only the first one is named.
    pub numbered: usize,
    /// Clips wider or narrower than their picture.
    pub stretched: usize,
    /// Sound tracks that are not in the middle.
    pub pans: usize,
    /// Clips louder than these files can say.
    pub loud: usize,
    /// Clips whose sound has more than two channels.
    pub channels: usize,
    /// Its sounds are around who listens, which these files cannot say.
    pub around: bool,
    /// The sound was brought to a loudness, which these files cannot say.
    pub loudness: bool,
    /// It is an edit decision list, which knows neither the frame, nor the opacity, nor the volume.
    pub list: bool,
    /// Clips of a list whose speed changes, or that show another timeline.
    pub speeds: usize,
    pub nested: usize,
    /// How some clips mix with those under them, by its name here.
    pub blends: BTreeMap<String, usize>,
    /// It is another format that says the cuts, the crossfades and the speeds, and nothing more.
    pub bare: bool,
    /// The blur of what moves is that of the whole project: only the rendered clips have it.
    pub blur: bool,
    /// Clips that are off, where that cannot be said.
    pub off: usize,
    /// Tracks that are turned off.
    pub muted: usize,
    /// Markers, where they cannot be said.
    pub markers: usize,
}

impl Left {
    /// How many times something of a clip was lost.
    pub(super) fn lost(&self) -> usize {
        let named = [&self.effects, &self.transitions, &self.generators];
        named.iter().map(|names| names.values().sum::<usize>()).sum::<usize>() + self.blends.values().sum::<usize>() + self.stretched + self.loud + self.nested + self.speeds
    }

    /// One sentence for each thing to know, what needs a hand first.
    pub fn lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut say = |n: usize, line: &dyn Fn(usize) -> String| {
            if n > 0 {
                out.push(line(n));
            }
        };
        say(self.missing, &|n| trn!("{n} file was not found: look at its clips in the other program.", "{n} files were not found: look at their clips in the other program.", n));
        say(self.numbered, &|n| trn!("{n} image sequence is named by its first picture: import it as a sequence in the other program.", "{n} image sequences are named by their first picture: import them as sequences in the other program.", n));
        say(usize::from(self.list), &|_| tr!("An EDL only says the cuts, the crossfades and the speeds: for the frame, the opacity, the volumes and the titles, export an XML.").to_owned());
        say(self.effects.len(), &|_| tr!("Effects left out, they belong to Rustyveg: {names}", names = listed(&self.effects)));
        say(self.transitions.len(), &|_| tr!("Transitions replaced by a crossfade: {names}", names = listed(&self.transitions)));
        say(self.generators.len(), &|_| tr!("Pictures and sounds made by Rustyveg, left out: {names}", names = listed(&self.generators)));
        say(self.titles, &|n| trn!("{n} title has its words, not its look.", "{n} titles have their words, not their look.", n));
        say(usize::from(self.bare), &|_| tr!("An OTIO file only says the cuts and the crossfades: for the rest to be there too, let what the other program does not have be rendered.").to_owned());
        say(self.blends.len(), &|_| tr!("Blend modes that the other program does not have: {names}", names = listed(&self.blends)));
        say(self.nested, &|n| trn!("{n} clip shows another timeline: it is left out.", "{n} clips show another timeline: they are left out.", n));
        say(self.speeds, &|n| trn!("{n} clip changes speed along the way: it has its average speed.", "{n} clips change speed along the way: they have their average speed.", n));
        say(self.stretched, &|n| trn!("{n} clip is stretched: it keeps its proportions.", "{n} clips are stretched: they keep their proportions.", n));
        say(self.pans, &|n| trn!("{n} audio track is not in the middle: check it, few programs read it.", "{n} audio tracks are not in the middle: check them, few programs read it.", n));
        say(self.loud, &|n| trn!("{n} clip is louder than +12 dB: it stays at +12.", "{n} clips are louder than +12 dB: they stay at +12.", n));
        say(usize::from(self.loudness), &|_| tr!("The loudness is not in this file: bring the sound to its level in the other program.").to_owned());
        say(usize::from(self.around), &|_| tr!("The sound is in stereo in this file: what comes from behind, from the middle or from the low speaker is to be placed again in the other program.").to_owned());
        say(self.off, &|n| trn!("{n} clip that is off is left out.", "{n} clips that are off are left out.", n));
        say(self.muted, &|n| trn!("{n} muted track is left out.", "{n} muted tracks are left out.", n));
        say(self.markers, &|n| trn!("{n} marker stays here: this file has none.", "{n} markers stay here: this file has none.", n));
        say(usize::from(self.blur), &|_| tr!("The motion blur of the project is only on the clips that were rendered: turn it on in the other program for those that move.").to_owned());
        say(self.channels, &|n| trn!("{n} sound has more than two channels: only the first two are there.", "{n} sounds have more than two channels: only the first two are there.", n));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_report_says_only_what_there_is_to_say() {
        let mut r = Report::default();
        assert!(r.is_empty() && r.lines().is_empty());
        (0..3).for_each(|_| count(&mut r.effects, "Lumetri Color"));
        count(&mut r.effects, "Blur");
        count(&mut r.effects, " ");
        r.guessed_rate = Some(29.97);
        let lines = r.lines();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].ends_with("Lumetri Color (3), ?, Blur"), "{}", lines[0]);
        assert!(lines[1].contains("29.97") || lines[1].contains("29,97"), "{}", lines[1]);
        (0..40).for_each(|n| count(&mut r.transitions, &format!("T{n}")));
        assert!(r.lines()[1].ends_with("…"));
    }
}
