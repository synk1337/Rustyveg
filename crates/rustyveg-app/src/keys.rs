//! Keyboard shortcuts: those of Vegas Pro (default configuration), for everything Rustyveg
//! can do. A single table, [`BINDINGS`], serves both to recognize keys and to
//! display the help (F1).
//!
//! Rule followed: when Vegas uses a key for a function that Rustyveg has, the
//! key does the same thing here. Rustyveg's own shortcuts (Ctrl+I, Ctrl+E…) stay
//! on keys whose Vegas function does not exist here.
//!
//! Modifiers are compared exactly: Ctrl+S is not triggered by Ctrl+Shift+S.
//!
//! **Numeric keypad**: Vegas tells the keypad digits (move, trim) apart from those of the
//! keyboard (go to a marker), but egui mixes them up. On Windows, a keyboard hook specific to the
//! window thread (`SetWindowsHookExW`, no extra library) records where the last keystroke of
//! each digit came from.
//!
//! **AZERTY keyboard**: punctuation keys are taken at their place on a US keyboard, as egui
//! does when the key gives no known character: `[` is the ^ key, `]` the $ key, `\` the * key.
//! The top-row digits count without Shift (& = 1, é = 2…).
//!
//! **`-` and `=`**, the two keys left of Backspace: also by the sign they give, wherever it is
//! (`+` being on the key of `=`), unless it is a digit's key: the 6 of an AZERTY keyboard, which
//! gives "-", stays the 6. They are shown with what their key prints.
//!
//! **The key left of 1** (`` ` `` in the US, ² in France, ^ in Germany, \ in Italy, º in Spain,
//! ' in Brazil, Ё in Russia) is always taken by its place, whatever it types, and is shown with
//! the character printed on the user's keyboard.

use eframe::egui::{self, Key, Modifiers};
use rveg_core::i18n::{n_, tr, trc};
use rveg_core::tr;

/// Where a digit must come from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pad {
    /// From the main keyboard or the numeric keypad.
    Any,
    /// From the numeric keypad only.
    Numpad,
    /// From the main keyboard only.
    Main,
}

/// A key combination.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Chord {
    pub key: Key,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub pad: Pad,
}

const fn k(key: Key) -> Chord {
    Chord { key, ctrl: false, shift: false, alt: false, pad: Pad::Any }
}

impl Chord {
    const fn ctrl(mut self) -> Chord {
        self.ctrl = true;
        self
    }

    const fn shift(mut self) -> Chord {
        self.shift = true;
        self
    }

    const fn alt(mut self) -> Chord {
        self.alt = true;
        self
    }

    /// Numeric keypad digit.
    const fn pad(mut self) -> Chord {
        self.pad = Pad::Numpad;
        self
    }

    /// Main keyboard digit.
    const fn main(mut self) -> Chord {
        self.pad = Pad::Main;
        self
    }

    /// Displayed text: "Ctrl+Shift+Q", "Numpad 4"…
    pub fn label(self) -> String {
        let mut s = String::new();
        if self.ctrl {
            s += trc("key", "Ctrl");
            s += "+";
        }
        if self.alt {
            s += trc("key", "Alt");
            s += "+";
        }
        if self.shift {
            s += trc("key", "Shift");
            s += "+";
        }
        if self.pad == Pad::Numpad {
            s += &tr!("Numpad {key}", key = key_name(self.key));
        } else if matches!(self.key, Key::Minus | Key::Equals) {
            s += &layout::sign(self.key == Key::Equals, self.shift);
        } else {
            s += key_name(self.key);
        }
        s
    }

    fn matches(self, key: Key, physical: Option<Key>, m: Modifiers) -> bool {
        if m.ctrl != self.ctrl || m.shift != self.shift || m.alt != self.alt {
            return false;
        }
        // The top-row digits of an AZERTY keyboard give "&", "é", "\""…: egui often recognizes them
        // by their position (physical key), sometimes as another sign ("-").
        let digit = digit_of(self.key);
        let same = if self.key == Key::Backtick || physical == Some(Key::Backtick) {
            // The key left of 1 answers only to its own place (its character varies with the layout;
            // without a physical key, as in scripted checks, the character decides).
            self.key == Key::Backtick && physical.map_or(key == Key::Backtick, |p| p == Key::Backtick)
        } else if matches!(self.key, Key::Minus | Key::Equals) {
            let sign = key == self.key || (self.key == Key::Equals && key == Key::Plus);
            physical == Some(self.key) || (sign && physical.is_none_or(|p| digit_of(p).is_none()))
        } else {
            key == self.key || (digit.is_some() && physical == Some(self.key))
        };
        if !same {
            return false;
        }
        match (self.pad, digit) {
            (Pad::Numpad, Some(d)) => numpad(d),
            (Pad::Main, Some(d)) => !numpad(d),
            _ => true,
        }
    }
}

/// Name of a key (translated).
pub fn key_name(key: Key) -> &'static str {
    match key {
        Key::Space => trc("key", "Space"),
        Key::Enter => trc("key", "Enter"),
        Key::Escape => trc("key", "Esc"),
        Key::Delete => trc("key", "Delete"),
        Key::Insert => trc("key", "Insert"),
        Key::Backspace => trc("key", "Backspace"),
        Key::Home => trc("key", "Home"),
        Key::End => trc("key", "End"),
        Key::PageUp => trc("key", "Page Up"),
        Key::PageDown => trc("key", "Page Down"),
        Key::ArrowLeft => "←",
        Key::ArrowRight => "→",
        Key::ArrowUp => "↑",
        Key::ArrowDown => "↓",
        Key::OpenBracket => "[",
        Key::CloseBracket => "]",
        Key::Backslash => "\\",
        Key::Backtick => layout::left_of_one(),
        other => other.name(),
    }
}

fn digit_of(key: Key) -> Option<u8> {
    const DIGITS: [Key; 10] = [Key::Num0, Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7, Key::Num8, Key::Num9];
    DIGITS.iter().position(|d| *d == key).map(|d| d as u8)
}

/// Did the last keystroke of digit `d` come from the numeric keypad?
pub fn numpad(d: u8) -> bool {
    pad::PAD.load(std::sync::atomic::Ordering::Relaxed) & (1 << d) != 0
}

