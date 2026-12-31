//! What an export makes of a project: a movie, a GIF or its sound; the shape and the size of its
//! picture, its frame rate, and what it may weigh.
//!
//! The picture is not made at the size of the project and enlarged or reduced afterwards: it is
//! computed at the size it goes out. A 4K export of a Full HD project shows the details of its 4K
//! clips, and its titles are drawn at that size.

use rveg_core::{FrameRate, Time};
use rveg_media::{EncodeOptions, Grade, VideoCodec};
pub use rveg_media::convert::{GIF_RATES, SoundCodec};
use rveg_video::{Bars, CropRect, Fit};

use crate::chapters::Chapters;
use crate::render_video::{output_size, plan_frame};
use crate::{Node, Project, ProjectSettings, Quality, Runtime, subtitles};
pub use crate::parts::Parts;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum What {
    Video(VideoCodec),
    Gif,
    Sound(SoundCodec),
}

impl What {
    pub fn extension(self) -> &'static str {
        match self {
            What::Video(codec) => codec.extension(),
            What::Gif => "gif",
            What::Sound(codec) => codec.extension(),
        }
    }
}

/// The proportions of the picture.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum Shape {
    /// Those of the project.
    #[default]
    Project,
    /// 16:9.
    Wide,
    /// 9:16.
    Tall,
    /// 4:5.
    Portrait,
    /// 1:1.
    Square,
}

impl Shape {
    pub const ALL: [Shape; 5] = [Shape::Project, Shape::Tall, Shape::Portrait, Shape::Square, Shape::Wide];

    /// Width and height.
    pub fn ratio(self) -> Option<(u32, u32)> {
        match self {
            Shape::Project => None,
            Shape::Wide => Some((16, 9)),
            Shape::Tall => Some((9, 16)),
            Shape::Portrait => Some((4, 5)),
            Shape::Square => Some((1, 1)),
        }
    }
}

/// How the picture of the project goes into another shape.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum Framing {
    /// It covers everything: what sticks out is cut.
    Fill,
    /// It is whole, over itself enlarged and blurred.
    #[default]
    Blur,
    /// It is whole, over black.
    Black,
}

/// The size of the picture, by the number of lines of its short side: 1080 is Full HD, upright too.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum Lines {
    /// As in the project.
    #[default]
    Project,
    Exactly(u32),
    /// The project's, or that many if it has fewer.
    AtLeast(u32),
    /// The project's, or that many if it has more.
    AtMost(u32),
}

/// Where the subtitles of a movie are.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum Captions {
    /// In its picture, for everyone.
    #[default]
    Picture,
    /// In its file: whoever watches it shows or hides them.
    File,
    /// In files of their own beside it, for a site to be given them.
    Beside,
}

#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Order {
    pub what: What,
    /// Constant quality (see [`rveg_media::EncodeOptions::crf`]).
    pub quality: u8,
    /// What takes its place in the formats made to go on editing.
    pub grade: Grade,
    /// Where the project shows nothing, neither does the movie, if its format knows how.
    pub clear: bool,
    /// Encoded by the graphics card, if one can.
    pub fast: bool,
    pub audio_kbps: u32,
    /// A project on six speakers stays so, where there is room for them.
    pub around: bool,
    /// Its sound as home cinemas read it (AC-3), in a movie to watch.
    pub ac3: bool,
    /// The sounds that go with the mix.
    pub parts: Parts,
    pub shape: Shape,
    pub framing: Framing,
    /// What [`Framing::Fill`] keeps, from the left or the top (0) to the right or the bottom (1).
    pub at: f32,
    pub lines: Lines,
    /// `None`: the project's. Never more than that: it would only repeat frames.
    pub rate: Option<FrameRate>,
    /// Bytes, at most: the quality is then whatever fits.
    pub limit: Option<u64>,
    /// An HDR project stays HDR.
    pub hdr: bool,
    /// The markers that are its chapters.
    pub chapters: Chapters,
    pub captions: Captions,
}

impl Default for Order {
    fn default() -> Order {
        Order {
            what: What::Video(VideoCodec::H264),
            quality: 18,
            grade: Grade::High,
            clear: false,
            fast: false,
            audio_kbps: 320,
            around: true,
            ac3: false,
            parts: Parts::None,
            shape: Shape::Project,
            framing: Framing::Blur,
            at: 0.5,
            lines: Lines::Project,
            rate: None,
            limit: None,
            hdr: true,
            chapters: Chapters::None,
            captions: Captions::Picture,
        }
    }
}

/// The largest side of a picture.
const MOST: u32 = 8192;

