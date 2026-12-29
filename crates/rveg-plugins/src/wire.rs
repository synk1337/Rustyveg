//! What the editor and the program of a plug-in tell each other, through the two ends of a pipe: words in
//! JSON for what happens now and then, numbers as they are for the sound.

use std::io::{self, Read, Write};

use rveg_audio::AudioBuffer;
use rveg_audio::fx::Pulse;
use rveg_core::Chunk;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// The first bytes of every message: anything else in the pipe is not one.
const MAGIC: u32 = u32::from_le_bytes(*b"RVpg");
/// The most a message may hold: a wrong length must not take all the memory of the computer.
const MOST: u32 = 192 << 20;
/// The most a plug-in may keep besides its settings: a project has to stay one that can be opened.
pub const MOST_KEPT: usize = 96 << 20;

/// The two families of plug-ins.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Format {
    Clap,
    Vst3,
}

impl Format {
    /// How the plug-ins of this family are told from the others in a project: `clap:…`.
    pub fn prefix(self) -> &'static str {
        match self {
            Format::Clap => "clap:",
            Format::Vst3 => "vst3:",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Format::Clap => "CLAP",
            Format::Vst3 => "VST3",
        }
    }
}

/// A plug-in, as its library presents it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Card {
    /// Its own identifier in its library, which never changes.
    pub key: String,
    pub name: String,
    pub vendor: String,
    pub version: String,
    /// The words it says what it is with.
    pub kinds: Vec<String>,
    pub settings: Vec<Setting>,
    /// It has a window, as far as it says.
    #[serde(default)]
    pub window: bool,
}

/// A setting of a plug-in.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Setting {
    pub id: u32,
    pub name: String,
    /// The part of the plug-in it belongs to.
    pub group: String,
    pub unit: String,
    pub min: f64,
    pub max: f64,
    pub default: f64,
    /// It only takes this many values after the first, evenly apart; 0: any.
    pub steps: u32,
    /// What each of those is called, when they are not numbers.
    pub choices: Vec<String>,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub enum Ask {
    /// What the library has ([`Card`]), without their settings.
    List,
    /// One of them, whole.
    Describe { key: String },
    /// One of them at work, under a number.
    Start(Box<Start>),
    End { voice: u32 },
    /// The window of one of them, under a number too: that of `voice` if it is at work, else one of its own.
    Open(Box<Opening>),
    Close { seat: u32 },
    /// Its settings are others in the project, or what it keeps besides them.
    Load { whose: Whose, state: Kept, values: Vec<(u32, f64)> },
    /// How values of a setting are written.
    Texts { key: String, setting: u32, values: Vec<f64> },
    /// The value that was written.
    Value { key: String, setting: u32, text: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Start {
    pub voice: u32,
    pub key: String,
    pub format: Sound,
    pub state: Option<Chunk>,
    pub values: Vec<(u32, f64)>,
    /// The window that shows it: the plug-in that is there is the one that works.
    pub seat: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Opening {
    pub seat: u32,
    pub key: String,
    pub voice: Option<u32>,
    pub state: Option<Chunk>,
    pub values: Vec<(u32, f64)>,
    pub title: String,
    /// The window of the editor, for this one to stay above it.
    pub main: i64,
    /// Where it was the last time, on the desktop.
    pub at: Option<[i32; 2]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Whose {
    Voice(u32),
    Seat(u32),
}

/// What the project keeps of a plug-in besides its settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Kept {
    /// The same as before.
    Same,
    /// Nothing: it is as when it was made.
    Fresh,
    This(Chunk),
}

/// What happens in the window of a plug-in, told without being asked.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Deed {
    /// Someone takes a setting, moves it, lets go of it.
    Begin(u32),
    Value(u32, f64),
    End(u32),
    /// What it keeps besides its settings is this now. `values`: the settings that it changed itself.
    /// `acted`: someone did something, and it is not one of the settings above.
    Kept { state: Option<Chunk>, values: Vec<(u32, f64)>, acted: bool },
    /// It has too much to keep.
    TooMuch,
    /// A key for the editor.
    Key(Key),
    /// The window is closed; where it was.
    Closed { at: Option<[i32; 2]>, why: Option<String> },
}

/// Those that go through to the editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Key {
    Space,
    Undo,
    Redo,
    Save,
}

/// The sound a plug-in works on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sound {
    pub rate: u32,
    pub channels: usize,
    /// Someone listens; else it takes its time.
    pub live: bool,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub enum Answer {
    /// Its first word: the library is loaded.
    Ready(Format),
    Listed(Vec<Card>),
    Described(Card),
    /// It is late by that many samples.
    Started(u32),
    Texts(Vec<String>),
    Value(Option<f64>),
    /// `shared`: with the plug-in of the voice that was asked for.
    Opened { shared: bool },
    Closed,
    /// Not an answer: something happened in a window.
    News(u32, Deed),
    Failed(String),
}

/// A setting that takes a value, `at` samples after the beginning of the block.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Change {
    pub at: u32,
    pub setting: u32,
    pub value: f64,
}