/// For automated checks: the next keystroke of digit `d` comes from the numeric
/// keypad (`true`) or from the main keyboard.
pub fn simulate_pad(d: u8, numpad: bool) {
    use std::sync::atomic::Ordering;
    if numpad {
        pad::PAD.fetch_or(1 << d, Ordering::Relaxed);
    } else {
        pad::PAD.fetch_and(!(1 << d), Ordering::Relaxed);
    }
}

/// Is the keyboard an AZERTY one (the key at the place of the US Q types A)?
pub fn azerty() -> bool {
    layout::azerty()
}

/// What the keyboard layout prints on some keys (Windows; elsewhere, a US keyboard).
#[cfg(windows)]
mod layout {
    use std::sync::OnceLock;

    const MAPVK_VSC_TO_VK: u32 = 1;
    const MAPVK_VK_TO_CHAR: u32 = 2;
    /// Scan codes: the key left of 1, and the key of the US Q.
    const SC_LEFT_OF_ONE: u32 = 0x29;
    /// …and the two keys left of Backspace.
    const SC_MINUS: u32 = 0x0C;
    const SC_EQUALS: u32 = 0x0D;
    const SC_Q: u32 = 0x10;

    #[link(name = "user32")]
    unsafe extern "system" {
        safe fn MapVirtualKeyW(code: u32, map_type: u32) -> u32;
        safe fn VkKeyScanW(c: u16) -> i16;
    }

    /// The character the key at scan code `sc` types without Shift (dead keys included).
    fn char_of(sc: u32) -> Option<char> {
        let vk = MapVirtualKeyW(sc, MAPVK_VSC_TO_VK);
        // Bit 31 marks a dead key (^, `…): the character is in the low word all the same.
        let c = MapVirtualKeyW(vk, MAPVK_VK_TO_CHAR) & 0xFFFF;
        char::from_u32(c).filter(|c| !c.is_control() && !c.is_whitespace())
    }

    /// Label of the key left of 1, as printed on the keyboard: "`", "²", "^", "\\", "º", "Ё"…
    pub fn left_of_one() -> &'static str {
        static LABEL: OnceLock<String> = OnceLock::new();
        LABEL.get_or_init(|| char_of(SC_LEFT_OF_ONE).map_or_else(|| "`".to_string(), |c| c.to_uppercase().collect()))
    }

    /// Is `c` typed without Shift, on another key than a digit's?
    fn plain(c: char) -> bool {
        let code = VkKeyScanW(c as u16);
        code != -1 && code >> 8 == 0 && !(0x30..=0x39).contains(&(code & 0xFF))
    }

    /// Label of the `-` key, or of the `=` one (`equals`), as printed on the keyboard; with Shift,
    /// they are only known by their place.
    pub fn sign(equals: bool, shift: bool) -> String {
        let (sc, signs) = if equals { (SC_EQUALS, "=+") } else { (SC_MINUS, "-") };
        let there = char_of(sc);
        let sign = signs.chars().find(|c| there == Some(*c) || (!shift && plain(*c)));
        sign.or(there).unwrap_or(if equals { '=' } else { '-' }).to_string()
    }

    pub fn azerty() -> bool {
        static AZERTY: OnceLock<bool> = OnceLock::new();
        *AZERTY.get_or_init(|| matches!(char_of(SC_Q), Some('a' | 'A')))
    }
}

#[cfg(not(windows))]
mod layout {
    pub fn left_of_one() -> &'static str {
        "`"
    }

    pub fn sign(equals: bool, _shift: bool) -> String {
        if equals { "=" } else { "-" }.into()
    }

    pub fn azerty() -> bool {
        false
    }
}

/// Installs the keyboard hook that recognizes the numeric keypad (Windows; elsewhere, nothing).
/// To call from the window thread, before opening the window.
pub fn install() {
    pad::install();
}

#[cfg(windows)]
mod pad {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicU16, Ordering};

    /// Bit `d`: the last keystroke of digit `d` came from the numeric keypad.
    pub static PAD: AtomicU16 = AtomicU16::new(0);

    const WH_KEYBOARD: i32 = 2;
    const HC_ACTION: i32 = 0;
    const VK_0: usize = 0x30;
    const VK_9: usize = 0x39;
    const VK_NUMPAD0: usize = 0x60;
    const VK_NUMPAD9: usize = 0x69;

    type HookProc = unsafe extern "system" fn(i32, usize, isize) -> isize;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn SetWindowsHookExW(id: i32, proc: HookProc, module: *mut c_void, thread: u32) -> *mut c_void;
        fn CallNextHookEx(hook: *mut c_void, code: i32, w: usize, l: isize) -> isize;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        safe fn GetCurrentThreadId() -> u32;
    }

    /// Called by Windows when the window loop removes a keyboard message from its queue,
    /// just before winit (then egui) translates it. Only records the digit that was typed.
    unsafe extern "system" fn on_key(code: i32, vk: usize, flags: isize) -> isize {
        // Bit 31 of the flags at 0: the key is down (repeats included).
        if code == HC_ACTION && (flags as u32) & 0x8000_0000 == 0 {
            match vk {
                VK_NUMPAD0..=VK_NUMPAD9 => {
                    PAD.fetch_or(1 << (vk - VK_NUMPAD0), Ordering::Relaxed);
                }
                VK_0..=VK_9 => {
                    PAD.fetch_and(!(1 << (vk - VK_0)), Ordering::Relaxed);
                }
                _ => {}
            }
        }
        // SAFETY: we pass it on as is to the next hook, as Windows requires.
        unsafe { CallNextHookEx(std::ptr::null_mut(), code, vk, flags) }
    }

    pub fn install() {
        // SAFETY: hook specific to the current thread (null module allowed in this case), `extern "system"`
        // function with the right signature, which lives as long as the program.
        unsafe {
            SetWindowsHookExW(WH_KEYBOARD, on_key, std::ptr::null_mut(), GetCurrentThreadId());
        }
    }
}

#[cfg(not(windows))]
mod pad {
    use std::sync::atomic::AtomicU16;

    pub static PAD: AtomicU16 = AtomicU16::new(0);

    pub fn install() {}
}