/// How a frame of the project becomes a frame of the export.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Making {
    /// The project's picture, relative to its own size.
    scale: f32,
    /// Put in a frame of another shape, of this size.
    place: Option<(CropRect, Bars, (u32, u32))>,
}

impl Order {
    /// Whether the picture has another shape than the project's.
    pub fn reshapes(&self, s: &ProjectSettings) -> bool {
        self.shape.ratio().is_some_and(|(w, h)| u64::from(s.width) * u64::from(h) != u64::from(s.height) * u64::from(w))
    }

    /// Its short side.
    fn short(&self, s: &ProjectSettings) -> u32 {
        let own = s.width.min(s.height).max(2);
        match self.lines {
            Lines::Project => own,
            Lines::Exactly(n) => n.max(2),
            Lines::AtLeast(n) => own.max(n),
            Lines::AtMost(n) => own.min(n.max(2)),
        }
    }

    fn making(&self, s: &ProjectSettings) -> Making {
        let (w, h) = (f64::from(s.width.max(1)), f64::from(s.height.max(1)));
        let short = f64::from(self.short(s));
        let Some((rw, rh)) = self.shape.ratio().filter(|_| self.reshapes(s)) else {
            return Making { scale: (short / w.min(h)).min(f64::from(MOST) / w.max(h)) as f32, place: None };
        };
        let ratio = f64::from(rw) / f64::from(rh);
        let (long, even) = (short * ratio.max(1.0 / ratio), |v: f64| ((v / 2.0).round() as u32 * 2).clamp(2, MOST));
        let out = if ratio >= 1.0 { (even(long), even(short)) } else { (even(short), even(long)) };
        let (kx, ky) = (f64::from(out.0) / w, f64::from(out.1) / h);
        let scale = if self.framing == Framing::Fill { kx.max(ky) } else { kx.min(ky) }.min(f64::from(MOST) / w.max(h)) as f32;
        let (iw, ih) = output_size(s, Quality { scale, ..Quality::FULL });
        let rect = match self.framing {
            Framing::Fill => {
                let mut r = CropRect::fill(iw, ih, f64::from(out.0) / f64::from(out.1));
                let at = f64::from(self.at.clamp(0.0, 1.0));
                r.center_x = r.width / 2.0 + (f64::from(iw) - r.width).max(0.0) * at;
                r.center_y = r.height / 2.0 + (f64::from(ih) - r.height).max(0.0) * at;
                r
            }
            _ => CropRect::fit(iw, ih, f64::from(out.0) / f64::from(out.1)),
        };
        let bars = match self.framing {
            Framing::Fill => Bars::Empty,
            Framing::Blur => Bars::BLUR,
            Framing::Black if self.is_clear() => Bars::Empty,
            Framing::Black => Bars::Color([0.0; 3]),
        };
        Making { scale, place: Some((rect, bars, out)) }
    }

    /// Size of its picture, in pixels (an odd size is made even by the encoders).
    pub fn size(&self, s: &ProjectSettings) -> (u32, u32) {
        let making = self.making(s);
        making.place.map_or_else(|| output_size(s, Quality { scale: making.scale, ..Quality::FULL }), |(.., size)| size)
    }

    /// Its frame rate.
    pub fn frame_rate(&self, s: &ProjectSettings) -> FrameRate {
        self.rate.filter(|r| r.fps() < s.frame_rate.fps() - 0.01).unwrap_or(s.frame_rate)
    }

    /// Whether what is transparent stays so.
    pub fn is_clear(&self) -> bool {
        self.clear && matches!(self.what, What::Video(codec) if codec.supports_clear())
    }

    /// Bytes, at most, if it can be made to fit: neither a sound can, nor what is made to go on editing.
    pub fn limit(&self) -> Option<u64> {
        let fits = match self.what {
            What::Video(codec) => codec.grades().is_empty() && !self.is_clear(),
            What::Gif => true,
            What::Sound(_) => false,
        };
        self.limit.filter(|_| fits)
    }

    /// The sounds that go with the mix, where there is room for them: a movie that must fit has better to do with it.
    pub fn parts(&self) -> Parts {
        let room = match self.what {
            What::Video(codec) => codec != VideoCodec::Pictures && self.limit().is_none(),
            What::Gif => false,
            What::Sound(_) => true,
        };
        if room { self.parts } else { Parts::None }
    }

    /// Its chapters, if its file holds some.
    pub fn chapters(&self) -> Chapters {
        let room = match self.what {
            What::Video(codec) => codec.has_words(),
            What::Gif => false,
            What::Sound(codec) => codec.has_chapters(),
        };
        if room { self.chapters } else { Chapters::None }
    }