/// A block of sound, on its way to a plug-in or back.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Block {
    pub voice: u32,
    /// The answer has that of what it answers.
    pub number: u32,
    /// It goes on from nothing: what the plug-in still had to say is forgotten first.
    pub anew: bool,
    /// On its way back: the plug-in could not.
    pub failed: bool,
    /// On its way back: by how many samples the plug-in is late.
    pub late: u32,
    /// Its first sample, in the timeline.
    pub start: i64,
    /// Where the music is at that sample.
    pub pulse: Pulse,
    pub changes: Vec<Change>,
    pub sound: AudioBuffer,
}

pub enum Message<T> {
    /// A request or an answer, and its number.
    Words(u64, T),
    Block(Block),
}

const WORDS: u32 = 0;
const BLOCK: u32 = 1;
const ANEW: u32 = 1;
const FAILED: u32 = 2;

/// Writes words and their number. `room` is used again from one message to the next.
pub fn say<T: Serialize>(to: &mut impl Write, room: &mut Vec<u8>, number: u64, words: &T) -> io::Result<()> {
    begin(room, WORDS);
    room.extend(number.to_le_bytes());
    serde_json::to_writer(&mut *room, words)?;
    end(to, room)
}

/// Writes a block of sound.
pub fn play(to: &mut impl Write, room: &mut Vec<u8>, b: &Block) -> io::Result<()> {
    begin(room, BLOCK);
    let flags = if b.anew { ANEW } else { 0 } | if b.failed { FAILED } else { 0 };
    let sizes = [b.voice, b.number, flags, b.late, b.changes.len() as u32, b.sound.channels() as u32, b.sound.frames() as u32];
    sizes.iter().for_each(|n| room.extend(n.to_le_bytes()));
    room.extend(b.start.to_le_bytes());
    room.extend(b.pulse.tempo.to_le_bytes());
    room.extend(b.pulse.beat.to_le_bytes());
    room.extend(b.pulse.bar.to_le_bytes());
    for c in &b.changes {
        room.extend(c.at.to_le_bytes());
        room.extend(c.setting.to_le_bytes());
        room.extend(c.value.to_le_bytes());
    }
    for ch in 0..b.sound.channels() {
        b.sound.channel(ch).iter().for_each(|x| room.extend(x.to_le_bytes()));
    }
    end(to, room)
}

fn begin(room: &mut Vec<u8>, what: u32) {
    room.clear();
    [MAGIC, what, 0].iter().for_each(|n| room.extend(n.to_le_bytes()));
}

fn end(to: &mut impl Write, room: &mut [u8]) -> io::Result<()> {
    let size = room.len() - 12;
    if size > MOST as usize {
        return Err(io::Error::other("a message too long"));
    }
    room[8..12].copy_from_slice(&(size as u32).to_le_bytes());
    // In one go: the other side wakes up once.
    to.write_all(room)?;
    to.flush()
}

/// Reads the next message.
pub fn hear<T: DeserializeOwned>(from: &mut impl Read, room: &mut Vec<u8>) -> io::Result<Message<T>> {
    let wrong = || io::Error::other("not a message");
    let mut head = [0; 12];
    from.read_exact(&mut head)?;
    let word = |i: usize| u32::from_le_bytes([head[i], head[i + 1], head[i + 2], head[i + 3]]);
    if word(0) != MAGIC || word(8) > MOST {
        return Err(wrong());
    }
    room.resize(word(8) as usize, 0);
    from.read_exact(room)?;
    let mut rest = Rest(room);
    match word(4) {
        WORDS => {
            let number = rest.long().ok_or_else(wrong)?;
            Ok(Message::Words(number as u64, serde_json::from_slice(rest.0)?))
        }
        BLOCK => rest.block().map(Message::Block).ok_or_else(wrong),
        _ => Err(wrong()),
    }
}