/// Keystrokes of `chord` in this frame's input; `repeat`: counting the repeat of a
/// held key. `consume`: remove them, so that nothing else sees them.
pub fn pressed(ctx: &egui::Context, chord: Chord, consume: bool, repeat: bool) -> usize {
    ctx.input_mut(|i| {
        let mut n = 0;
        i.events.retain(|e| match e {
            egui::Event::Key { key, physical_key, pressed: true, modifiers, repeat: r, .. } if chord.matches(*key, *physical_key, *modifiers) => {
                if repeat || !*r {
                    n += 1;
                }
                !consume
            }
            _ => true,
        });
        n
    })
}

/// Keyboard commands.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cmd {
    // File
    NewProject,
    NewProjectQuick,
    CloseProject,
    Open,
    Save,
    SaveAs,
    SaveVersion,
    ProjectProperties,
    Import,
    Export,
    OpenEdit,
    ImportSubtitles,
    ExportSubtitles,
    ExportEdit,
    AutoSubtitles,
    VerticalVersion,
    FindHighlights,
    NewFromTemplate,
    SaveTemplate,
    Help,
    // Windows
    ShowMixer,
    ShowMedia,
    ShowTransitions,
    ShowVideoFx,
    ShowAudioFx,
    ShowSounds,
    ShowTranscript,
    ShowHighlights,
    ShowTemplates,
    ShowFlare,
    ShowScopes,
    ShowProperties,
    ShowColor,
    GalleryCapture,
    /// Alt+D: waits for the next key (D or V: default layout).
    LayoutChord,
    // View
    ToggleEventButtons,
    ToggleWaveforms,
    ToggleEnvelopes,
    ZoomIn,
    ZoomOut,
    ZoomInLarge,
    ZoomOutLarge,
    ZoomFrames,
    ZoomAll,
    CenterCursor,
    TallerTracks,
    ShorterTracks,
    MinimizeTracks,
    DefaultTrackHeights,
    WaveformsTaller,
    WaveformsShorter,
    PrevTrack,
    NextTrack,
    RebuildPeaks,
    // Cursor, region
    GoTo,
    SelectionStart,
    SelectionEnd,
    ProjectStart,
    ProjectEnd,
    PreviousRegion,
    GridLeft,
    GridRight,
    FrameLeft,
    FrameRight,
    MarkerLeft,
    MarkerRight,
    EditPointLeft,
    EditPointRight,
    JogLeft,
    JogRight,
    CursorToPlayback,
    GoToMarker(u8),
    Cameras,
    RegionIn,
    RegionOut,
    RegionSelect,
    // Edit
    Cut,
    Copy,
    Paste,
    PasteInsert,
    Undo,
    Redo,
    Delete,
    SelectAll,
    SelectNone,
    Split,
    AddTransition,
    TrimToRegion,
    CursorPrevSelectedEdge,
    CursorNextSelectedEdge,
    TrimStartToCursor,
    TrimEndToCursor,
    RegionPrevSelected,
    RegionNextSelected,
    EdgeStart,
    EdgeEnd,
    EdgeExit,
    NudgeFrameLeft,
    NudgeFrameRight,
    NudgePixelLeft,
    NudgePixelRight,
    StretchFrameLeft,
    StretchFrameRight,
    EventsTrackUp,
    EventsTrackDown,
    PitchUp,
    PitchDown,
    PitchCentUp,
    PitchCentDown,
    PitchOctaveUp,
    PitchOctaveDown,
    PitchReset,
    Group,
    Ungroup,
    ClearGroup,
    SelectGroup,
    Marker,
    NextTool,
    PrevTool,
    NormalTool,
    InsertAudioTrack,
    InsertVideoTrack,
    InsertAdjustment,
    InsertTitle,
    NewTimeline,
    Nest,
    AlignSounds,
    PrevTimeline,
    NextTimeline,
    Mute,
    MuteOnly,
    Solo,
    SoloOnly,
    Snapping,
    Ripple,
    VolumeEnvelope,
    RemoveVolumeEnvelope,
    BalanceEnvelope,
    RemoveBalanceEnvelope,
    BalanceLeft,
    BalanceRight,
    // Playback
    PlayStop,
    PlayAnywhere,
    PlayFromStart,
    PlayPause,
    Stop,
    Loop,
    PreviewCursor,
    RamPreview,
    ClearRamPreview,
}

/// Help sections.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Section {
    File,
    Windows,
    View,
    Cursor,
    Edit,
    Events,
    Tracks,
    Playback,
}

impl Section {
    pub const ALL: [Section; 8] = [Section::Playback, Section::Cursor, Section::Edit, Section::Events, Section::Tracks, Section::View, Section::Windows, Section::File];

    pub fn title(self) -> &'static str {
        tr(match self {
            Section::File => n_("File"),
            // The panel commands are those of the Window menu: same title, same translation.
            Section::Windows => return rveg_core::i18n::trc("menu", "Window"),
            Section::View => n_("View"),
            Section::Cursor => n_("Cursor and region"),
            Section::Edit => n_("Edit"),
            Section::Events => n_("Events (numpad, keyboard trimming, pitch)"),
            Section::Tracks => n_("Tracks"),
            Section::Playback => n_("Playback"),
        })
    }
}

impl Cmd {
    /// Repeats while the key is held (moves, zoom, adjustments).
    pub fn repeats(self) -> bool {
        use Cmd::*;
        matches!(
            self,
            ZoomIn | ZoomOut | ZoomInLarge | ZoomOutLarge | TallerTracks | ShorterTracks | WaveformsTaller | WaveformsShorter | PrevTrack | NextTrack | GridLeft | GridRight | FrameLeft | FrameRight | MarkerLeft | MarkerRight | EditPointLeft | EditPointRight | JogLeft | JogRight | BalanceLeft | BalanceRight | NudgeFrameLeft | NudgeFrameRight | NudgePixelLeft | NudgePixelRight | StretchFrameLeft | StretchFrameRight | EventsTrackUp | EventsTrackDown | PitchUp | PitchDown | PitchCentUp | PitchCentDown | EdgeStart | EdgeEnd | Undo | Redo
        )
    }

    /// The key stays visible to the rest of the interface: Esc also cancels a drag in
    /// progress and stops a motion track.
    pub fn keep_event(self) -> bool {
        self == Cmd::Stop
    }