    /// Where its subtitles are: in the picture where there is nowhere else.
    pub fn captions(&self) -> Captions {
        if matches!(self.what, What::Video(codec) if codec.has_words()) { self.captions } else { Captions::Picture }
    }

    /// On how many channels its sound is.
    pub fn channels(&self, s: &ProjectSettings) -> usize {
        // An MP3 has two at most; and whoever wants a movie to be light does not listen to it on six speakers.
        let room = !matches!(self.what, What::Sound(SoundCodec::Mp3) | What::Gif) && self.limit().is_none();
        if self.around && room { s.channels } else { s.channels.min(2) }
    }

    /// How much each second of its sound weighs (kb/s): twice as much on six speakers.
    pub fn kbps(&self, s: &ProjectSettings) -> u32 {
        if self.channels(s) > 2 { 2 * self.audio_kbps } else { self.audio_kbps }
    }

    /// Whether it comes out in HDR.
    pub fn is_hdr(&self, s: &ProjectSettings) -> bool {
        // Some only have the usual range; H.264 too, but whoever asks for both has to be told.
        let can = matches!(self.what, What::Video(codec) if codec.supports_hdr() || codec == VideoCodec::H264);
        s.hdr.is_some() && self.hdr && can && self.limit().is_none()
    }

    /// How a movie of `s`, itself made by [`Order::project`], is encoded in `codec`.
    pub(crate) fn encoding(&self, codec: VideoCodec, s: &ProjectSettings) -> EncodeOptions {
        EncodeOptions { codec, grade: self.grade, clear: self.is_clear(), crf: self.quality, fast: self.fast, audio_kbps: self.audio_kbps, ac3: self.ac3, hdr: s.hdr }
    }

    /// The project as it is exported: at its frame rate, in its range, and without the subtitles that are kept apart.
    pub fn project(&self, p: &Project) -> Project {
        let mut p = p.clone();
        p.settings.frame_rate = self.frame_rate(&p.settings);
        if !self.is_hdr(&p.settings) {
            p.settings.hdr = None;
        }
        if self.captions() != Captions::Picture {
            subtitles::hide(&mut p);
        }
        p
    }

    /// The graph of frame `index` of `p`, itself made by [`Order::project`].
    pub(crate) fn plan(&self, p: &Project, rt: &Runtime, index: i64) -> Node {
        let making = self.making(&p.settings);
        let node = plan_frame(p, rt, index, Quality { scale: making.scale, whole: true, clear: self.is_clear(), ..Quality::FULL });
        let Some((rect, bars, (width, height))) = making.place else { return node };
        let behind = || {
            let (w, h) = output_size(&p.settings, Quality { scale: making.scale, ..Quality::FULL });
            CropRect::fill(w, h, f64::from(width) / f64::from(height))
        };
        let bars = (!bars.is_empty()).then(|| (bars, behind()));
        Node::Place { input: Box::new(node), rect, trail: None, bars, fit: Fit::KEEP, width, height }
    }

    /// What it looks like at `t`, `lines` high or wide at most: for a small picture of it.
    pub fn glimpse(&self, p: &Project, rt: &Runtime, t: Time, lines: u32) -> Node {
        let small = Order { lines: Lines::Exactly(lines), rate: None, ..*self };
        let p = small.project(p);
        small.plan(&p, rt, p.settings.frame_rate.frame_at(t))
    }
}

#[cfg(test)]
mod tests {
    use rveg_core::PluginRef;
    use rveg_core::params::values;
    use rveg_video::color::Hdr;

    use super::*;
    use crate::{MediaSource, VideoEvent, run};

    fn settings(width: u32, height: u32) -> ProjectSettings {
        ProjectSettings { width, height, frame_rate: FrameRate::FPS_60, ..Default::default() }
    }

