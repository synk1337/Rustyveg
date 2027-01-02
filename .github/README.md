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
program: automatic subtitles, vertical versions, motion tracking, serious color grading, masks, animated
titles and a full library of effects.

It started with gaming montages, where every cut lands on the beat. The goal is wider: an editor that
opens in two seconds, never loses your work, and is a pleasure to use for any video.

> [!NOTE]
> Rustyveg is at version 0.13 and moves fast. It edits real footage today, but it is not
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
<img src="images/velocity.webp" alt="The editor at work: a velocity envelope is added to a clip, its points are dragged to 25% and 400%, a ready-made ramp goes on the next clip, and the result plays on the beat"><br>
<b>Velocity on the beat</b><br>
Draw the speed of a clip right on it: ramps, freezes, reverse. Rustyveg finds the beat of your music,
and cuts, clips and speed points snap to it. The sound follows, with its pitch kept.
</td>
<td width="50%" valign="top">
<img src="images/transitions.webp" alt="The editor at work: a clip dropped over another, the library playing transitions on a real cut, a cube, then a different transition on every cut"><br>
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
<b>88 video effects</b><br>
With more than 300 presets and styles. Hover one to see it on your clip. Every effect can be masked,
animated and mixed.
</td>
</tr>
<tr>
<td width="50%" valign="top">
<img src="images/subtitles.webp" alt="The editor at work: a voice is written down, a sentence and the silences are taken out with the video, and captions appear whose current word is highlighted"><br>
<b>Subtitles, and editing by the text</b><br>
Rustyveg writes down what is said, on your own computer and without limits, then lays animated captions word
by word. Delete a sentence from the text, and the video is cut with it.
</td>
<td width="50%" valign="top">
<img src="images/tracking.webp" alt="A label above a tower in a city at night; a small cross on the tower and the path it follows"><br>
<b>Motion tracking</b><br>
Click a detail, or a whole person or object <i>(next version)</i>, and attach a title, a picture, a mask or an
effect to it. Hidden for a while, it is found again. Lay a picture on a screen or a sign, in perspective <i>(next version)</i>,
or make a title stand in the street you filmed <i>(next version)</i>.
</td>
</tr>
<tr>
<td width="50%" valign="top">
<img src="images/moments.webp" alt="The best moments of a recording: a strip with peaks, and the list of clips to keep"><br>
<b>Best moments</b><br>
Give it a long recording: it finds the gunshots, explosions, shouts and laughs, and the kills of
Counter-Strike. You choose how many to keep.
</td>
<td width="50%" valign="top">
<img src="images/templates.webp" alt="A template being filled: its music, its texts and its clips on the left, the montage on the timeline"><br>
<b>Templates</b><br>
Turn a montage into a template. Drop other clips in, change the music: the cuts, ramps, effects and
transitions stay, on the new beat. One file to share it.
</td>
</tr>
<tr>
<td width="50%" valign="top">
<img src="images/timelines.webp" alt="An episode made of three timelines, Intro, City at night and The lake, each a clip on its tracks and a tab above them"><br>
<b>Timelines inside timelines</b><br>
An intro, a scene or a whole episode becomes a single clip in another timeline. Cut it, slow it down, give it
effects. Double-click it to go inside: what you change there changes everywhere.
</td>
<td width="50%" valign="top">
<img src="images/open-flare.webp" alt="Open Flare: ready-made lens flares on the left, a flare over a neon road, its elements and their settings"><br>
<b>Open Flare</b><br>
Ready-made lens flares to choose from, take apart and make your own. They follow the lights of the picture, pass
behind what hides them, and use your own pictures.
</td>
</tr>
<tr>
<td width="50%" valign="top">
<img src="images/multicam.webp" alt="Three cameras of a concert side by side under the preview, and the cuts from one to another on the timeline"><br>
<b>Several cameras</b><br>
Cameras and recorders are put in time by their sound, then shown side by side. Click the one you want while it
plays: the cuts are made for you, and stay ordinary cuts.
</td>
<td width="50%" valign="top">
<img src="images/takes.webp" alt="A clip with three takes: the list of its versions, with their pictures"><br>
<b>Takes</b><br>
Keep several versions of a shot in one clip, and compare them in place with one key. The length, the fades and the
effects do not change.
</td>
</tr>
<tr>
<td colspan="2" valign="top">
<img src="images/cutout.webp" alt="A robot in front of a lake with a frame drawn around it and its outline found, then the same robot in front of a city at night"><br>
<b>Cut out with one click</b><br>
Click a person or an object, or drag a frame around it. Its outline is found, then followed over the whole clip, and
another clip shows behind it. A part is missing, or too much? Click it in any picture: the others follow. The AI is included and runs on your computer: nothing to download, nothing sent.
</td>
</tr>
</table>

