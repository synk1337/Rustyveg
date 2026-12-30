//! The programs an edit goes to: the file each of them opens, how to open it there, and what that file
//! can say. The rest is rendered ([`bake`](super::bake)).

use std::path::Path;

use rveg_core::i18n::{n_, tr};
use rveg_core::{PluginRef, tr};

use super::names;
use crate::model::BlendMode;

/// A program an edit is for.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Program {
    CapCut,
    Premiere,
    Resolve,
    FinalCut,
    Vegas,
    Filmora,
    Kdenlive,
    Avid,
    /// Any other one: it gets finished clips.
    Other,
}

/// What an edit is written as.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Form {
    /// A project of CapCut, in its folder.
    CapCut,
    /// The XML of Final Cut Pro 7.
    Fcp7,
    /// That of Final Cut Pro.
    Fcpx,
    /// OpenTimelineIO.
    Otio,
    /// An edit decision list: the cuts only.
    Edl,
    /// A folder of finished clips, one for each cut.
    Clips,
}

impl Program {
    pub const ALL: [Program; 9] = [Program::CapCut, Program::Premiere, Program::Resolve, Program::FinalCut, Program::Vegas, Program::Filmora, Program::Kdenlive, Program::Avid, Program::Other];

    pub fn name(self) -> &'static str {
        match self {
            Program::CapCut => "CapCut",
            Program::Premiere => "Premiere Pro",
            Program::Resolve => "DaVinci Resolve",
            Program::FinalCut => "Final Cut Pro",
            Program::Vegas => "VEGAS Pro",
            Program::Filmora => "Filmora",
            Program::Kdenlive => "Kdenlive",
            Program::Avid => "Avid Media Composer",
            Program::Other => tr!("Another program"),
        }
    }

    /// What it is called where words are typed: in the preferences, on the command line.
    pub fn key(self) -> &'static str {
        match self {
            Program::CapCut => "capcut",
            Program::Premiere => "premiere",
            Program::Resolve => "resolve",
            Program::FinalCut => "finalcut",
            Program::Vegas => "vegas",
            Program::Filmora => "filmora",
            Program::Kdenlive => "kdenlive",
            Program::Avid => "avid",
            Program::Other => "other",
        }
    }

    pub fn of_key(key: &str) -> Option<Program> {
        Program::ALL.into_iter().find(|p| p.key().eq_ignore_ascii_case(key.trim()))
    }

    /// What it opens, the best first.
    pub fn forms(self) -> &'static [Form] {
        match self {
            Program::CapCut => &[Form::CapCut, Form::Clips],
            Program::Premiere | Program::Resolve | Program::Vegas => &[Form::Fcp7, Form::Edl, Form::Clips],
            Program::FinalCut => &[Form::Fcpx, Form::Clips],
            Program::Filmora => &[Form::Fcp7, Form::Clips],
            Program::Kdenlive => &[Form::Otio, Form::Clips],
            Program::Avid => &[Form::Otio, Form::Edl, Form::Clips],
            Program::Other => &[Form::Clips, Form::Fcp7, Form::Edl],
        }
    }

    /// How to open there what was written.
    pub fn how(self, form: Form) -> &'static str {
        tr(match (self, form) {
            (Program::CapCut, Form::Clips) => n_("In CapCut, start a project, import the whole folder, select the numbered clips and drag them to the timeline: they go one after the other. Then put the sounds at the very beginning."),
            (_, Form::CapCut) => n_("In CapCut, go back to its first page: the project is there, among the others."),
            (_, Form::Clips) => n_("Import the folder, put the numbered clips one after the other, then the sounds at the very beginning."),
            (Program::Premiere, _) => n_("In Premiere Pro: File › Import."),
            (Program::Resolve, _) => n_("In DaVinci Resolve: File › Import › Timeline."),
            (Program::FinalCut, _) => n_("In Final Cut Pro: File › Import › XML. If it does not find the files on that Mac, File › Relink Files lets you show where they are."),
            (Program::Vegas, _) => n_("In VEGAS Pro: File › Import."),
            (Program::Filmora, _) => n_("In Filmora: File › Import Media › Import Timeline XML."),
            (Program::Kdenlive, _) => n_("In Kdenlive (25.04 or later): File › OpenTimelineIO Import."),
            (Program::Avid, _) => n_("In Media Composer (2025.6 or later): File › Input › Import Media."),
            (Program::CapCut | Program::Other, _) => n_("Look for “Import” in the File menu of the other program."),
        })
    }
}