    #[test]
    fn a_picture_has_the_size_asked_for() {
        let (hd, tall) = (settings(1920, 1080), settings(1080, 1920));
        let of = |shape, lines| Order { shape, lines, ..Default::default() };
        assert_eq!(of(Shape::Project, Lines::Project).size(&hd), (1920, 1080));
        assert_eq!(of(Shape::Project, Lines::Exactly(720)).size(&hd), (1280, 720));
        assert_eq!(of(Shape::Project, Lines::AtLeast(1440)).size(&hd), (2560, 1440));
        assert_eq!(of(Shape::Project, Lines::AtLeast(1440)).size(&settings(3840, 2160)), (3840, 2160));
        assert_eq!(of(Shape::Project, Lines::AtMost(1440)).size(&hd), (1920, 1080));
        assert_eq!(of(Shape::Project, Lines::AtMost(360)).size(&hd), (640, 360));
        assert_eq!(of(Shape::Project, Lines::Exactly(720)).size(&tall), (720, 1280), "the short side counts");
        assert_eq!(of(Shape::Tall, Lines::Exactly(1080)).size(&hd), (1080, 1920));
        assert_eq!(of(Shape::Tall, Lines::Exactly(1080)).size(&tall), (1080, 1920));
        assert!(of(Shape::Tall, Lines::Project).reshapes(&hd) && !of(Shape::Tall, Lines::Project).reshapes(&tall));
        assert_eq!(of(Shape::Portrait, Lines::Exactly(1080)).size(&hd), (1080, 1350));
        assert_eq!(of(Shape::Square, Lines::Project).size(&hd), (1080, 1080));
        assert_eq!(of(Shape::Wide, Lines::Exactly(1080)).size(&tall), (1920, 1080));
        // Whatever is asked for, a size an encoder may take.
        assert!(of(Shape::Project, Lines::Exactly(4320)).size(&settings(5120, 1440)).0 <= MOST);
    }

    #[test]
    fn a_rate_is_only_ever_lowered_and_hdr_only_kept_where_it_can_be() {
        let mut s = settings(1920, 1080);
        let of = |rate| Order { rate, ..Default::default() };
        assert_eq!(of(Some(FrameRate::FPS_30)).frame_rate(&s), FrameRate::FPS_30);
        assert_eq!(of(Some(FrameRate::FPS_120)).frame_rate(&s), FrameRate::FPS_60);
        assert_eq!(of(None).frame_rate(&s), FrameRate::FPS_60);
        s.hdr = Some(Hdr::default());
        let hevc = Order { what: What::Video(VideoCodec::Hevc), ..Default::default() };
        assert!(Order { what: What::Video(VideoCodec::ProRes), limit: Some(1), ..hevc }.is_hdr(&s), "nothing makes it fit");
        assert!([VideoCodec::WebM, VideoCodec::Pictures].iter().all(|c| !Order { what: What::Video(*c), ..hevc }.is_hdr(&s)));
        assert!(hevc.is_hdr(&s) && !Order { hdr: false, ..hevc }.is_hdr(&s) && !Order { limit: Some(1), ..hevc }.is_hdr(&s) && !Order { what: What::Gif, ..hevc }.is_hdr(&s));
    }

    /// Red on the left half, blue on the right one, 320 × 180.
    fn halves() -> (Project, Runtime) {
        let mut p = Project::new(ProjectSettings { width: 320, height: 180, ..Default::default() });
        p.add_video_track("Top");
        p.add_video_track("Bottom");
        for (track, color, shift) in [(1, [0.0, 0.0, 1.0, 1.0], 0.0), (0, [1.0, 0.0, 0.0, 1.0], 160.0)] {
            let generator = PluginRef::new("rveg.gen.solid", values([("color", color.into())]));
            let m = p.add_media("Solid", MediaSource::VideoGenerator { generator, width: 320, height: 180 });
            let id = p.new_id();
            let mut e = VideoEvent::new(id, m, Time::ZERO, Time::from_seconds(1.0));
            if shift > 0.0 {
                let r = CropRect::full(320, 180);
                e.pan_crop = Some(rveg_video::PanCrop::new(rveg_core::Envelope::constant(r.centered_at(160.0 + shift, 90.0))));
            }
            p.video_tracks[track].add(e);
        }
        let rt = Runtime::for_project(&p);
        (p, rt)
    }

    #[test]
    fn a_wide_picture_goes_upright_cut_or_whole() {
        let (p, rt) = halves();
        let of = |framing, at| Order { shape: Shape::Tall, framing, at, lines: Lines::Exactly(180), ..Default::default() };
        let frame = |o: Order| run(o.plan(&p, &rt, 3));
        let is_red = |c: rveg_video::Rgba| c.r > 0.9 && c.b < 0.1;
        let is_blue = |c: rveg_video::Rgba| c.b > 0.9 && c.r < 0.1;
        // Cut: only what is asked for shows, from top to bottom.
        for (at, left, right) in [(0.0, true, true), (0.5, true, false), (1.0, false, false)] {
            let f = frame(of(Framing::Fill, at));
            assert_eq!(f.size(), (180, 320));
            for y in [2, 160, 317] {
                assert!(if left { is_red(f.get(4, y)) } else { is_blue(f.get(4, y)) }, "{at}: {:?}", f.get(4, y));
                assert!(if right { is_red(f.get(175, y)) } else { is_blue(f.get(175, y)) }, "{at}: {:?}", f.get(175, y));
            }
        }
        // Whole, over black or over itself.
        for framing in [Framing::Black, Framing::Blur] {
            let f = frame(of(framing, 0.5));
            assert_eq!(f.size(), (180, 320));
            assert!(is_red(f.get(4, 160)) && is_blue(f.get(175, 160)), "{framing:?}");
            let bar = f.get(20, 20);
            assert!(bar.a > 0.99 && if framing == Framing::Black { bar.r + bar.b < 0.01 } else { bar.r > 0.3 && bar.r < 0.95 }, "{framing:?}: {bar:?}");
        }
        assert_eq!(run(of(Framing::Blur, 0.5).glimpse(&p, &rt, Time::ZERO, 54)).size(), (54, 96));
    }

