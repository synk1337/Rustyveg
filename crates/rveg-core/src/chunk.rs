//! What a plug-in of others keeps besides its settings, in its own language: the picture it shows, the file
//! it plays from, the knobs it does not tell. A project gives it back as it was, without reading it.

use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::pictures::{from_base64, to_base64};

/// Bytes that only the plug-in understands. All the copies of a project share them; a file has them as text.
#[derive(Clone, Default)]
pub struct Chunk(Arc<[u8]>);

impl Chunk {
    pub fn new(bytes: Vec<u8>) -> Chunk {
        Chunk(bytes.into())
    }

    pub fn bytes(&self) -> &[u8] {
        &self.0
    }
}

impl PartialEq for Chunk {
    fn eq(&self, other: &Chunk) -> bool {
        // Most of the time, they are the same ones.
        Arc::ptr_eq(&self.0, &other.0) || self.0 == other.0
    }
}

impl fmt::Debug for Chunk {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Chunk({} bytes)", self.0.len())
    }
}

impl Serialize for Chunk {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        to.serialize_str(&to_base64(&self.0))
    }
}

impl<'de> Deserialize<'de> for Chunk {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Chunk, D::Error> {
        let text = String::deserialize(from)?;
        from_base64(&text).map(Chunk::new).ok_or_else(|| serde::de::Error::custom("not bytes"))
    }
}

/// For a project: a damaged one is left out rather than the whole project refused.
pub fn if_whole<'de, D: Deserializer<'de>>(from: D) -> Result<Option<Chunk>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Read {
        Text(String),
        Other(serde::de::IgnoredAny),
    }
    Ok(match Option::<Read>::deserialize(from)? {
        Some(Read::Text(text)) => from_base64(&text).map(Chunk::new),
        Some(Read::Other(_)) | None => None,
    })
}

#[cfg(test)]
mod tests {
    use crate::PluginRef;

    use super::*;

    #[test]
    fn it_goes_through_a_file_and_a_damaged_one_does_not_stop_it() {
        let mut fx = PluginRef::new("clap:one", Default::default());
        assert!(!serde_json::to_string(&fx).unwrap().contains("state"));
        fx.state = Some(Chunk::new((0..=255).collect()));
        let text = serde_json::to_string(&fx).unwrap();
        let back: PluginRef = serde_json::from_str(&text).unwrap();
        assert_eq!(back, fx);
        assert_eq!(format!("{:?}", back.state), "Some(Chunk(256 bytes))");
        for wrong in ["\"§\"", "12", "null", "[1,2]", "{\"a\":1}"] {
            let at = text.find("\"AAEC").unwrap();
            let end = at + 1 + text[at + 1..].find('"').unwrap() + 1;
            let damaged: PluginRef = serde_json::from_str(&format!("{}{wrong}{}", &text[..at], &text[end..])).unwrap();
            assert_eq!(damaged, PluginRef::new("clap:one", Default::default()), "{wrong}");
        }
    }
}