impl Form {
    /// What it is called in the files of the editor.
    pub fn key(self) -> &'static str {
        match self {
            Form::CapCut => "capcut",
            Form::Fcp7 => "fcp7",
            Form::Fcpx => "fcpx",
            Form::Otio => "otio",
            Form::Edl => "edl",
            Form::Clips => "clips",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Form::CapCut => tr!("A CapCut project"),
            Form::Fcp7 | Form::Fcpx => tr!("The edit, in XML"),
            Form::Otio => tr!("The edit, in OTIO"),
            Form::Edl => tr!("The cuts only, in EDL"),
            Form::Clips => tr!("Finished clips"),
        }
    }

    /// What one gets with it.
    pub fn note(self) -> &'static str {
        match self {
            Form::CapCut => tr!("The tracks, the cuts, the frame, the speeds, the fades, the volumes and the texts are there to go on with."),
            Form::Fcp7 | Form::Fcpx => tr!("The tracks, the cuts, the frame, the speeds, the fades and the volumes are there to go on with."),
            Form::Otio => tr!("The tracks, the cuts and the crossfades are there to go on with."),
            Form::Edl => tr!("Only the cuts, the crossfades and the speeds, one list for each video track."),
            Form::Clips => tr!("One video for each cut, exactly as it is here, and the sounds beside: any program can take them, on a phone too."),
        }
    }

    /// The ending of its file; `None`: it is a folder.
    pub fn extension(self) -> Option<&'static str> {
        match self {
            Form::Fcp7 => Some("xml"),
            Form::Fcpx => Some("fcpxml"),
            Form::Otio => Some("otio"),
            Form::Edl => Some("edl"),
            Form::CapCut | Form::Clips => None,
        }
    }

    /// That of the file at `path`, by its name.
    pub fn of(path: &Path) -> Option<Form> {
        let ending = path.extension()?.to_str()?;
        [Form::Fcp7, Form::Fcpx, Form::Otio, Form::Edl].into_iter().find(|f| f.extension().is_some_and(|e| e.eq_ignore_ascii_case(ending)))
    }

    /// Whether what it cannot say is worth being rendered.
    pub fn renders(self) -> bool {
        !matches!(self, Form::Edl | Form::Clips)
    }

    /// Whether the texts can go otherwise than in the pictures.
    pub fn has_texts(self) -> bool {
        self == Form::Clips || self.renders() && self.skills().texts
    }

    pub(super) fn skills(self) -> Skills {
        match self {
            Form::CapCut => Skills {
                nested: false,
                spaces: true,
                frozen: false,
                backward: false,
                steady: (0.1, 100.0),
                ramps: Some((0.1, 10.0)),
                crops_move: false,
                bends: true,
                flips: true,
                stretches: true,
                pans: false,
                films_heard: false,
                sounds: false,
                markers: false,
                loudest: 10.0,
                blend: |mode| super::write_capcut::blend(mode).is_some(),
                passage: |look, edge| !edge && super::write_capcut::transition(Some(look)).is_some(),
                ..FCP7
            },
            Form::Fcp7 => FCP7,
            Form::Fcpx => Skills { texts: true, flips: true, stretches: true, pans: false, blend: |mode| super::write_fcpx::blend(mode).is_some(), passage: |look, _| look.plugin == "rveg.crossfade", ..FCP7 },
            Form::Otio | Form::Clips => Skills {
                nested: false,
                looks: false,
                texts: false,
                sounds: false,
                // How a speed is counted there is not said the same way by all.
                steady: (1.0, 1.0),
                frozen: false,
                backward: false,
                ramps: None,
                pans: false,
                blend: |_| false,
                passage: |look, edge| !edge && look.plugin == "rveg.crossfade",
                ..FCP7
            },
            Form::Edl => LIST,
        }
    }
}

/// What a file can say.
#[derive(Copy, Clone, Debug)]
pub struct Skills {
    /// It is an edit decision list.
    pub list: bool,
    /// A timeline inside another one.
    pub nested: bool,
    /// The place, the size and the opacity of a picture, its fades, the volume of a sound.
    pub looks: bool,
    pub texts: bool,
    /// The space between the letters and between the lines of a text.
    pub spaces: bool,
    /// Settings that move, in a clip that starts anywhere in its media, at any speed.
    pub moves: bool,
    pub crops_move: bool,
    /// Handles between the points of what moves.
    pub bends: bool,
    /// A picture that stays, a clip that goes backward.
    pub frozen: bool,
    pub backward: bool,
    /// The slowest and the fastest, when the speed stays the same, and when it changes (`None`: it cannot).
    pub steady: (f64, f64),
    pub ramps: Option<(f64, f64)>,
    pub flips: bool,
    /// A picture wider or narrower than it is.
    pub stretches: bool,
    pub pans: bool,
    /// The sound of a film without its picture.
    pub films_heard: bool,
    /// A sound that is not the first one of its file.
    pub sounds: bool,
    pub markers: bool,
    /// What a sound can be multiplied by.
    pub loudest: f64,
    pub blend: fn(BlendMode) -> bool,
    /// A transition: between two clips, or at the edge of one alone.
    pub passage: fn(&PluginRef, bool) -> bool,
}

/// What the XML of Final Cut Pro 7 says.
pub const FCP7: Skills = Skills {
    list: false,
    nested: true,
    looks: true,
    texts: true,
    spaces: false,
    moves: true,
    crops_move: true,
    bends: false,
    frozen: true,
    backward: true,
    steady: (0.0, f64::MAX),
    ramps: Some((f64::MIN, f64::MAX)),
    flips: false,
    stretches: false,
    pans: true,
    films_heard: true,
    sounds: true,
    markers: true,
    // +12 dB.
    loudest: 3.98107,
    blend: |_| true,
    passage: |look, _| names::said(look).is_some(),
};

/// What an edit decision list says.
pub const LIST: Skills = Skills { list: true, nested: false, passage: |look, _| names::wipe_code(look).is_some(), ..FCP7 };
