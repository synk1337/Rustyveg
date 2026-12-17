//! `rustyveg-render` : rendu en ligne de commande d'un projet Rustyveg (ou de la démo).
//!
//! ```text
//! rustyveg-render [PROJET.rveg] [--out DOSSIER] [--video]
//! rustyveg-render [PROJET.rveg] --export FILM.mp4 [--codec h264|hevc|prores] [--crf N] [--de S] [--a S | --region]
//! ```
//!
//! Sans projet, rend la démo intégrée et l'enregistre aussi en `demo.rveg` (à ouvrir dans
//! l'application). Produit dans le dossier de sortie (par défaut `out/`) :
//! - `planche.png`   : 24 images réparties sur le projet ;
//! - `images/*.png`  : quelques images pleine taille (démo) ;
//! - `velocite.png`  : la courbe de vélocité et le temps source qu'elle produit (démo) ;
//! - `mixage.wav`    : le mixage audio ;
//! - `video.y4m`     : avec `--video`, la vidéo complète non compressée (VLC, mpv).
//!
//! Avec `--export`, encode seulement le film (image et son) par FFmpeg : H.264 par défaut,
//! ProRes si le fichier finit par `.mov`. `--de` / `--a` (en secondes) n'exportent qu'une partie ;
//! `--region`, la région de rendu enregistrée dans le projet.

mod export;

use std::fs;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::Ordering;
use std::time::Instant;

use rveg_core::{Time, VelocityMap};
use rveg_engine::export::{EncodeOptions, Progress, VideoCodec};
use rveg_engine::{Project, Quality, Runtime, demo, document, render_audio, render_frames};
use rveg_video::draw::{fill_circle, fill_rect, polyline, stroke_line};
use rveg_video::text::{draw_text, text_width};
use rveg_video::{Frame, Rgba};

fn main() -> ExitCode {
    let mut out_dir = PathBuf::from("out");
    let mut video = false;
    let mut project_path = None;
    let mut export_to: Option<PathBuf> = None;
    let mut codec: Option<VideoCodec> = None;
    let mut opts = EncodeOptions::default();
    let (mut from, mut to): (Option<f64>, Option<f64>) = (None, None);
    let mut region = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--out" => match args.next() {
                Some(dir) => out_dir = PathBuf::from(dir),
                None => return usage("--out attend un dossier"),
            },
            "--video" => video = true,
            "--export" => match args.next() {
                Some(file) => export_to = Some(PathBuf::from(file)),
                None => return usage("--export attend un fichier (film.mp4)"),
            },
            "--codec" => match args.next().as_deref() {
                Some("h264") => codec = Some(VideoCodec::H264),
                Some("hevc" | "h265") => codec = Some(VideoCodec::Hevc),
                Some("prores") => codec = Some(VideoCodec::ProRes),
                _ => return usage("--codec attend h264, hevc ou prores"),
            },
            "--crf" => match args.next().and_then(|v| v.parse::<u8>().ok()).filter(|v| *v <= 51) {
                Some(v) => opts.crf = v,
                None => return usage("--crf attend un nombre de 0 (sans perte) à 51"),
            },
            "--de" | "--a" => match args.next().and_then(|v| v.replace(',', ".").parse::<f64>().ok()).filter(|v| v.is_finite() && *v >= 0.0) {
                Some(v) if arg == "--de" => from = Some(v),
                Some(v) => to = Some(v),
                None => return usage(&format!("{arg} attend un temps en secondes (ex. 2,5)")),
            },
            "--region" => region = true,
            "-h" | "--help" => return usage(""),
            other if !other.starts_with('-') && project_path.is_none() => project_path = Some(PathBuf::from(other)),
            other => return usage(&format!("argument inconnu : {other}")),
        }
    }
    let result = match export_to {
        Some(file) => {
            let is_mov = file.extension().is_some_and(|e| e.eq_ignore_ascii_case("mov"));
            opts.codec = codec.unwrap_or(if is_mov { VideoCodec::ProRes } else { VideoCodec::H264 });
            export_film(project_path.as_deref(), &file, &opts, codec.is_some(), (from, to), region)
        }
        None => run(project_path.as_deref(), &out_dir, video),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("erreur : {e}");
            ExitCode::FAILURE
        }
    }
}