    /// Only for the sounds of the selection.
    pub fn on_sounds(self) -> bool {
        use Cmd::*;
        matches!(self, PitchUp | PitchDown | PitchCentUp | PitchCentDown | PitchOctaveUp | PitchOctaveDown | PitchReset)
    }

    /// Also works while typing text (save, open a window…).
    pub fn global(self) -> bool {
        use Cmd::*;
        matches!(
            self,
            NewProject | NewProjectQuick | CloseProject | Open | OpenEdit | Save | SaveAs | SaveVersion | ProjectProperties | Import | Export | ImportSubtitles | ExportSubtitles | ExportEdit | AutoSubtitles | VerticalVersion | FindHighlights | NewFromTemplate | SaveTemplate | Help | ShowMixer | ShowMedia | ShowTransitions | ShowVideoFx | ShowAudioFx | ShowSounds | ShowTranscript | ShowHighlights | ShowTemplates | ShowFlare | ShowScopes | ShowProperties | ShowColor | GalleryCapture | LayoutChord | Undo | Redo | PlayAnywhere
        )
    }

    pub fn section(self) -> Section {
        use Cmd::*;
        match self {
            NewProject | NewProjectQuick | CloseProject | Open | OpenEdit | Save | SaveAs | SaveVersion | ProjectProperties | Import | Export | ImportSubtitles | ExportSubtitles | ExportEdit | AutoSubtitles | VerticalVersion | FindHighlights | NewFromTemplate | SaveTemplate | Help => Section::File,
            ShowMixer | ShowMedia | ShowTransitions | ShowVideoFx | ShowAudioFx | ShowSounds | ShowTranscript | ShowHighlights | ShowTemplates | ShowFlare | ShowScopes | ShowProperties | ShowColor | GalleryCapture | LayoutChord => Section::Windows,
            ToggleEventButtons | ToggleWaveforms | ToggleEnvelopes | ZoomIn | ZoomOut | ZoomInLarge | ZoomOutLarge | ZoomFrames | ZoomAll | CenterCursor | TallerTracks | ShorterTracks | MinimizeTracks | DefaultTrackHeights | WaveformsTaller | WaveformsShorter | RebuildPeaks => Section::View,
            GoTo | SelectionStart | SelectionEnd | ProjectStart | ProjectEnd | PreviousRegion | GridLeft | GridRight | FrameLeft | FrameRight | MarkerLeft | MarkerRight | EditPointLeft | EditPointRight | JogLeft | JogRight | CursorToPlayback | GoToMarker(_) | RegionIn | RegionOut | RegionSelect => Section::Cursor,
            Cut | Copy | Paste | PasteInsert | Undo | Redo | Delete | SelectAll | SelectNone | Split | AddTransition | TrimToRegion | CursorPrevSelectedEdge | CursorNextSelectedEdge | TrimStartToCursor | TrimEndToCursor | RegionPrevSelected | RegionNextSelected | Group | Ungroup | ClearGroup | SelectGroup | Marker | NextTool | PrevTool | NormalTool => Section::Edit,
            EdgeStart | EdgeEnd | EdgeExit | NudgeFrameLeft | NudgeFrameRight | NudgePixelLeft | NudgePixelRight | StretchFrameLeft | StretchFrameRight | EventsTrackUp | EventsTrackDown | PitchUp | PitchDown | PitchCentUp | PitchCentDown | PitchOctaveUp | PitchOctaveDown | PitchReset => Section::Events,
            PrevTrack | NextTrack | InsertAudioTrack | InsertVideoTrack | InsertAdjustment | InsertTitle | NewTimeline | Nest | AlignSounds | Cameras | PrevTimeline | NextTimeline | Mute | MuteOnly | Solo | SoloOnly | Snapping | Ripple | VolumeEnvelope | RemoveVolumeEnvelope | BalanceEnvelope | RemoveBalanceEnvelope | BalanceLeft | BalanceRight => Section::Tracks,
            PlayStop | PlayAnywhere | PlayFromStart | PlayPause | Stop | Loop | PreviewCursor | RamPreview | ClearRamPreview => Section::Playback,
        }
    }

