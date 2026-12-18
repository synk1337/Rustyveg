//! Portage GPU (WGSL) du rendu de référence.
//!
//! Les shaders reproduisent, passe par passe, les fonctions CPU de ce crate : réduction, Pan/Crop,
//! fondus, transitions, composition des pistes, étalonnage primaire, effets, conversion pour
//! l'écran. Ce module ne dépend d'aucune bibliothèque graphique : il fournit le code WGSL et les
//! paramètres de chaque passe ; le moteur GPU de l'application les exécute (wgpu) et ses tests
//! comparent chaque passe au calcul CPU.
//!
//! Une image GPU est un tableau de pixels RVBA flottants prémultipliés rangés comme [`Frame`] ;
//! chaque passe reçoit un bloc de [`PARAMS`] valeurs (les tailles d'images, puis ses réglages à
//! partir de [`K`]) et des tables (courbes, LUT, noyau de flou).
//!
//! [`Frame`]: crate::Frame

/// Bindings et fonctions communes des passes de rendu.
pub const PRELUDE: &str = include_str!("wgsl/prelude.wgsl");
/// Réduction, Pan/Crop, fondus, transitions, composition, effets.
pub const KERNELS: &str = include_str!("wgsl/kernels.wgsl");
/// Étalonnage primaire.
pub const GRADE: &str = include_str!("wgsl/grade.wgsl");
/// Conversion en pixels 8 bits pour l'écran (et signal HDR des oscilloscopes).
pub const DISPLAY: &str = include_str!("wgsl/display.wgsl");

/// Nombre de valeurs du bloc de paramètres d'une passe.
pub const PARAMS: usize = 256;
/// Début des réglages propres à une passe dans le bloc (avant : les tailles d'images).
pub const K: usize = 8;

/// Réglages d'une passe : ses valeurs (placées à partir de [`K`]) et ses tables.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Block {
    pub params: Vec<f32>,
    pub tables: Vec<f32>,
}

/// Un effet vidéo tel que le moteur GPU l'exécute (réglages déjà évalués à l'instant rendu).
#[derive(Clone, Debug, PartialEq)]
pub enum FxKernel {
    /// Ne change rien.
    Identity,
    /// Couleur droite c' = M·c + o (luminosité et contraste, noir et blanc, sépia, négatif).
    Affine { m: [[f32; 3]; 3], o: [f32; 3] },
    ColorCorrector { saturation: f32, inv_gamma: f32, gain: f32, offset: f32, tint: [f32; 3] },
    /// Clé en (cb, cr) ; douceur déjà bornée.
    ChromaKey { kb: f32, kr: f32, tolerance: f32, softness: f32 },
    Vignette { amount: f32, radius: f32, softness: f32 },
    /// Flou gaussien séparable (`sigma` en pixels de rendu).
    Blur { sigma: f32 },
    Sharpen { amount: f32, sigma: f32 },
    Glow { threshold: f32, intensity: f32, sigma: f32 },
    /// Blocs de `size` pixels de rendu.
    Pixelate { size: u32 },
    /// Décalage (pixels de rendu) et rotation (sinus, cosinus).
    Shake { dx: f32, dy: f32, sin: f32, cos: f32 },
}