**Editing**
- Slip, slide, ripple, rolling edits and time stretch, from the mouse or the keyboard. VEGAS Pro
  shortcuts work for everything Rustyveg can do (press <kbd>F1</kbd> for the list).
- **The keys you already know**: at the first start, choose the shortcuts of VEGAS Pro, Premiere
  Pro, DaVinci Resolve or CapCut, then change any key you like.
- A source viewer to choose the best part of a clip before it reaches the timeline.
- Pan/Crop in the preview, 20 ready-made camera moves and your own, smooth paths, stabilization.
- **Vertical version**: a 16:9 project becomes 9:16, 4:5 or 1:1, and the frame follows whoever is filmed. Six
  layouts, with the player's camera above, below or over the game. The wide one stays as it is.
- **Big projects stay tidy**: put tracks in folders that open, close and mute together, and find
  any clip, title, effect, marker or spoken word with <kbd>Ctrl</kbd>+<kbd>F</kbd>.
- **Your media sorted the way you think**: folders, tags, colors and notes, on one clip or on fifty at
  once. And folders that fill themselves: everything at 240 fps or more, what is not on the timeline yet, the videos where a word is
  said. What you import tomorrow goes in too.
- **Videos that others refuse**: a folder of numbered pictures, as Blender makes them, opens as one video
  (PNG, EXR, TIFF, DPX…). Old camcorders and DVDs lose their comb teeth, and move twice as smoothly.
- **A project you can take with you**: gather it in one folder with its videos, sounds, pictures, LUTs
  and fonts, to archive it or open it on another computer. Long recordings can be cut down to what the edit shows,
  with nothing encoded again.
- **From and to other editors**: open an XML or EDL edit made in VEGAS Pro, Premiere Pro, DaVinci
  Resolve or Final Cut Pro, or export yours to finish it there. Tracks, cuts, speeds and fades come along, and what
  does not is listed.
- **Finish it in CapCut, or anywhere**: name the other program, and Rustyveg writes what it can open. A
  real CapCut project, an XML for Premiere Pro, DaVinci Resolve, Filmora or VEGAS Pro, an FCPXML for Final Cut Pro, an OTIO for Kdenlive
  and Avid, or one finished clip for each cut. The effects it does not have are rendered, so the video looks the same there.
- While you trim, the preview shows the very frame you are cutting on, and the points of the speed and of the
  Pan/Crop move with the edge.
- **Ramps that do what they say**: linear, smooth, fast or slow, the speed follows the very line you
  see on the clip, as smooth on the way down as on the way up. Older projects keep their timing to the frame.
- **Curves you draw yourself**: every keyframe shows as a line, with handles to pull. Decide exactly
  how a zoom lands, how a ramp brakes, how an effect bounces. It works for the speed, the Pan/Crop, the opacity, the volume, the
  colors and the settings of the effects. Keep the shapes you like for every project, copy one from a move to another, and see
  how fast a move goes.
- **Paste only what you choose**: copy a clip, then give the others its framing, its effects, its
  colors, its speed or its volume, one of them or several. A window shows what the clip has, and one undo takes it all back.
- **Turn a clip off**: it stays on the timeline with everything you did to it, but nothing is seen or heard of
  it, and it is not exported. Turn it back on whenever you like, to compare two ideas for example.
- **Animate by hand, while it plays**: give a setting a keyframe, press play and move its slider. What your
  hand does is written down, with as few keyframes as it takes. Switches and lists can be animated too.
- **Moves by one pixel**: points, keyframes, clip edges, frames and sliders follow the mouse at
  once, from the exact spot you took them. Prefer a little resistance against moves by accident? One box in the Edit menu.
- **Sounds go anywhere**: a picture moves from frame to frame, a sound does not have to. Its place, its
  edges, its cuts, its fades and its points go right where you put them, and a sound grouped with its picture stays in sync with it.
- **Markers you can handle**: click a flag to choose it, drag it, double-click it to name it in place, give
  it a color. Several move together, and a panel lists them all, with a search. A marker can also cover a whole passage, a round
  or a scene, and each of these passages can come out as a file of its own.
