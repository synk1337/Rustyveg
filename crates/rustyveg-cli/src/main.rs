//! `rustyveg-render`: command-line rendering of a Rustyveg project (or of the demo).
//!
//! ```text
//! rustyveg-render [PROJECT.rveg] [--out DIR] [--video]
//! rustyveg-render EDIT.xml --save PROJECT.rveg
//! rustyveg-render PROJECT.rveg --save EDIT.xml|EDIT.edl
//! rustyveg-render [PROJECT.rveg] --export MOVIE.mp4 [--codec h264|hevc|av1|webm|prores|dnxhr|png] [--grade G] [--transparent] [--sounds buses|tracks] [--stereo] [--ac3] [--chapters] [--subtitles file|beside] [--fast] [--crf N] [--lines N] [--shape 9:16] [--fps N] [--max-mb N] [--from S] [--to S | --region]
//! ```
//!
//! Without a project, renders the built-in demo and also saves it as `demo.rveg` (to open in
//! the application). Writes to the output folder (`out/` by default):
//! - `planche.png`   : 24 frames spread over the project;
//! - `images/*.png`  : a few full-size frames (demo);
//! - `velocite.png`  : the velocity curve and the source time it produces (demo);
//! - `mixage.wav`    : the audio mix;
//! - `video.y4m`     : with `--video`, the complete uncompressed video (VLC, mpv).
//!
//! With `--export`, only encodes the movie (picture and sound) through FFmpeg: H.264 by default,
//! ProRes if the file ends in `.mov`, WebM in `.webm`, a folder of numbered pictures in `.png`, a GIF if it ends in
//! `.gif`, the sound alone in `.mp3`, `.m4a`, `.wav` or `.flac`; `--fast` encodes on the graphics card, if it can.
//! `--grade` is how much ProRes, DNxHR and the pictures keep (proxy, light, normal, high, full), `--transparent`
//! leaves out the background (WebM, ProRes, pictures), and `--sounds` adds each bus or each track apart, after
//! the mix. The sound of a 5.1 project stays so, as AC-3 with `--ac3` (H.264, HEVC, AV1), or is what two
//! speakers play of it with `--stereo`. `--chapters` makes chapters of the markers that have a name, and
//! `--subtitles` keeps the subtitles in the file (`file`) or in files beside it (`beside`), out of the picture. `--lines` is the size of the
//! picture (1080: Full HD), `--shape` its proportions (9:16, 4:5, 1:1, 16:9; the picture whole over
//! blurred edges), `--max-mb` what the file may weigh. `--from` / `--to` (in seconds; `--de` / `--a`
//! also work) export only a part; `--region`, the render region saved in the project.
//!
//! In place of a project, an edit of another program can be given: the XML of Premiere, Resolve,
//! Vegas or Final Cut, or an edit decision list. `--save` only makes a project of it, and says what
//! did not come along. The other way round, `--save` with a name in `.xml`, `.fcpxml`, `.otio` or `.edl`
//! writes the edit for another program, and says what stays behind; `--for` says which one, and `--for capcut`
//! makes a folder that is a project of CapCut. What the other program does not have is rendered, without
//! `--no-render`.

mod export;

use std::fs;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::Ordering;
use std::time::Instant;

use rveg_ai::Engine;
use rveg_ai::between::{Finder, looked_at};
use rveg_core::{FrameRate, Time, VelocityMap, tr, trn};
use rveg_engine::exchange::{Form, Program, Sending};
use rveg_engine::export::{Grade, Progress, VideoCodec};
use rveg_engine::chapters::Chapters;
use rveg_engine::order::{Captions, Lines, Order, Parts, Shape, SoundCodec, What};
use rveg_engine::{Project, Quality, Runtime, demo, document, exchange, loud, plugins, render_audio, render_frames};
use rveg_plugins::Known;
use rveg_video::between::Ways;
use rveg_video::draw::{fill_circle, fill_rect, polyline, stroke_line};
use rveg_video::text::{draw_text, text_width};
use rveg_video::{Frame, Rgba};

/// The frames that slowed-down clips lack, made by the AI engine where they are asked for, as in the editor.
fn make_frames_with_ai() {
    let frames = Finder::new(Engine::beside(std::env::current_exe().unwrap_or_default()));
    if frames.is_ready() {
        rveg_engine::between::make_with(looked_at, move |pair, t| {
            let [a, b] = &pair.pictures;
            let found = frames.find((pair.width as usize, pair.height as usize), [a, b], t)?;
            Ways::new(found.width, found.height, found.covered, found.places)
        });
    }
}

