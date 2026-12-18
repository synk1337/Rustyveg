//! Raccourcis clavier : ceux de Vegas Pro (configuration par défaut), pour tout ce que Rustyveg
//! sait faire. Une seule table, [`BINDINGS`], sert à la fois à reconnaître les touches et à
//! afficher l'aide (F1).
//!
//! Règle suivie : quand Vegas utilise une touche pour une fonction que Rustyveg possède, la
//! touche fait la même chose ici. Les raccourcis propres à Rustyveg (Ctrl+I, Ctrl+E…) restent
//! sur des touches dont la fonction Vegas n'existe pas ici.
//!
//! Les modificateurs sont comparés exactement : Ctrl+S n'est pas déclenché par Ctrl+Maj+S.
//!
//! **Pavé numérique** : Vegas distingue les chiffres du pavé (déplacer, rogner) de ceux du
//! clavier (aller à un repère), mais egui les confond. Sous Windows, un crochet clavier propre au
//! fil de la fenêtre (`SetWindowsHookExW`, sans bibliothèque de plus) note d'où vient la dernière
//! frappe de chaque chiffre.
//!
//! **Clavier AZERTY** : les touches de ponctuation sont prises à leur place sur un clavier
//! américain, comme le fait egui quand la touche ne donne pas de caractère connu : `[` est la
//! touche ^, `]` la touche $, `\` la touche *, et `` ` `` la touche ². Les chiffres du haut
//! valent sans Maj (& = 1, é = 2…).

use eframe::egui::{self, Key, Modifiers};

/// D'où doit venir un chiffre.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pad {
    /// Du clavier principal ou du pavé numérique.
    Any,
    /// Du pavé numérique seulement.
    Numpad,
    /// Du clavier principal seulement.
    Main,
}

/// Une combinaison de touches.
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

    /// Chiffre du pavé numérique.
    const fn pad(mut self) -> Chord {
        self.pad = Pad::Numpad;
        self
    }

    /// Chiffre du clavier principal.
    const fn main(mut self) -> Chord {
        self.pad = Pad::Main;
        self
    }

    /// Texte affiché : « Ctrl+Maj+Q », « Pavé 4 »…
    pub fn label(self) -> String {
        let mut s = String::new();
        if self.ctrl {
            s += "Ctrl+";
        }
        if self.alt {
            s += "Alt+";
        }
        if self.shift {
            s += "Maj+";
        }
        if self.pad == Pad::Numpad {
            s += "Pavé ";
        }
        s += key_name(self.key);
        s
    }

    fn matches(self, key: Key, physical: Option<Key>, m: Modifiers) -> bool {
        if m.ctrl != self.ctrl || m.shift != self.shift || m.alt != self.alt {
            return false;
        }
        // Les chiffres du haut d'un clavier AZERTY donnent « & », « é », « " »… : egui les
        // reconnaît souvent à leur place (touche physique), parfois comme un autre signe (« - »).
        let digit = digit_of(self.key);
        let same = key == self.key || (digit.is_some() && physical == Some(self.key));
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

/// Nom d'une touche, en français.
pub fn key_name(key: Key) -> &'static str {
    match key {
        Key::Space => "Espace",
        Key::Enter => "Entrée",
        Key::Escape => "Échap",
        Key::Delete => "Suppr",
        Key::Insert => "Inser",
        Key::Backspace => "Retour arrière",
        Key::Home => "Origine",
        Key::End => "Fin",
        Key::PageUp => "Pg préc.",
        Key::PageDown => "Pg suiv.",
        Key::ArrowLeft => "←",
        Key::ArrowRight => "→",
        Key::ArrowUp => "↑",
        Key::ArrowDown => "↓",
        Key::OpenBracket => "[",
        Key::CloseBracket => "]",
        Key::Backslash => "\\",
        Key::Backtick => "`",
        other => other.name(),
    }
}

fn digit_of(key: Key) -> Option<u8> {
    const DIGITS: [Key; 10] = [Key::Num0, Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7, Key::Num8, Key::Num9];
    DIGITS.iter().position(|d| *d == key).map(|d| d as u8)
}

/// La dernière frappe du chiffre `d` venait-elle du pavé numérique ?
pub fn numpad(d: u8) -> bool {
    pad::PAD.load(std::sync::atomic::Ordering::Relaxed) & (1 << d) != 0
}

