<div align="center">

<img src="images/logo.png" width="112" alt="Rustyveg logo">

# Rustyveg

**A free, open-source video editor for Windows, built for fast, rhythmic editing.**<br>
Everything happens on the timeline. No account, no watermark, no paid features.

[![Latest release](https://img.shields.io/github/v/release/synk1337/Rustyveg?label=release&color=3565c9)](https://github.com/synk1337/Rustyveg/releases/latest)
[![Tests](https://github.com/synk1337/Rustyveg/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/synk1337/Rustyveg/actions/workflows/ci.yml)
![Windows 10 and 11](https://img.shields.io/badge/Windows-10%20%7C%2011-3565c9)
[![12 languages](https://img.shields.io/badge/languages-12-3565c9)](../translations/README.md)
[![License: MIT or Apache-2.0](https://img.shields.io/badge/license-MIT%20or%20Apache--2.0-3565c9)](#license)

[**Download**](https://github.com/synk1337/Rustyveg/releases/latest) ·
[User guide](https://github.com/synk1337/Rustyveg/wiki) ·
[Features](#features) ·
[Roadmap](#roadmap) ·
[Build it](#build-from-source) ·
[Report a problem](https://github.com/synk1337/Rustyveg/issues)

<img src="images/editor.webp" alt="The Rustyveg editor: media and transitions on the left, a title in the preview, color wheels and scopes on the right, and a timeline with video, music and sound effects">

</div>

## What is Rustyveg?

Rustyveg is a video editor written in Rust, with its own GPU engine. It keeps what makes the
VEGAS way of editing so quick: drag two clips over each other and you have a crossfade, pull a corner and
you have a fade, bend a line and you have slow motion. Then it adds what usually takes a second
program: serious color grading, motion tracking, masks, animated titles and a full library of effects.

It started with gaming montages, where every cut lands on the beat. The goal is wider: an editor that
opens in two seconds, never loses your work, and is a pleasure to use for any video.

> [!NOTE]
> Rustyveg is at version 0.8 and moves fast. It edits real footage today, but it is not
> finished: keep copies of important projects, and [tell us](https://github.com/synk1337/Rustyveg/issues)
> what goes wrong.

<div align="center">

<img src="images/demo.webp" width="720" alt="A short edit: an animated title, a light leak, a speed ramp, a zoom, a 3D cube and an ink transition">

<sub>Edited and exported with Rustyveg: title, speed ramp and four transitions.</sub>

</div>

## Features

<table>
<tr>
<td width="50%" valign="top">
<img src="images/velocity.webp" alt="A speed ramp drawn on a clip, with the beat of the music marked on its waveform"><br>
<b>Velocity on the beat</b><br>
Draw the speed of a clip right on it: ramps, freezes, reverse. Rustyveg finds the beat of your music,
and cuts, clips and speed points snap to it. The sound follows, with its pitch kept.
</td>
<td width="50%" valign="top">
<img src="images/transitions.webp" alt="A 3D cube transition between two clips, with the library previewing cubes on the same cut"><br>
<b>54 transitions</b><br>
Light, 3D, wipes, motion, stylized, and a smooth cut that hides jump cuts. The library plays each one on
your own clips before you choose.
</td>
</tr>
<tr>
<td width="50%" valign="top">
<img src="images/color.webp" alt="Before and after of a graded clip, with the color panel and an RGB parade"><br>
<b>Real color grading</b><br>
Wheels, curves, LUTs, looks, scopes, secondary corrections that track a subject, shot matching, camera
log formats and HDR output.
</td>
<td width="50%" valign="top">
<img src="images/effects.webp" alt="The effects library previewing neon outlines on a city at night"><br>
<b>87 video effects</b><br>
With nearly 300 presets and styles. Hover one to see it on your clip. Every effect can be masked,
animated and mixed.
</td>
</tr>
</table>

**Editing**
- Slip, slide, ripple, rolling edits and time stretch, from the mouse or the keyboard. VEGAS Pro
  shortcuts work for everything Rustyveg can do (press <kbd>F1</kbd> for the list).
- A source viewer to choose the best part of a clip before it reaches the timeline.
- Pan/Crop in the preview, 20 ready-made camera moves, subject following, stabilization.
- Optical flow for smooth slow motion, and sources up to 1000 frames per second.

**Titles and sound**
- Titles with your own fonts, animated by letter, word or line. SRT and VTT subtitles.
- 90 built-in sound effects, all made by Rustyveg itself, that snap by the moment they strike.
- 22 audio effects, among them noise reduction, a de-esser, a compressor and a reverb, and a mixer.

**Compositing**
- Masks with a pen, a freehand tool and an edge that settles on the subject.
- Chroma key, 26 blend modes, track mattes and adjustment clips.

**Safe and smooth**
- Preview and export computed on the graphics card, with an automatic fallback to the processor.
- Proxies made in the background, so 4K plays smoothly forward and backward.
- After a crash or a power cut, Rustyveg offers to recover the work that was not saved. Undo history
  is kept when you reopen a project.
- Exports to MP4 (H.264, HEVC) and MOV (ProRes), in SDR or HDR.

**In your language**: English, Français, Español, Português (Brasil), Deutsch, Italiano, Polski, Türkçe,
Русский, 日本語, 한국어, 简体中文.

## Install

1. Download **`Rustyveg-x.y.z-setup.exe`** from the
   [latest release](https://github.com/synk1337/Rustyveg/releases/latest). It needs Windows 10 or 11
   (64-bit) and no administrator rights. A portable `.zip` is there too.
2. The installer is not signed yet, so Windows SmartScreen may warn you: click **More info**, then
   **Run anyway**. `SHA256SUMS.txt` lets you check the file.
3. Rustyveg reads and writes videos with [FFmpeg](https://ffmpeg.org). The installer offers to
   install it. To do it yourself:

   ```powershell
   winget install Gyan.FFmpeg
   ```

At startup, Rustyveg asks GitHub whether a newer version exists. It sends nothing else, and you can turn
this off in the Help menu.

**New to video editing?** The [user guide](https://github.com/synk1337/Rustyveg/wiki) explains everything step by step, in plain words. Start with
[Your first video](https://github.com/synk1337/Rustyveg/wiki/Your-First-Video).

## Roadmap

Eight versions are out, from the first timeline to a complete editor. Seven steps are left before 1.0.

### Done

| Version | What it brought |
|:--:|---|
| **0.1** | The timeline, velocity, Pan/Crop, color grading, mixer, import and export |
| **0.2** | GPU engine, motion tracking, looks, shot matching, HDR output, VEGAS Pro shortcuts |
| **0.3** | 12 languages, RAM preview, drag and drop from File Explorer |
| **0.4** | Timeline edit tools, first transitions library, crash reports |
| **0.5** | 54 transitions, with light and 3D families, and the smooth cut |
| **0.6** | Effects library with live previews, blend modes, adjustment clips, stabilization |
| **0.7** | Source viewer, beat detection, optical flow, sound effects, animated titles, subtitles |
| **0.8** | Sound that follows velocity, masks, keyframe timeline, autosave recovery, proxies |

**Already on `main`, for the next version:** save and reuse your own speed ramps and camera moves, smooth
camera paths, clip pitch in semitones, transitions you move, resize and copy right on the timeline, and a
motion blur like a real camera's, for the whole project or clip by clip.

### To come

| Version | Theme | Status |
|:--:|---|:--:|
| **0.9** | [Speed and gaming](#09--speed-and-gaming) | **In progress** |
| **0.10** | [Social videos](#010--social-videos) | Planned |
| **0.11** | [Long projects](#011--long-projects) | Planned |
| **0.12** | [AI on your own computer](#012--ai-on-your-own-computer) | Planned |
| **0.13** | [Professional sound](#013--professional-sound) | Planned |
| **0.14** | [Professional picture](#014--professional-picture) | Planned |
| **1.0** | [Trust](#10--trust) | Planned |

The order can change with what you report. A crash always comes before a new feature.

#### 0.9 · Speed and gaming
- [ ] Much faster exports, with NVIDIA, AMD and Intel encoders, and AV1
- [ ] Recordings with several audio tracks (OBS): game, microphone and chat each on their own track
- [ ] Hours of sound without filling the memory
- [ ] Ready-to-publish exports: YouTube, TikTok, Shorts, Discord, GIF, and a queue
- [ ] Hours of automated random editing, to find crashes before you do

#### 0.10 · Social videos
- [ ] Automatic subtitles, offline and without limits
- [ ] Editing by text: delete a sentence, and the video is cut
- [ ] Automatic vertical framing that follows the subject
- [ ] Highlights found in long recordings
- [ ] Templates to reuse and share

#### 0.11 · Long projects
- [ ] Several timelines, and timelines inside timelines
- [ ] Multicam, with cameras aligned by their sound
- [ ] XML and EDL exchange with other editors
- [ ] Shortcut profiles for people coming from other editors
- [ ] Track folders, takes, timeline search, and a project gathered in one folder

#### 0.12 · AI on your own computer
- [ ] Cut out a person or an object with one click
- [ ] Voice cleanup
- [ ] Cleaner slow motion for very fast movements
- [ ] Voice and music separation, if the license of the models allows it

Nothing is sent online: the models run on your computer, and are downloaded only if you use them.

#### 0.13 · Professional sound
- [ ] Voice recording on the timeline
- [ ] Buses, and music that lowers itself when someone speaks
- [ ] Loudness standards for the web and television
- [ ] VST3 and CLAP plug-ins

#### 0.14 · Professional picture
- [ ] OFX plug-ins
- [ ] 2D and 3D motion graphics, shapes, text on a path
- [ ] The rest of the color tools on the graphics card
- [ ] Arabic, Hindi and other scripts in titles

#### 1.0 · Trust
- [ ] Linux and macOS
- [ ] A signed installer
- [ ] Tutorials inside the editor
- [ ] A period of fixes only, on many different computers

## Build from source

You need a recent stable [Rust](https://rustup.rs) (1.96 or later), and FFmpeg to import and export.

```powershell
git clone https://github.com/synk1337/Rustyveg.git
cd Rustyveg
cargo run --release -p rustyveg-app -- --demo
```

`--demo` opens a sample project; leave it out to start on an empty one. `cargo test --workspace` runs
the tests.

| Crate | Role |
|---|---|
| `rveg-core` | Exact time, curves, envelopes, parameters |
| `rveg-video` | Transitions, effects, color, Pan/Crop: reference CPU renderer and GPU shaders |
| `rveg-audio` | Audio effects and sound effects |
| `rveg-media` | Import and export through FFmpeg, kept in a separate process |
| `rveg-engine` | Projects, editing operations, undo, rendering, export |
| `rustyveg-app` | The editor |
| `rustyveg-cli` | Rendering from the command line |

[ARCHITECTURE.md](../ARCHITECTURE.md) explains how it all works, and why.

## Take part

- **Something is wrong?** [Open an issue](https://github.com/synk1337/Rustyveg/issues). After a crash,
  attach the report that Rustyveg offers to open.
- **Missing something?** Say so in an issue: it helps decide what comes first.
- **A word sounds wrong in your language?** You can
  [fix a translation](../translations/README.md) in two minutes, without any tool.

## License

[MIT](../LICENSE-MIT) or [Apache-2.0](../LICENSE-APACHE), at your option.

<sub>Rustyveg is an independent project. It is not affiliated with or endorsed by the owners of VEGAS Pro.
VEGAS and the other product names belong to their owners. Rustyveg contains none of their code or
assets.</sub>