fn main() -> ExitCode {
    // Started by itself to run a plug-in, or the AI models: nothing else.
    rveg_plugins::serve_if_asked();
    rveg_ai::serve_if_asked();
    make_frames_with_ai();
    let mut out_dir = PathBuf::from("out");
    let mut video = false;
    let mut project_path = None;
    let mut export_to: Option<PathBuf> = None;
    let mut save_to: Option<PathBuf> = None;
    let mut codec: Option<VideoCodec> = None;
    let mut order = Order::default();
    let (mut from, mut to): (Option<f64>, Option<f64>) = (None, None);
    let mut region = false;
    let (mut program, mut render): (Option<Program>, bool) = (None, true);
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--out" => match args.next() {
                Some(dir) => out_dir = PathBuf::from(dir),
                None => return usage(tr!("--out expects a folder")),
            },
            "--video" => video = true,
            "--export" => match args.next() {
                Some(file) => export_to = Some(PathBuf::from(file)),
                None => return usage(tr!("--export expects a file (movie.mp4)")),
            },
            "--save" => match args.next() {
                Some(file) => save_to = Some(PathBuf::from(file)),
                None => return usage(tr!("--save expects a file (project.rveg, edit.xml, edit.fcpxml, edit.otio or edit.edl)")),
            },
            "--for" => match args.next().and_then(|name| Program::of_key(&name)) {
                Some(p) => program = Some(p),
                None => return usage(&tr!("--for expects one of these: {names}", names = Program::ALL.map(Program::key).join(", "))),
            },
            "--no-render" => render = false,
            "--codec" => match args.next().as_deref() {
                Some("h264") => codec = Some(VideoCodec::H264),
                Some("hevc" | "h265") => codec = Some(VideoCodec::Hevc),
                Some("prores") => codec = Some(VideoCodec::ProRes),
                Some("av1") => codec = Some(VideoCodec::Av1),
                Some("webm") => codec = Some(VideoCodec::WebM),
                Some("dnxhr") => codec = Some(VideoCodec::DnxHr),
                Some("png") => codec = Some(VideoCodec::Pictures),
                _ => return usage(tr!("--codec expects h264, hevc, av1, webm, prores, dnxhr or png")),
            },
            "--grade" => match args.next().as_deref() {
                Some("proxy") => order.grade = Grade::Proxy,
                Some("light") => order.grade = Grade::Light,
                Some("normal") => order.grade = Grade::Normal,
                Some("high") => order.grade = Grade::High,
                Some("full") => order.grade = Grade::Full,
                _ => return usage(tr!("--grade expects proxy, light, normal, high or full")),
            },
            "--transparent" => order.clear = true,
            "--sounds" => match args.next().as_deref() {
                Some("mix") => order.parts = Parts::None,
                Some("buses") => order.parts = Parts::Buses,
                Some("tracks") => order.parts = Parts::Tracks,
                _ => return usage(tr!("--sounds expects mix, buses or tracks")),
            },
            "--stereo" => order.around = false,
            "--ac3" => order.ac3 = true,
            "--fast" => order.fast = true,
            "--chapters" => order.chapters = Chapters::Named,
            "--subtitles" => match args.next().as_deref() {
                Some("picture") => order.captions = Captions::Picture,
                Some("file") => order.captions = Captions::File,
                Some("beside") => order.captions = Captions::Beside,
                _ => return usage(tr!("--subtitles expects picture, file or beside")),
            },
            "--crf" => match args.next().and_then(|v| v.parse::<u8>().ok()).filter(|v| *v <= 51) {
                Some(v) => order.quality = v,
                None => return usage(tr!("--crf expects a number from 0 (lossless) to 51")),
            },
            "--lines" => match args.next().and_then(|v| v.parse::<u32>().ok()).filter(|v| (64..=4320).contains(v)) {
                Some(v) => order.lines = Lines::Exactly(v),
                None => return usage(tr!("--lines expects the size of the short side, in pixels (e.g. 1080)")),
            },
            "--shape" => {
                let asked = args.next().unwrap_or_default();
                match Shape::ALL.into_iter().find(|s| s.ratio().is_some_and(|(w, h)| asked == format!("{w}:{h}"))) {
                    Some(shape) => order.shape = shape,
                    None => return usage(tr!("--shape expects 16:9, 9:16, 4:5 or 1:1")),
                }
            }
            "--fps" => match args.next().and_then(|v| v.parse::<u32>().ok()).filter(|v| (1..=240).contains(v)) {
                Some(v) => order.rate = Some(FrameRate::new(v, 1)),
                None => return usage(tr!("--fps expects a whole number of frames per second")),
            },
            "--max-mb" => match args.next().and_then(|v| v.replace(',', ".").parse::<f64>().ok()).filter(|v| v.is_finite() && *v >= 0.1) {
                Some(v) => order.limit = Some((v * 1e6) as u64),
                None => return usage(tr!("--max-mb expects a size in megabytes (e.g. 20)")),
            },
            // `--de` / `--a`: the first names (French), still accepted.
            "--from" | "--to" | "--de" | "--a" => match args.next().and_then(|v| v.replace(',', ".").parse::<f64>().ok()).filter(|v| v.is_finite() && *v >= 0.0) {
                Some(v) if arg == "--from" || arg == "--de" => from = Some(v),
                Some(v) => to = Some(v),
                None => return usage(&tr!("{arg} expects a time in seconds (e.g. 2.5)", arg = arg)),
            },
            "--region" => region = true,
            "-h" | "--help" => return usage(""),
            other if !other.starts_with('-') && project_path.is_none() => project_path = Some(PathBuf::from(other)),
            other => return usage(&tr!("unknown argument: {arg}", arg = other)),
        }
    }
    if let Some(file) = &save_to {
        let saved = || {
            let (project, view) = read(project_path.as_deref())?;
            match sending(file, program, render, project_path.as_deref().and_then(Path::parent)) {
                Some(to) => save_edit(project_path.as_deref(), &project, &to),
                None => Ok(document::save_with_view(&project, &view, file)?),
            }
        };
        return finished(saved());
    }
    let result = match export_to {
        Some(file) => {
            let extension = file.extension().unwrap_or_default().to_string_lossy().to_lowercase();
            order.what = match SoundCodec::ALL.into_iter().find(|c| c.extension() == extension) {
                Some(sound) => What::Sound(sound),
                None if extension == "gif" => What::Gif,
                None => What::Video(codec.unwrap_or(match extension.as_str() {
                    "mov" => VideoCodec::ProRes,
                    "webm" => VideoCodec::WebM,
                    "png" => VideoCodec::Pictures,
                    _ => VideoCodec::H264,
                })),
            };
            if order.clear && !order.is_clear() {
                return usage(tr!("--transparent needs webm, prores or png"));
            }
            export_film(project_path.as_deref(), &file, order, codec.is_some(), (from, to), region)
        }
        None => run(project_path.as_deref(), &out_dir, video),
    };
    finished(result)
}