/// Pour les vérifications automatiques : la prochaine frappe du chiffre `d` vient du pavé
/// numérique (`true`) ou du clavier principal.
pub fn simulate_pad(d: u8, numpad: bool) {
    use std::sync::atomic::Ordering;
    if numpad {
        pad::PAD.fetch_or(1 << d, Ordering::Relaxed);
    } else {
        pad::PAD.fetch_and(!(1 << d), Ordering::Relaxed);
    }
}

/// Installe le crochet clavier qui reconnaît le pavé numérique (Windows ; ailleurs, rien).
/// À appeler depuis le fil de la fenêtre, avant d'ouvrir celle-ci.
pub fn install() {
    pad::install();
}

#[cfg(windows)]
mod pad {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicU16, Ordering};

    /// Bit `d` : la dernière frappe du chiffre `d` venait du pavé numérique.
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

    /// Appelé par Windows quand la boucle de la fenêtre retire un message clavier de sa file,
    /// juste avant que winit (puis egui) ne le traduise. Ne fait que noter le chiffre frappé.
    unsafe extern "system" fn on_key(code: i32, vk: usize, flags: isize) -> isize {
        // Bit 31 des drapeaux à 0 : la touche est enfoncée (répétitions comprises).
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
        // SAFETY : on transmet tel quel au crochet suivant, comme l'exige Windows.
        unsafe { CallNextHookEx(std::ptr::null_mut(), code, vk, flags) }
    }

    pub fn install() {
        // SAFETY : crochet propre au fil courant (module nul permis dans ce cas), fonction
        // `extern "system"` à la bonne signature, qui vit aussi longtemps que le programme.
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

/// Frappes de `chord` dans l'entrée de cette image ; `repeat` : en comptant la répétition d'une
/// touche maintenue. `consume` : les retirer, pour que rien d'autre ne les voie.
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

/// Commandes du clavier.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cmd {
    // Fichier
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
    Help,
    // Fenêtres
    ShowMixer,
    ShowMedia,
    ShowTransitions,
    ShowVideoFx,
    ShowAudioFx,
    ShowScopes,
    ShowProperties,
    ShowColor,
    GalleryCapture,
    /// Alt+D : attend la touche suivante (D ou V : disposition par défaut).
    LayoutChord,
    // Affichage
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
    // Curseur, région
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
    RegionIn,
    RegionOut,
    RegionSelect,
    // Édition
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
    Group,
    Ungroup,
    ClearGroup,
    SelectGroup,
    Marker,
    InsertAudioTrack,
    InsertVideoTrack,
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
    // Lecture
    PlayStop,
    PlayAnywhere,
    PlayFromStart,
    PlayPause,
    Stop,
    Loop,
    PreviewCursor,
    RamPreview,
}

/// Rubriques de l'aide.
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
        match self {
            Section::File => "Fichier",
            Section::Windows => "Fenêtres",
            Section::View => "Affichage",
            Section::Cursor => "Curseur et région",
            Section::Edit => "Édition",
            Section::Events => "Événements (pavé numérique, rognage au clavier)",
            Section::Tracks => "Pistes",
            Section::Playback => "Lecture",
        }
    }
}

impl Cmd {
    /// Se répète tant que la touche est maintenue (déplacements, zoom, réglages).
    pub fn repeats(self) -> bool {
        use Cmd::*;
        matches!(
            self,
            ZoomIn | ZoomOut | ZoomInLarge | ZoomOutLarge | TallerTracks | ShorterTracks | WaveformsTaller | WaveformsShorter | PrevTrack | NextTrack | GridLeft | GridRight | FrameLeft | FrameRight | MarkerLeft | MarkerRight | EditPointLeft | EditPointRight | JogLeft | JogRight | BalanceLeft | BalanceRight | NudgeFrameLeft | NudgeFrameRight | NudgePixelLeft | NudgePixelRight | StretchFrameLeft | StretchFrameRight | EventsTrackUp | EventsTrackDown | EdgeStart | EdgeEnd | Undo | Redo
        )
    }

    /// La touche reste visible du reste de l'interface : Échap annule aussi un glisser en
    /// cours et arrête un suivi de mouvement.
    pub fn keep_event(self) -> bool {
        self == Cmd::Stop
    }