- Space goes back to where playback started, or pauses in place: one key switches.
- The preview zooms with the mouse wheel, to place a mask, a title or a tracking cross to the pixel.
- **The picture, and nothing else**: one key fills the screen with it. With a second screen, it can stay
  there while you edit on the first. What it shows can be saved as a photo in full quality, or copied to be pasted elsewhere.
- Any panel can leave the editor for a window of its own, and fill another screen.
- Optical flow for smooth slow motion, and sources up to 1000 frames per second. New pictures are made only where the clip
  has too few of its own: a 600 fps clip in a 60 fps project keeps its real pictures down to 10% speed.
- **Slow motion made by AI**: one choice on the clip, for the shots where things move fast. The AI is
  included and runs on your computer: nothing to download, nothing sent.

**Titles and sound**
- **Record your voice right on the timeline**: a countdown on the picture, you speak while you watch your
  edit, and your voice is where you said it. Say it again, and the clip keeps every take.
- **Buses**: all the voices, or all the sounds of the game, under one volume and the same effects. They stand
  beside the master in the mixer.
- **Sends, and buses inside buses**: one reverb for all your voices, each with as much of it as you like. The volume of a
  bus is a line under the tracks, to turn it all down at the right moment.
- **Music that lowers itself when someone speaks**: one box on the music, and it goes down just before each
  voice, then comes back. Move, cut or record a voice, and it follows. No points to place, and nothing sent: your computer listens.
- **Your own audio plug-ins, VST3 and CLAP**: the effects already on your computer are in the list with ours, and open
  in their own window, with their real buttons. What you do there is saved in the project, can be animated, and is undone like the rest.
  They follow the beats found in your music. Each library runs in a program of its own: if one crashes, your edit goes on. If one is
  not on this computer, the editor says so when the project opens, and gives it its place back once it is installed.
- **Sound all around, in 5.1**: drag a dot in a small square, and the sound comes from in front, from behind or from
  the side. It can move with time. No home cinema at your desk? On two speakers, you hear what they would play of it.
- **The right loudness for YouTube, podcasts or the television**: one box, and the whole edit is measured and
  brought to the level they expect, without distortion. You hear it at once, and a graph shows where it is too quiet.
  In the mixer, you see how loud it is while it plays.
- Titles with your own fonts, animated by letter, word or line. SRT and VTT files are read too.
- Recordings with several sound tracks (OBS): the game, the microphone and the chat each get their own.
- The volume of each clip on its waveform, and its pitch in semitones.
- 90 built-in sound effects, all made by Rustyveg itself, that snap by the moment they strike.
- **Clean a voice with one click**: the hiss, the fan, the keyboard and the street go away behind it. The AI is
  included, runs on your computer, and is heard at once.
- **Separate a sound into its parts**: the voice, the music and the sound effects of a video, or the
  voice and the instruments of a song, each on its own track. The AI is included and runs on your computer: about 10 seconds
  for a minute of video with an RTX 5070.
- 23 audio effects, among them a de-esser, a compressor and a reverb, and a mixer.

**Compositing**
- **Cut out a person or an object with one click**: it is followed over the whole clip, and another one
  shows behind it. A click adds what was forgotten or takes away what is too much, all along the clip. The AI that finds it is
  included, and runs on your computer: about 10 seconds for a 10-second clip with an RTX 5070.
- **Follow a whole person or object** *(next version)*: click it, and a title, a picture or an effect goes with it,
  even behind something or out of the picture. The same AI finds it in each picture. For a logo or an eye, a tracking cross
  on the detail is quicker, and right to less than a pixel.
- **Lay a picture on a screen, a sign or a door** *(next version)*: click the surface, and your video, picture or title is
  on it, in perspective, and stays there when the camera moves, even if part of it leaves the picture. A hand or someone who
  passes in front stays in front, the round corners of a phone are found, and the picture takes the light, the reflections and the
  grain of the surface. A corner is not quite right? Drag it once: it is right in all the pictures, or at that moment only.
  A mask can be drawn on a surface too, to blur a license plate or darken a poster as it turns.
- **Put a title in the scene** *(next version)*: Rustyveg works out how the camera moved, and your title, picture or video
  stands on the road, is painted on it, hangs on a wall or floats in the air. It stays there while the camera walks past, as if
  it had been filmed. The ground and the walls are found under the mouse, and handles in the preview move it, turn it, lift it and size it.
  It takes about as long as the shot lasts.