/// What is left to read of a message.
struct Rest<'a>(&'a [u8]);

impl Rest<'_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (first, rest) = self.0.split_first_chunk::<N>()?;
        self.0 = rest;
        Some(*first)
    }

    fn int(&mut self) -> Option<u32> {
        self.take().map(u32::from_le_bytes)
    }

    fn long(&mut self) -> Option<i64> {
        self.take().map(i64::from_le_bytes)
    }

    fn number(&mut self) -> Option<f64> {
        self.take().map(f64::from_le_bytes)
    }

    fn block(&mut self) -> Option<Block> {
        let (voice, number, flags, late) = (self.int()?, self.int()?, self.int()?, self.int()?);
        let (count, channels, frames) = (self.int()? as usize, self.int()? as usize, self.int()? as usize);
        let start = self.long()?;
        let pulse = Pulse { tempo: self.number()?, beat: self.number()?, bar: self.int()? };
        // What it announces is what it has: nothing is set aside for more.
        let samples = channels.checked_mul(frames)?;
        (count.checked_mul(16)?.checked_add(samples.checked_mul(4)?)? == self.0.len()).then_some(())?;
        let mut changes = Vec::with_capacity(count);
        for _ in 0..count {
            changes.push(Change { at: self.int()?, setting: self.int()?, value: self.number()? });
        }
        let mut sound = AudioBuffer::new(channels, frames);
        if frames > 0 {
            for (ch, bytes) in self.0.chunks_exact(4 * frames).enumerate() {
                sound.channel_mut(ch).iter_mut().zip(bytes.chunks_exact(4)).for_each(|(x, b)| *x = f32::from_le_bytes([b[0], b[1], b[2], b[3]]));
            }
        }
        Some(Block { voice, number, anew: flags & ANEW != 0, failed: flags & FAILED != 0, late, start, pulse, changes, sound })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_arrive_as_they_left() {
        let (mut pipe, mut room) = (Vec::new(), Vec::new());
        let sound = AudioBuffer::from_channels(vec![vec![0.5, -0.25, 1e-9], vec![1.0, f32::MAX, 0.0]]);
        let changes = vec![Change { at: 2, setting: u32::MAX, value: 0.1 }, Change { at: 0, setting: 3, value: -60.0 }];
        let block = Block { voice: 7, number: 41, anew: true, failed: false, late: 512, start: -12, pulse: Pulse { tempo: 128.5, beat: 7.25, bar: 3 }, changes, sound };
        say(&mut pipe, &mut room, 9, &Ask::Describe { key: "é".into() }).unwrap();
        play(&mut pipe, &mut room, &block).unwrap();
        play(&mut pipe, &mut room, &Block::default()).unwrap();
        let mut from = &pipe[..];
        assert!(matches!(hear::<Ask>(&mut from, &mut room), Ok(Message::Words(9, Ask::Describe { key })) if key == "é"));
        assert!(matches!(hear::<Ask>(&mut from, &mut room), Ok(Message::Block(b)) if b == block));
        assert!(matches!(hear::<Ask>(&mut from, &mut room), Ok(Message::Block(b)) if b == Block::default()));
        assert!(hear::<Ask>(&mut from, &mut room).is_err(), "the pipe is over");
    }

    #[test]
    fn a_spoiled_message_is_refused_without_taking_memory() {
        let (mut pipe, mut room) = (Vec::new(), Vec::new());
        play(&mut pipe, &mut room, &Block { sound: AudioBuffer::new(2, 64), ..Block::default() }).unwrap();
        let hears = |bytes: &[u8]| hear::<Ask>(&mut &bytes[..], &mut Vec::new()).is_ok();
        assert!(hears(&pipe));
        // One number of its head at a time: the name, the kind, the length, how many channels, samples, changes.
        for at in [0, 4, 8, 28, 32, 36] {
            for n in [u32::MAX, 0x7FFF_FFFF, 3] {
                let mut wrong = pipe.clone();
                wrong[at..at + 4].copy_from_slice(&n.to_le_bytes());
                assert!(!hears(&wrong), "{at}: {n}");
            }
        }
    }
}