    /// Marche aussi pendant la saisie d'un texte (enregistrer, ouvrir une fenêtre…).
    pub fn global(self) -> bool {
        use Cmd::*;
        matches!(
            self,
            NewProject | NewProjectQuick | CloseProject | Open | Save | SaveAs | SaveVersion | ProjectProperties | Import | Export | Help | ShowMixer | ShowMedia | ShowTransitions | ShowVideoFx | ShowAudioFx | ShowScopes | ShowProperties | ShowColor | GalleryCapture | LayoutChord | Undo | Redo | PlayAnywhere
        )
    }

    pub fn section(self) -> Section {
        use Cmd::*;
        match self {
            NewProject | NewProjectQuick | CloseProject | Open | Save | SaveAs | SaveVersion | ProjectProperties | Import | Export | Help => Section::File,
            ShowMixer | ShowMedia | ShowTransitions | ShowVideoFx | ShowAudioFx | ShowScopes | ShowProperties | ShowColor | GalleryCapture | LayoutChord => Section::Windows,
            ToggleEventButtons | ToggleWaveforms | ToggleEnvelopes | ZoomIn | ZoomOut | ZoomInLarge | ZoomOutLarge | ZoomFrames | ZoomAll | CenterCursor | TallerTracks | ShorterTracks | MinimizeTracks | DefaultTrackHeights | WaveformsTaller | WaveformsShorter | RebuildPeaks => Section::View,
            GoTo | SelectionStart | SelectionEnd | ProjectStart | ProjectEnd | PreviousRegion | GridLeft | GridRight | FrameLeft | FrameRight | MarkerLeft | MarkerRight | EditPointLeft | EditPointRight | JogLeft | JogRight | CursorToPlayback | GoToMarker(_) | RegionIn | RegionOut | RegionSelect => Section::Cursor,
            Cut | Copy | Paste | PasteInsert | Undo | Redo | Delete | SelectAll | SelectNone | Split | TrimToRegion | CursorPrevSelectedEdge | CursorNextSelectedEdge | TrimStartToCursor | TrimEndToCursor | RegionPrevSelected | RegionNextSelected | Group | Ungroup | ClearGroup | SelectGroup | Marker => Section::Edit,
            EdgeStart | EdgeEnd | EdgeExit | NudgeFrameLeft | NudgeFrameRight | NudgePixelLeft | NudgePixelRight | StretchFrameLeft | StretchFrameRight | EventsTrackUp | EventsTrackDown => Section::Events,
            PrevTrack | NextTrack | InsertAudioTrack | InsertVideoTrack | Mute | MuteOnly | Solo | SoloOnly | Snapping | Ripple | VolumeEnvelope | RemoveVolumeEnvelope | BalanceEnvelope | RemoveBalanceEnvelope | BalanceLeft | BalanceRight => Section::Tracks,
            PlayStop | PlayAnywhere | PlayFromStart | PlayPause | Stop | Loop | PreviewCursor | RamPreview => Section::Playback,
        }
    }