- Masks with a pen, a freehand tool and an edge that settles on the subject. Their points are animated, to cut a moving
  person out of a clip (rotoscoping) and show another one behind.
- Chroma key, 26 blend modes, track mattes and adjustment clips.

**Safe and smooth**
- Preview and export computed on the graphics card, with an automatic fallback to the processor.
- **Color at full speed** *(next version)*: looks, correction layers and their masks are computed on the graphics card
  too, and so are the scopes. A look is about eight times faster on an RTX 5070. The scopes read every pixel, tell you the
  level under the mouse, and show what is too bright or too dark for the file. All four can be open at once.
- **A faster preview** *(next version)*: pictures go straight from the graphics card to the screen. Each picture of a 4K
  video takes half the time, and less than a third of it in HDR: that leaves room for effects.
- **Fast exports**, with the encoders of NVIDIA, AMD and Intel cards: a plain 1080p clip exports at about 260
  frames per second on an RTX 5070.
- Ready-to-publish exports for YouTube, TikTok, Shorts, Reels and Discord (never over the size limit), with
  presets of your own and a queue that works while you edit.
- MP4 (H.264, HEVC, AV1), MOV (ProRes, DNxHR), WebM, PNG pictures, GIF, or the sound alone, in SDR or HDR.
- **Exports made for what comes next**: a title without its background, to lay over a stream or another video (WebM,
  ProRes, PNG); DNxHR, which editing programs read without effort; and the voice, the game and the music as sounds of their own in
  the same file, next to the mix.
- **Ready for the people who watch**: your named markers become chapters, in the file and in the description of
  your YouTube video. Your subtitles can stay out of the picture, for viewers to show, hide or pick in their language. And
  files name themselves: the project, the site, the date, the size.
- Projects open at once, even with hours of recordings, and their sound does not fill the memory.
- **A RAM preview that shares**: it plays any passage smoothly, always leaves memory to your other
  programs, and gives some back when a game needs it.
- Proxies made in the background, so 4K plays smoothly forward and backward, and so do ramps on clips filmed at 240
  or 600 fps.
- **The 4:2:2 of recent cameras, read by the graphics card**, and so are HEVC, AV1 and VP9 in 4K: jumps are
  up to a third faster, and the processor works three times less. The picture is the same to the last bit: Rustyveg checks it
  before it lets the card do it.
- Every picture stays on screen as long as the others: playback follows the sound without the small
  jumps of the sound card.
- After a crash or a power cut, Rustyveg offers to recover the work that was not saved. Undo history
  is kept when you reopen a project.
- **Your edit of last night is still there**: earlier versions of each project are kept by themselves,
  with their picture and what was done in each. See both edits at the same instant, with what changed in color, then go back, or
  open the old one beside to copy only what you miss. Going back loses nothing: what you had is a version too.
- Robots edit at random for hours, and damaged files are opened on purpose, to find crashes before you do.

**Private**: the subtitles, the best moments, the faces, the cut-outs and the tracking are computed on your computer. No
video, no sound and no text is sent anywhere.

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

   Automatic subtitles need version 8 or later. The first time, they offer to download a speech model
   (190 or 574 MB).

At startup, Rustyveg asks GitHub whether a newer version exists. It sends nothing else, and you can turn
this off in the Help menu.

