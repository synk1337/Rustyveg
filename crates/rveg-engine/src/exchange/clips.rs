//! The timeline as a folder of finished clips, for the programs that open nothing: one movie for each cut, as it
//! is seen here, and the other sounds beside. One after the other, they are the whole of it.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use rveg_audio::fx::unless;
use rveg_core::i18n::{tr, trc};
use rveg_core::{Time, tr};
use rveg_media::convert::{SoundCodec, write_sound};
use rveg_media::{EncodeOptions, Mix, Track, VideoCodec};

use super::bake::{called, file_name};
use crate::document::write_atomic;
use crate::export::{Draft, IS_A_SOURCE, Progress, Reel, Render, film_of, is_a_source, together};
use crate::model::{Id, Project};
use crate::render_audio::render_audio_to;
use crate::render_video::{Quality, is_matte, output_size, plan_frame};
use crate::runtime::Runtime;
use crate::subtitles;

/// Constant quality of the clips, that will be encoded once more.
const QUALITY: u8 = 15;

/// A part of the timeline between two cuts, in frames, and the clip that is seen.
struct Shot {
    from: i64,
    to: i64,
    name: String,
}

/// Writes them in `folder`, which is made. `texts`: the texts are in a file of their own, not in the pictures.
pub(super) fn write(p: &Project, rt: &Runtime, folder: &Path, texts: bool, progress: &Progress, render: &Render) -> Result<Vec<PathBuf>, String> {
    let mut p = p.playing().into_owned();
    // Each clip is a part of the whole: it is not brought to a loudness of its own.
    p.loudness = None;
    p.settings.channels = p.settings.channels.min(2);
    let mut files = Vec::new();
    let mut cues = Vec::new();
    if texts {
        let solo = p.video_tracks.iter().any(|t| t.solo);
        let seen: Vec<usize> = (0..p.video_tracks.len()).filter(|i| p.video_tracks[*i].plays(solo)).collect();
        cues = subtitles::cues_of(&p, &seen);
        let gone: HashSet<Id> = p.video_tracks.iter().flat_map(|t| &t.events).filter(|e| subtitles::is_title_clip(&p, e)).map(|e| e.id).collect();
        p.video_tracks.iter_mut().for_each(|t| t.events.retain(|e| !gone.contains(&e.id)));
    }
    let rate = p.settings.frame_rate;
    let end = rate.frame_at(p.duration() - Time(1)).max(0) + 1;
    let (shots, with) = shots(&p, end);
    // The sounds that do not go with those pictures: each track apart.
    let heard = p.heard();
    let others: Vec<usize> = (0..p.audio_tracks.len()).filter(|i| heard(&p.audio_tracks[*i]) && p.audio_tracks[*i].events.iter().any(|e| !with.contains(&e.id))).collect();
    drop(heard);
    let total: i64 = shots.iter().map(|s| s.to - s.from).sum();
    let each = 1 + end / 30;
    progress.begin(total + each * others.len() as i64);
    std::fs::create_dir_all(folder).map_err(|e| tr!("{path}: {error}", path = folder.display(), error = e))?;
    let free = |out: &Path| if is_a_source(&p, rt, out) { Err(tr(IS_A_SOURCE).to_owned()) } else { Ok(()) };
    let own = only(&p, |id| with.contains(&id));
    let s = &p.settings;
    let record = |project: &Project, from: Time, to: Time| {
        unless(&|| progress.is_cancelled(), || {
            Mix::record(s.sample_rate, s.channels, |write| {
                render_audio_to(project, rt, from, to, |block| {
                    progress.go_on()?;
                    write(block)
                })
            })
        })
    };
    let codec = super::bake::fitting(VideoCodec::H264, s.hdr.is_some(), output_size(s, Quality::FULL));
    let made = together(shots.len(), progress, &|n, stop| {
        let shot = &shots[n];
        let out = folder.join(format!("{:03} {}.{}", n + 1, shot.name, codec.extension()));
        free(&out)?;
        let draft = Draft::new(&out, "partial", codec.extension());
        let sounds = if with.is_empty() { Vec::new() } else { vec![Track::only(record(&own, rate.time_of_frame(shot.from), rate.time_of_frame(shot.to))?)] };
        let opts = EncodeOptions { codec, crf: QUALITY, fast: true, hdr: s.hdr, ..Default::default() };
        let reel = Reel { out: &draft.0, size: output_size(s, Quality::FULL), rate, opts, total: shot.to - shot.from, along: sounds.into(), may_stand: false, shared: true };
        let counted = std::cell::Cell::new(0);
        film_of(&reel, &|i| plan_frame(&p, rt, shot.from + i, Quality::FULL), &|made| progress.add(made - counted.replace(made)), &|| stop.asked(), render)?;
        draft.settle(&out)
    })?;
    files.extend(made);
    for (n, i) in others.into_iter().enumerate() {
        let t = p.audio_tracks[i].id;
        let mut alone = only(&p, |id| !with.contains(&id));
        // What lowers it is on the other tracks, that are not heard here.
        crate::duck::to_points(&mut alone, t);
        alone.audio_tracks[i].bus.into_iter().for_each(|b| _ = crate::duck::to_points(&mut alone, b));
        alone.audio_tracks.iter_mut().filter(|x| x.id != t).for_each(|x| x.events.clear());
        let mix = record(&alone, Time::ZERO, rate.time_of_frame(end))?;
        let name = &p.audio_tracks[i].name;
        let out = folder.join(format!("{} {}{}.wav", tr!("Sound"), n + 1, if name.is_empty() { String::new() } else { format!(" {}", file_name(name)) }));
        free(&out)?;
        let draft = Draft::new(&out, "partial", "wav");
        write_sound(&mix, &Default::default(), &draft.0, SoundCodec::Wav, 0, &mut |_| progress.go_on().is_ok())?;
        files.push(draft.settle(&out)?);
        progress.add(each);
    }
    if !cues.is_empty() {
        let out = folder.join(format!("{}.srt", tr!("Texts")));
        write_atomic(&out, format!("\u{feff}{}", subtitles::to_srt(&cues)).as_bytes(), false).map_err(|e| tr!("{path}: {error}", path = out.display(), error = e))?;
        files.push(out);
    }
    Ok(files)
}