fn usage(error: &str) -> ExitCode {
    if !error.is_empty() {
        eprintln!("{error}");
    }
    eprintln!("usage : rustyveg-render [PROJET.rveg] [--out DOSSIER] [--video]");
    eprintln!("        rustyveg-render [PROJET.rveg] --export FILM.mp4 [--codec h264|hevc|prores] [--crf N] [--de S] [--a S | --region]");
    if error.is_empty() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

/// Projet à rendre, son runtime (médias ouverts) et sa vue (région de rendu) ; la démo si aucun
/// projet n'est donné.
fn load(project_path: Option<&Path>) -> Result<(Project, Runtime, document::View), Box<dyn std::error::Error>> {
    let (project, view, base_dir) = match project_path {
        Some(path) => {
            let (project, view) = document::load_with_view(path)?;
            (project, view, path.parent().map(Path::to_path_buf))
        }
        None => (demo::build(), document::View::default(), None),
    };
    if let Err(errors) = project.validate() {
        return Err(format!("projet invalide :\n  {}", errors.join("\n  ")).into());
    }
    let mut rt = Runtime::new(std::sync::Arc::new(rveg_engine::Registry::builtin()));
    rt.base_dir = base_dir;
    rt.sync(&project);
    for m in &project.media {
        if let Some(e) = rt.error(m.id) {
            println!("  attention : média « {} » : {e}", m.name);
        }
    }
    Ok((project, rt, view))
}

/// `--export` : le film (en entier, de `--de` à `--a`, ou sur la région de rendu enregistrée),
/// encodé par FFmpeg, avec l'avancement.
fn export_film(project_path: Option<&Path>, file: &Path, opts: &EncodeOptions, chosen: bool, (from, to): (Option<f64>, Option<f64>), region: bool) -> Result<(), Box<dyn std::error::Error>> {
    let (project, rt, view) = load(project_path)?;
    let s = &project.settings;
    // Un projet HDR passe en HEVC si aucun codec n'a été demandé (H.264 ne porte pas le HDR).
    let mut opts = *opts;
    if s.hdr.is_some() && !chosen && !opts.codec.supports_hdr() {
        opts.codec = VideoCodec::Hevc;
    }
    let opts = &opts;
    let range = if region {
        Some(view.region.ok_or("--region : ce projet n'a pas de région de rendu enregistrée")?)
    } else {
        (from.is_some() || to.is_some()).then(|| (Time::from_seconds(from.unwrap_or(0.0)), to.map_or(project.duration(), Time::from_seconds)))
    };
    let output = s.hdr.map_or("SDR Rec.709".to_owned(), |h| h.label());
    println!("Rustyveg — export {} ({output}) : {}×{} à {:.3} i/s, {:.1} s → {}", opts.codec.label(), s.width, s.height, s.frame_rate.fps(), range.map_or(project.duration(), |(a, b)| (b - a).max(Time::ZERO)).seconds(), file.display());
    let progress = Progress::default();
    let report = std::thread::scope(|scope| {
        let job = scope.spawn(|| rveg_engine::export::export(&project, &rt, file, opts, range, &progress));
        while !job.is_finished() {
            std::thread::sleep(std::time::Duration::from_millis(250));
            print!("\r  {}/{} images ({:.0} %)", progress.done.load(Ordering::Relaxed), progress.total.load(Ordering::Relaxed), progress.fraction() * 100.0);
            let _ = std::io::stdout().flush();
        }
        job.join().unwrap_or_else(|_| Err("le rendu a planté".into()))
    })?;
    println!(
        "\r  {} images en {:.1} s ({:.1} i/s), {:.1} Mo → {}",
        report.frames,
        report.seconds,
        report.frames as f64 / report.seconds.max(1e-6),
        report.bytes as f64 / 1e6,
        file.display()
    );
    Ok(())
}

fn run(project_path: Option<&Path>, out_dir: &Path, video: bool) -> Result<(), Box<dyn std::error::Error>> {
    fs::create_dir_all(out_dir.join("images"))?;
    let started = Instant::now();
    let is_demo = project_path.is_none();
    let (project, rt, _) = load(project_path)?;
    if is_demo {
        document::save(&project, &out_dir.join("demo.rveg"))?;
        println!("  écrit {}", out_dir.join("demo.rveg").display());
    }
    let s = &project.settings;
    let rate = s.frame_rate;
    let blur = s.motion_blur.map_or(1, |m| m.samples);
    println!(
        "Rustyveg — {} : {}×{} à {} i/s, {} images, {:.1} s, flou de mouvement {} sous-images",
        if is_demo { "projet de démo" } else { "projet" },
        s.width,
        s.height,
        rate.fps(),
        project.frame_count(),
        project.duration().seconds(),
        blur
    );

    // Planche contact : 24 images réparties sur la durée du projet.
    let step = project.duration().seconds() / 24.0;
    let times: Vec<f64> = (0..24).map(|i| (i as f64 + 0.5) * step).collect();
    let indices: Vec<i64> = times.iter().map(|t| rate.frame_at(Time::from_seconds(*t))).collect();
    let t0 = Instant::now();
    let frames = render_frames(&project, &rt, &indices, Quality::FULL);
    let dt = t0.elapsed().as_secs_f64();
    println!("  {} images rendues en {:.2} s ({:.1} i/s, {} rendus de timeline)", frames.len(), dt, frames.len() as f64 / dt, frames.len() as u32 * blur);
    let sheet = contact_sheet(&frames, &times, is_demo);
    write(out_dir.join("planche.png"), &export::png(&sheet))?;

    if is_demo {
        // Quelques images pleine taille, choisies sur les moments forts.
        for (name, t) in [("1_velocite_400pc", 2.15), ("2_iris", 3.25), ("3_pancrop", 6.0), ("4_effets", 8.4), ("5_zoom", 9.2), ("6_impact", 10.05)] {
            let frame = &render_frames(&project, &rt, &[rate.frame_at(Time::from_seconds(t))], Quality::FULL)[0];
            write(out_dir.join("images").join(format!("{name}.png")), &export::png(frame))?;
        }
        write(out_dir.join("velocite.png"), &export::png(&velocity_chart()))?;
    }

    let t0 = Instant::now();
    let audio = render_audio(&project, &rt, Time::ZERO, project.duration());
    println!(
        "  audio : {:.1} s mixées en {:.2} s, crête {:.1} dBFS",
        audio.frames() as f64 / s.sample_rate as f64,
        t0.elapsed().as_secs_f64(),
        rveg_audio::gain_to_db(audio.peak())
    );
    write(out_dir.join("mixage.wav"), &rveg_audio::wav::encode_wav16(&audio, s.sample_rate))?;
    write(out_dir.join("forme_onde.png"), &export::png(&waveform(&audio, s.sample_rate, is_demo)))?;

    if video {
        render_video(&project, &rt, &out_dir.join("video.y4m"))?;
    }
    println!("Terminé en {:.1} s → {}", started.elapsed().as_secs_f64(), out_dir.display());
    Ok(())
}

fn write(path: PathBuf, bytes: &[u8]) -> std::io::Result<()> {
    fs::write(&path, bytes)?;
    println!("  écrit {} ({} Ko)", path.display(), bytes.len() / 1024);
    Ok(())
}

/// Rend toute la timeline en Y4M, par lots parallèles écrits dans l'ordre.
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
        print!("\r  vidéo : {next}/{total} images");
        std::io::stdout().flush()?;
    }
    out.flush()?;
    let dt = t0.elapsed().as_secs_f64();
    println!("\r  vidéo : {total} images en {dt:.1} s ({:.1} i/s) → {}", total as f64 / dt, path.display());
    Ok(())
}