    /// Ce que fait la commande (aide F1).
    pub fn label(self) -> &'static str {
        use Cmd::*;
        match self {
            NewProject => "Nouveau projet (puis ses propriétés)",
            NewProjectQuick => "Nouveau projet, sans ouvrir ses propriétés",
            CloseProject => "Fermer le projet",
            Open => "Ouvrir un projet ou un média",
            Save => "Enregistrer",
            SaveAs => "Enregistrer sous",
            SaveVersion => "Enregistrer une version (projet_01, _02…)",
            ProjectProperties => "Propriétés du projet",
            Import => "Importer des médias",
            Export => "Exporter la vidéo",
            Help => "Cette liste des raccourcis",
            ShowMixer => "Mixeur (bus maître)",
            ShowMedia => "Médias du projet (et générateurs)",
            ShowTransitions => "Transitions",
            ShowVideoFx => "Effets vidéo",
            ShowAudioFx => "Effets audio (plug-ins)",
            ShowScopes => "Oscilloscopes",
            ShowProperties => "Propriétés de l'événement",
            ShowColor => "Étalonnage (panneau Couleur)",
            GalleryCapture => "Capturer l'aperçu dans la galerie",
            LayoutChord => "puis D ou V : disposition par défaut ; 1 à 4 : dispositions toutes prêtes",
            ToggleEventButtons => "Afficher / masquer les boutons des événements",
            ToggleWaveforms => "Afficher / masquer les formes d'onde",
            ToggleEnvelopes => "Afficher / masquer les enveloppes",
            ZoomIn => "Zoom avant",
            ZoomOut => "Zoom arrière",
            ZoomInLarge => "Zoom avant rapide, ou sur la région",
            ZoomOutLarge => "Zoom arrière rapide",
            ZoomFrames => "Zoom jusqu'à une vignette par image",
            ZoomAll => "Tout le projet",
            CenterCursor => "Centrer la vue sur le curseur",
            TallerTracks => "Agrandir toutes les pistes",
            ShorterTracks => "Réduire toutes les pistes",
            MinimizeTracks => "Pistes réduites au minimum / rétablies",
            DefaultTrackHeights => "Hauteur normale des pistes",
            WaveformsTaller => "Formes d'onde plus hautes",
            WaveformsShorter => "Formes d'onde plus basses",
            PrevTrack => "Piste précédente",
            NextTrack => "Piste suivante",
            RebuildPeaks => "Recalculer les formes d'onde",
            GoTo => "Aller à un instant (code temporel)",
            SelectionStart => "Début de la région (sinon de la vue)",
            SelectionEnd => "Fin de la région (sinon de la vue)",
            ProjectStart => "Début du projet",
            ProjectEnd => "Fin du projet",
            PreviousRegion => "Région précédente (jusqu'à 5)",
            GridLeft => "Graduation précédente de la règle",
            GridRight => "Graduation suivante de la règle",
            FrameLeft => "Image précédente",
            FrameRight => "Image suivante",
            MarkerLeft => "Repère précédent (piste choisie : son volume / niveau)",
            MarkerRight => "Repère suivant (piste choisie : son volume / niveau)",
            EditPointLeft => "Point de montage précédent (bords, fondus)",
            EditPointRight => "Point de montage suivant (bords, fondus)",
            JogLeft => "Pas à pas en arrière (rognage : bord à gauche)",
            JogRight => "Pas à pas en avant (rognage : bord à droite)",
            CursorToPlayback => "Pendant la lecture : le point de retour devient la position lue",
            GoToMarker(_) => "Aller au repère 1 à 9, 0 = repère 10",
            RegionIn => "Début de la région au curseur",
            RegionOut => "Fin de la région au curseur",
            RegionSelect => "Reprendre la région (curseur à son début, lecture jusqu'à sa fin)",
            Cut => "Couper les événements sélectionnés",
            Copy => "Copier les événements sélectionnés",
            Paste => "Coller au curseur (sur la piste choisie)",
            PasteInsert => "Coller en insérant (la suite se décale)",
            Undo => "Annuler",
            Redo => "Rétablir",
            Delete => "Supprimer la sélection",
            SelectAll => "Tout sélectionner",
            SelectNone => "Ne rien sélectionner",
            Split => "Fractionner au curseur",
            TrimToRegion => "Rogner la sélection à la région",
            CursorPrevSelectedEdge => "Curseur au bord précédent d'un événement sélectionné",
            CursorNextSelectedEdge => "Curseur au bord suivant d'un événement sélectionné",
            TrimStartToCursor => "Rogner le début de la sélection au curseur",
            TrimEndToCursor => "Rogner la fin de la sélection au curseur",
            RegionPrevSelected => "Région sur l'événement sélectionné précédent",
            RegionNextSelected => "Région sur l'événement sélectionné suivant",
            EdgeStart => "Rognage au clavier : début de l'événement (encore : bord précédent)",
            EdgeEnd => "Rognage au clavier : fin de l'événement (encore : bord suivant)",
            EdgeExit => "Quitter le rognage au clavier (aussi Échap)",
            NudgeFrameLeft => "Déplacer d'une image à gauche (en rognage : le bord)",
            NudgeFrameRight => "Déplacer d'une image à droite (en rognage : le bord)",
            NudgePixelLeft => "Déplacer d'un pixel à gauche (en rognage : le bord)",
            NudgePixelRight => "Déplacer d'un pixel à droite (en rognage : le bord)",
            StretchFrameLeft => "Compresser d'une image (débit de la vidéo)",
            StretchFrameRight => "Étirer d'une image (débit de la vidéo)",
            EventsTrackUp => "Événements sur la piste du dessus",
            EventsTrackDown => "Événements sur la piste du dessous",
            Group => "Grouper",
            Ungroup => "Sortir la sélection de son groupe",
            ClearGroup => "Défaire tout le groupe",
            SelectGroup => "Sélectionner tout le groupe",
            Marker => "Ajouter un repère",
            InsertAudioTrack => "Ajouter une piste audio",
            InsertVideoTrack => "Ajouter une piste vidéo",
            Mute => "Rendre muette la piste choisie",
            MuteOnly => "Seule cette piste muette",
            Solo => "Solo de la piste choisie",
            SoloOnly => "Seule cette piste en solo",
            Snapping => "Magnétisme",
            Ripple => "Édition ondulante",
            VolumeEnvelope => "Enveloppe de volume (opacité en vidéo)",
            RemoveVolumeEnvelope => "Retirer l'enveloppe de volume (opacité)",
            BalanceEnvelope => "Enveloppe de balance (vidéo : celle de son son)",
            RemoveBalanceEnvelope => "Retirer l'enveloppe de balance",
            BalanceLeft => "Piste choisie : balance à gauche",
            BalanceRight => "Piste choisie : balance à droite",
            PlayStop => "Lecture / arrêt (retour au départ)",
            PlayAnywhere => "Lecture / arrêt, même pendant une saisie",
            PlayFromStart => "Lire depuis le début (de la région en boucle)",
            PlayPause => "Lecture / pause (le curseur reste)",
            Stop => "Arrêt (retour au départ)",
            Loop => "Lecture en boucle",
            PreviewCursor => "Écouter / voir une seconde au curseur",
            RamPreview => "Aperçu RAM : calculer la région (sinon la suite du curseur) en mémoire, puis la lire sans à-coups",
        }
    }
}