/// The project with these sounds only.
fn only(p: &Project, keep: impl Fn(Id) -> bool) -> Project {
    let mut out = p.clone();
    out.audio_tracks.iter_mut().for_each(|t| t.events.retain(|e| keep(e.id)));
    out
}

/// Where the timeline is cut, up to frame `end`: where the track that is seen the longest is. With the sounds that
/// go with its pictures.
fn shots(p: &Project, end: i64) -> (Vec<Shot>, HashSet<Id>) {
    let rate = p.settings.frame_rate;
    let solo = p.video_tracks.iter().any(|t| t.solo);
    let long = |i: &usize| p.video_tracks[*i].events.iter().map(|e| e.length.0).sum::<i64>();
    // Of two as long, the lowest one.
    let main = (0..p.video_tracks.len()).filter(|i| p.video_tracks[*i].plays(solo) && !is_matte(p, p.video_tracks[*i].id)).max_by_key(|i| (long(i), *i)).filter(|i| long(i) > 0);
    let events = main.map_or(&[][..], |m| &p.video_tracks[m].events);
    let mut out: Vec<Shot> = Vec::new();
    let mut last = 0;
    let mut add = |from: i64, to: i64, name: String| {
        if to > from {
            out.push(Shot { from, to, name });
        }
    };
    for (k, e) in events.iter().enumerate() {
        let start = rate.frame_at(e.start).max(last);
        let next = events.get(k + 1).filter(|n| n.start < e.end());
        // In the middle of a transition.
        let stop = next.map_or(e.end(), |n| n.start + (e.end() - n.start).scale(0.5));
        let stop = rate.frame_at(stop + rate.frame_duration().scale(0.5)).min(end);
        add(last, start, trc("file name", "empty").to_owned());
        add(start, stop, called(p, e.media));
        last = last.max(stop).max(start);
    }
    add(last, end, if main.is_some() { trc("file name", "empty").to_owned() } else { tr!("clip").to_owned() });
    // A sound filmed with a picture goes with it, wherever it is.
    let groups: HashSet<Id> = events.iter().filter_map(|e| e.group).collect();
    let with = p.audio_tracks.iter().flat_map(|t| &t.events).filter(|e| e.group.is_some_and(|g| groups.contains(&g))).map(|e| e.id).collect();
    (out, with)
}