fn finished(result: Result<(), Box<dyn std::error::Error>>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{}", tr!("error: {error}", error = e));
            ExitCode::FAILURE
        }
    }
}

fn usage(error: &str) -> ExitCode {
    if !error.is_empty() {
        eprintln!("{error}");
    }
    eprintln!(
        "{}",
        tr!("usage: rustyveg-render [PROJECT.rveg] [--out FOLDER] [--video]\n       rustyveg-render EDIT.xml --save PROJECT.rveg\n       rustyveg-render PROJECT.rveg --save EDIT.xml|EDIT.fcpxml|EDIT.otio|EDIT.edl [--for PROGRAM] [--no-render]\n       rustyveg-render PROJECT.rveg --for capcut --save FOLDER\n       rustyveg-render [PROJECT.rveg] --export MOVIE.mp4 [--codec h264|hevc|av1|webm|prores|dnxhr|png] [--grade G] [--transparent] [--sounds buses|tracks] [--stereo] [--ac3] [--chapters] [--subtitles file|beside] [--fast] [--crf N] [--lines N] [--shape 9:16] [--fps N] [--max-mb N] [--from S] [--to S | --region]")
    );
    if error.is_empty() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

/// The project, or the edit of another program, and its view (render region); the demo if none is
/// given.
fn read(project_path: Option<&Path>) -> Result<(Project, document::View), Box<dyn std::error::Error>> {
    let (project, view) = match project_path {
        Some(path) if exchange::is_edit(path) || exchange::is_vegas_list(path) => {
            let opened = exchange::open(path, &[], &|_, _| {})?;
            opened.report.lines().iter().for_each(|l| println!("  {l}"));
            (opened.project, document::View::default())
        }
        Some(path) => document::load_with_view(path)?,
        None => (demo::build(), document::View::default()),
    };
    if let Err(errors) = project.validate() {
        return Err(tr!("invalid project:\n  {errors}", errors = errors.join("\n  ")).into());
    }
    find_plugins(&project);
    Ok((project, view))
}

/// The plug-ins that the project uses: as the editor found them, otherwise where they usually are.
fn find_plugins(project: &Project) {
    if plugins::used(project).is_empty() {
        return;
    }
    let settings = std::env::var_os("APPDATA").map(|p| PathBuf::from(p).join("Rustyveg"));
    let known = settings.map(|p| Known::read(&p.join(rveg_plugins::KNOWN_FILE))).unwrap_or_default();
    rveg_plugins::publish(&known);
    if !plugins::missing(plugins::used(project)).is_empty() {
        rveg_plugins::publish(&rveg_plugins::search(&known.places(), &known, false, &Default::default()));
    }
}

/// Where an edit goes: at `file`, for the program that was asked for or for the one its name is of. `None`: it is a
/// project of Rustyveg.
fn sending(file: &Path, program: Option<Program>, render: bool, base: Option<&Path>) -> Option<Sending> {
    let named = Form::of(file);
    let form = named.or(program.map(|p| p.forms()[0]))?;
    let program = program.unwrap_or(match form {
        Form::Fcp7 | Form::Edl => Program::Premiere,
        Form::Fcpx => Program::FinalCut,
        _ => Program::Other,
    });
    let mut to = file.to_owned().into_os_string();
    if let (None, Some(ending)) = (named, form.extension()) {
        to.push(format!(".{ending}"));
    }
    Some(Sending { program, form, to: to.into(), base: base.map(Path::to_owned), render, texts: true })
}

/// Writes the edit of `project` for another program, and says what stays behind.
fn save_edit(project_path: Option<&Path>, project: &Project, to: &Sending) -> Result<(), Box<dyn std::error::Error>> {
    if to.form.extension().is_none() && to.to.exists() {
        return Err(tr!("{path} is already there", path = to.to.display()).into());
    }
    let rt = open(project_path, project);
    let progress = Progress::default();
    let written = std::thread::scope(|s| {
        let work = s.spawn(|| exchange::send(project, &rt, to, &progress, &|_, _| {}, &rveg_engine::export::render_coded));
        while !work.is_finished() {
            std::thread::sleep(std::time::Duration::from_millis(100));
            if progress.total.load(Ordering::Relaxed) > 0 {
                eprint!("\r  {:3.0} %", (progress.fraction() * 100.0).floor());
            }
        }
        eprint!("\r        \r");
        work.join().unwrap_or_else(|_| Err(tr!("the render crashed").into()))
    })?;
    written.left.lines().iter().for_each(|l| println!("  {l}"));
    if let Some(folder) = written.folder.as_ref().filter(|_| written.rendered > 0 && to.form != Form::Clips) {
        println!("  {}", trn!("{n} clip was rendered in {folder}", "{n} clips were rendered in {folder}", written.rendered, folder = folder.display()));
    }
    written.files.iter().for_each(|f| println!("  {}", tr!("wrote {file}", file = f.display())));
    println!("  {}", to.program.how(to.form));
    Ok(())
}

/// The same, with its media open.
fn load(project_path: Option<&Path>) -> Result<(Project, Runtime, document::View), Box<dyn std::error::Error>> {
    let (project, view) = read(project_path)?;
    let rt = open(project_path, &project);
    Ok((project, rt, view))
}

fn open(project_path: Option<&Path>, project: &Project) -> Runtime {
    let mut rt = Runtime::new(std::sync::Arc::new(rveg_engine::Registry::builtin()));
    rt.settle_in(project_path.and_then(Path::parent).map(Path::to_path_buf));
    rt.sync(project);
    for m in &project.media {
        if let Some(e) = rt.error(m.id) {
            println!("  {}", tr!("warning: media “{name}”: {error}", name = m.name, error = e));
        }
    }
    rt
}

/// `--export`: the movie (whole, from `--from` to `--to`, or over the saved render region),
/// encoded by FFmpeg, with progress.
fn export_film(project_path: Option<&Path>, file: &Path, mut order: Order, chosen: bool, (from, to): (Option<f64>, Option<f64>), region: bool) -> Result<(), Box<dyn std::error::Error>> {
    let (project, rt, view) = load(project_path)?;
    let s = &project.settings;
    // An HDR project goes to HEVC if no codec was requested (H.264 can't carry HDR).
    if order.is_hdr(s) && !chosen && matches!(order.what, What::Video(c) if !c.supports_hdr()) {
        order.what = What::Video(VideoCodec::Hevc);
    }
    let order = &order;
    let range = if region {
        Some(view.region.ok_or_else(|| tr!("--region: this project has no saved render region"))?)
    } else {
        (from.is_some() || to.is_some()).then(|| (Time::from_seconds(from.unwrap_or(0.0)), to.map_or(project.ends(), Time::from_seconds)))
    };
    let output = s.hdr.filter(|_| order.is_hdr(s)).map_or("SDR Rec.709".to_owned(), |h| h.label());
    let length = format!("{:.1}", range.map_or(project.ends(), |(a, b)| (b - a).max(Time::ZERO)).seconds());
    let codec = match order.what {
        What::Video(codec) => codec.label(),
        What::Gif => "GIF",
        What::Sound(codec) => codec.label(),
    };
    if let What::Sound(_) = order.what {
        println!("{}", tr!("Rustyveg — sound {codec}: {length} s → {file}", codec = codec, length = length, file = file.display()));
    } else {
        let (width, height) = order.size(s);
        println!(
            "{}",
            tr!(
                "Rustyveg — export {codec} ({output}): {width}×{height} at {fps} fps, {length} s → {file}",
                codec = codec,
                output = output,
                width = width,
                height = height,
                fps = format!("{:.3}", order.frame_rate(s).fps()),
                length = length,
                file = file.display()
            )
        );
    }
    let progress = Progress::default();
    let report = std::thread::scope(|scope| {
        let job = scope.spawn(|| rveg_engine::export::export(&project, &rt, file, order, range, &progress));
        while !job.is_finished() {
            std::thread::sleep(std::time::Duration::from_millis(250));
            if progress.total.load(Ordering::Relaxed) == 0 {
                continue;
            }
            print!("\r  {}", tr!("{done}/{total} frames ({percent}%)", done = progress.done.load(Ordering::Relaxed), total = progress.total.load(Ordering::Relaxed), percent = format!("{:.0}", progress.fraction() * 100.0)));
            let _ = std::io::stdout().flush();
        }
        job.join().unwrap_or_else(|_| Err(tr!("the render crashed").into()))
    })?;
    if report.frames == 0 {
        println!("  {}", tr!("{size} MB in {seconds} s → {file}", size = format!("{:.1}", report.bytes as f64 / 1e6), seconds = format!("{:.1}", report.seconds), file = report.path.display()));
        report.others.iter().for_each(|f| println!("  {}", tr!("wrote {file}", file = f.display())));
        if let Some(l) = &report.loud {
            say_loudness(l.after.loudness, l.gain_db, l.held_db);
        }
        if let Some(but) = report.but() {
            println!("  {but}");
        }
        return Ok(());
    }
    println!(
        "\r  {}",
        tr!(
            "{frames} frames in {seconds} s ({fps} fps), {size} MB → {file}",
            frames = report.frames,
            seconds = format!("{:.1}", report.seconds),
            fps = format!("{:.1}", report.frames as f64 / report.seconds.max(1e-6)),
            size = format!("{:.1}", report.bytes as f64 / 1e6),
            file = report.path.display()
        )
    );
    if let Some(l) = &report.loud {
        say_loudness(l.after.loudness, l.gain_db, l.held_db);
    }
    if let Some(but) = report.but() {
        println!("  {but}");
    }
    Ok(())
}

/// How loud the sound comes out, and what brought it there.
fn say_loudness(level: f32, gain: f32, held: f32) {
    println!("  {}", tr!("loudness: {level} LUFS ({gain} dB, peaks held back by {held} dB at most)", level = format!("{level:.1}"), gain = format!("{gain:+.1}"), held = format!("{:.1}", held.abs())));
}

fn run(project_path: Option<&Path>, out_dir: &Path, video: bool) -> Result<(), Box<dyn std::error::Error>> {
    fs::create_dir_all(out_dir.join("images"))?;
    let started = Instant::now();
    let is_demo = project_path.is_none();
    let (project, rt, _) = load(project_path)?;
    if is_demo {
        document::save(&project, &out_dir.join("demo.rveg"))?;
        println!("  {}", tr!("wrote {file}", file = out_dir.join("demo.rveg").display()));
    }
    let s = &project.settings;
    let rate = s.frame_rate;
    let blur = s.motion_blur.map_or(0.0, |m| m.shutter * 100.0);
    println!(
        "{}",
        tr!(
            "Rustyveg — {kind}: {width}×{height} at {fps} fps, {frames} frames, {length} s, motion blur {strength} %",
            kind = if is_demo { tr!("demo project") } else { tr!("project") },
            width = s.width,
            height = s.height,
            fps = rate.fps(),
            frames = project.frame_count(),
            length = format!("{:.1}", project.ends().seconds()),
            strength = blur.round()
        )
    );

    // Contact sheet: 24 frames spread over the project's duration.
    let step = project.ends().seconds() / 24.0;
    let times: Vec<f64> = (0..24).map(|i| (i as f64 + 0.5) * step).collect();
    let indices: Vec<i64> = times.iter().map(|t| rate.frame_at(Time::from_seconds(*t))).collect();
    let t0 = Instant::now();
    let frames = render_frames(&project, &rt, &indices, Quality::FULL);
    let dt = t0.elapsed().as_secs_f64();
    println!(
        "  {}",
        tr!(
            "{frames} frames rendered in {seconds} s ({fps} fps)",
            frames = frames.len(),
            seconds = format!("{dt:.2}"),
            fps = format!("{:.1}", frames.len() as f64 / dt)
        )
    );
    let sheet = contact_sheet(&frames, &times, is_demo);
    write(out_dir.join("planche.png"), &export::png(&sheet))?;

    if is_demo {
        // A few full-size frames, chosen at the highlights.
        for (name, t) in [("1_velocite_400pc", 2.15), ("2_iris", 3.25), ("3_pancrop", 6.0), ("4_effets", 8.4), ("5_zoom", 9.2), ("6_impact", 10.05)] {
            let frame = &render_frames(&project, &rt, &[rate.frame_at(Time::from_seconds(t))], Quality::FULL)[0];
            write(out_dir.join("images").join(format!("{name}.png")), &export::png(frame))?;
        }
        write(out_dir.join("velocite.png"), &export::png(&velocity_chart()))?;
    }

    let t0 = Instant::now();
    let mixed = |p: &Project, rt: &Runtime| render_audio(&loud::as_mixed(p), rt, Time::ZERO, project.ends());
    let mut audio = match rveg_engine::duck::ready(&project, &rt, &|_| true) {
        Some((spoken, voices)) => mixed(&spoken, &voices),
        None => mixed(&project, &rt),
    };
    let plugins = plugins::told_since(&project, t0);
    let brought = loud::bring(&mut audio, &project);
    println!(
        "  {}",
        tr!(
            "audio: {length} s mixed in {seconds} s, peak {peak} dBFS",
            length = format!("{:.1}", audio.frames() as f64 / s.sample_rate as f64),
            seconds = format!("{:.2}", t0.elapsed().as_secs_f64()),
            peak = format!("{:.1}", rveg_audio::gain_to_db(audio.peak()))
        )
    );
    plugins.iter().for_each(|said| println!("  {said}"));
    if let Some(l) = brought {
        say_loudness(l.after.loudness, l.gain_db, l.held_db);
    }
    write(out_dir.join("mixage.wav"), &rveg_audio::wav::encode_wav16(&audio, s.sample_rate))?;
    write(out_dir.join("forme_onde.png"), &export::png(&waveform(&audio, s.sample_rate, is_demo)))?;

    if video {
        render_video(&project, &rt, &out_dir.join("video.y4m"))?;
    }
    println!("{}", tr!("Done in {seconds} s → {folder}", seconds = format!("{:.1}", started.elapsed().as_secs_f64()), folder = out_dir.display()));
    Ok(())
}

fn write(path: PathBuf, bytes: &[u8]) -> std::io::Result<()> {
    fs::write(&path, bytes)?;
    println!("  {}", tr!("wrote {file} ({size} KB)", file = path.display(), size = bytes.len() / 1024));
    Ok(())
}

/// Renders the whole timeline to Y4M, in parallel batches written in order.
fn render_video(project: &Project, rt: &Runtime, path: &Path) -> std::io::Result<()> {
    let s = &project.settings;
    let mut out = BufWriter::new(fs::File::create(path)?);
    export::y4m_header(&mut out, s.width, s.height, s.frame_rate)?;
    let total = project.frame_count();
    let t0 = Instant::now();
    let mut next = 0;
    while next < total {
        let batch: Vec<i64> = (next..(next + 32).min(total)).collect();
        for frame in render_frames(project, rt, &batch, Quality::FULL) {
            export::y4m_frame(&mut out, &frame)?;
        }
        next += batch.len() as i64;
        print!("\r  {}", trn!("video: {done}/{total} frame", "video: {done}/{total} frames", total, done = next, total = total));
        std::io::stdout().flush()?;
    }
    out.flush()?;
    let dt = t0.elapsed().as_secs_f64();
    println!("\r  {}", trn!("video: {frames} frame in {seconds} s ({fps} fps) → {file}", "video: {frames} frames in {seconds} s ({fps} fps) → {file}", total, frames = total, seconds = format!("{dt:.1}"), fps = format!("{:.1}", total as f64 / dt), file = path.display()));
    Ok(())
}

/// Waveform of the mix (left on top, right at the bottom) with the SFX markers.
fn waveform(audio: &rveg_audio::AudioBuffer, sample_rate: u32, is_demo: bool) -> Frame {
    let (w, lane, top, left) = (1600u32, 140u32, 50u32, 20u32);
    let h = top + 2 * lane + 50;
    let mut f = Frame::filled(w, h, Rgba::hex(0x15171C));
    let title = if is_demo { tr!("FINAL MIX - LEFT / RIGHT CHANNEL  (W = WHOOSH, I = IMPACT)") } else { tr!("FINAL MIX - LEFT / RIGHT CHANNEL") };
    draw_text(&mut f, 20, 16, 2, Rgba::WHITE, title);
    let plot_w = (w - 2 * left) as usize;
    let seconds = (audio.frames() as f32 / sample_rate as f32).max(1e-3);
    let x_of = |t: f32| left as f32 + plot_w as f32 * t / seconds;
    let marks: &[(&str, f32)] = if is_demo { &[("I", 0.0), ("W", 3.25), ("W", 6.25), ("W", 9.25), ("I", 10.0)] } else { &[] };
    for &(mark, t) in marks {
        let x = x_of(t).max(left as f32 + 1.0);
        stroke_line(&mut f, (x, top as f32), (x, (top + 2 * lane) as f32), 1.0, Rgba::hex(0x6B5B2E));
        draw_text(&mut f, x as i64 + 4, top as i64 - 2, 1, Rgba::hex(0xD9B44A), mark);
    }
    for ch in 0..audio.channels().min(2) {
        let data = audio.channel(ch);
        let mid = (top + ch as u32 * lane + lane / 2) as f32;
        for px in 0..plot_w {
            let (a, b) = (px * data.len() / plot_w, ((px + 1) * data.len() / plot_w).max(px * data.len() / plot_w + 1));
            let (lo, hi) = data[a..b.min(data.len())].iter().fold((0.0f32, 0.0f32), |(lo, hi), s| (lo.min(*s), hi.max(*s)));
            let x = (left as usize + px) as i64;
            let half = lane as f32 * 0.45;
            fill_rect(&mut f, x, (mid - hi * half) as i64, x + 1, (mid - lo * half) as i64 + 1, Rgba::hex(0x5FB878));
        }
    }
    for i in 0..=seconds as u32 {
        let label = format!("{i}S");
        let x = (x_of(i as f32) as i64 - 6).min((w - text_width(&label, 2) - 4) as i64);
        draw_text(&mut f, x, (top + 2 * lane + 14) as i64, 2, DIM, &label);
    }
    f
}

const LABEL: Rgba = Rgba::rgb(0.85, 0.87, 0.9);
const DIM: Rgba = Rgba::rgb(0.45, 0.48, 0.55);

fn contact_sheet(frames: &[Frame], times: &[f64], is_demo: bool) -> Frame {
    let (cols, tw, gap, label_h, header) = (6usize, 320u32, 10u32, 22u32, 44u32);
    let th = frames.first().map_or(180, |f| (tw as f32 * f.height() as f32 / f.width() as f32).round() as u32);
    let rows = frames.len().div_ceil(cols) as u32;
    let width = cols as u32 * tw + (cols as u32 + 1) * gap;
    let height = header + rows * (th + label_h + gap) + gap;
    let mut sheet = Frame::filled(width, height, Rgba::hex(0x15171C));
    draw_text(&mut sheet, gap as i64, 14, 2, Rgba::WHITE, tr!("RUSTYVEG 0.1 - CONTACT SHEET"));
    for (i, (frame, t)) in frames.iter().zip(times).enumerate() {
        let (c, r) = ((i % cols) as u32, (i / cols) as u32);
        let x = (gap + c * (tw + gap)) as i64;
        let y = (header + r * (th + label_h + gap)) as i64;
        sheet.blit(&frame.downscale(tw, th), x, y);
        let section = match *t {
            _ if !is_demo => "",
            t if t < 3.0 => tr!("VELOCITY"),
            t if t < 3.5 => tr!("IRIS TRANSITION"),
            t if t < 6.0 => "PAN/CROP",
            t if t < 6.5 => tr!("LINEAR WIPE"),
            t if t < 9.0 => tr!("VIDEO FX"),
            t if t < 9.5 => tr!("ZOOM TRANSITION"),
            _ => tr!("SEPIA + SHAKE"),
        };
        draw_text(&mut sheet, x, y + th as i64 + 6, 2, LABEL, &format!("{t:5.2}S"));
        let sw = text_width(section, 2) as i64;
        draw_text(&mut sheet, x + tw as i64 - sw, y + th as i64 + 6, 2, DIM, section);
    }
    sheet
}

/// Chart: speed v(t) on top, source time ∫v at the bottom, for the first sequence.
fn velocity_chart() -> Frame {
    let env = demo::velocity_envelope();
    let map = VelocityMap::new(env.clone());
    let (w, h) = (960u32, 624u32);
    let mut f = Frame::filled(w, h, Rgba::hex(0x15171C));
    let (left, right) = (90.0f32, w as f32 - 30.0);
    let span = 3.5f32;
    let x_of = |t: f32| left + (right - left) * t / span;
    draw_text(&mut f, 20, 16, 2, Rgba::WHITE, tr!("VELOCITY ENVELOPE (TOP) AND INTEGRATED SOURCE TIME (BOTTOM)"));

    // (title, top, bottom, min, max, tick, color, function)
    type Series<'a> = (&'a str, f32, f32, f32, f32, f32, Rgba, Box<dyn Fn(f32) -> f32 + 'a>);
    let panels: [Series; 2] = [
        (tr!("SPEED (%)"), 60.0, 300.0, -200.0, 500.0, 100.0, Rgba::hex(0xFF6B35), Box::new(|t| map.velocity_at(Time::from_seconds(t as f64)) as f32 * 100.0)),
        (tr!("SOURCE (S)"), 350.0, 560.0, 0.0, 4.0, 0.5, Rgba::hex(0x3FD0FF), Box::new(|t| map.source_offset(Time::from_seconds(t as f64)) as f32)),
    ];
    for (n, (title, top, bottom, lo, hi, step, color, value)) in panels.iter().enumerate() {
        let y_of = |v: f32| bottom - (bottom - top) * (v - lo) / (hi - lo);
        fill_rect(&mut f, left as i64, *top as i64, right as i64, *bottom as i64, Rgba::hex(0x1D2027));
        let mut v = *lo;
        while v <= *hi + 1e-3 {
            let y = y_of(v);
            let strong = v.abs() < 1e-3;
            stroke_line(&mut f, (left, y), (right, y), if strong { 2.0 } else { 1.0 }, if strong { DIM } else { Rgba::hex(0x2B2F38) });
            let label = format!("{v}");
            draw_text(&mut f, left as i64 - 10 - text_width(&label, 2) as i64, y as i64 - 7, 2, DIM, &label);
            v += step;
        }
        draw_text(&mut f, left as i64 + 8, *top as i64 + 8, 2, LABEL, title);
        let points: Vec<(f32, f32)> = (0..=700).map(|i| {
            let t = span * i as f32 / 700.0;
            (x_of(t), y_of(value(t)))
        }).collect();
        polyline(&mut f, &points, 3.0, *color);
        if n == 0 {
            // Keyframes on the speed curve.
            for k in env.keys() {
                fill_circle(&mut f, x_of(k.time.seconds() as f32), y_of(k.value as f32 * 100.0), 6.0, Rgba::WHITE);
            }
        }
    }
    // Time axis.
    for i in 0..=7 {
        let t = i as f32 * 0.5;
        let label = format!("{t:.1}");
        draw_text(&mut f, x_of(t) as i64 - text_width(&label, 2) as i64 / 2, 572, 2, DIM, &label);
    }
    let axis = tr!("TIMELINE TIME (S)");
    draw_text(&mut f, right as i64 - text_width(axis, 2) as i64, 598, 2, LABEL, axis);
    f
}