/// Forme d'onde du mixage (gauche en haut, droite en bas) avec les repères des SFX.
fn waveform(audio: &rveg_audio::AudioBuffer, sample_rate: u32, is_demo: bool) -> Frame {
    let (w, lane, top, left) = (1600u32, 140u32, 50u32, 20u32);
    let h = top + 2 * lane + 50;
    let mut f = Frame::filled(w, h, Rgba::hex(0x15171C));
    let title = if is_demo { "MIXAGE FINAL - CANAL GAUCHE / DROIT  (W = WHOOSH, I = IMPACT)" } else { "MIXAGE FINAL - CANAL GAUCHE / DROIT" };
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
    draw_text(&mut sheet, gap as i64, 14, 2, Rgba::WHITE, "RUSTYVEG 0.1 - PLANCHE CONTACT");
    for (i, (frame, t)) in frames.iter().zip(times).enumerate() {
        let (c, r) = ((i % cols) as u32, (i / cols) as u32);
        let x = (gap + c * (tw + gap)) as i64;
        let y = (header + r * (th + label_h + gap)) as i64;
        sheet.blit(&frame.downscale(tw, th), x, y);
        let section = match *t {
            _ if !is_demo => "",
            t if t < 3.0 => "VELOCITE",
            t if t < 3.5 => "TRANSITION IRIS",
            t if t < 6.0 => "PAN/CROP",
            t if t < 6.5 => "VOLET LINEAIRE",
            t if t < 9.0 => "EFFETS VIDEO",
            t if t < 9.5 => "TRANSITION ZOOM",
            _ => "SEPIA + SECOUSSE",
        };
        draw_text(&mut sheet, x, y + th as i64 + 6, 2, LABEL, &format!("{t:5.2}S"));
        let sw = text_width(section, 2) as i64;
        draw_text(&mut sheet, x + tw as i64 - sw, y + th as i64 + 6, 2, DIM, section);
    }
    sheet
}

