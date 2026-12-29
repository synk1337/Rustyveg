//! Who can encode on this computer: the processor always, and the graphics cards FFmpeg can drive
//! (NVIDIA, AMD, Intel).
//!
//! That a card is there, or that FFmpeg knows its encoder, says little: the card may be too old for
//! a codec, its driver for FFmpeg. So each is asked to encode a few frames, once, with the very
//! settings of an export; what answers is kept until Rustyveg closes.

use std::process::Stdio;
use std::sync::{Mutex, OnceLock};

use rveg_core::i18n::n_;
use rveg_video::color::Hdr;

use crate::encode::{VideoCodec, filters, input_args, video_args};
use crate::tools::{command, tools};

/// Who encodes.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Device {
    Processor,
    Nvidia,
    Amd,
    Intel,
}

impl Device {
    /// The graphics cards, in the order they are preferred: a computer often has a small one in its
    /// processor besides the real one.
    pub const CARDS: [Device; 3] = [Device::Nvidia, Device::Amd, Device::Intel];

    /// The name of its maker (`None`: the processor).
    pub fn maker(self) -> Option<&'static str> {
        match self {
            Device::Processor => None,
            Device::Nvidia => Some("NVIDIA"),
            Device::Amd => Some("AMD"),
            Device::Intel => Some("Intel"),
        }
    }
}

/// An encoder that answered.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Maker {
    pub(crate) device: Device,
    /// Only with the settings an older card accepts.
    pub(crate) plain: bool,
}

impl Maker {
    pub fn device(&self) -> Device {
        self.device
    }
}

/// Message when nothing here encodes AV1.
pub const NO_AV1: &str = n_("neither FFmpeg nor the graphics card can encode AV1 here");

type Asked = ((VideoCodec, bool, Device), Option<Maker>);
static ANSWERS: Mutex<Vec<Asked>> = Mutex::new(Vec::new());

fn answer(codec: VideoCodec, hdr: bool, device: Device) -> Option<Option<Maker>> {
    let answers = ANSWERS.lock().unwrap_or_else(|e| e.into_inner());
    answers.iter().find(|(k, _)| *k == (codec, hdr, device)).map(|(_, m)| *m)
}

fn note(codec: VideoCodec, hdr: bool, device: Device, maker: Option<Maker>) {
    let mut answers = ANSWERS.lock().unwrap_or_else(|e| e.into_inner());
    answers.retain(|(k, _)| *k != (codec, hdr, device));
    answers.push(((codec, hdr, device), maker));
}

/// Encodes a few frames for nothing.
fn try_out(codec: VideoCodec, hdr: bool, maker: Maker) -> bool {
    let Some(tools) = tools() else { return false };
    let hdr = hdr.then(Hdr::default);
    let mut cmd = command(&tools.ffmpeg);
    let coding = codec.coding(hdr);
    let status = cmd
        .env("SVT_LOG", "1")
        .args(["-v", "error", "-nostdin"])
        .args(input_args(maker, hdr.as_ref()))
        .args(["-f", "lavfi", "-i", &format!("color=c=gray:s=640x360:r=30,format={}", coding.ffmpeg()), "-frames:v", "6"])
        .args(["-vf", &filters(codec, maker, hdr.as_ref())])
        .args(video_args(codec, maker, 20.0, hdr.as_ref(), (640, 360), 30.0))
        .args(["-f", "null", "-"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    status.is_ok_and(|s| s.success())
}

fn ask(codec: VideoCodec, hdr: bool, device: Device) -> Option<Maker> {
    if let Some(known) = answer(codec, hdr, device) {
        return known;
    }
    // The encoders of the processor come with FFmpeg; AV1 is not in every one of them.
    let best = Maker { device, plain: false };
    let found = match device {
        Device::Processor if codec != VideoCodec::Av1 => Some(best),
        Device::Processor => Some(best).filter(|m| try_out(codec, hdr, *m)),
        _ if codec.is_prores() => None,
        _ => [best, Maker { plain: true, ..best }].into_iter().find(|m| try_out(codec, hdr, *m)),
    };
    note(codec, hdr, device, found);
    found
}

/// The cards to ask: all, or only the one named by `RUSTYVEG_CARD` (`nvidia`, `amd`, `intel`,
/// `none`), to test one on a computer that has several.
fn wanted(device: Device) -> bool {
    static ONLY: OnceLock<Option<String>> = OnceLock::new();
    let only = ONLY.get_or_init(|| std::env::var("RUSTYVEG_CARD").ok());
    only.as_ref().is_none_or(|name| device.maker().is_some_and(|m| m.eq_ignore_ascii_case(name)))
}

/// The cards that encode `codec`; those not yet asked are asked together.
fn cards(codec: VideoCodec, hdr: bool) -> Vec<Maker> {
    let answers = std::thread::scope(|s| Device::CARDS.map(|d| s.spawn(move || if wanted(d) { ask(codec, hdr, d) } else { None })).map(|t| t.join().ok().flatten()));
    answers.into_iter().flatten().collect()
}

/// The smallest side of a picture that goes to a card. They refuse the smaller ones, or worse: AMD's never ends on
/// some (HEVC in 10 bits, 128 pixels). The processor makes them in no time.
const SMALLEST: u32 = 144;

/// Who can encode a movie of `size` in `codec`, the one to take first: a card if `fast`, the others in
/// case it refuses this very movie (too large for it, busy elsewhere). Otherwise the processor, and a
/// card only for what the processor cannot do. The first call for a codec takes a second or two.
pub fn encoders(codec: VideoCodec, hdr: bool, size: (u32, u32), fast: bool) -> Vec<Maker> {
    let fast = fast && size.0.min(size.1) >= SMALLEST;
    let processor = || ask(codec, hdr, Device::Processor);
    if !fast && let Some(processor) = processor() {
        return vec![processor];
    }
    let mut all = cards(codec, hdr);
    all.extend(processor());
    all
}

/// What is known about a codec without asking: the card that encodes it (`None`: none does), and
/// whether the processor does. `None`: not asked yet ([`look`]).
pub fn known(codec: VideoCodec, hdr: bool) -> Option<(Option<Device>, bool)> {
    let processor = answer(codec, hdr, Device::Processor)?.is_some();
    let mut first = None;
    for d in Device::CARDS.into_iter().filter(|d| wanted(*d)) {
        first = first.or(answer(codec, hdr, d)?.map(|m| m.device));
    }
    Some((first, processor))
}

/// Asks everyone about every codec, `first` before the others, for [`known`]; takes a few seconds,
/// off the interface thread.
pub fn look(first: VideoCodec, hdr: bool) {
    for codec in [first].into_iter().chain(VideoCodec::ALL) {
        if !hdr || codec.supports_hdr() {
            cards(codec, hdr);
            ask(codec, hdr, Device::Processor);
        }
    }
}