    /// What the command does (F1 help).
    pub fn label(self) -> &'static str {
        use Cmd::*;
        tr(match self {
            NewProject => n_("New project (then its properties)"),
            NewProjectQuick => n_("New project, without opening its properties"),
            CloseProject => n_("Close project"),
            Open => n_("Open a project or media file"),
            OpenEdit => n_("Open an edit from another program: the XML of Premiere, Resolve, Vegas or Final Cut, or an EDL"),
            Save => n_("Save"),
            SaveAs => n_("Save as"),
            SaveVersion => n_("Save a version (project_01, _02…)"),
            ProjectProperties => n_("Project properties"),
            Import => n_("Import media"),
            Export => n_("Export video"),
            ImportSubtitles => n_("Import subtitles (SubRip or WebVTT) as title clips on a track of their own"),
            ExportEdit => n_("Export the edit to another program: an XML for Premiere, Resolve or Vegas, or an EDL"),
            ExportSubtitles => n_("Export the title clips of the selected track (or of every track) as SubRip subtitles"),
            AutoSubtitles => n_("Automatic subtitles: write down what is said, on this computer"),
            FindHighlights => n_("Find the best moments of a recording: kills, gunshots, shouts, laughs"),
            NewFromTemplate => n_("Begin with a template: choose one, then give it your clips"),
            SaveTemplate => n_("Save the montage as a template"),
            VerticalVersion => n_("Vertical version: the project in 9:16, the frame following whoever is filmed"),
            Help => n_("This list of shortcuts"),
            ShowMixer => n_("Mixer (master bus)"),
            ShowMedia => n_("Project media (and generators)"),
            ShowTransitions => n_("Transitions"),
            ShowVideoFx => n_("Video FX"),
            ShowAudioFx => n_("Audio FX (plug-ins)"),
            ShowSounds => n_("Sound effects library"),
            ShowTranscript => n_("Transcript: edit the video by its text"),
            ShowHighlights => n_("Best moments of the recordings"),
            ShowTemplates => n_("Templates: a montage whose clips are replaced"),
            ShowFlare => n_("Open Flare: lens flares to choose and to take apart"),
            ShowScopes => n_("Scopes"),
            ShowProperties => n_("Event properties"),
            ShowColor => n_("Color grading (Color panel)"),
            GalleryCapture => n_("Capture the preview to the gallery"),
            LayoutChord => n_("then D or V: default layout; 1 to 4: ready-made layouts"),
            ToggleEventButtons => n_("Show / hide event buttons"),
            ToggleWaveforms => n_("Show / hide waveforms"),
            ToggleEnvelopes => n_("Show / hide envelopes"),
            ZoomIn => n_("Zoom in"),
            ZoomOut => n_("Zoom out"),
            ZoomInLarge => n_("Fast zoom in, or zoom to the region"),
            ZoomOutLarge => n_("Fast zoom out"),
            ZoomFrames => n_("Zoom in to one thumbnail per frame"),
            ZoomAll => n_("Whole project"),
            CenterCursor => n_("Center the view on the cursor"),
            TallerTracks => n_("Make all tracks taller"),
            ShorterTracks => n_("Make all tracks shorter"),
            MinimizeTracks => n_("Minimize / restore tracks"),
            DefaultTrackHeights => n_("Normal track height"),
            WaveformsTaller => n_("Taller waveforms"),
            WaveformsShorter => n_("Shorter waveforms"),
            PrevTrack => n_("Previous track"),
            NextTrack => n_("Next track"),
            RebuildPeaks => n_("Rebuild waveforms"),
            GoTo => n_("Go to a time (timecode)"),
            SelectionStart => n_("Start of the region (otherwise of the view)"),
            SelectionEnd => n_("End of the region (otherwise of the view)"),
            ProjectStart => n_("Start of the project"),
            ProjectEnd => n_("End of the project"),
            PreviousRegion => n_("Previous region (up to 5)"),
            GridLeft => n_("Previous ruler tick"),
            GridRight => n_("Next ruler tick"),
            FrameLeft => n_("Previous frame"),
            FrameRight => n_("Next frame"),
            MarkerLeft => n_("Previous marker (selected track: its volume / level)"),
            MarkerRight => n_("Next marker (selected track: its volume / level)"),
            EditPointLeft => n_("Previous edit point (edges, fades)"),
            EditPointRight => n_("Next edit point (edges, fades)"),
            JogLeft => n_("Jog backward (trimming: left edge)"),
            JogRight => n_("Jog forward (trimming: right edge)"),
            CursorToPlayback => n_("During playback: the return point becomes the playback position"),
            GoToMarker(_) => n_("Go to marker 1 to 9, 0 = marker 10"),
            RegionIn => n_("Region start at the cursor"),
            RegionOut => n_("Region end at the cursor"),
            RegionSelect => n_("Recall the region (cursor to its start, playback to its end)"),
            Cut => n_("Cut the selected events"),
            Copy => n_("Copy the selected events"),
            Paste => n_("Paste at the cursor (on the track clicked last)"),
            PasteInsert => n_("Paste and insert (what follows moves along)"),
            Undo => n_("Undo"),
            Redo => n_("Redo"),
            Delete => n_("Delete the selection"),
            SelectAll => n_("Select all"),
            SelectNone => n_("Select none"),
            Split => n_("Split at the cursor"),
            AddTransition => n_("Add the default transition: on both ends of the selected video clips, or at the cursor"),
            TrimToRegion => n_("Trim the selection to the region"),
            CursorPrevSelectedEdge => n_("Cursor to the previous edge of a selected event"),
            CursorNextSelectedEdge => n_("Cursor to the next edge of a selected event"),
            TrimStartToCursor => n_("Trim the start of the selection to the cursor"),
            TrimEndToCursor => n_("Trim the end of the selection to the cursor"),
            RegionPrevSelected => n_("Region over the previous selected event"),
            RegionNextSelected => n_("Region over the next selected event"),
            EdgeStart => n_("Keyboard trimming: start of the event (again: previous edge)"),
            EdgeEnd => n_("Keyboard trimming: end of the event (again: next edge)"),
            EdgeExit => n_("Leave keyboard trimming (also Esc)"),
            NudgeFrameLeft => n_("Move one frame left (when trimming: the edge)"),
            NudgeFrameRight => n_("Move one frame right (when trimming: the edge)"),
            NudgePixelLeft => n_("Move one pixel left (when trimming: the edge)"),
            NudgePixelRight => n_("Move one pixel right (when trimming: the edge)"),
            StretchFrameLeft => n_("Compress by one frame (playback rate)"),
            StretchFrameRight => n_("Stretch by one frame (playback rate)"),
            EventsTrackUp => n_("Events to the track above"),
            EventsTrackDown => n_("Events to the track below"),
            PitchUp => n_("Selected sounds: one semitone higher"),
            PitchDown => n_("Selected sounds: one semitone lower"),
            PitchCentUp => n_("Selected sounds: a hundredth of a semitone higher"),
            PitchCentDown => n_("Selected sounds: a hundredth of a semitone lower"),
            PitchOctaveUp => n_("Selected sounds: one octave higher"),
            PitchOctaveDown => n_("Selected sounds: one octave lower"),
            PitchReset => n_("Selected sounds: original pitch"),
            Group => n_("Group"),
            Ungroup => n_("Take the selection out of its group"),
            ClearGroup => n_("Break up the whole group"),
            SelectGroup => n_("Select the whole group"),
            Marker => n_("Add a marker"),
            NextTool => n_("Next edit tool (Normal, Envelope, Selection, Zoom)"),
            PrevTool => n_("Previous edit tool"),
            NormalTool => n_("Back to the Normal edit tool"),
            InsertAudioTrack => n_("Add an audio track"),
            InsertVideoTrack => n_("Add a video track"),
            InsertAdjustment => n_("Add an adjustment clip (its effects change every track beneath)"),
            InsertTitle => n_("Add a title at the cursor, on a track of titles above the selected one"),
            NewTimeline => n_("New timeline in this project"),
            Nest => n_("Nest the selected clips in a timeline of their own: a single clip takes their place"),
            AlignSounds => n_("Align the selected clips by their sound: cameras and recorders of the same moment"),
            Cameras => n_("Several cameras side by side in the preview: a click, or 1 to 9, cuts to one of them"),
            PrevTimeline => n_("Previous timeline"),
            NextTimeline => n_("Next timeline"),
            Mute => n_("Mute the selected track"),
            MuteOnly => n_("Mute only this track"),
            Solo => n_("Solo the selected track"),
            SoloOnly => n_("Solo only this track"),
            Snapping => n_("Snapping"),
            Ripple => n_("Ripple editing"),
            VolumeEnvelope => n_("Volume envelope (opacity for video)"),
            RemoveVolumeEnvelope => n_("Remove the volume envelope (opacity)"),
            BalanceEnvelope => n_("Pan envelope (video: that of its audio)"),
            RemoveBalanceEnvelope => n_("Remove the pan envelope"),
            BalanceLeft => n_("Selected track: pan left"),
            BalanceRight => n_("Selected track: pan right"),
            PlayStop => n_("Play / stop (back to the start point)"),
            PlayAnywhere => n_("Play / stop, even while typing"),
            PlayFromStart => n_("Play from the start (of the region when looping)"),
            PlayPause => n_("Play / pause (the cursor stays)"),
            Stop => n_("Stop (back to the start point)"),
            Loop => n_("Loop playback"),
            PreviewCursor => n_("Hear / see one second at the cursor"),
            RamPreview => n_("RAM preview: render the region (otherwise what follows the cursor) to memory, then play it back smoothly"),
            ClearRamPreview => n_("Remove the RAM preview"),
        })
    }
}