/// Graphique : vitesse v(t) en haut, temps source ∫v en bas, pour la première séquence.
fn velocity_chart() -> Frame {
    let env = demo::velocity_envelope();
    let map = VelocityMap::new(env.clone());
    let (w, h) = (960u32, 624u32);
    let mut f = Frame::filled(w, h, Rgba::hex(0x15171C));
    let (left, right) = (90.0f32, w as f32 - 30.0);
    let span = 3.5f32;
    let x_of = |t: f32| left + (right - left) * t / span;
    draw_text(&mut f, 20, 16, 2, Rgba::WHITE, "ENVELOPPE DE VELOCITE (EN HAUT) ET TEMPS SOURCE INTEGRE (EN BAS)");

    // (titre, haut, bas, min, max, graduation, couleur, fonction)
    type Series<'a> = (&'a str, f32, f32, f32, f32, f32, Rgba, Box<dyn Fn(f32) -> f32 + 'a>);
    let panels: [Series; 2] = [
        ("VITESSE (%)", 60.0, 300.0, -200.0, 500.0, 100.0, Rgba::hex(0xFF6B35), Box::new(|t| map.velocity_at(Time::from_seconds(t as f64)) as f32 * 100.0)),
        ("SOURCE (S)", 350.0, 560.0, 0.0, 4.0, 0.5, Rgba::hex(0x3FD0FF), Box::new(|t| map.source_offset(Time::from_seconds(t as f64)) as f32)),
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
            // Images clés sur la courbe de vitesse.
            for k in env.keys() {
                fill_circle(&mut f, x_of(k.time.seconds() as f32), y_of(k.value as f32 * 100.0), 6.0, Rgba::WHITE);
            }
        }
    }
    // Axe du temps.
    for i in 0..=7 {
        let t = i as f32 * 0.5;
        let label = format!("{t:.1}");
        draw_text(&mut f, x_of(t) as i64 - text_width(&label, 2) as i64 / 2, 572, 2, DIM, &label);
    }
    let axis = "TEMPS DE LA TIMELINE (S)";
    draw_text(&mut f, right as i64 - text_width(axis, 2) as i64, 598, 2, LABEL, axis);
    f
}