    #[test]
    fn what_the_project_does_not_show_stays_transparent_if_asked() {
        let mut p = Project::new(ProjectSettings { width: 320, height: 180, ..Default::default() });
        p.add_video_track("V");
        let solid = PluginRef::new("rveg.gen.solid", values([("color", [1.0, 0.0, 0.0, 0.5].into())]));
        let m = p.add_media("Solid", MediaSource::VideoGenerator { generator: solid, width: 160, height: 180 });
        let id = p.new_id();
        p.video_tracks[0].add(VideoEvent::new(id, m, Time::ZERO, Time::from_seconds(1.0)));
        let rt = Runtime::for_project(&p);
        let of = |codec, clear, shape| run(Order { what: What::Video(codec), clear, shape, framing: Framing::Black, ..Default::default() }.plan(&p, &rt, 3));
        let clear = of(VideoCodec::ProRes, true, Shape::Project);
        assert!((clear.get(160, 90).a - 0.5).abs() < 0.01 && clear.get(5, 90).a == 0.0, "{:?} {:?}", clear.get(160, 90), clear.get(5, 90));
        // Put in another shape, what is around is not black either.
        assert_eq!(of(VideoCodec::WebM, true, Shape::Square).get(90, 4).a, 0.0);
        // Over black otherwise, or where the format has no transparency.
        for f in [of(VideoCodec::ProRes, false, Shape::Project), of(VideoCodec::H264, true, Shape::Project), of(VideoCodec::DnxHr, true, Shape::Square)] {
            assert!(f.get(2, 2).a == 1.0 && f.get(2, 2).r == 0.0, "{:?}", f.get(2, 2));
        }
    }

    #[test]
    fn a_larger_export_draws_titles_at_its_size() {
        let mut p = Project::new(ProjectSettings { width: 320, height: 180, ..Default::default() });
        p.add_video_track("V");
        let solid = PluginRef::new("rveg.gen.solid", values([("color", [0.0, 0.0, 0.0, 0.0].into())]));
        let m = p.add_media("Title", MediaSource::VideoGenerator { generator: solid, width: 320, height: 180 });
        let id = p.new_id();
        let mut e = VideoEvent::new(id, m, Time::ZERO, Time::from_seconds(1.0));
        e.fx.push(PluginRef::new("rveg.title", values([("text", "HIM".into())])));
        p.video_tracks[0].add(e);
        let rt = Runtime::for_project(&p);
        let small = run(Order::default().plan(&p, &rt, 5));
        let large = run(Order { lines: Lines::Exactly(720), ..Default::default() }.plan(&p, &rt, 5));
        assert_eq!((small.size(), large.size()), ((320, 180), (1280, 720)));
        // The share of the pixels that are neither black nor white: the edges get thinner.
        let grey = |f: &rveg_video::Frame| {
            let (w, h) = f.size();
            let lit = (0..h).flat_map(|y| (0..w).map(move |x| (x, y))).map(|(x, y)| f.get(x, y).g).filter(|g| *g > 0.02);
            let (all, soft) = lit.fold((0.0, 0.0), |(a, s), g| (a + 1.0, s + if g < 0.95 { 1.0 } else { 0.0 }));
            soft / all
        };
        assert!(grey(&large) < grey(&small) * 0.45, "{} against {}", grey(&large), grey(&small));
        // The same picture otherwise.
        let back = large.downscale(320, 180);
        let gap = (0..180).flat_map(|y| (0..320).map(move |x| (x, y))).map(|(x, y)| (back.get(x, y).g - small.get(x, y).g).abs()).sum::<f32>() / 57_600.0;
        assert!(gap < 0.01, "{gap}");
    }
}