/// The shortcuts, in help order. Putting the most specific first no longer matters: modifiers
/// are compared exactly.
pub const BINDINGS: &[(Chord, Cmd)] = &[
    // Playback (J, K, L: see the help)
    (k(Key::Space), Cmd::PlayStop),
    (k(Key::Space).ctrl(), Cmd::PlayAnywhere),
    (k(Key::F12), Cmd::PlayAnywhere),
    (k(Key::Space).shift(), Cmd::PlayFromStart),
    (k(Key::F12).shift(), Cmd::PlayFromStart),
    (k(Key::Enter), Cmd::PlayPause),
    (k(Key::F12).ctrl(), Cmd::PlayPause),
    (k(Key::Escape), Cmd::Stop),
    (k(Key::Q), Cmd::Loop),
    (k(Key::L).ctrl().shift(), Cmd::Loop),
    (k(Key::Num0).pad(), Cmd::PreviewCursor),
    (k(Key::B).shift(), Cmd::RamPreview),
    (k(Key::B).ctrl().shift(), Cmd::ClearRamPreview),
    // Cursor and region
    (k(Key::ArrowLeft), Cmd::FrameLeft),
    (k(Key::ArrowRight), Cmd::FrameRight),
    (k(Key::ArrowLeft).alt(), Cmd::FrameLeft),
    (k(Key::ArrowRight).alt(), Cmd::FrameRight),
    (k(Key::ArrowLeft).ctrl(), Cmd::MarkerLeft),
    (k(Key::ArrowRight).ctrl(), Cmd::MarkerRight),
    (k(Key::ArrowLeft).ctrl().alt(), Cmd::EditPointLeft),
    (k(Key::ArrowRight).ctrl().alt(), Cmd::EditPointRight),
    (k(Key::PageUp), Cmd::GridLeft),
    (k(Key::PageDown), Cmd::GridRight),
    (k(Key::F3), Cmd::JogLeft),
    (k(Key::F9), Cmd::JogRight),
    (k(Key::Home), Cmd::SelectionStart),
    (k(Key::End), Cmd::SelectionEnd),
    (k(Key::Home).ctrl(), Cmd::ProjectStart),
    (k(Key::W), Cmd::ProjectStart),
    (k(Key::End).ctrl(), Cmd::ProjectEnd),
    (k(Key::G).ctrl(), Cmd::GoTo),
    (k(Key::Num1).main(), Cmd::GoToMarker(1)),
    (k(Key::Num2).main(), Cmd::GoToMarker(2)),
    (k(Key::Num3).main(), Cmd::GoToMarker(3)),
    (k(Key::Num4).main(), Cmd::GoToMarker(4)),
    (k(Key::Num5).main(), Cmd::GoToMarker(5)),
    (k(Key::Num6).main(), Cmd::GoToMarker(6)),
    (k(Key::Num7).main(), Cmd::GoToMarker(7)),
    (k(Key::Num8).main(), Cmd::GoToMarker(8)),
    (k(Key::Num9).main(), Cmd::GoToMarker(9)),
    (k(Key::Num0).main(), Cmd::GoToMarker(10)),
    (k(Key::I), Cmd::RegionIn),
    (k(Key::O), Cmd::RegionOut),
    (k(Key::G).ctrl().shift(), Cmd::RegionOut),
    (k(Key::Q).shift(), Cmd::RegionSelect),
    (k(Key::Backspace), Cmd::PreviousRegion),
    (k(Key::ArrowDown).alt(), Cmd::CursorToPlayback),
    // Edit
    (k(Key::X).ctrl(), Cmd::Cut),
    (k(Key::Delete).shift(), Cmd::Cut),
    (k(Key::C).ctrl(), Cmd::Copy),
    (k(Key::Insert).ctrl(), Cmd::Copy),
    (k(Key::V).ctrl(), Cmd::Paste),
    (k(Key::Insert).shift(), Cmd::Paste),
    (k(Key::V).ctrl().shift(), Cmd::PasteInsert),
    (k(Key::Z).ctrl(), Cmd::Undo),
    (k(Key::Backspace).alt(), Cmd::Undo),
    (k(Key::Z).ctrl().shift(), Cmd::Redo),
    (k(Key::Y).ctrl(), Cmd::Redo),
    (k(Key::Delete), Cmd::Delete),
    (k(Key::A).ctrl(), Cmd::SelectAll),
    (k(Key::A).ctrl().shift(), Cmd::SelectNone),
    (k(Key::S), Cmd::Split),
    (k(Key::T), Cmd::AddTransition),
    (k(Key::T).ctrl(), Cmd::TrimToRegion),
    (k(Key::OpenBracket).ctrl(), Cmd::CursorPrevSelectedEdge),
    (k(Key::CloseBracket).ctrl(), Cmd::CursorNextSelectedEdge),
    (k(Key::OpenBracket).alt(), Cmd::TrimStartToCursor),
    (k(Key::CloseBracket).alt(), Cmd::TrimEndToCursor),
    (k(Key::OpenBracket).ctrl().shift(), Cmd::RegionPrevSelected),
    (k(Key::CloseBracket).ctrl().shift(), Cmd::RegionNextSelected),
    (k(Key::G), Cmd::Group),
    (k(Key::U), Cmd::Ungroup),
    (k(Key::U).ctrl(), Cmd::ClearGroup),
    (k(Key::G).shift(), Cmd::SelectGroup),
    (k(Key::M), Cmd::Marker),
    (k(Key::D), Cmd::NextTool),
    (k(Key::D).shift(), Cmd::PrevTool),
    (k(Key::D).ctrl(), Cmd::NormalTool),
    // Events on the numeric keypad
    (k(Key::Num1).pad(), Cmd::NudgeFrameLeft),
    (k(Key::Num3).pad(), Cmd::NudgeFrameRight),
    (k(Key::Num4).pad(), Cmd::NudgePixelLeft),
    (k(Key::Num6).pad(), Cmd::NudgePixelRight),
    (k(Key::Num1).pad().ctrl(), Cmd::StretchFrameLeft),
    (k(Key::Num3).pad().ctrl(), Cmd::StretchFrameRight),
    (k(Key::Num8).pad(), Cmd::EventsTrackUp),
    (k(Key::Num2).pad(), Cmd::EventsTrackDown),
    (k(Key::Num7).pad(), Cmd::EdgeStart),
    (k(Key::OpenBracket), Cmd::EdgeStart),
    (k(Key::Num9).pad(), Cmd::EdgeEnd),
    (k(Key::CloseBracket), Cmd::EdgeEnd),
    (k(Key::Num5).pad(), Cmd::EdgeExit),
    (k(Key::Equals), Cmd::PitchUp),
    (k(Key::Minus), Cmd::PitchDown),
    (k(Key::Equals).ctrl(), Cmd::PitchCentUp),
    (k(Key::Minus).ctrl(), Cmd::PitchCentDown),
    (k(Key::Equals).shift(), Cmd::PitchOctaveUp),
    (k(Key::Minus).shift(), Cmd::PitchOctaveDown),
    (k(Key::Equals).ctrl().shift(), Cmd::PitchReset),
    (k(Key::Minus).ctrl().shift(), Cmd::PitchReset),
    // Tracks
    (k(Key::ArrowUp).alt().shift(), Cmd::PrevTrack),
    (k(Key::ArrowDown).alt().shift(), Cmd::NextTrack),
    (k(Key::Q).ctrl(), Cmd::InsertAudioTrack),
    (k(Key::Q).ctrl().shift(), Cmd::InsertVideoTrack),
    (k(Key::Z), Cmd::Mute),
    (k(Key::Z).shift(), Cmd::MuteOnly),
    (k(Key::X), Cmd::Solo),
    (k(Key::X).shift(), Cmd::SoloOnly),
    (k(Key::V), Cmd::VolumeEnvelope),
    (k(Key::V).shift(), Cmd::RemoveVolumeEnvelope),
    (k(Key::P), Cmd::BalanceEnvelope),
    (k(Key::P).shift(), Cmd::RemoveBalanceEnvelope),
    (k(Key::ArrowLeft).ctrl().shift(), Cmd::BalanceLeft),
    (k(Key::ArrowRight).ctrl().shift(), Cmd::BalanceRight),
    (k(Key::N).ctrl().alt(), Cmd::NewTimeline),
    (k(Key::N).alt(), Cmd::Nest),
    (k(Key::A).alt(), Cmd::AlignSounds),
    (k(Key::D).ctrl().shift(), Cmd::Cameras),
    (k(Key::PageUp).ctrl(), Cmd::PrevTimeline),
    (k(Key::PageDown).ctrl(), Cmd::NextTimeline),
    (k(Key::F8), Cmd::Snapping),
    (k(Key::L).ctrl(), Cmd::Ripple),
    // View
    (k(Key::ArrowUp), Cmd::ZoomIn),
    (k(Key::ArrowDown), Cmd::ZoomOut),
    (k(Key::ArrowUp).ctrl(), Cmd::ZoomInLarge),
    (k(Key::ArrowDown).ctrl(), Cmd::ZoomOutLarge),
    (k(Key::ArrowUp).alt(), Cmd::ZoomFrames),
    (k(Key::Num0).ctrl(), Cmd::ZoomAll),
    (k(Key::Backslash), Cmd::CenterCursor),
    (k(Key::ArrowUp).ctrl().shift(), Cmd::TallerTracks),
    (k(Key::ArrowDown).ctrl().shift(), Cmd::ShorterTracks),
    (k(Key::Backtick), Cmd::MinimizeTracks),
    (k(Key::Backtick).ctrl(), Cmd::DefaultTrackHeights),
    (k(Key::ArrowUp).shift(), Cmd::WaveformsTaller),
    (k(Key::ArrowDown).shift(), Cmd::WaveformsShorter),
    (k(Key::C).ctrl().shift(), Cmd::ToggleEventButtons),
    (k(Key::W).ctrl().shift(), Cmd::ToggleWaveforms),
    (k(Key::E).ctrl().shift(), Cmd::ToggleEnvelopes),
    (k(Key::F5).shift(), Cmd::RebuildPeaks),
    // Windows
    (k(Key::Num3).alt(), Cmd::ShowMixer),
    (k(Key::Num5).alt().ctrl(), Cmd::ShowMixer),
    (k(Key::Num5).alt(), Cmd::ShowMedia),
    (k(Key::Num9).alt(), Cmd::ShowMedia),
    (k(Key::Num7).alt(), Cmd::ShowTransitions),
    (k(Key::Num8).alt(), Cmd::ShowVideoFx),
    (k(Key::Num1).alt().ctrl(), Cmd::ShowAudioFx),
    (k(Key::Num6).alt(), Cmd::ShowSounds),
    (k(Key::T).alt(), Cmd::ShowTranscript),
    (k(Key::H).alt(), Cmd::ShowHighlights),
    (k(Key::M).alt(), Cmd::ShowTemplates),
    (k(Key::O).alt(), Cmd::ShowFlare),
    (k(Key::Num2).alt().ctrl(), Cmd::ShowScopes),
    (k(Key::O).ctrl().shift(), Cmd::ShowScopes),
    (k(Key::Num4).alt().ctrl(), Cmd::ShowProperties),
    (k(Key::G).alt(), Cmd::ShowColor),
    (k(Key::G).ctrl().alt(), Cmd::GalleryCapture),
    (k(Key::D).alt(), Cmd::LayoutChord),
    // File
    (k(Key::N).ctrl(), Cmd::NewProject),
    (k(Key::N).ctrl().shift(), Cmd::NewProjectQuick),
    (k(Key::F4).ctrl(), Cmd::CloseProject),
    (k(Key::O).ctrl(), Cmd::Open),
    (k(Key::S).ctrl(), Cmd::Save),
    (k(Key::S).ctrl().shift(), Cmd::SaveAs),
    (k(Key::S).ctrl().alt(), Cmd::SaveVersion),
    (k(Key::Enter).alt(), Cmd::ProjectProperties),
    (k(Key::K).ctrl(), Cmd::ProjectProperties),
    (k(Key::I).ctrl(), Cmd::Import),
    (k(Key::E).ctrl(), Cmd::Export),
    (k(Key::F1), Cmd::Help),
];