**New to video editing?** The [user guide](https://github.com/synk1337/Rustyveg/wiki) explains everything step by step, in plain words. Start with
[Your first video](https://github.com/synk1337/Rustyveg/wiki/Your-First-Video).

## Roadmap

The goal of 1.0: a complete editor, free and open source, that people choose because it is the best one for them, not because it
costs nothing. Fourteen versions are out. The way there has three parts:

1. **Have everything** (0.12 to 0.18): what a complete editor needs and Rustyveg does not have yet.
2. **Rework everything** (from 0.20): each part is taken again, one at a time, and compared with the best editors on the same
   real tasks. It is finished when it stands beside them, not when it exists.
3. **Trust** (1.0): a beta open to all, and nothing but fixes.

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
| **0.9** | Fast exports, OBS sound tracks, automatic subtitles, editing by the text, vertical versions, best moments, templates, tracking crosses, panels on other screens |
| **0.9.1** | Open Flare, several timelines and timelines inside timelines, a preview that zooms |
| **0.10** | Several cameras, takes, folders of tracks, search, XML and EDL from and to other editors, their shortcuts, projects gathered in one folder |
| **0.11** | AI on your own computer: cut-outs in one click, clean voices, sounds separated into their parts, sharper slow motion. Speed ramps and mouse moves made exact |
| **0.12** | Professional sound: voice recording, buses, music that lowers itself, loudness standards, VST3 and CLAP plug-ins. Edits taken to CapCut and other programs, new markers |
| **0.13** | The basics, all of them: curves drawn by hand, media sorted in folders and tags, earlier versions of a project, a full mixer with 5.1, image sequences, transparent exports, chapters |

### To come

| Version | Theme | Status |
|:--:|---|:--:|
| **0.14** | [Professional picture](#014--professional-picture) | **Next** |
| **0.15** | [Titles and motion graphics](#015--titles-and-motion-graphics) | Planned |
| **0.16** | [More AI on your computer](#016--more-ai-on-your-computer) | Planned |
| **0.17** | [Open to everyone's work](#017--open-to-everyones-work) | Planned |
| **0.18** | [Everywhere](#018--everywhere) | Planned |
| **0.20 and on** | [Everything reworked](#020-and-on--everything-reworked) | Planned |
| **1.0** | [Trust](#10--trust) | Planned |

The order can change with what you report. A crash always comes before a new feature.

#### 0.14 · Professional picture
- [x] Motion tracking of a whole object, even hidden for a while
- [x] Pictures, videos and titles laid on a surface in perspective: a screen, a sign, a door
- [x] What passes in front of such a surface, its round corners, its light and its grain, and masks drawn on it
- [x] Motion tracking of the camera in 3D: titles and pictures that stay in the place that was filmed
- [ ] What passes in front of them, and fast camera moves of video games
- [ ] OFX plug-ins
- [x] Looks, correction layers and scopes on the graphics card, and pictures straight from it to the screen
- [ ] HDR shown on HDR screens, more camera profiles

#### 0.15 · Titles and motion graphics
- [ ] Shapes to draw, animate and cut out
- [ ] A style for each letter, text on a path, and Arabic, Hindi and other scripts
- [ ] Text and objects in 3D, with light and shadows
- [ ] Tracks that move in 2D and 3D, attached to one another
- [ ] Settings that follow another one, or the sound
- [ ] SVG and Lottie files, animated numbers and charts

#### 0.16 · More AI on your computer
- [ ] Find a shot by describing it
- [ ] Who is speaking, and subtitles in other languages
- [ ] Text read by a voice
- [ ] Videos made larger and cleaner
- [ ] Depth: blur what is behind, put a text behind someone
- [ ] Skin retouching that follows the face
- [ ] A first draft of an edit, and music fitted to the right length

#### 0.17 · Open to everyone's work
- [ ] Effects and transitions in files, for anyone to write and share
- [ ] Scripts and macros
- [ ] A door for AI assistants, to sort or export by asking
- [ ] A shared library of templates, presets, effects and sounds

#### 0.18 · Everywhere
- [ ] Linux
- [ ] macOS
- [ ] Small computers, measured and made comfortable

#### 0.20 and on · Everything reworked
- [ ] The timeline, velocity, Pan/Crop, transitions, effects, titles, color, sound, masks and tracking, big projects, social
  videos, import and export, first steps, speed: fourteen parts, each compared with the best editors, then reworked until it is as good or better

#### 1.0 · Trust
- [ ] A signed installer
- [ ] First steps taught inside the editor
- [ ] An open beta with fixes only, on many different computers, by people who edit real projects

## Build from source

You need a recent stable [Rust](https://rustup.rs) (1.96 or later), and FFmpeg to import and export.

```powershell
git clone https://github.com/synk1337/Rustyveg.git
cd Rustyveg
cargo run --release -p rustyveg-app -- --demo
```

`--demo` opens a sample project; leave it out to start on an empty one. `cargo test --workspace` runs
the tests. `powershell -File packaging\ai-engine.ps1` puts the AI engine beside the editor you built.

| Crate | Role |
|---|---|
| `rveg-core` | Exact time, curves, envelopes, parameters |
| `rveg-video` | Transitions, effects, color, Pan/Crop: reference CPU renderer and GPU shaders |
| `rveg-audio` | Audio effects and sound effects |
| `rveg-media` | Import and export through FFmpeg, kept in a separate process |
| `rveg-ai` | AI models, run in a separate process |
| `rveg-plugins` | VST3 and CLAP plug-ins, each library in a separate process |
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