/// Les raccourcis, dans l'ordre de l'aide. Les plus précis d'abord n'importe plus : les
/// modificateurs sont comparés exactement.
pub const BINDINGS: &[(Chord, Cmd)] = &[
    // Lecture (J, K, L : voir l'aide)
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
    // Curseur et région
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
    // Édition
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
    // Événements au pavé numérique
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
    // Pistes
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
    (k(Key::F8), Cmd::Snapping),
    (k(Key::L).ctrl(), Cmd::Ripple),
    // Affichage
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
    // Fenêtres
    (k(Key::Num3).alt(), Cmd::ShowMixer),
    (k(Key::Num5).alt().ctrl(), Cmd::ShowMixer),
    (k(Key::Num5).alt(), Cmd::ShowMedia),
    (k(Key::Num9).alt(), Cmd::ShowMedia),
    (k(Key::Num7).alt(), Cmd::ShowTransitions),
    (k(Key::Num8).alt(), Cmd::ShowVideoFx),
    (k(Key::Num1).alt().ctrl(), Cmd::ShowAudioFx),
    (k(Key::Num2).alt().ctrl(), Cmd::ShowScopes),
    (k(Key::O).ctrl().shift(), Cmd::ShowScopes),
    (k(Key::Num4).alt().ctrl(), Cmd::ShowProperties),
    (k(Key::G).alt(), Cmd::ShowColor),
    (k(Key::G).ctrl().alt(), Cmd::GalleryCapture),
    (k(Key::D).alt(), Cmd::LayoutChord),
    // Fichier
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

/// Les touches d'une commande, pour les menus : « Ctrl+Maj+Q », « G ou Maj+G »…
pub fn keys_of(cmd: Cmd) -> String {
    BINDINGS.iter().filter(|(_, c)| *c == cmd).map(|(chord, _)| chord.label()).collect::<Vec<_>>().join(" ou ")
}

/// La première touche d'une commande, pour les menus.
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
                assert!(a != b, "{} sert à la fois à {ca:?} et à {cb:?}", a.label());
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
    fn top_row_digits_match_by_position_and_numpad_is_told_apart() {
        // AZERTY : la touche du 6 donne « - » ; elle reste le 6.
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
    fn labels_are_readable() {
        assert_eq!(k(Key::Q).ctrl().shift().label(), "Ctrl+Maj+Q");
        assert_eq!(k(Key::Num4).pad().label(), "Pavé 4");
        assert_eq!(keys_of(Cmd::Redo), "Ctrl+Maj+Z ou Ctrl+Y");
    }
}