/// The keys of a command, for menus: "Ctrl+Shift+Q", "G or Shift+G"…
pub fn keys_of(cmd: Cmd) -> String {
    BINDINGS.iter().filter(|(_, c)| *c == cmd).map(|(chord, _)| chord.label()).reduce(|a, b| tr!("{a} or {b}", a = a, b = b)).unwrap_or_default()
}

/// The first key of a command, for menus.
pub fn key_of(cmd: Cmd) -> String {
    BINDINGS.iter().find(|(_, c)| *c == cmd).map_or(String::new(), |(chord, _)| chord.label())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_chord_is_bound_twice() {
        for (i, (a, ca)) in BINDINGS.iter().enumerate() {
            for (b, cb) in &BINDINGS[i + 1..] {
                assert!(a != b, "{} is bound to both {ca:?} and {cb:?}", a.label());
            }
        }
    }

    #[test]
    fn modifiers_are_compared_exactly() {
        let ctrl = Modifiers { ctrl: true, command: true, ..Modifiers::NONE };
        let ctrl_shift = Modifiers { shift: true, ..ctrl };
        let save = k(Key::S).ctrl();
        assert!(save.matches(Key::S, None, ctrl));
        assert!(!save.matches(Key::S, None, ctrl_shift));
        assert!(k(Key::S).ctrl().shift().matches(Key::S, None, ctrl_shift));
    }

    #[test]
    fn the_key_left_of_one_answers_by_its_place_only() {
        let minimize = k(Key::Backtick);
        // Italian keyboard: that key types "\\", Brazilian: "'"; the command follows the place.
        assert!(minimize.matches(Key::Backslash, Some(Key::Backtick), Modifiers::NONE));
        assert!(minimize.matches(Key::Quote, Some(Key::Backtick), Modifiers::NONE));
        assert!(!k(Key::Backslash).matches(Key::Backslash, Some(Key::Backtick), Modifiers::NONE));
        // Elsewhere, a "`" typed by another key (dead key on a Brazilian keyboard) does nothing.
        assert!(!minimize.matches(Key::Backtick, Some(Key::OpenBracket), Modifiers::NONE));
        // Scripted keystrokes, without a physical key.
        assert!(minimize.matches(Key::Backtick, None, Modifiers::NONE));
    }

    #[test]
    fn top_row_digits_match_by_position_and_numpad_is_told_apart() {
        // AZERTY: the 6 key gives "-"; it stays the 6.
        assert!(k(Key::Num6).main().matches(Key::Minus, Some(Key::Num6), Modifiers::NONE));
        assert!(!k(Key::ArrowUp).matches(Key::Minus, Some(Key::Num6), Modifiers::NONE));
        simulate_pad(4, true);
        assert!(k(Key::Num4).pad().matches(Key::Num4, Some(Key::Num4), Modifiers::NONE));
        assert!(!k(Key::Num4).main().matches(Key::Num4, Some(Key::Num4), Modifiers::NONE));
        simulate_pad(4, false);
        assert!(!k(Key::Num4).pad().matches(Key::Num4, Some(Key::Num4), Modifiers::NONE));
        assert!(k(Key::Num4).main().matches(Key::Num4, Some(Key::Num4), Modifiers::NONE));
    }

    #[test]
    fn the_signs_are_found_by_their_place_or_by_what_they_give() {
        let (minus, equals) = (k(Key::Minus), k(Key::Equals));
        let none = Modifiers::NONE;
        // A US keyboard; with Shift, it gives "+" and "_" (unknown to egui, which gives the place).
        assert!(minus.matches(Key::Minus, Some(Key::Minus), none) && equals.matches(Key::Equals, Some(Key::Equals), none));
        assert!(equals.shift().matches(Key::Plus, Some(Key::Equals), Modifiers::SHIFT) && minus.shift().matches(Key::Minus, Some(Key::Minus), Modifiers::SHIFT));
        // AZERTY: ")" then "=" left of Backspace; the 6, which gives "-", stays the 6.
        assert!(minus.matches(Key::Minus, Some(Key::Minus), none) && !minus.matches(Key::Minus, Some(Key::Num6), none));
        // A German keyboard: "+" and "-" on keys of their own, "=" on the 0.
        assert!(equals.matches(Key::Plus, Some(Key::CloseBracket), none) && minus.matches(Key::Minus, Some(Key::Slash), none));
        assert!(!equals.shift().matches(Key::Equals, Some(Key::Num0), Modifiers::SHIFT));
        // Without a place (scripted checks), what is typed.
        assert!(minus.matches(Key::Minus, None, none) && !minus.matches(Key::Equals, None, none));
    }

    #[test]
    fn labels_are_readable() {
        assert_eq!(k(Key::Q).ctrl().shift().label(), "Ctrl+Shift+Q");
        assert_eq!(k(Key::Num4).pad().label(), "Numpad 4");
        assert_eq!(keys_of(Cmd::Redo), "Ctrl+Shift+Z or Ctrl+Y");
    }
}
