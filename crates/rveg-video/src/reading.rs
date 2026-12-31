//! How the file of a media is read, where there is more than one way.

use rveg_core::FrameRate;
use serde::{Deserialize, Serialize};

/// What the user says of a file, for what it does not say itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Reading {
    /// Its file is the first of numbered pictures: they are one video, at this rate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pictures: Option<FrameRate>,
    #[serde(default, skip_serializing_if = "Fields::is_usual")]
    pub fields: Fields,
}

impl Reading {
    pub fn is_usual(&self) -> bool {
        *self == Reading::default()
    }

    /// Numbered pictures, `rate` of them a second.
    pub fn pictures(rate: FrameRate) -> Reading {
        Reading { pictures: Some(rate), ..Reading::default() }
    }
}

/// Which lines of an interlaced video come first. Each of its frames holds two moments, one on the
/// even lines, the other on the odd ones: they are shown one after the other, twice as many a second.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Fields {
    /// As the file says.
    #[default]
    Auto,
    /// Interlaced, whatever the file says: the first line is of the first moment.
    Top,
    /// The same, the first line being of the second one.
    Bottom,
    /// Not interlaced, whatever the file says.
    Whole,
}

impl Fields {
    pub const ALL: [Fields; 4] = [Fields::Auto, Fields::Top, Fields::Bottom, Fields::Whole];

    fn is_usual(&self) -> bool {
        *self == Fields::Auto
    }
}
