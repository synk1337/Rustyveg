# Rustyveg — architecture notes

> Goal: a free, open-source video editor written in Rust that keeps **what makes people prefer
> Vegas over Premiere Pro** — not a copy of Vegas. Its own file formats, no `.veg` import.
> Priorities: velocity, SFX, Pan/Crop, transitions, video FX.

## 0. The DNA to keep (and what we don't copy)

The principles that guide every interface decision:

1. **Everything happens on the timeline.** Fade handles at the event's corners, overlap =
   crossfade, envelopes (velocity, volume, pan, opacity) drawn directly on the event.
2. **Zero ceremony.** No mandatory sequence or bin: drop a file and it is on the timeline; mixed
   frame rates, sizes and formats, with no conversion beforehand.
3. **Speed at the tip of the mouse.** Ctrl + dragging an event's edge changes its speed; the
   velocity envelope handles ramps.
4. **The tools are on the event.** FX and Pan/Crop buttons on the event itself.
5. **A real audio engine.** Sample accuracy, track FX, automatic crossfades.
6. **Keyboard first.** The Vegas shortcuts (`S` split, `J`/`K`/`L`, numeric keypad, keyboard
   trimming…) or those of the editor the user comes from, unlimited `Ctrl+Z`, optional ripple editing.
7. **Lightweight and stable.** Instant startup, few concepts, and no crash that loses your work.

What we don't take: the code, the graphic assets, the preset names, and the flaws (blocking modal
windows, GPU dependency with no fallback, in-process plug-ins).

**Vegas 2026 as a reference, treated as a black box.** French law allows the licensee of a piece
of software to observe, study and test it during normal use in order to understand its principles
(art. L122-6-1 III of the French Intellectual Property Code). So we use it to **measure** (renders
of test projects, compared frame by frame and sample by sample), not to decompile it: code derived
from a disassembly would expose the whole open-source project to a lawsuit. Vegas's official
scripting API can generate these test projects automatically.

## 1. Verdict of the exploration

**It is feasible, and Rust is a good choice — but not for the reasons you might think.**

- The five priority features are *not* the hard part. This repository's prototype implements all
  of them, tested, in about 5,000 lines with no dependencies, and renders the demo at 640×360 at
  **40 fps on the CPU** with 6-subframe motion blur (Ryzen 9 9900X).
- The hard parts of a video editor are elsewhere: frame-accurate **decoding** (long GOPs, variable
  frame rate from phones), A/V-synced **real-time playback**, the **GPU pipeline**, and a
  **timeline** as responsive as Vegas's.
- Rust's main gain is **stability**: no memory corruption, parallelism checked by the compiler.
  But stability comes mostly from the architecture: isolate whatever crashes.

## 2. Why Vegas crashes, and Rustyveg's answer

Causes often cited by the Vegas community (to be confirmed with your own crashes):

| Cause of crashes in Vegas | Rustyveg's answer |
|---|---|
| Third-party plug-in (OFX, VST) crashing **inside** the Vegas process | **Out-of-process** plug-ins (like browser tabs). A plug-in that crashes is disabled; the project survives. |
| Decoding exotic files, variable frame rate (OBS, phones) | FFmpeg run as **separate processes** (`ffprobe`, `ffmpeg`, raw frames over pipes): a file that crashes the decoder does not touch the editor. Variable frame rate made constant at decoding, phone rotation applied. |
| GPU acceleration / drivers (the famous "turn off the GPU") | GPU through `wgpu` with **automatic fallback to this prototype's CPU engine**; tests that compare GPU and CPU frame by frame. |
| Project lost or corrupted after a crash | Atomic save (write, then rename), and **autosaves** (§ 6): what was not saved is offered at the next start, at most ten seconds behind, and earlier versions of each project are kept. |
| Memory that keeps growing over long sessions | Bounded caches (LRU) with an explicit memory budget; Rust ownership, no leaks from a forgotten free. |
| Inconsistent project that crashes in the middle of a render | `Project::validate()` refuses to render **before** starting, with the list of problems. |
| A crash or a freeze that leaves no trace (a release build has no console) | **Crash report** (`rustyveg-app/src/crash.rs`), written to `%APPDATA%\Rustyveg\crash-report.txt`: each panic, a window that cannot open, each native exception nothing handles (exception code, module and offset: a driver, an injected overlay…). A **watchdog** thread asks Windows every second whether the window still answers (`IsHungAppWindow`, the test behind "is not responding"); if not, it writes the start-up steps reached, whether the frozen frame is in Rustyveg's code, and the calls the interface thread is stuck in (the thread is suspended and unwound with `RtlVirtualUnwind`, nothing allocated meanwhile). The machine's facts head the report: Windows, language, graphics card of the window and of the rendering, audio device. A crash shows a message offering to open the report; a freeze, which Windows closes without a word, gets that message at the next start. `RUSTYVEG_CRASH_TEST=panic`, `exception` or `freeze` checks all this on a given machine. |

## 3. What the prototype contains

```
rustyveg/
├── crates/rveg-core     exact time, curves, envelopes, velocity      (0 dependencies)
├── crates/rveg-video    reference CPU renderer: Pan/Crop, transitions, effects, generators, color grading; WGSL shaders
├── crates/rveg-audio    buffers, sources, 23 effects (EQ, dynamics, voice cleanup, pitch, modulation…), presets, 90 synthesized sound effects, beat detection, time stretching
├── crates/rveg-media    import/export through out-of-process FFmpeg: probing, exact frame access, audio, encoding, exact partial copies
├── crates/rveg-ai       AI models run by ONNX Runtime in a process of its own, the graphics card first
├── crates/rveg-plugins  VST3 and CLAP audio plug-ins, each library in a process of its own
├── crates/rveg-engine   serializable project, registry, editing, undo/redo, video and audio rendering, export
├── crates/rustyveg-app  the editor: timeline, preview, dockable panels, mixer, Pan/Crop, Color, scopes, playback (egui + cpal), GPU engine (wgpu)
├── crates/rustyveg-cli  command-line rendering: PNG, WAV, Y4M, MP4/MOV export
├── packaging/           Windows package (zip, Inno Setup installer), release, release notes
└── .github/workflows/   tests on every push, release on every vX.Y.Z tag
```

Render chain of a frame (a **pure** function of the project and time → parallel rendering,
preview identical to the export):

```
media ─▶ velocity + resampling ─▶ event color grading (+ layers) ─▶ event FX ─▶ Pan/Crop
      ─▶ event opacity + blend mode ─▶ fade / transition ─▶ track color grading + FX
      ─▶ track matte ─▶ track opacity + blend mode ─▶ compositing (bottom → top)
      ─▶ output color grading + FX ─▶ (averaged over the shutter if motion blur)
```

Audio chain (stateful, in blocks of 512 samples):

```
events (playback rate, gain, fades, automatic crossfades) ─▶ track FX ─▶ track volume/pan
      ─▶ (its bus: bus FX ─▶ bus volume/pan ─▶ the bus of that one…) ─▶ master bus ─▶ master FX ─▶ master volume ─▶ loudness
         a track or a bus may also give a part of itself to other buses, before or after its volume
```

Foundational choices that matter for what comes next:

- **Time in flicks** (`i64`, 1/705,600,000 s): exact for 23.976 → 240 fps and 44.1 → 192 kHz.
  Cutting/moving an event never shifts it by a frame.
- **A single envelope abstraction** (`Envelope<T>`) for everything: volume, velocity, blur radius,
  the full Pan/Crop frame. Vegas's six curves (Linear, Fast, Slow, Smooth, Sharp, Hold), and a seventh drawn by hand with two
  handles (`Curve::Free`, § 4.5).
- **Stateless video FX**: a prerequisite for parallel rendering and random access.
- **Two-part audio FX** (saved description / DSP processor), like CLAP and VST3: the plug-ins of
  others are effects like ours (§ 5.18).
- **Everything can be animated, switches and lists too.** What is on or off, or chosen in a list, is kept as places (0, 1, 2…) that hold until
  the next keyframe (`params::of_steps`): there is nothing halfway between two choices. The timeline of the keyframes shows them as named
  stretches. The projects that use it are written as version 9.
- **A gesture made while the project plays is recorded** (`hand`, in the interface). On an animated setting, the values under the hand
  are written over what was there, from where it was taken to where it is let go, then thinned out: a point stays only if leaving it out would move the
  line by more than the eye can see on the slider. The former curve takes over again right after. The whole gesture is one step of the history.
- **Floating-point frames with premultiplied alpha**: correct fades and transparent edges.

## 4. The priorities

### 4.1 Velocity

**Done.** Envelope from −100% to +1000% with the six curves, event playback rate, looping.
The source position is the integral of the speed; since each curve is a polynomial of degree ≤ 3,
Simpson's rule gives the **exact** integral of each segment (no drift, even over hours).

**The curve drawn is the curve seen** (`Keyframe::even`, `velocity::speed_height`). A speed is felt by how many
times faster it is, not by its number. Shaped in plain percents, as in Vegas, a ramp from 50 to 400 % has
done more than two thirds of its way for the eye when it is half way in time: a linear ramp looks like a fast one, a slow one
looks almost straight, and a smooth ramp down holds, then brakes all at once. The curve therefore
shapes the **height of the line** on the clip, not the number: even up to 100 % (a freeze and a rewind have
their place there), then by ratios, with no corner at 100 %. Linear is a straight line, smooth is the same
going up and down. Below 100 %, both ways are the same thing. Above, the speed is an exponential of a
polynomial: its integral is Gauss's, ten points on either side of 100 %, exact to a billionth. Checked on 6,960
exported frames (6 curves, up and down, over 0.16 and 1 s, sources of 30, 60 and 600 fps), each compared
with a calculation made apart: none is wrong.
The mark is on each point, for the part that starts there. The projects made before do not have it: **their ramps
play the same frames as ever**, their cuts and their beats stay where they are. A part takes the new way
when its curve or one of its ends is changed, or all at once with *True speed curves* (Properties, the clip's menu,
shown only where it would change something). What comes from another program keeps plain curves, and
what goes there is told in plain ones (`in_plain_curves`).

Resampling of a slowed-down clip or of another frame rate, per clip (clip properties, or the
clip's right-click menu for every selected clip): the frame that covers each instant (sharp, the
default for new clips, as in Premiere Pro and Resolve), a blend of the two nearest (smoother, with
double images; Vegas turns it on everywhere), or **optical flow**: where the clip has too few frames,
the one between the two nearest, each moved along the flow between them (`Node::Between`, `transition::interpolate`: the
smooth cut's morph, § 4.4), for smooth slow motion from a 24 to 60 fps source and frame-rate
conversion. Unlike the smooth cut, it follows the whole motion whatever the flow's trust (a thin
hand that turns explains little of the picture, yet it is all the motion there is); where the
motion explains nothing (what was hidden, a cut in the source), the nearest frame takes over
around the middle instead of a double image. The flow (~60 ms in Full HD on one core; the morph
~25 ms on the CPU, almost nothing on the GPU) is kept for the next frames (`cached_flow`: at 25 %,
four frames in a row are made between the same two), under a fingerprint of both frames' pixels
and their size, shared by both engines. The setting is saved with each clip, so projects made
before keep their blend.

**A frame is made only where one is missing** (`lacks_frames`, `render_video::Cadence`). Going through its
media at a given speed, a clip shows speed × its own frame rate frames each second; as long as that is no
less than the project's rate, optical flow shows the nearest of the clip's own frames, as they were
filmed. In a project at 60, a clip filmed at 600 has enough down to 10 % of its speed, at 240 down to 25 %, at
120 down to 50 %. It is decided **at each instant**: along a ramp, frames are made only while it is too slow.
The limit is taken to within 1 %, so that a clip at 59.94 is not redrawn for a project at 60. The nearest frame, not
the one that covers the instant: where a ramp crosses the limit, the picture is then never more than half a frame
of the source from where the flow takes over, and does not jump. The project is the one being rendered: an
export at another rate follows its own. What reads the shown picture (tracking crosses,
stabilization, cut-outs, motion blur) asks the same question, so it stays on it; the analyses of a clip (colors)
always read one of its own frames. For a clip that is itself a timeline, there is no picture to make from two others: what
is on it is computed at the exact instant, titles and moves included, and the setting reaches the videos on
it, each with its own rate and both speeds counted.

**Made by AI** (`Resample::Ai`, § 5.14): the same frames, where and when they are missing by the same rule, made by the
RIFE network, for the hardest motions (what passes before something else, what is fast or thin). It takes longer
than a frame lasts, so playback and the moving cursor show the optical flow; the frame at rest, the RAM preview and
the export show the AI.
See `out/velocite.png` and `out/images/1_velocite_400pc.png`.

**Motion blur** (`rveg_video::exposure`, `render_video::trail`). What a camera lets in while its
shutter is open, with a single setting, its **Strength** (the opening, in % of a frame: 50, a film
camera). Between two neighboring frames of the source, the picture is moved along the optical flow
to as many positions as the fastest point crosses pixels (one every 1.5 pixel, at most 96), and
those are averaged: the trail is one, not a row of copies, and there is **no number of samples to
choose**. It works on **every video**, whatever its frame rate, its speed and its resampling: a clip
that shows whole frames keeps its pace, only the trail follows the flow. On the last frame of a
media, the motion that led there goes on. The average is made **in linear light**, as on a sensor: a
lamp that passes leaves a bright streak, not a grey one (the averages of the Pan/Crop, of the
animations and of the instants below too); the color grading comes before it, so that a log picture
adds up as light. Against the exact blur of a drawn scene (a disc crossing a city that pans the other
way at 48 pixels per frame): 35.2 dB at 50 % and 36.9 dB at 100 %, versus 26.7 and 25.6 dB for the
earlier average of 16 and 32 copies in display values, along the same flow. Two frames that the
motion does not explain (a cut inside the media, a flash, a move too fast for the flow) stay sharp:
over 10 % of the picture missed, not counting what enters or leaves the frame (measured: under 3 %
up to 250 pixels per frame in Full HD, from 14 % on cuts).
One instant of the project per frame is therefore enough; `render_video::instants` takes more when
an effect or a transition moves the picture meanwhile (16), or when a clip goes through several
frames of its media while the shutter is open (one each, up to 16). The projects saved before keep
their opening; their number of samples is still written (16), for the versions that ask for it.
Turned off, its opening is 0 and the one it had is kept beside it, in the project too: turned on again,
it is the same, which makes before / after possible. The same goes for the blur of a camera move, kept
by the panel (`moves_ui`).
The **Motion blur effect** (§ 4.5) does the same on one clip, from 0 to 300 %. Exporting 4 s of a
moving Full HD clip at 60 fps on the graphics card (RTX 5070, Ryzen 9 9900X) takes 1.9 s without
blur, 4.9 s with the project's at 50 %, 10.9 s with the effect at 100 %.

**Speed ramps** (`rveg_engine::speed`). Fourteen ready-made ones, drawn as small curves in the
clip's Properties and listed in the right-click menu for every selected clip. Nine cover the clip
(speed up, slow down, slow or fast middle, fast start or end, ups and downs, short freeze, rewind)
and five repeat **on the beat** of the music (hits, slow beats, freezes, rewinds, fast and slow),
every half beat, beat, 2 beats or bar. A strength goes from normal speed (0 %) to the ramp (100 %)
and beyond (150 %). With **Same first and last pictures** (the default), the speeds are adjusted so
that the clip goes through the same seconds of its media as before the ramp: it keeps its place and
its cuts, and does not run out of pictures, where a ramp drawn by hand shifts all that
follows it in the clip. The result is an ordinary velocity envelope, edited like any other.
A clip slowed down until it repeats frames, given its own rate and the project's, offers optical flow
in one click. Time-stretching a clip
(Ctrl + drag an edge) stretches its envelope too, so its content does not change.

**The sound follows** (`edit::follow_pictures`, `rveg_audio::stretch`). Vegas leaves the sound of a
clip at its normal speed under a velocity envelope, and the two drift apart; here, ramps, slow
motion, freezes and rewinds are heard, always in sync. An audio event has its own velocity envelope;
the sound of a picture (same media, same group) takes the picture's after every change, in the same
undo step, and what it plays where the picture starts does not move (a sound slipped on purpose
stays slipped). The waveform shows what is heard: tighter, wider, reversed, flat on a freeze. A
sound alone (music, a voice-over) has its own line, its ramps and a **record stop**. For each clip
(Properties, or the right-click menu for the whole selection): *Same pitch* (the default), *Like a
tape* (the pitch goes with the speed: sound effects placed from the library), or *Normal speed*, as
in Vegas. Projects made before sound the same: the sounds whose picture already had another speed
stay as they were, the others are ready to follow.

- *Like a tape* (`stretch::tape`): the media read at the exact position of each sample, through a
  windowed sinc whose cutoff goes down when the sound is sped up (no aliasing). It keeps no state,
  so the backward shuttle, which asks for blocks in reverse order, uses it for every clip.
- *Same pitch* (`stretch::Stretch`): a phase vocoder (4,096 samples, a quarter of that per hop).
  Each group of bins around a peak turns as one, both channels together, by the angle found from
  the frame one hop earlier *in the media*: the tones go on without a seam and the stereo image
  holds. Attacks are taken out first (medians in time and in frequency) and played once each, as
  they are, at the instant the map crosses them: a drum hit at 25 % is one sharp hit, not a smear.
  At ×1 the original comes back exactly. Measured against the source on a voice and on music
  (log-spectral distance), it is closer than Rubber Band in 18 measures out of 20 and level with
  FFmpeg's `atempo`, neither of which follows a speed that changes at each sample, stops and goes
  back. It takes 2 to 9 % of a core per clip.
- Below 10 % of the speed, the level goes down with it: silent when stopped. Beats and the moment
  sound effects strike follow the same map (`VelocityMap::crossings`).

**The points move with the edges of their clip** (`edit::points_follow_edges`, `moved_with_edges`; an
option, on by default, in the *Edit* menu, under the velocity points and in the options of the Pan/Crop
panel).
Trimming a clip in Vegas cuts its velocity envelope: the points past the edge are gone from view, and
the ramp with them. Here, when an edge goes in or out (dragged edge, slip trim, rolling edit, slide,
keys, trim to cursor or to region, clips laid on the beat), the points move with the start of the clip
and **keep their spacing**: a ramp lasts as long after the trim as before. The points that the end
reaches, or that were on it, go with it as long as a long stretch of constant speed before them can
give way (`give`: the longest one, before every change of speed, or longer than the changes around
it); past that they wait beyond the end, hidden but kept. The frame of the edge that did not move
stays the same, and the sound stays in sync. A curve with a point on every beat (`beats::carries`)
stays on the beat instead. Option off: the points stay on the same pictures.

The **keyframes of the frame** (Pan/Crop) follow by the same rule (`edit::frames_follow_edges`), a zoom
on the beat staying there too. Two things stay on the pictures whatever the option: the subject the
frame follows (`PanCrop::follow`), and the keyframes made from what is filmed, those of a vertical
version (`PanCrop::on_pictures`). Those of the effects do not follow: masks and crosses are tied to
the picture.

**A line without corners.** The line of a clip goes from −100 % to 1000 %, 100 % at mid-height
(`speed_height`, which the curves follow too, § 4.1). Up to 100 % its scale is even; above, it tightens little by little, starting at
the very pace it had below, so that a curve crossing 100 % shows no peak the speed does not have.
Points added by hand are **smooth** from the start, and one button (Properties, the clip's menu)
gives the smooth curve to every point of a curve but its freezes.

**The line has its own menu.** A right-click on the velocity line, between two points, offers the
curves of that part, each with its drawing (`velocity_line_menu`); the part is lit under the mouse
(`part_at`, `lit_speed`), so that it is clear which one will change. The rest of the clip keeps the
clip's menu. A double-click on the line adds a point, on a point it brings it back to 100 %. The line
is caught by its distance to the mouse (`line_distance`), not by its height at that instant: a steep
ramp is as easy to click as a flat one. The envelopes of the tracks and the volume line of the clips
offer their curves the same way.

**The preview is looked at from closer** (`close_view`, shared with the Pan/Crop window). The wheel
zooms around the mouse, the middle button held moves the view, a button in the corner shows the whole
picture again; the wheel stops there on its way, and goes farther, to reach what is outside the frame,
when it is turned again. Masks, titles, crosses and targets are set on it as on the whole picture: only
the rectangle they are given changes. The preview keeps its quality: when it has fewer pixels than the
screen shows, the frame at the cursor is rendered again with more by a second one (`preview::Finer`),
once everything is at rest. Neither playback nor the RAM preview pays for it.

**What is trimmed is seen** (`edge_view` module). While an edge is dragged, the preview shows the frame
of that edge, not the one under the playhead, which stays where it is: the first frame of the clip, or
its last one. When two pictures change they are side by side: both sides of a cut that rolls or of a
split trim, both ends of a clip that slips or slides. A sound shows the picture it is grouped with.
Keyboard trimming does the same for the edge it holds. The clip is shown whole (`edge_view::alone`):
without its fades, entrance, exit and transition, on a track that shows, without the clips above that
hide it; an edge that opens on a fade would otherwise be black just where it matters. A late frame is
still shown during the gesture (`Preview::chase`), so that the picture follows a mouse that never stops.
The second picture has a `Preview` of its own, made the first time it is needed, then emptied and kept.

Velocity points **snap** to beats, markers, the cursor and the edges of clips while they are dragged
(Shift to ignore), and the tip shows the source position under the point.

**Your own ramps** (`speed::SpeedCurve`, module `ramps`). "Save this curve…" keeps the speed curve of
a clip under a name, for every project (`%APPDATA%\Rustyveg\ramps.json`); it becomes a card above the
ready-made ramps, and an entry of the clip's menu for all the selected clips. It is given exactly as it
was drawn: neither the strength nor "Same first and last pictures" changes it. Three places: from
the start of the clip, its points as far from one another as they were; at the cursor, the first change of
speed on it, the clip keeping its speed before and after (a smooth joint of 0.15 s, no more); or over the
whole clip. The clip menu also copies a speed curve and pastes it on other clips, in another project too.

### 4.2 SFX (audio)

**Done.** Audio events, fades and **automatic crossfades** on overlap (as in Vegas), volume and
pan envelopes (the side being panned away from folds into the other one, at constant power: § 7),
track and master FX chains: parametric equalizer (RBJ biquads, same bands as the Vegas track EQ),
compressor, noise gate, delay, reverb (Freeverb). A library of sound effects (below) and a
small synth for the demo. Muted or **soloed** tracks (audio solo only silences audio, video solo
only video). **Mixer**: one channel strip per audio track (fader in dB, pan, M/S, effects) and the
master bus; stereo meters fed by the peaks of the mix actually being played (`Levels`), 1.5 s peak
hold, 24 dB/s fall-off, clip indicator above 0 dBFS. **Track envelopes drawn on the timeline**, as
in Vegas: volume (fader scale, bottom = silence) and pan (left at the top) on audio tracks, opacity
on video tracks; shown with `V` / `P` or the header menu (visibility is saved in the `.rveg`), they
sit in front of the events: dragging the line moves the segment, double-click = point,
right-click = curve, round values, deletion.

**Buses** (`rveg_engine::buses`, `buses_ui`). Tracks that sound together, all the voices or all the sounds of
the game, go through one volume, one pan and the same effects before the master bus. A track names its bus
(`AudioTrack::bus`), and goes straight to the master without one; a bus goes to another one in the same way (`Bus::bus`).
Each timeline has its own (`Project::buses`, `Timeline::buses`).
- **Sends** (`Sent`): a track or a bus also gives a part of itself to other buses, at a level that has its envelope. One reverb
  serves all the voices, each with its own dose. It is taken after the volume and the pan, or before both. No sound comes
  back to where it was: `can_go` follows every way, those that are off included, so that turning one on never closes a circle, and
  `tidy` cuts what a damaged file would close.
- **Who is heard** (`buses::playing`, the one rule for the mix, the exports to other programs, the timeline and
  the search for a voice): what is muted lets nothing in and nothing out. As soon as something is soloed, a sound is heard only on
  the ways to the master where something is: a voice alone keeps its reverb without that of the others, and a reverb alone is heard
  without the voices themselves.
- **In the mix**, tracks and buses are the same thing, a node: what answers late on one asks those before it for
  their sound ahead, as everywhere else. A node that goes to several places may be asked for the same instant at different moments, as one of
  these places may have an effect that asks ahead: its effects work once, and what came out of them is kept for as long as someone may
  still ask for it (`Kept`). Its volume and pan are read at the instant that comes out.
  Without a bus, the sound is the one of before, to the last bit. A track sent elsewhere while it plays: the
  effects of the buses it leaves and of those it joins listen again from just before, otherwise what they had
  already heard ahead would play twice, or not at all.
- **Nested timelines** (§ 5.5): what all that is nested goes through stays outside; the buses before that have a copy inside, with
  what is sent between them, and nothing changes to the ear. Taking it out again gives the buses back, and brings those that are not
  there.
- **Exports to other programs** know no bus: a volume and a pan go with each clip, and what is sent, or goes through effects, becomes a
  sound file of its own.
- **In the interface**, the buses stay beside the master in the mixer while the tracks scroll. Each track shows
  where it goes there, on its header in the timeline and in the Properties panel; the same menu sends all the
  chosen tracks elsewhere. The name of a track is dragged onto a bus to send it there (Ctrl: a part of it), and that of a bus between two
  others to change their order. A new bus takes the chosen tracks and the name of their folder, if they have one.
  Everything that acts on a track (effects, presets, listening to an effect before it is applied, keyframes,
  Z and X, Delete) acts on the bus chosen. An effect that lands on a bus which only gets parts (`is_aside`) gives only what it adds, as the
  sounds are heard already.
- **On the timeline** (`timeline::buses`), the buses and the master are rows at its foot, under the tracks and always in sight, with their
  volume, their pan and what they send. They have no clips. Their points, gestures and menus are those of the envelopes of the tracks, which find a
  row by its number. They take half of the height at most, and scroll on their own.

**A track or a bus goes down while someone speaks** (`rveg_engine::duck`, `duck_ui`). The music under a voice, without a
point to lay by hand, and without the pumping of a compressor that listens to another track.
- **Nothing is measured while it plays.** Each sound that may hold a voice is listened to once, ahead
  (`rveg_audio::talk`), by two networks that were already here: the one that cleans voices (further down) says how loud the voice is
  without what is behind it, 100 times a second, and the one that finds the best moments has to have heard someone
  speaking around there. A fan, a keyboard or a shot alone lower nothing; a song with words may. About 30 times faster
  than real time on a recent processor, only around what the clips play, in parts of five minutes.
- **What was found belongs to the media** (`MediaItem::talk`): in the time of its file, so that a clip moved, cut, sped
  up or reversed carries its voices with it. It is not a step of the history, and is known again after an undo.
- **The lowering is a volume envelope** (`duck::Lowered`), computed again when something it depends on changes, and
  added to the fader in the mix. As it knows what comes next, it is already down when the voice starts, and stays down
  through a pause too short to come back for.
- **What counts as a voice**: every track that is heard, but for those unticked, those too quiet to be heard, and
  those that go down themselves, or two musics would lower each other. A nested timeline counts for what is said in it.
- **It can become points** (`duck::to_points`), which sound the same. The exports to other programs get these points; a
  movie export first listens to what was not yet.
- **In the interface**: a section of the Properties panel of a track or a bus, the menus of the headers and of the
  mixer, a mark where it is on. On the timeline the waveform of the music gets smaller, a violet line shows how far it
  goes down, and another one, at the foot of the clips, when someone speaks.

**The whole comes out at a chosen loudness** (`rveg_audio::loud`, `rveg_engine::loud`, `loud_ui`): −14 LUFS for the web, −16 for a
podcast, −23 and −24 for the television in Europe and in the United States, or any other, with its true peaks under a ceiling.
- **It is measured like everybody does** (ITU-R BS.1770, EBU R 128): the weighting of the ear, the two gates, true peaks between the
  samples, the loudness range. The tests are the signals of EBU Tech 3341 and 3342; on music, voices, a film and game recordings it says
  the same as the `ebur128` of FFmpeg, to a tenth. About 1.3 ms for a second of sound.
- **One gain for the whole, not a compressor**: a quiet passage stays quiet. What would go over the ceiling is held back
  (`Leveler`) by a limiter that looks 4 ms ahead, stays down long enough not to distort a bass, and comes back in about 60 ms after a
  peak alone, slower after a loud passage, so that it does not pump.
- **The gain is found without hearing it again.** The measure keeps, for each millisecond, its energy and its true peak
  (`Heard`): 8 bytes, enough to know what any gain and any ceiling would give, the holding of the peaks included. The settings answer while
  they are dragged, 35 ms for 17 minutes of sound.
- **How loud it is while it plays** (`Live`): over four tenths of a second, over three seconds, and since playback started, with the
  highest true peak. The thread that mixes measures the blocks it has just made, only at normal speed, and starts again at each jump. It
  keeps one number for each tenth of a second, so an hour of playback weighs nothing, and the tests ask that it says what the whole measure
  says. The mixer shows it on the master, against the level asked for.
- **What was found is in the project** (`Loudness::found`) with a print of all that makes the sound: opened again, nothing is measured
  again, and playback starts at the right level. When the sound changes, it is listened to again in the background, once nothing has moved for
  a second. What changes no sound (a title, a marker, these settings) does not start it again. It is no step of the history.
- **An export measures what it exports**: a part of the timeline comes out at the level too. The mix is written once, measured
  on the way, and brought to its level as it is read back by the encoder (`Mix::rework`).
- **Each timeline has its own**; inside another one it sounds as it was mixed, or it would be brought to a level twice. Other programs are not
  given it: the report of the export says so.

**On six speakers** (`rveg_audio::around`, `Around`, `around_ui`). A project has two channels, or the six of a home cinema, in the order of
files and sound cards: left, right, center, low, left and right behind.
- **A place, not six faders.** A track or a bus has its pan and how far behind it is (`Around::depth`, an envelope), how much of its front
  comes from the center, and how loud its lowest sounds go to their speaker (under 120 Hz, a fourth-order slope). The power stays the same
  from the front to the back; and whatever comes from the center, two speakers play the same thing. In the mixer it is a point in a square seen from above, whose speakers light up as much as they play.
- **Stereo stays what it was.** A track of stereo sounds is mixed on two channels, with the code of before, and only goes on six when it is
  placed: the volumes, the effects and the plug-ins work as in a stereo project. One with a sound of six channels, and every bus, works on
  the six. Folded into two, a sound that was not placed is the same to the last bit; the tests say so.
- **Effects that tie two sides together** (an echo from side to side, a reverb, the plug-ins of others) run once for the front, once for the
  center and the low one, once for what is behind (`around::by_sides`): what is in front never leaks behind. The others know any number
  of channels. The tests give each effect six different sounds.
- **One fold for all** (`around::lay`): playback on two speakers, a stereo export, the measure of the loudness and the listening for voices
  all hear the same one, that of televisions: the center and what is behind 3 dB lower, without the low one. A card with four, six or eight
  outputs gets them where its speakers are.
- **The loudness** follows BS.1770: what is behind counts 1.5 dB more, the low one not at all.
- A project with a sound placed around does not open in an older Rustyveg: it would lose the places in silence. Other programs get the stereo
  one, and the report says so.

**The volume of a clip is on the clip** (`timeline/volume.rs`): a line over the whole length of each
sound, at the height of its volume on the scale of the faders, dragged up and down (Shift: finer;
it stops for a moment at 0 dB); the other selected sounds move by as many dB. A double-click makes it
an envelope (`AudioEvent::volume`, in dB, times from the start of the clip): its points are dragged,
between two of them only that part of the line moves (Ctrl: all of it), and trimming, splitting or
stretching the clip keeps them on what they were set on. It is heard as it is drawn: read every 64
samples of the clip, whatever the blocks asked for. The waveform follows. The line leaves the clip to
the actions asked for with a key or a mode (slip, slide, shuffle), and the title of the clip always
moves it. On a sound, the menu and the properties put the volume first; its speed (velocity) is a
part of its own, closed until it is used.
See `out/forme_onde.png`: the whooshes land right in the middle of the transitions.

**The sound effects library** (`sound_library`, the "Sound effects" tab, Alt+6). Ninety sounds in
nine families: whooshes, impacts, risers and falls, interface, cartoon and games, objects, glitches
and machines, drums, ambiences. All of them are computed here (`rveg_audio::sounds`, on the small
synthesis kit of `rveg_audio::synth`: filtered noise, sweeping tones, struck objects made of damped
sines, a room): no sound file, nothing to download or to license. Each family is a generator with
the same settings, found in the clip's Properties: style, length, pitch, reverb, reversed, and
**variation**, which draws the same sound again, slightly different, so that one heard ten times in
an edit does not sound copied. Your own folders of sounds stand next to them ("My sounds",
subfolders included, files left where they are); favorites and folders are kept in
`%APPDATA%\Rustyveg\sounds.json`. A click listens, a double-click places at the cursor, or drag
onto the timeline; right-click: replace the sound of the selected clip.

*A sound is placed by the moment it strikes*, not by its start: the crack of a whip, the middle of
a whoosh, the end of a riser (`rveg_audio::sounds::moment`, which reads the sound itself, thus also
works on your files; 0 for sounds over 15 s, or when nothing stands out). That moment is drawn on
the waveform, in the library and on the clip; it is what snaps to cuts, to the middle of
transitions, to beats and markers when a sound is dropped or moved, exactly, below the frame. When
the sound is replaced or its settings change, the clip moves so as to strike at the same time
(`rveg_engine::sounds::refit`). A sound goes on the track aimed at if nothing plays there,
otherwise on the first free track of sound effects, created if needed; it never pushes anything.
Nothing is ever added on its own: transitions and cuts come without sound.

**The beat of the music** (`rveg_audio::beats`, `rveg_engine::beats`). *Find the beat*, in an audio
clip's Properties or right-click menu, listens to its media on a separate thread. The attacks are
the rises of the spectrum in 36 bands every 10 ms; their autocorrelation gives the tempo, a comb the
exact grid, and dynamic programming follows the beats one by one. When the grid explains them, the
tempo is **steady** (a tempo and a first beat, exact over the whole song, breaks included);
otherwise, each beat is kept. The first beat of the bar comes from the bass and the changes of
harmony. Nothing is invented: a voice, a noise, a held note or silence give no beat. On synthesized
rhythms (the tests), the tempo is right to 0.02 BPM and the last beat to 10 ms. All of it can be
corrected: tempo, ×2, ÷2, shift, beats per bar (4 unless changed), start of the bar.

The beat belongs to the **media** and is saved in the `.rveg`: every clip made from it shows it,
trimmed, moved or stretched. Beats are drawn over the waveform, taller where a bar starts, and
across the tracks during a drag; clips, edges, cuts, the region and velocity points snap to them.
*On the beat* (right-click, or the properties of several clips) **cuts** the selected clips on every
half beat, beat, 2 beats or bar, or **lays** them end to end: one per beat, 2 beats or bar, or each
cut moved to the nearest beat; the overlaps, thus the transitions, are kept. One undo step each.

**Clip effects.** Like Vegas's event FX, every audio clip has its own chain (`AudioEvent::fx`),
run on its sound alone before its gain and fades, in the clip's own time (an animated setting
follows the clip when it moves; split and trim keep the keyframes in place). The renderer keeps
one set of processors per clip that has effects, rebuilt only when that clip's chain changes, so
their state (reverb tails, filters) runs on across blocks. An "fx" icon on the clip (lit when it
has effects) opens its chain in the Effects panel, as for video clips.

**The pitch of a clip** (`AudioEvent::semitones`, `stretch::Shift`): two octaves either way, by
semitones or by hundredths, in its Properties, its right-click menu (the whole selection), or with
Vegas's keys (`=` and `-`; with Shift an octave, with Ctrl a hundredth, with both the original
pitch back). The length does not change, whatever the speed, a velocity curve included. The clip is
slowed down by the ratio of the two pitches, its pitch kept (§ 4.1), then read faster by as much,
with the band-limited interpolation of the tape; a sound that goes like a tape is first played so,
then moved. On a pure tone: the exact note, the level within 2 %, less than 2 % of anything else.
5 to 7 % of a core per clip.

*Natural voice* keeps the timbre. In each frame of the vocoder, the tops of the notes are joined by
a line, which is the shape of the mouth; each note then takes the level that line has where the note
goes. How far apart the notes are is read in the cepstrum, so that the line does not follow them for
a high voice either. Attacks are played over the result as they are: consonants stay those of the
same person, drums do not move. On synthesized vowels from 110 to 330 Hz moved by −7 to +9
semitones, the notes are within 3 dB of the mouth they should have, against 7 to 13 dB without it.

**The effects** (`rveg-audio`: `fx` for the first six, `effects` for the rest; all written here,
no outside library, every setting animatable): gain, parametric EQ, compressor, noise gate,
simple delay, reverb, plus a filter (low-pass, high-pass, band-pass, notch; 12 or 24 dB/octave),
**noise reduction** (spectral subtraction on 512-point FFTs with half overlap and √Hann windows,
10.7 ms of latency: the noise is learned by itself, a bin under 3× its estimate being noise; the
power rises slowly and falls fast, and the gains are smoothed across neighbouring bins and over
≈ 10 ms, so there is no "musical noise"; measured: −15 dB of hiss between words, the voice
within 0.05 dB), a hum remover (notches on 50 or 60 Hz and up to ten harmonics), a de-esser
(the band above the frequency is what a low-pass leaves, x − low(x), so the two add back to the
exact input), a look-ahead limiter (1.5 ms; the gain is the running minimum over the window,
averaged over it, so no sample ever passes the ceiling and the gain glides), chorus, flanger,
phaser, tremolo, auto-pan (equal power), ring modulator, distortion (tube, hard clipping, fuzz,
with a DC blocker), bitcrusher, **pitch shift** (two read heads gliding through a delay line,
crossfaded by sin²: the pitch changes, the length does not, unlike the playback rate) and
ping-pong delay, stereo tools (width down to mono, swap, polarity).

**Voice cleanup** (`rveg_audio::voice`; right click on a clip or an audio track → **Clean the voice**). The
voice stays; hiss, a fan, a keyboard, the street go. The network is DeepFilterNet 3 (H. Schröter and
others; MIT or Apache 2.0, weights included), computed here without any library; its weights are
`assets/deepfilternet.i8`, 2.2 MB on 8 bits, and `assets/deepfilternet.LICENSE` goes with them.

- 100 times a second it hears 481 frequencies, through a window of 20 ms. It answers a gain for each of
  32 bands, and, below 4.8 kHz, how to add up five instants in a row so that the voice is what is left.
  Five layers of 256 numbers remember what was heard.
- Its answers are those of the published network: a test compares some of them, on a sound made for it. On
  8 bits, what is left of a voice in noise is the same to 0.2 dB as with the whole weights.
- Both sides of a stereo sound are heard together, and what is answered is done to each: a voice stays
  where it is, and stereo costs no more than one side for the network.
- It works at 48 kHz. In a project at another rate, the sound goes there and back through a windowed
  sinc, true up to nine tenths of the highest frequency.
- Measured on one recorded voice under a fan, a hiss, a keyboard and two recorded noises. As loud as the
  voice, the noise ends 8 to 14 dB under it; 10 dB under it, 14 to 20 dB. Between the words, its loudest moments
  fall by 28 to 43 dB, except for one of the recorded noises: the network takes it for a voice now and then, and
  lowers it by 3 dB. On a clean voice alone, what changes is 39 dB under it. Two things that the authors
  offer were tried and are not used: a filter at the end, which lowers what is left between the words but
  takes the voice further from the clean one, and a silence where the network hears no voice, which does the same.
- A digital silence is not listened to, neither before the first sound nor between two clips: the network
  would take the noise that comes next for something new, and let it through for a second.
- **Amount** says how much of the rest stays: nothing at 100 %, 20 dB less at 50 %.
- 0.2 ms for 10.7 ms of sound: 2 % of a core for each clip or track that has it.

**Effects that answer late** (`render_audio::Pass`). The voice cleanup needs 40 ms of what comes next, the
noise reduction 10.7 ms, the limiter 1.5 ms (`AudioProcessor::latency`). Nothing is late for all that. The
last effect of a chain asks the one before it for its sound, as far ahead as it is late, and so on to the
clips, which read their file ahead: on a clip, on a track, on a bus, on the master, or on all of them at once, the
sound stays on its picture, and each setting is read at the instant that comes out. When an effect does not
go on from what it last heard (a jump, a clip that begins, a track heard again), it starts from what comes
just before, as long as it needs to get used to it (`AudioProcessor::habit`): a fifth of a second for the
voice cleanup, computed in 5 ms, after which it answers as if it had always been listening. Played backward,
block by block, this one is left out. The tests put each of them on a clip, a track and the master, at
44.1, 48 and 96 kHz, from the start and after a jump: the sound is the one without effects to a
thousandth.

**The Audio FX library** (`audio_library`, the "Audio FX" tab). Thirty presets in five groups
(`rveg_audio::presets`): dialogue (clean up dialogue, podcast voice, voice clarity, broadcast
loudness…), voice changer (robot, monster, chipmunk, deep voice, alien, ghost), radio & phone
(telephone, walkie-talkie, old radio, megaphone), rooms & echoes (small room to cathedral, next
room, underwater, canyon, stadium…), music (lo-fi, bass boost, wide stereo, mono, loud and safe
for the master…), then every effect by category, each with a sentence saying what it does;
search by name, category or description. **▶ listens before applying**: the clip, the track or
the whole mix plays for six seconds from the cursor through the effect, on a second audio
output, from a copy of the project; nothing changes and the timeline does not move (a demo
tune when there is nothing to hear there). Drag an entry onto an audio clip, an audio track or
outside the tracks (master bus); a double-click applies it to the selected audio clips, else the
selected audio track, else the audio clip at the cursor, else the master bus. The user's own come
first: **favorites** (the star of a row) and **presets** saved from the Effects panel, one effect or
a whole chain with its settings, which can also be copied from one clip, track or bus to another.
Both libraries, audio and video, keep them with the same code (`shelf`), in
`%APPDATA%\Rustyveg\audio_effects.json` and `effects.json`, written beside then put in place
(`user_file`, as the user's ramps and camera moves).

**To do.**
- Out-of-process **CLAP** and **VST3** hosting (the VST3 SDK moved to the MIT license with
  version 3.8 in late 2025 — to be confirmed at integration time).
- Resampling (`rubato`), a learned noise profile ("learn from a selection").
- A pitch that changes along the clip (an envelope of semitones).
- Online sound banks in the sound effects library.

### 4.3 Pan/Crop

**Done.** Animated frame (center, width, height, rotation) with keyframes and curves, "contain"
(bars) and "fill" modes, optional stretching, horizontal and vertical flips (`PanCrop::fit`,
`Fit::scales`: signed scales, the same mirror on the CPU and the GPU), 4×4 supersampling when
zoomed out (equivalent to "Best" quality). "Fit" and "fill" take the turn of the frame into
account (`CropRect::fit_turned`, `fill_turned`): a frame turned a quarter still shows the whole
source. See the photo sequence on the contact sheet.

**The Pan/Crop window** (`pancrop_ui`). A right-click on the picture gives what Vegas keeps in
its own right-click menu, and more: reset the frame, fit, fill, center, zoom 100 %, straighten,
turn the picture a quarter either way (keeping the zoom), match the output's or the source's
proportions, flips, lock aspect, stretch, copy / paste the frame, keyframe at cursor, delete the
other keyframes, reset the whole Pan/Crop. **The wheel zooms the view** on the picture, around the mouse
(`close_view`), and the middle button held moves it: the frame is placed to the pixel, on a picture read
again finer in the background once the cursor rests. Ctrl + wheel sizes the frame; a checkbox, kept for
the next sessions, swaps the two. Under the picture, the keyframes have **a timeline of
their own** (`keys_view`, shared with the effects, § 4.5), drawn like the main one: header with the cursor's timecode, ruler with timecodes
(click or drag: the cursor), a "Position" lane where each segment shows its curve, the playhead,
the clip's outside dimmed. The wheel zooms around the mouse (Shift: scrolls; buttons for −, + and
the whole clip), with a scrollbar once zoomed in; the view follows the cursor. A drag on empty space
draws a **marquee** that selects keyframes (Ctrl adds; a click toggles with Ctrl); the selected
keys move together (snapped to frames, kept inside the clip), take a curve together (Linear, Fast,
Slow, Smooth, Sharp, Hold, from their right-click menu) and are deleted together (the menu, the
button or the Delete key, which acts on them while the window is in use). Removing every
keyframe leaves the frame at the cursor.

**Keyframes go from a clip to others** (`keys_clip`, `Copied::paste_keys`): Ctrl+C on those selected in
the panel, Ctrl+V on another clip, or on several; also the buttons under the keyframes (all of them if
none is selected) and the right-click menu, where they can be pasted under the mouse. All those of a
clip, given to another, keep their times from its start; a part of them, or on the same clip, starts at
the cursor; the status bar says which. On a picture of another size they show the same thing. They
take the place of the keyframes they cover, and what else the clip has (its flips, its bars, what it
follows) stays. The keyframes of effects are copied in the same way, setting by setting: they go to
the same effect of the other clip, which is added if it does not have it.

**Animated from the first keyframe** (`PanCrop::set_at`, `is_still`). The frame set at the start of a
clip is a keyframe like any other: changing the frame further on adds one, and the start stays as it
was set. (In Vegas too the first change made elsewhere adds a keyframe; Rustyveg used to move the
only one, and the start was lost.) "Animate" turned off gives one frame to the whole clip, changed as
a whole wherever the cursor is. Projects made before keep what they show.

The panel has four sides: the **frame** (above), ready-made **moves**, a subject to **follow**, and
the **options** of the picture. The keyframes stay under all of them. In a panel too low for its
picture and its keyframes, the whole of it scrolls.

**Even zoom** (`CropRect::between`, `PanCrop::even`). Interpolating the frame's size, as Vegas does,
makes a zoom in speed up: going from 200 to 100 pixels wide, the last ten pixels count for twice as
much as the first ten. Here the size changes by the same ratio at each instant, and the center goes
with it so that the point that is to stay still does (the paths of the four corners are straight).
Same size at both ends: a plain move. Projects made before it keep the pace they were made with.

**Smooth path** (`Keyframe::glide`, module `glide` of `rveg-video`). A keyframe is a corner, or the
frame glides through it: along a curve, without a jump of its speed. A check box does it for the
selected keyframes, or all of them; the menu of a keyframe says how much (0 to 100 %, Vegas's
"smoothness"). The speed at a keyframe comes from the way in and the way out, the shorter one
counting for more, on top of the even zoom above. What usually goes wrong with splines does not:
a zoom in several steps keeps the point it goes to still, all along; a frame that pauses does not
drift during the pause; a size or an angle never goes past those of its keyframes; and where a curve
goes wide of keyframes that lean on the edge of the picture, the frame follows the edge
(`PanCrop::in_turns`): no bars. At the first and the last keyframes, and beside a hold, it starts and
stops gently. Splitting the clip changes nothing: the keyframe beyond is kept too.

**The way on the picture** (`path_ui`). The way the frame goes is drawn on the picture, with a dot
every so many frames: close together where it is slow, apart where it is fast. Its keyframes (square:
a corner; round: smooth) are taken with the mouse wherever the cursor is: a drag moves one, its frame
showing meanwhile, a click goes to it, a right-click gives its options. A picture smaller than the
frame (it slides in, goes from a corner to another) has its way in the preview too.

**Bars** (`Bars`). Where the picture does not fill the frame: nothing (the tracks beneath), a color,
or the picture itself, enlarged to cover the frame, blurred and darkened (`PanCrop::behind`: it
stays still while the frame moves). It is blurred at ½ or ¼ size when the blur is wide. A clip with
bars is opaque; nothing is computed when the picture covers the output (`Placing::covers`).

**Motion blur** (`PanCrop::trail`). How long the shutter stays open, in frames (0.5: a film camera).
The frame moves from its place at the start of the opening to its place at the end, averaged in
linear light over as many positions as the fastest point crosses pixels (at most 96), so that the
trail is one, not a row of copies. A frame on
hold jumps without a trail. The kernel `place_trail` is its GPU version.

**Camera moves** (`rveg_engine::moves`, `moves_ui`). Twenty moves, written relative to the frame the
clip already has, in how close it gets and how much of the room there is it crosses: push in, pull
out, pans and tilts (a panorama or a tall picture is crossed whole), drift, slow roll, one side then
the other, crash zoom, landing, handheld; and on the beat of the music (§ 4.1): zoom hits,
breathing, near and far, closer and closer, shakes, swing, whips, four corners. The same move
therefore suits a video, a photo of other proportions and a panorama, **without ever showing bars**
(a test goes through every move, on four kinds of pictures, three strengths, turned and flipped).
What they leave are ordinary keyframes. Each tile shows the frames the move goes through on the
clip's own picture, and plays it under the mouse. As with the speed ramps, another move tried on the
same clip starts from the frame it had before the first one, and the strength is changed after the
fact. The clip menu gives a move to all the selected clips, or **a different one to each**, for a
series of photos.

**Your own moves** (`rveg_engine::own_moves`, `own_moves_ui`). "Save this move…" keeps what the frame
of a clip does under a name, for every project (`%APPDATA%\Rustyveg\moves.json`); it becomes a tile
above the ready-made moves, with the way it goes, and an entry of the clip's menu. If the picture fills
the frame all along, each keyframe is written as how close it gets and how much of the room it crosses,
as the ready-made moves are: it suits any picture and never shows bars. Otherwise as where the
picture is on screen, and how large: it slides in from the same side and stops in the same corner. Over
the whole clip or at its own pace; the strength works on it too. The clip menu also **copies a
Pan/Crop** (frame, keyframes, flips, bars) and pastes it on other clips, in another project too: the
same keyframes on a picture of the same size, what shows the same on another.

**Following a subject** (`Follow`). *Follow* in the panel, a click on a face or an object of the
picture, and the frame goes with it: it is attached to a tracking cross (§ 4.5), like a title or a
mask, in one step of the history. The motion is carried on top of its own keyframes, which stay
editable: zooming, or giving it a camera move, does not undo the tracking. It is smoothed by a
Gaussian average over an adjustable time; past the ends of the path, it is carried on by its mirror
image, so that the frame does not slow down before the subject does. It can also keep the subject the
same size, and stops at the edges of the picture. In a tall project, a wide video is cut to a slice
that follows its subject. What the frame does at an instant is worked out from the cross around it
(`attached::Scene::solved`): correcting the cross corrects the frame.

**Reframing in the preview** (`reframe`; the button beside the loop, remembered). The selected clip
shows its outline under the mouse: dragged, it moves; its corners size it; its handle turns it
(Shift: by 15°). Its middle and its edges snap to those of the frame, with a guide (Shift, or
snapping off: free). A click on another picture selects its clip, the highest that is not
transparent there; a right-click gives the usual frames, the flips, the blurred bars and the camera
moves. A picture larger than the preview keeps its handles at the edge, within reach. It changes the
same Pan/Crop, seen from the other side: in the panel one moves the frame on the picture, here the
picture in the frame. A clip never reframed takes its first frame as a whole; then each change is
made at the cursor, as in the panel.
The windows of a color layer, the masks and the handles of a title come before it.

**To do.** 2D/3D track motion. (Vegas's Mask tab: the Mask effect, § 4.5.)

### 4.4 Transitions

**Done.** Transition = overlap of two events on a track, with a progress curve.
54 transitions in six families: dissolves (crossfade, dip to color, additive, blur, noise, smooth
cut), light (flash, light leak, film burn, light sweep, strobe, lens flare, light rays), wipes
(linear, wave, iris, clock — with blades, a pinwheel —, barn doors, shape iris — rectangle,
diamond, cross —, star, heart, blinds, slices, checkerboard, tiles, honeycomb, ink, dots, luma
wipe), motion (push, slide in or out, bounce, whip pan, zoom, spin, stretch, shake, drip), 3D
(cube, flip, doors, swap, page curl, tile flip) and stylized (glitch, pixelate, ripple dissolve,
swirl, lens, RGB split, liquid, wind, kaleidoscope, color phase); and 72 ready-made presets (dip to
white, golden leak, page turn, cube up, showroom cube, sun flare, closing heart, tornado…). Sizes are fractions of the picture, so that
the preview at ½ shows the same transition as the export.

Rendering quality, where most editors show their seams:
- **Motion blur is a continuous trail**, never a row of copies, and there is no "quality"
  setting: the first pass averages a few positions of the motion, then `smear` passes fill the
  gaps between them, each with a few samples closer together (`Transition::smear`,
  `SmearPass`). For a trail of L pixels: ⌈log₁₆ L⌉ levels of ⌈L^(1/levels)⌉ samples, so the
  samples end up less than a pixel apart — a 400-pixel whip pan in Full HD takes 3 × 8 reads per
  pixel. Line blurs (push, slide, whip pan) draw a margin around the frame for the next passes;
  the zoom reads closer to the center (inside the frame); the spin reads the mirror image.
  Push and slide have a **Motion blur** setting too (0.5 by default), following the speed of
  their ease; the trail never reaches before the start or past the end of the motion, so the far
  edges of the pictures never come into the frame.
- **No black edges**: the spin, the glitch and the ripples read the mirror image of the picture
  outside the frame (`Frame::sample_mirror`); a push adds its two pictures (they never overlap)
  instead of laying one over the other, so their edges meet without a dark seam.
- **Flash** climbs in exposure stops along t⁴ and burns out only around the cut (about a tenth
  of the transition), with the cut hidden in the peak. **Glitch**: jittering bands, blocks that
  jump (a quarter of them show the other clip) with a wider color split, shapes that change 24
  times during the transition.
- **3D without a 3D engine**: the cube, flip, doors and swap place each picture as a card in
  space, seen through one camera; each card is a single homography (`Card`, computed once on the
  CPU and inverted in double precision), so a pixel costs one division and one bilinear read,
  with antialiased edges and a shade that follows how far the card has turned. On a **stage**
  (three settings, none by default): the camera **pulls back** while the pictures turn, a
  **mirror floor** under the bottom edge of the frame reflects them (each card mirrored in that
  plane, faded with the distance below the floor, laid under the cards, showing as they leave the
  screen) and the faces have a **gloss**: a Blinn-Phong glint of one light, to the left and in
  front, that slides over a face as it turns (added in exposure, none at both ends). Each card
  carries its place in space (29 values in the GPU table) for the reflection and the glint. The
  doors only take the gloss (a door swings in front of `b`, a floor would show through). Depth of
  field and cast shadows are not done. The **page curl**
  rolls the picture around a cylinder: the front of the page, its back seen through the paper, and
  the shadow it casts on the picture underneath.
- **Light** is added in exposure, never painted over: leaks, burns and sweeps push each channel
  toward white by 1 − e^(−light), so highlights burn out first and the colors of the clip stay
  under the glow. Leaks and burns are shaped by smooth value noise, with a **Variation** setting
  for another pattern. The **lens flare** carries a flare of Open Flare (any of the library, or one of the
  user's, whose elements are then among its values: `flare::carried`): it lights up, goes across the
  frame and floods it at the cut, where `b` dissolves in (`TransitionFx::over`: what the graphics card
  lays over the picture of the transition). **Light rays** gather, for
  each pixel, 24 samples toward the light of what is brighter than a threshold (lower at the cut),
  so the rays come from the bright parts of the pictures themselves.
- **Smooth cut**, for jump cuts (the same shot with a moment taken out, an interview): instead of
  dissolving two copies of the speaker into each other, it follows the motion from one picture
  to the other, home-made optical flow (`flow.rs`). The flow is symmetric — it lives on the
  picture halfway, so the morph reads both pictures without holes — and estimated coarse to fine
  on the luminance reduced to 320 pixels (the same for the preview and the export): at each level,
  warping steps that solve a linearized Horn-Schunck problem by over-relaxation, with a robust
  data term (what one picture hides pulls less), smoothness that loosens across the edges of the
  picture (a head that moves does not drag the background along) and a median filter of the flow
  after each step. About 60 ms per frame on one core; the preview renders several frames at once.
  A **trust** measure turns it back into a crossfade when the flow cannot explain the change (two
  different shots). On the GPU, the reduction and the morph run on the card, the flow on the CPU
  from the reduced pictures, so both engines follow the same flow. Where the motion explains
  nothing (a face that changes expression, an arm raised in only one picture), a **miss** map —
  the difference that remains once both pictures are moved halfway, softened — makes the dissolve
  there three times shorter, so it never shows two faces at once. Tried on a real film (Tears of
  Steel, CC-BY Blender Foundation): one flow per frame aligns better than one flow per transition
  (people move during it), which was tried and dropped. A short transition (a third of a second)
  hides the jump best; the demo has one at 4.5 s.
- **Patterns in whole pixels**: tiles, honeycomb cells, wind bands and slices are found from the
  pixel's integer position, so the GPU draws exactly the same cells as the CPU, and the cell edges
  are antialiased by coverage, not by blurring.

Settings, as in Premiere or Resolve: a **border** (thickness and color) along the moving edge of
the wipes, of the same thickness all around even off center; a **center** (X, Y) for the iris,
the shapes, the clock, the zoom, the spin and the ripples (an iris off center still covers the
whole picture at the end); **Reverse** for the transitions where it means something (closing iris,
doors that close, zoom that pulls back…: the engine swaps the two pictures and runs the progress
backward, `TransitionFx::reversed`); diagonals for the slide (a diagonal push would leave two
corners empty); a flash color. Whole-number settings (slats, columns) move by whole
steps (`ParamSpec::count`). In the Properties of the event, or of the transition picked: the transitions grouped by family,
**▶ Preview** (plays the overlap with half a second before and after), the **duration**, changed
around the middle of the overlap with each clip's own pictures (`edit::resize_overlap`; the rest
of the timeline does not move), the presets of this transition (the library's and the user's),
"Save as preset…" and ↺ back to the defaults.

The **Transitions library** (`library.rs`) is a grid of thumbnails computed in the background by
the CPU engine from two built-in pictures; hovering a tile plays it. Search (current language and
English), favorites (right-click), and the user's own presets ("Save as preset…" in the Properties
of an event): both kept in `%APPDATA%\Rustyveg\transitions.json`.
On the timeline, the overlap is drawn on top of both shots (amber veil, X-shaped curves): it is a
plain crossfade by default; for another effect, drag a transition from the library onto the
overlap (it gets a yellow outline when the transition would land there), or double-click it in
the library to apply it at the cursor. **Preview on**: the tiles play either on the two sample
pictures or on **the cut at the cursor** — the two clips of the cut or overlap nearest the
timeline cursor, on the selected video track if it has one (`render_event` renders each clip
alone; the tiles follow the cursor once it has been still for a third of a second). Dropped on a **cut** (two clips that touch), it first makes
them overlap, as Premiere does and Vegas does not: one second centered on the cut, each clip
extended with its own pictures (`edit::overlap_cut`; never past the end of the media, never more
than half of a clip — when one side has nothing left, the other gives more), grouped audio
following with a crossfade; while dragging, the overlap to come is shown. Fade-ins and fade-outs have a
yellow vertical bar at their boundary, which can be dragged along its whole height; with no fade,
you pull it from the top corner of the event. Right-clicking the bar, inside a fade or inside an
overlap picks its curve (linear, fast, slow, smooth, sharp).
Audio also has its own crossfade curve per event: the incoming sound follows it, the outgoing one
follows its reciprocal (reversed in time), as in Vegas. Default: fast — power stays constant to
within 0.5 dB between two different sounds (the "+3 dB" of Premiere or Resolve); smooth keeps the
level of a single sound joined back to itself. Fades pulled from an edge use, as in Vegas, fast
for the fade-in and slow for the fade-out on audio, smooth on video (§ 7).

Timing and workflow, beyond what the rivals do in one place:
- **Progress with points** (`VideoEvent::transition_keys`, `progress_at`): on top of its curve, a
  transition's progress can go through points (where in the overlap, how far along, curve of the
  segment after it), like a speed ramp: pause in the middle, strong ease, back and forth. In the
  Properties, a small graph (drag a point, double-click to add one, right-click for its curve or
  to delete it) and three ready-made shapes; choosing a plain curve, there or on the timeline,
  clears the points. The overlap on the timeline draws the real shape.
- **From and to black** (`fade_in_transition`, `fade_out_transition`): a fade can play a
  transition instead of a plain fade, from or to the tracks below (black if there are none) — the
  render graph wraps the event in a `Transition` node with a `Node::Fill` (transparent) on the
  other side, the fade's curve giving the progress. Drop a transition on the free end of a clip,
  or choose it in the Properties ("From black" / "To black" rows); the fade area shows its name and
  its right-click menu reverts to a plain fade. Overlaps keep their own transition.
- **Default transition and T**: right-click a tile, "Make it the default (T)" (a T keycap marks
  it); T adds it on both ends of the selected video clips (`edit::edit_points`: cuts, overlaps,
  and from or to black where nothing touches the clip), or at the cursor with no selection.
  "Apply to the selected clips" and "Apply to every cut" (of the selected video track, or all of
  them, `edit::track_cuts`) do the same with any tile, in a single undo step.
- **Length** of the transitions made on a cut or a free end, and by T (1 s by default), in the
  library's header; `edit::transition_span` shows it while dragging.
- **In hand on the timeline** (`transition_ui.rs`, `rveg_engine::transitions`): each overlap of two
  video clips has a handle, a band along its bottom. A click picks the transition (its settings
  show in the Properties, on their own), Ctrl + click several; a drag moves it along the cut, its
  middle or its edges snapping; an end of the band makes it longer or shorter around its middle,
  all those picked getting the same length; a double-click plays it; Delete goes back to a cut.
  Whatever is done, both clips keep showing their own pictures at the same instants and nothing
  else moves: `move_overlap` stops where a clip has no pictures left, or at the next transition,
  and the label by the mouse says so. Above the band, the edges of the clips still trim one side
  only. The velocity points stay within reach over the band. A short transition keeps a small
  square, as long as its clips leave room.
- **Copy and paste** (`transitions::Look`): the transition, its settings, its progress and its
  length, from one cut to those picked, to the cuts of the selected clips, or to the cut at the
  cursor. Ctrl+V pastes what was copied last, clips or transition.
- **Clips are pasted on the track clicked last** (`State::aimed`, `EventClip::shifts`): copy, click
  anywhere in a track, or on its header, Ctrl+V, or *Paste here* in the menu of an empty place. The
  header of that track is slightly lit. Clips copied from several tracks keep their distances from it;
  the sound that goes with a picture stays on its own track, or takes the next free one. Without a
  click since the copy, they go back to the tracks they come from.
- **Only some of what a clip has is pasted** (`rveg_engine::attributes`, `attributes_ui`): Ctrl+C also keeps
  the settings of the clip (the first one, if there are several), and *Paste settings* gives those that are
  checked to the clips selected: Pan/Crop, effects, color grade, opacity and blend mode, style of the text,
  speed, fades, volume, audio effects, pitch. For this, a clip is a picture with its own sounds; in a
  recording with several sounds, each goes on the same one of the other clip. No clip moves nor changes
  length, a title keeps its words and its place, a frame shows the same place on a picture of another size,
  and what belongs to one picture only (stabilization, what it is attached to, its transitions) is never
  given. Effects take the place of those there or come after them; keyframes keep their times or spread over
  the clip. *Remove settings* opens the same window to take them away. What is not checked is remembered.
- **A clip can be turned off** (`off` of an event, `edit::turn`): it stays on the timeline, veiled, and
  everything goes on as if it were not there: the picture, the sound, the transitions with its neighbors, the
  automatic lowering, the loudness, the length of the export, the subtitles, the edits sent to other
  programs. Each of these asks the project what is on (`VideoTrack::on`, `AudioTrack::on`, `Project::ends`,
  `Project::playing`), so that nothing has to be removed to be ignored. A picture takes its sounds with it, and
  one that was off already is still off when the picture comes back (`stays_off`); a sound chosen alone is turned
  off alone.
- **A different transition on each cut** (the dice of the library, the menu of several transitions):
  drawn from the favorites, from a family or from the whole library, on the transitions picked, the
  cuts of the selected clips, or every cut. Each one comes once before any comes back, never twice
  in a row (`transitions::draw`); once more, another draw.
- **Photos** (`VideoSource::is_still`) overlap around their cut like clips with pictures to spare:
  a still picture has no start and no end.

All of them also run on the GPU (WGSL shaders, § 5.1): what depends only on the progress is
computed once on the CPU (`Transition::kernel_params`) for both engines; random patterns use an
integer hash, identical on both.

**Center in the preview.** With a transition picked, or one video clip selected, and the cursor in its transition (overlap,
from or to black), a target marks the transition's center on the preview: drag it, double-click
to bring it back to the middle; animated, it moves the key at the cursor (or adds one). One undo
step per drag.

**Not done: transitions in shader files.** Loading transitions from shader files (the
gl-transitions collection) was studied and set aside: such a transition would only run on the
GPU, while the CPU engine is the reference (command line, PCs without a usable GPU), so the export
could differ from the preview; and each file of the collection has its own license. The
transitions it inspired (pinwheel, dots, kaleidoscope, drip, color phase) are written here
instead, on both engines.

### 4.5 Video FX

**Done.** 88 animatable effects: brightness/contrast, color corrector, black and white,
sepia, negative, hue and saturation, levels, channel mixer, photo filter, gradient map, keep one
color, change color, noise reduction, skin smoothing, clarity, dehaze, Gaussian, motion, directional, radial, zoom and lens blurs, tilt-shift, sharpen, glow,
bloom, light rays, Open Flare, light leak, chromatic aberration, lens distortion, twirl, bulge, waves,
turbulent displace, mirror, kaleidoscope, 3D transform, corner pin, video wall, tile, little planet,
magnifier, flip, gradient, fractal noise, grid, cells, sunburst, fill,
film grain, damaged film, VHS, digital glitch, posterize, cartoon, find
edges, threshold, solarize, oil paint, watercolor, halftone, retro screen, pixel art, chroma key, luma key, mask, crop, drop shadow, stroke, light wrap, frosted glass, vignette,
pixelate, procedural shake, particles, echo, choppy frame rate, strobe light, timecode, entrance, exit
and looping animations, deflicker, dust and dead pixels, temporal noise reduction, patch, title. Chains on events,
tracks, the output and adjustment clips.

**Motion blur of a clip** (`rveg.motion_blur`). The shutter opened around the frame, half before and
half after, along the optical flow to the neighboring frames of the clip (`Temporal::Expose`, the
trail of § 4.1); its **Strength** goes from 0 to 300 % of the way from one frame to the next, beyond
what a camera can do. A slowed-down clip, which shows the same frame several times, is blurred by the
motion between two different ones. At the ends of a clip, the only neighbor gives the motion on both
sides. Like any effect, it can be animated, mixed and limited by a mask (to spare the interface of a
game, for instance).

**Blurs and light in linear light** (`optics.rs`). A lens averages light, not display values:
the blurs decode the picture with the color pipeline's display curve, work, and encode it back,
so a highlight spreads and stays bright instead of turning grey (a "Linear light" switch, on by
default, gives the old look back; the Gaussian blur has it too, so a project saved before blurs a
little differently). Directional (angle, length), radial (spin around a center) and zoom (toward a
center) blurs average shifted, turned or scaled copies in **two passes** (the transitions'
`SmearPass`): √L samples over the whole path, then √L over one step of it, so a 300 px streak
costs about 35 samples per pixel and shows no steps. The **lens blur** lifts the highlights
(threshold, gain) so they bloom into the shape of the iris (circle, pentagon, hexagon, octagon,
turned), gathered on a golden spiral of up to 256 samples over a pre-softened picture. The
**tilt-shift** mixes three blur levels by the distance to a focus line (position, angle, sharp
band, transition). The **bloom** takes the light above a threshold (soft knee), spreads it at four
sizes, each twice the last, and adds it back tinted (halation: red); **light rays** stretch that
light away from a center. The
**chromatic aberration** pulls red and blue apart, from the center as a lens does or by a shift.
**Distortions** (`distort.rs`) are warps: each pixel takes its color from elsewhere, the outside
of the frame being its mirror image (no holes), one `fx_warp` kernel on the GPU. Lens distortion
(barrel to fisheye, or pincushion; "Fill the frame" scales so the corners stay inside), twirl,
bulge or pinch, waves (lines or ripples, travelling with time), mirror (a line through a center,
at any angle), kaleidoscope. **Stylize** (`stylize.rs`) draws its randomness from an integer hash
of position and frame number, the same on the GPU: film grain (smooth noise on cells of the
chosen size, strongest in the mid-tones, mono or color, new every frame, fainter in a reduced
preview where several grains share a pixel, as in the final render seen that small), damaged film
(scratches that live a few frames, dust, flicker, gate weave), VHS (line jitter, a tracking band
travelling down, color bleeding to the right in YIQ, worn levels, noise and dropouts), digital
glitch (torn bands and moved blocks with a color split, holding for 1 / rate seconds and absent
now and then), posterize and cartoon (flat colors on softened steps, so no pixel flickers
between two levels, and ink outlines from a Sobel gradient), find edges (neon, pencil sketch,
emboss).
**Keying and compositing** (`keying.rs`). The **chroma key** is a color difference key, as
studio keyers are: how much of the screen a pixel holds is the key's main channel above the
larger of the two others, relative to the key's own. It is proportional in a pixel half screen
and half hair, so fine hair stays half transparent; yellows and cyans keep their green and stay
whole; a screen lit unevenly still goes, its default key being a real studio green rather than
pure green. Tolerance and softness place the ramp; **spill removal** brings the main channel
down to the larger of the others and gives what it weighed in the brightness back to all three
(the subject loses its green cast without darkening); the matte can be shrunk or grown (in
pixels, an octagon of four line passes plus a fraction, `spread_passes`) and softened, and shown
in black and white. The **luma key** removes the dark or the bright areas. The **crop** cuts each
edge and rounds the corners (a share of the shorter side), with a soft edge if asked. Keys,
shadows and strokes share one GPU shape, `FxKernel::Layered`: a plane made from the picture,
grown or shrunk, blurred, then put back with it.
**Framed effects** (`VideoFx::framed`): the **drop shadow** and the **stroke** work on the picture
as placed in the frame. In a clip's chain, the first enabled one and every effect below it run
after Pan/Crop (`render_video::framed_from`), so a shadow or an outline reaches past the clip's
edges around a picture in picture or a cut-out subject: in Vegas or Premiere Pro, it is cut at
the clip's own edges unless the clip is nested first. The library's thumbnails lay an opaque
picture smaller first, so these effects show there.
**The keyframes of the effects** (`fx_keys`). At the bottom of the Effects panel, as soon as a
setting is animated, the timeline of the Pan/Crop window (§ 4.3) with a lane for each animated
setting of the chain, all effects together, and for each animated window of their masks. A lane
draws its value, from its least to its most, and its keyframes on it; they are selected, moved,
given a curve and deleted together, across lanes. A button sets a keyframe on every lane at the
cursor: the look of this instant, kept. The panel leaves the room to the settings first: two to six
lanes show, the others scroll. Pressing the key button of a setting animates it even with one
keyframe (`Envelope::is_animated`): the next change made elsewhere adds one. The same panel serves
the audio effects, the tracks and the outputs, over the whole project.

**Curves drawn by hand** (`rveg_core::handles`, `Curve::Free`). A cubic Bézier between two keyframes. Along the time, a handle is at a part of the
way from one to the other: a part made longer keeps its shape. Along the values, it is **so much above or below its own keyframe**, in the unit
of the setting, not at a part of the change: raise a keyframe, and its handles come along; two keyframes with the same value can still make a bump. What
is not one number (a Pan/Crop frame, the window of a mask) goes by the part of the way done. Numbers and frames may go past their keyframes, inside what
the setting accepts; **a speed never does**, so a clip told to slow down to 20 % is never slower. The position in the source stays an exact integral
(`velocity::free_integral`). A keyframe put on a line cuts its curve in two (de Casteljau): nothing moves. The ready-made shapes have handles too, at a
third and two thirds: pulling one starts from what is seen.
**The Curves panel** shows them. `curves` is what it knows: a `Line` for each setting of the clip and of the sounds that go with it, read from the
project and written back, with a scale (`Scale`) that says how high a value is, how it is written and what it may be. A speed is as high as on the
clip (`speed_height`), a volume goes by decibels. `curves_ui` draws one of them, and others behind it, each on its own heights: only the time is shared.
The view moves by itself for what no longer fits, never under the hand. The timeline of the keyframes gave its ruler, its zoom and its bar to
`time_view`, which both use. A gesture starts again from the line as it was when it was taken, so going back undoes it; it is one step of the
history. Ctrl+C there keeps the keyframes of a speed, of a volume or of an opacity too (`keys_clip`).
**Colors** are lines too (`color_keys`): each number of the grade and of its correction layers, how strong a layer is, and its windows. A wheel is
two numbers and a level, so it goes by the part of the way done, as a frame does. The names, the ranges and the usual values are said once, for this
panel and for the Color panel. The buses and the master have their volume there.
**A shape goes from one line to another** (`shapes`): as two handles in parts of the time and of the way, the same from 0 to 100 % in one second and from
3 to 2 dB in ten. The user's own are kept in `%APPDATA%\Rustyveg\curves.json`, and offered wherever a curve is chosen: in this panel, on the timeline, and on the
keyframes of the effects and of the Pan/Crop. Where a speed is concerned, only those that never go past their keyframes.
**How fast it goes** can be drawn under the line, as a hill (`Line::pace`): how much what is seen changes in a second, whichever way. It is taken from
one side only at each keyframe, so a corner shows as the step it is. A frame counts by how far it moves and grows on screen, a wheel by the way it goes.

An effect's color setting has an **eyedropper**: while it is on, the preview shows the picture
entering that effect (the green screen, not its key), and a click sets the color. Adding a chroma
key turns its eyedropper on at once: one click on the background and it is gone; so do "Keep one
color" and "Change color" while their color is still the default one (a preset chose its own).
Effects with a center, a position or corners show them as **targets in the preview** while the
Effects panel is open (`fx_library::POINTS`: the centers of blurs, light rays, the light and the lens of an Open Flare,
distortions, a loupe, a little planet, a grid or a sunburst; the position of a 3D transform; the
four corners of a corner pin, joined by its outline; the start and end of a gradient, joined by a
dashed line): drag one (through the clip's Pan/Crop, within its setting's
bounds, a key set at the cursor when it is animated), double-click to bring it back to its
default.

Every effect has a **Mix** (`fx::MIX`, 0 to 100 %, animatable, as in Final Cut Pro): how much of
its result replaces the picture it receives. It is stored with the effect's values under an id
no effect declares, so old projects keep 100 %; the engine skips an effect at 0 %, and the GPU
blends the picture kept before the effect with its result (`fx_mix`).

Every effect can have a **mask** (`PluginRef::mask`): the color grade's windows, in
`rveg_core::window` so both share them. The effect shows only inside them, and the Mix scales it
(`fx::apply_masked`, `fx_mask_mix` on the GPU, which reads the windows packed by `MaskOp::pack`
from the table). The windows live in the picture the effect receives: the source, which follows
Pan/Crop, for a clip's effects; the frame for framed effects, track and output effects. A clip
effect's window can go with an object (the tracking crosses, below), so a blurred
face follows the face. Trimming, splitting and stretching a clip shift, split and stretch the
keyframes and tracks of its masks. In Premiere Pro and DaVinci Resolve, masks belong to the effect
in the same way; Vegas masks the whole clip, in Pan/Crop's Mask tab or with a separate effect.

**Windows** (`rveg_core::window`, `rveg_core::path`). An ellipse, a rectangle, a gradient, or a
**path**: points joined by straight lines or Bézier curves, each point smooth or a corner, flattened
into short segments whose signed distance gives the edge. Nine ready shapes are such paths (triangle,
diamond, hexagon, star, heart, arrow, speech bubble, slanted band, blob), so each of their points can
be moved. The path has keyframes of its own (`Envelope<Path>`), set with those of the placement, so
the interface shows a single row. Between two keys, points go from one place to the other; a path
keeps the same points at each key: adding or removing one does it at every key, on the curve, so
nothing jumps. Softness is centered on the edge; **expand** pushes the edge out or in by a distance.
Windows are **combined** in the order of the list: each one adds to those above it (the strongest
wins), is taken from them, or keeps what they have in common (`Join`).

**The Mask effect** (`rveg_video::cutout`) keeps what is inside its windows and makes the rest
transparent: the tracks beneath show, and a stroke or a shadow further down the chain follows the
cut-out. It is also a clip command: right-click a clip or the preview > **Mask**, then a ready shape,
the pen or freehand; the settings of what is outside (how much of it stays) and a black and white
view to check the edge. Drawn over a picture zoomed by Pan/Crop, a ready shape is placed where the
frame shows it (`window_overlay::Seen`).

**Rotoscoping** is this effect with its shape animated: the key button of the shape, then, at other
instants, its points put back on the subject. Each change sets a keyframe, and the points go from one
to the next.

**Smart edge** (`cutout::settle`) is what a rough outline lacks. Up to a distance the user sets, the
colors on both sides of the edge are averaged apart; each pixel then goes to the side its color is
closest to, in proportion between the two, so hair and motion blur stay half transparent. Six passes,
each starting from the edge the last one found, the first at the full distance, the last at a tenth
of it, settle on the outline; where both sides look alike, the edge as drawn decides. There is no
model to download and nothing to analyze: every frame is computed on its own (two blurs of reduced
pictures per pass, on the GPU too: the `cut_*` kernels), so it follows a tracked or animated window
by itself; it adds 1.5 to 2 ms to a Full HD frame (RTX 5070). Its limit is a subject of the same colors as its background.

**Drawing in the preview** (`masks`, `window_overlay`). The **pen** puts a corner at each click and a
curve at each drag, closes on the first point or with Enter, takes the last point back with
Backspace. **Freehand** follows the pointer; the line is then reduced to a few smooth points
(Schneider's curve fitting), so it is adjusted like any other. Afterwards: drag a point, a segment
handle or the shape; double-click the edge to add a point, a point to make it round or sharp; a
marquee or Shift chooses several, Delete removes them; Alt pulls the two handles of a point apart.
The same tools serve the masks of every effect and the windows of the color layers.

**Stabilization** (`rveg_video::stabilize`, `rveg_engine::analyze_camera`) belongs to the clip,
in its Properties, as Premiere Pro's Warp Stabilizer does, and not to an effect as in Vegas. One
analysis in the background (Esc stops it, the clip stays unchanged) follows the camera over the
clip's source frames (`rveg_video::tracking::CameraTracker`: corners followed from one frame to the
next by pyramidal Lucas-Kanade, both ways, and the shift, rotation and zoom most of them agree on; a
frame it loses counts as still). The path is stored once per source frame, so
trims and splits keep it. **Smooth motion** keeps the intended moves: each frame's steady
position is a Gaussian-weighted local linear fit of the path (±3σ, σ = the smoothing, 0.1 to
5 s), which neither lags behind a pan nor jerks at the clip's ends as a plain average does.
**Tripod** holds the mean position. Rotation and zoom can be left uncorrected. **Hide the
edges** zooms in just enough that no frame shows its edges, the largest zoom any frame needs
(found by bisection), up to 160 %; beyond, the clip is called too shaky and the edges show now
and then. The correction is one inverse similarity applied right after the source is decoded
(`Node::Stabilize`, a `stabilize` kernel on the GPU), so the grade, the effects, their masks and
Pan/Crop all see the steadied picture.

**Tracking crosses** (`rveg_video::pinpoint`, `rveg_engine::cross`, `attached`, `attaching`; `crosses`
in the editor). A small cross put on a detail of the picture is followed by itself over the whole
clip, and anything can be attached to it: a title, a picture, a video, the window of a mask or of a
grade, the frame of a Pan/Crop, the point of an effect (flare, loupe, rays, centered blurs). "Follow an
object…", a click on the object, and it is done, in one step of the history. It is the only tracking of
the editor. The windows and the frames tracked by the one before it (a `track` in the project file)
still show as they did, and can be cleared.
- **The cross belongs to the media**, its path to the numbers of the pictures of the file. Cutting a
  clip, changing its speed or copying it breaks nothing; several things share a cross, and correcting
  it corrects them all. A clip made longer has its crosses followed further by itself. In the project
  file, a path is a text of differences between pictures, about 10 characters each.
- **It does not drift.** The detail is found near where it should be by its likeness with what it was
  a moment ago, then set to a fraction of a pixel, with its size and rotation, on what it was *where
  the cross was put*; that reference is replaced only when the detail has changed too much for it.
  Hidden, it is not made up: it is looked for wider and wider, and the path goes straight from where
  it left to where it came back. A detail that leaves the picture goes on its way out of it.
- **It looks at what it should** (`Look`, kept with the cross). On a detail, that is the detail. In the
  middle of something plain (the lens of a scope, a lamp, a ball), nothing there can be told from what
  is beside it: the outline around it is found, and followed instead, its middle measured in every
  picture. On the scope of a rifle that crosses the picture in slow motion, the cross stays within 0.2
  of the radius of the lens in nine pictures out of ten, over 730 pictures.
- **It does not tremble** (`Steady`). Each place is that of the curve that goes the nearest to what is
  seen around it (a weighted local fit over ±0.08 s, ±0.2 s for sizes, rotations and whole faces), which is neither
  late nor cut short where the object turns back; it never leaves what was measured by more than a
  small share of the picture.
- **On a face**, the detector of the vertical version (below) helps: when a head turns, what is under
  the cross changes all at once. If the detail is lost for three pictures, or is found off the face, the
  cross goes on from its place on the face. The size and the tilt are those of the face, from its eyes
  and its mouth, not those of a detail that is turning away.
- **Corrected by hand**: the cross is dragged where it drifted, and only the stretch up to the places
  where it was put before is followed again; the new path joins the old one where they are closest.
- **A window follows what it surrounds**, in one click: the cross is put in its middle, and looks at as
  much of the picture as the window covers (70 % of it: the edges are mostly what is behind). Around a
  face, it goes with the whole face; put around the whole head, with the head, whose middle is told
  from the side the eyes and the mouth are on. A face the detector is not sure of (under 0.8), or that
  leaves the detail all at once, is not believed.
- **What is attached** keeps its own place and its own keyframes, and is carried by the motion of the
  cross since then: nothing jumps. It chooses what it follows (position, size, rotation), how smoothly, and
  whether it hides with the object. A **second cross** gives the size and the rotation of the line
  between the two, much steadier than those of a detail. Detached, it stays where it is; or the motion
  becomes ordinary keyframes, as few as keep it within a pixel and a half in Full HD.
- **A whole object** (`rveg_video::objects`, `rveg_engine::object`; `followed` in the editor). When the AI engine is there, what is
  clicked is an object rather than a detail, unless *Precise detail* is chosen over the preview. It is cut out (§ 5.13) without a mask,
  and a cross tied to it (`Cross::cutout`) gets its path from its outlines. An outline says where the object is, whatever
  happened before, but it trembles, and shrinks when something passes in front. The details inside it say to a fraction of a
  pixel how it moves from a picture to the next, but little errors add up, and nothing is left of them once it was hidden. So the
  path is the one that agrees the most with both, over all the pictures at once (`objects::way`): where the details are sure, it
  goes as they do; where there are none, it bends as little as it can, and behind something it goes on its way from where it
  went in to where it came out. An outline cut by what is in front, or by the edge of the picture, counts for little. On ten films drawn
  for it, twice each, in Full HD, half the paths stay within 3 px of the object (root mean square) while it is in sight, and within 11 to
  31 px while it is hidden. An object that turns around is the hardest: 25 px, where a cross on a detail loses it.
  Dragged, such a cross goes elsewhere on its object in all the pictures at once: there is nothing to follow again. Each time the
  engine brings more outlines, or others, only the pictures that are new are looked at (1,800 pictures: 3.4 s on four threads, then 3 ms).
  The object stays known as long as a mask or a cross goes with it.
- **A flat surface** (`rveg_video::plane`, `laid`; `rveg_engine::surface`; `surfaces` in the editor). "Lay on a surface" puts a clip on a screen,
  a sign, a door or the side of a car, in perspective. The surface is a cross like the others, with four corners: what is not
  flat (a flare, the frame of Pan/Crop) can go with its middle too.
  - *Found*: the outline the AI engine gives under the mouse is brought to four corners, past round ones and a thumb over an
    edge (`corners_of`), which then settle on the edges of the picture. In a television, the screen inside its frame comes first, the frame
    next. Four clicks or a dragged frame do without the engine.
  - *Followed* (`PlaneTracker`): everything on the surface is compared at once, by small squares, with what it was in the picture where
    the corners were put, so errors do not add up. Each square has its own light (a reflection that passes changes nothing), and those
    that are hidden are left out. What is behind the surface moves otherwise: its edges only tell how it moves across themselves, and the strip
    right inside them is looked at apart. When a film plays on the screen, it is the edges that are believed. When the AI engine is
    there, it watches the surface meanwhile (`surface_watch`): picture after picture, it tells the tracker what is seen of it and what
    is in front, and learns from the tracker where the surface is. A hand or someone is then never taken for the surface.
  - *What is not seen*: a rectangle whose sides and lens are known is where it has to be, even half out of the picture (`Solid`, Zhang's
    whiteboard method, learned from all the pictures where its four corners were seen). Its proportions come from there as well.
  - *Corrected*: what is followed (`Surface::region`) and the corners of what is laid on it (`Surface::corners`) are kept apart. A
    corner dragged in one picture is right in all of them, and nothing is followed again. Or it is put right at one moment
    (`Surface::moments`): all of it there, and less and less over half a second on each side (or as long as is said), with an ease.
  - *What passes in front* (`rveg_ai::bare`, `cutout_work::Flat`, off until it is ticked): what is seen of the surface is a cut-out (§ 5.13) that
    nobody clicked. Its corners are known, so it is looked for from several places at once. Then, in each picture, a plain model
    of the colors of the surface (one color, lighter on a side; or what it was before, in another light) tells what was taken for it and
    goes past its edges, and which pieces are missing when a post cuts it in two. A shadow is still the surface. Clicks put it
    right as they do for any object. If the corners go elsewhere, it is looked for again.
  - *In the picture* (`rveg_video::film`, `Node::Lay`): the outline is known to a few pixels only, so near it each pixel is taken for a
    mix of the surface and of what is in front, whose two colors are read around there. What the surface left in the pixel goes away, as with a
    good chroma key: no fringe of a white sign around a dark sleeve. The same is done on the pixels just past the edges of the
    surface, for the green line around the screen of a phone. *Light* multiplies what is laid by the picture over what the surface is where it is lit,
    with its grain; *Reflections* adds what is above its darkest color. The round corners are measured in the picture when the surface is clicked.
  - *Masks* (`Attach::corners`, `Window::warp`): a window can be drawn on a surface. It keeps its own shape as it was there, and a
    homography takes it to where the surface is now. The mask asks the other way (`Window::back`), for each pixel: its place on
    the window, and by how much the window is larger there, so its softness leans with it. In the preview, its handles go through the same map.
    Turned into keyframes, it becomes a shape with points, whose curves pass where they passed.
  - *Drawn* in a pass of its own (`Node::Lay`), from the clip after its Pan/Crop and its effects: each pixel averages what it covers of it, more on the far side than on
    the near one, and the edges are as soft as a pixel. With motion blur, its places while the shutter is open are averaged. Both
    engines give the same picture.
  - On three films drawn for it, in 720p, the corners in sight are 0.2 to 0.3 px from the truth (median over 150 pictures), and the worst corner out of the picture
    6.5 px. A picture takes about 10 ms.
- **The place that was filmed** (`rveg_video::trails`, `camera`, `ground`; `rveg_engine::filming`; `in_scene` in the editor). "Place in
  the scene" puts a clip on the ground, on a wall or in the air, where the camera was, and it stays there while the camera goes by.
  - *The details* (`trails`): hundreds of them are followed at once, each for as long as it is seen, and set each time on what it was
    where it was first seen, so none slips a little more at each picture.
  - *The camera* (`camera`): two pictures where what is near has gone faster than what is far give a first guess of the lens and of the
    way between them; the others are added one by one. Everything is then put right together (a bundle adjustment: cameras, places of the
    details and lens; those that go their own way, a car or a passer-by, count for little). The lens may bend straight lines, and zoom on the
    way. What is drawn on the glass (the signs and the hands of a game) is recognized and left out. A camera that only turns, or does not move, is told
    apart (`Kind`): it says nothing of how far things are. What is needed of a shot, between two cuts, is worked out by the processor in about the time it
    lasts, further when a clip is made longer, and is kept with its media (`Filming`), as texts of differences. It comes as a result of
    background work, with no step of the history.
  - *The place* (`ground`): upright and at a plausible size, from what places have in common (a flat ground under the camera, walls that
    stand on it, a camera seldom held askew, held about as high as the eyes). `under` tells in 0.03 ms what is under the mouse: the ground, a
    wall, a slope, or the air. What hardly moves against what is beside it while the camera goes is the sky: what is put there is
    as far as what is beside it.
  - *What is put there* (`filming::Place`) is a rectangle of the scene held by a cross. Seen by the camera, it is a surface like the ones
    above, whose corners are known in each picture rather than followed (`filming::link`, worked out again when a project is read or
    changes): clips, masks and points of effects go with it with no code of their own. A wide lens bends it as it bends the rest
    (`space::Bent`), in the picture and under the handles. Title generators draw it larger when it is seen from near (`render_video::grown`), so it stays sharp.
  - *Handles* in the preview: along what it is on, up, around, and its size; each keeps what is under the mouse under it. "Further" keeps how large it looks in the
    picture of the cursor.
  - On eight films drawn for it, in 720p (a walk, a drone, a car window, a wide lens, a zoom, a busy street, a camera on its tripod that turns or not), something
    put in the scene is 0.02 to 0.16 px from the truth (median), and within 0.1 to 1.4 px in 99 % of the cases. The quick turns of a first-person game are the
    hardest: tens of pixels in the worst moments. What passes in front does not hide it yet.
- `attached::Scene` tells where a cross is in the frame of reference of what is attached: through the
  speed, the stabilization and the Pan/Crop of the clip that shows it, and what that clip is itself
  attached to. The preview, both engines and the export ask it, so the handles are where the picture is.
  An attached point may leave the frame: the light of a flare goes out with the lamp.

**Compositing** (`rveg_video::blend`). The **26 blend modes** of Photoshop and After Effects, in
the order and with the formulas of the W3C's *Compositing and Blending* (normal; darken,
multiply, color and linear burn, darker color; lighten, screen, color dodge, add, lighter color;
overlay, soft, hard, vivid, linear and pin light, hard mix; difference, exclusion, subtract,
divide; hue, saturation, color, luminosity), where Vegas had four for a whole track. A **clip**
has its own mode and its own animatable **opacity** (Properties → Compositing), before its
track's: a light leak in Screen or a texture in Multiply goes on the clip itself, on the track
of the shot, with no extra track. The menu groups the modes as every editor does, a tooltip
says what each group does, and **hovering a mode shows it in the preview** (a copy of the
project with that mode, under its own key), as Photoshop does and no video editor: trying the
modes one by one ends. The stack now starts **transparent** and each layer sees the picture of
those beneath it (`run_in(node, below)` on the CPU, `Exec::below` on the GPU): a mode over
nothing leaves the clip as it is instead of mixing it with black, and the stack is laid over
black at the end. A clip in a mode is mixed with the tracks below inside its transition
(`Node::Blend`, `blend_layer`), then laid normally. **Track mattes** (`VideoTrack::matte`):
a track shows only where another track's picture says, its alpha or its brightness, inverted
or not (`Node::Matte`); the matte track is hidden as long as it is someone's matte, muting it
shows the track whole, and both headers carry a badge. This is Premiere Pro's Track Matte Key
and Vegas's parent / child compositing, set in the track's Properties instead of with a parent
button and an effect on the child; a matte of a matte is refused. The **light wrap** (category
Compositing) is the first effect that reads the picture beneath its clip
(`VideoFx::backdrop` / `apply_over`): the colors of the background, blurred with the clip's
alpha, light the subject's edges and fade inward, light only (Screen) or light and shadow; on the
GPU, `FxKernel::Backdrop`. Its library thumbnail lays the card over a synthetic bright scene, since
the sample picture has nothing beneath it. Preset "Green screen composite": a clean key, then a
light wrap. The **frosted glass** reads it too: within the clip's shape, what lies beneath,
blurred, toward the clip's own color (tint) and toward white (haze) — glass cards and lower thirds
over the footage, as in Final Cut Pro's and CapCut's; style "Frosted glass panel" (a rounded crop,
the glass, a thin light edge, a soft shadow).

**Adjustment clips** (Insert → Adjustment clip; also a media generator). A clip with no picture of
its own: its source is **what lies beneath its track** (`Node::Backdrop`, the stack's `below`
copied on the GPU), so its color grade, effects, Pan/Crop (a zoom or a turn of the whole picture),
masks, fades, opacity and blend mode apply to every track below it, over its length only — one
look over many shots, a flash or a shake over a cut, without touching the clips. Premiere Pro's
adjustment layer and DaVinci Resolve's adjustment clip; Vegas has only track and output effects,
which last the whole project. It goes over the region (5 s from the cursor without one) on an
adjustments track just above the selected one, created if needed; on the timeline it is violet and
hatched; the Pan/Crop window and the library's thumbnails show it on the picture beneath
(`render_beneath`).

**Particles and light** (`rveg_video::particles`). What CapCut and the overlay packs sold for
Premiere Pro offer as filmed clips, computed: **particles** (snow, rain, sparkles, confetti, dust,
bokeh, fireflies; density, size, speed, wind, color and its variety, depth, opacity, seed) and
**light leaks** (warm, golden, rose, cool, rainbow, film burn; from a side or all around), any
length and resolution, the same at every render. Both are framed and cover the whole frame
(`VideoFx::overlay`): a slow Pan/Crop zoom does not grow the snowflakes, and on an adjustment
clip they fall over every track beneath. The processor works out where each particle is at the
clip's local time on a field a little larger than the frame, which they wrap around (so they never
run out), far ones first (smaller, slower, fainter with depth); then the graphics card
(`fx_particles`, one table of 13 values per particle, each pixel reading those that reach it) and
the processor (each particle drawn over its square only) lay the same list in the same order:
matter (snow, rain, confetti) over the picture, light (sparkles, dust, bokeh, fireflies)
screened onto it. A light leak is four colored lights drifting along its side and a wash from it,
screened; the film burn adds a moving noise. Presets: gentle snow, blizzard, heavy rain, glitter,
confetti shower, floating dust, dreamy bokeh, firefly night, golden and rainbow leaks, film burn;
styles "Winter wonderland", "Party", "Golden hour".

**Creative color** (`rveg_video::creative`, category Color), beside the grade of the Color tab,
what Premiere Pro, DaVinci Resolve and CapCut offer as effects: **gradient map** (the luminance
mapped onto a gradient: custom shadows, midtones and highlights, or thermal, night vision,
infrared, sunset, ocean, neon, gold; reversible), **keep one color** (everything else turns gray,
or only that color; tolerance and softness in degrees of hue, grays of no hue), **change color**
(a hue turned into another, its shading kept: the hue brought to the new one, a third of its
distance to the color picked kept so the shades stay varied, saturation scaled, value unchanged),
**channel mixer** (each channel from the three), **levels** (input and output black and white,
gamma; all channels or one), **photo filter** (the photographic warming 85 and 81, cooling 80
and 82, sepia, red, green, blue or a custom color, at a density; luminosity preserved or not)
and **hue and saturation** (hue turned around the grays, saturation, lightness towards white or
black). The channel mixer, the photo filter and hue and saturation are matrices (`fx_affine`); the
others have their own kernel. Presets: psychedelic, muted colors, faded and crushed blacks, bright
and airy, swap red and blue, false color infrared, warming and cooling filters, thermal camera,
night vision, infrared, pink and blue duotone, gold tone, keep the reds or the greens, autumn
foliage; styles "Red accent", "Heat vision", "Night vision goggles", "Faded summer".

**Enhance** (`rveg_video::enhance`, category Enhance): what DaVinci Resolve, Lightroom and CapCut
offer to fix a shot rather than to style it. **Noise reduction** (light noise and color noise
apart, radius, detail kept), **skin smoothing** (skin tones only or everything, texture kept,
lightened a little), **clarity** (local contrast, or softened below 0) and **dehaze** (the haze
taken away, or a fog laid below 0; haze color with its eyedropper). All four rest on one
edge-preserving smoothing, the **guided filter** (He, Sun and Tang), each channel guided by
itself: over a Gaussian of a few pixels, what varies more than a threshold (edges, features) is
kept and what varies less (noise, pores, haze) is smoothed, for four blurs whatever the radius;
for a large radius they run at a reduced size (the fast guided filter: its coefficients vary
slowly, so they are computed small and enlarged, the result made at full size from them). A
pass makes the plane to smooth from the picture (its color; a luminance and two color
differences, so that the noise of color is smoothed harder; or its dark channel, for the haze),
the filter smooths it, and a pass joins it with the picture (`FxKernel::Guided`, `guided_*`
passes). The thumbnails of the effects that clean add grain to the sample first and work at its
scale (`VideoFx::cleans`, `VideoFx::thumbnail_scale`; oil paint too, pixel art at half that
scale), so that what they take away or the strokes show. Presets: light and strong noise
reduction, soft skin, beauty glow, airbrush, strong clarity, soften, remove haze, light and thick
fog; styles "Portrait retouch", "Landscape pop", "Low-light cleanup", "Misty morning".

**Artistic** (`rveg_video::artistic`, category Artistic; threshold and solarize in Stylize): the
picture painted, printed or shown on an old screen, as the stylize and comic effects of Premiere
Pro, DaVinci Resolve and CapCut. **Oil paint** is a generalized Kuwahara filter with polynomial
weights (Kyprianidis, Kang and Döllner): around each pixel, eight overlapping sectors of a disc,
their means mixed with the most uniform ones weighted most, so that flat strokes form along the
edges; at most 17 × 17 samples whatever the brush (spaced beyond 8 pixels), and a woven canvas
under the paint. **Watercolor** paints softly with the same filter, then lets the colors run (the
picture read through a slow noise), pools the pigment along the edges, settles it in the grain of
the paper and unevenly over large areas, and lightens the whole (wash). **Halftone** prints the
softened picture in dots, lines or diamonds whose area is the darkness: in black ink, in the four
process inks on their own screen angles (cyan −30°, magenta +30°, yellow −45° from black), or in
dots of the picture's colors; ink and paper colors. **Retro screen**: the picture on a tube, bent
by the glass, drawn in scanlines that widen where it is bright, through an aperture grille, a
shadow mask or a slot mask, with a glow, a slow bar rolling down and a flicker that changes
every frame. **Pixel art**: blocks (the pixelate effect's), then the picture's colors in so many
levels or a palette (black and white, 4 grays, a green handheld, cyan and magenta, 16 retro
colors, 8 sunset colors), with an ordered (Bayer 8 × 8) or noise dithering laid per block.
**Threshold** (two colors, a soft step) and **solarize** (each channel rising to the threshold,
then inverted above it). So that both engines agree, nothing jumps where they might round
differently: the nearest palette color is blended with the next when both are almost as near; a
pixel of a halftone takes the most covering dot of the 3 × 3 cells around it (the lines, their
width along the row), so that it does not matter which cell the pixel is said to be in; and the
phosphor mask starts off the pixel grid, so that no pixel center lies on the border of two
stripes. Presets: oil painting, impasto, watercolor wash, newspaper, comic dots,
magazine print, old TV, arcade monitor, 8-bit, handheld game, 1-bit dither, stencil, photocopy,
solarized; styles "Retro arcade", "Comic print", "Old master", "Security monitor".

**Transform** (`rveg_video::transform`, category Transform): the picture turned, pinned,
duplicated, rolled or magnified, as Premiere Pro's Basic 3D, Corner Pin, Replicate and flips,
After Effects' Motion Tile and Polar Coordinates, DaVinci Resolve's Video Collage and CapCut's
split screens and magnifier. The **3D transform** and the **corner pin** are one projective map
from the result to the picture (`Homography`, `fx_homography`): the card is scaled, tilted
(the top goes away), swivelled (the right side goes away), turned in its plane, moved and seen
in perspective (the field of view grows with the setting, 0 % without), its back shown mirrored
or hidden, with a built-in animation that needs no keyframe (swing, spin or float, amount and
speed); the corner pin maps the picture onto the quadrilateral of its four corners (Heckbert's
square to quad). The edges are smoothed over one pixel of the result, their distance measured
with the map's derivatives, so they stay clean whatever the angle. The **video wall** lays the
picture on columns × rows screens (filled or whole, a gap of any color, transparent included,
rounded corners, every other column or row mirrored); with a **delay between screens**, each one
shows the clip that much later than the one before: an effect of time
(`Temporal::Screens`), the engine plans the clip at each screen's instant (its first frame
before its start) and paints the wall screen by screen (`Wall::paint`, `Node::Wall`, `fx_wall`
over the wall so far on the GPU). **Tile** repeats the picture at a size, offset and scrolling
by itself, every other tile mirrored if asked (seamless); **little planet** rolls the picture
around a center, its bottom in the middle (or its top, a tunnel), mirrored once around so that it
has no seam, turned and spinning, four points averaged per pixel; the **magnifier** shows a part
of the picture enlarged in a circle or a rounded square, with a border and a soft shadow;
**flip** mirrors it horizontally and vertically. What is shrunk (a small card, a 4 × 4 wall, small
tiles) is blurred in proportion first, so that it does not shimmer; the borders between tiles and
screens are placed off the pixel grid, as the halftone's screens. Presets: floating in 3D,
swinging, spinning card, angled left and right, lying flat, keystone, split screen (side by side
or stacked), three columns, grids 2 × 2 and 3 × 3, video wall 4 × 4, mirror grid, delayed grid,
rounded grid, replicate, seamless wallpaper, scrolling tiles, offset by half, spinning planet,
tunnel, zoom on a detail, upside down; styles "Photo card", "TV wall", "Comic strip" (three
panels, each a moment later), "Dream planet".

**Generate** (`rveg_video::generate`, category Generate): pictures drawn from nothing, as After
Effects' Gradient Ramp, 4-Color Gradient, Fractal Noise, Grid, Cell Pattern and Fill, DaVinci
Resolve's generators and CapCut's backgrounds. Each one **draws** (`draw`, shared by all):
in place of the picture, over it, under it (a background behind a key or a title), **inside** it
(only where the picture is, so a title is filled with a gradient), or with a blend mode (add
light, screen, multiply, overlay, soft light: the clips' blend modes, `layer_pixel`). The
**gradient** (linear, radial, angular, diamond or four corners; two to four colors; none,
repeated or mirrored) mixes its colors in **OKLab**, the perceptual space, so red to blue goes
through purple and not through grey, then adds a dither of ±½ step (two hashes of the pixel) so
that a slow ramp shows no bands in 8 bits; the seam of a repeated or angular gradient is smoothed
over one pixel. **Fractal noise** is gradient noise (Perlin's 16 directions on a lattice
hashed with the seed, quintic fade), up to 10 octaves each turned and twice as fine, soft,
turbulent, ridged or marbled, with contrast, brightness, an evolution in time (the third
coordinate) and a scrolling; its two colors are mixed in OKLab. **Turbulent displace**
(category Distort) moves each pixel by two such noises. The **grid** draws lines, dots, a
checkerboard or graph paper (a major line every five), turned, scrolling, its lines covered
exactly over their thickness (no aliasing, on the GPU too); **cells** are a Voronoi pattern
(bubbles, crystals, outlines or mosaic, their points moving on circles) and the **sunburst** rays
from a center, twisted into a spiral if asked, spinning, with a glow; **fill** paints a color.
Generators set `VideoFx::generates`: dropped on an **empty spot of a video track**, one makes a
**clip of its own** (`fx_library::generated_clip`): a transparent generated media as long as the
gap (at most a still's length), its effects on it, in one undo step; what would be drawn inside
the picture is drawn in its place. Presets: sunset sky, ocean depths, pastel corners, color
wheel, graduated sky filter, soft spotlight, gold fill, clouds, drifting smoke, marble, water
caustics, underwater wobble, liquid, graph paper, blueprint, polka dots, moving checkerboard,
bubbles, ice crystals, comic burst, retro rays, hypnotic spiral, silhouette; styles "Synthwave
floor" (a grid tilted in 3D, glowing, over a gradient), "Stained glass", "Gold title", "Haunted
fog".

**Animate** (`rveg_video::animate`, category Animate): entrance, exit and looping animations
without a keyframe, as CapCut's In / Out / Combo, Premiere Pro's and Resolve's presets. A clip has
**at most one of each**: the library replaces the one of the same kind instead of stacking a
second. An **entrance** (fade, slide, zoom, spin, swing like a door, flip, stretch, wipe, blur)
comes from a side over its duration with a curve (smooth, ease in and out, linear, overshoot,
bounce, elastic), its strength (negative: the other way) and a fade if asked; an **exit** is the
same played backward over the end of its clip, which needs the clip's length: the context of an
effect carries it (`FxContext::length`: the event's on a clip, the project's on the output, none
on a track). A **loop** (pulse, heartbeat, rock, float, shake, pendulum, spin, jelly, sway in 3D,
orbit) repeats every cycle and starts in place. Each instant is a **pose** (position, scale on
both axes, roll, tilt and swivel in perspective around a pivot, opacity) turned into a
**homography** (`Pose::forward`, the 3D transform's camera), the wipe into a soft half-plane, the
blur into a Gaussian before the move. **Real motion blur**: the shutter (motion blur %, of one
frame) is sampled up to 16 times, as many as the pixels travelled need (one sample at rest, so a
clip in place costs nothing and stays exact), and the samples **close at the frame's instant**,
so the first frame of an entrance shows no ghost ahead of it. One GPU kernel (`fx_animate`) draws
it, the homographies and their opacities in its parameters. Dropped on a **track**, an animation
goes on **each of its clips** (the status says how many). The **timeline** shows them on the
clip: a teal band over the length of the entrance or exit, its arrow and a handle whose drag
changes the duration (snapped to the frame, one undo step), a wave under a loop. Hovering an
animation in the library **plays it over and over** in the preview on its clip (the entrance and
0.6 s more, or the end of the clip, or a cycle, then a pause), the cursor left where it was. The
thumbnails show the card halfway through its move (whatever its curve), a faint trail behind it
and the dashed outline of its place; a loop shows its card and faint copies along its cycle.
Presets: fade in, rise, slide in from the left or right, drop in (bouncing), grow, pop in,
shrink into place, spin in, swing in, flip in, unroll, wipe in, focus in, elastic entrance; fade
out, sink, slide out to the left or right, fly away, shrink away, burst out, spin out, flip out,
wipe out, blur out; pulse, heartbeat, rock, float, jitter, pendulum, endless spin, jelly, sway in
3D, orbit, breathe; styles "Carousel" (in from the right, out to the left), "Card flip", "Gentle
slideshow" (a slow breath between two fades) and "Bouncy title" (drops in, wobbles, pops out).

**Repair** (`rveg_video::repair`, category Repair): what DaVinci Resolve's Revival effects do
and Vegas does not. The **deflicker** measures each frame on a grid of 64 × 36 cells (the GPU's
`downscale`) and brings the brightness of each of 16 × 9 regions, or of the whole picture, toward
its **median** over the frames around (1 to 12 each side), at most ×2 or ½: a passer-by in one
of them does not move a median, and a gain on display values evens out an exposure (for a power
curve, the ratio of two displayed values is the ratio of the light to that power); the gains are
interpolated between the regions. **Dust and dead pixels**: what is brighter or darker than in
both the frame before and the frame after while they agree (dust on a film scan, a drop for one
frame) is replaced by their average, grown by a pixel so a speck's soft edge goes too; a pixel
brighter or darker than its eight neighbors (a hot or dead pixel of the sensor) by theirs; "Show
what it removes" paints it red. **Temporal noise reduction** averages each pixel with the same
point in up to three frames each side, **along the optical flow** (`flow.rs`, estimated between
now and each frame, looked up halfway as the smooth cut does) so the camera may move, and only
where they agree (their 3 × 3 averages within a tolerance; what the flow leaves unexplained
counts less): nothing that moves leaves a ghost, a still background gets √(2n + 1) times less
noise. These three are effects of time (`Temporal::Repair`): the engine plans the clip at the
frames around, within the clip (`Node::Repair`); the GPU stacks the cells or the frames it needs
(buffer copies) and accumulates the frames around one at a time (`tnr_acc`: the sums and the
weights in one buffer twice the frame's height), so a frame of memory per neighbor is never
needed at once. The **patch** covers what is inside **its mask** (an effect may read its own mask:
`VideoFx::apply_in`, `kernel_in`), so the mask is drawn, animated and **tracked** like any
other: with another part of the picture (its source, dragged in the preview with the mask's
outline drawn there, follows the mask), whose colors are matched to the surroundings as a
healing brush does (the difference between the picture and the source just outside the mask,
found in 24 directions by doubling then halving the step, interpolated inside with weights 1/r),
or with the surroundings alone (a spot, a dead pixel cluster). Added from the library, the patch
comes with an ellipse to place. The thumbnails damage the sample as what each repairs would (a
flash in a time-lapse, dust in one frame, grain, a striped logo) and show the damage on the left,
the repair on the right. Presets: time-lapse flicker, flickering lights, old film flicker, film
dust, dead pixels, find the dust, gentle cleanup across frames, low light across frames, strong
temporal noise reduction, remove a logo, remove a spot, erase an object; styles "Film
restoration", "Night video rescue", "Time-lapse finish".

**Titles** (`rveg_video::font`, `rveg_video::title`, category Titles). Until now the only text was
the 5 × 7 pixel font of the old generator (now named "Pixel text"); the title is a real titler,
with no library. `font.rs` reads the fonts installed on the computer (Windows, and the user's own
fonts folder; Linux and macOS folders too): TrueType and OpenType outlines (`glyf` with composite
glyphs, `CFF` with its Type 2 charstrings, CID-keyed fonts included), collections (`.ttc`),
character maps 0, 4, 6 and 12, advances, kerning from `GPOS` (pair adjustments, formats 1 and 2)
or the old `kern` table, family, style, weight and italic from `name` and `OS/2`. The scan reads
only the headers (392 files here) once, on a thread started with the editor; faces are loaded when
used and kept. A character the font lacks comes from another (Segoe UI, Arial, Symbol, then the
Japanese, Korean or Chinese fonts in the order of the interface language, then emoji). The layout
puts the lines (typed with Enter) one under the other, with kerning, letter spacing and line
spacing, aligned left, center or right. The outlines are flattened to segments, rasterized
exactly (signed area accumulation, as font-rs does: coverage, so the edges are as smooth as the
font's) and the **distance** to the outline is measured within reach of each pixel: the fill is
the coverage, the outline a ring at that distance (it shows the inside when the fill is
transparent: hollow letters), the glow falls off with it, the shadow is that same field offset
and softened, the background a rounded box around the text's block; all of it turned with the
title. The field is computed once per text, style, place and angle (a cache of 16 fields and
256 MB at most), so an unchanging title costs one look-up per pixel per frame, on the CPU and on the GPU (`fx_title`,
the field in its table) alike; every setting is animatable, the text and the font are not. Its
parameters: text, **font** (`ParamKind::Font`: a menu of the installed families with a search
field, each written in its own font, the number of styles in a tooltip; a missing font is shown
"(not installed)" and replaced by the default), weight (Thin to Black, the nearest the family
has), italic, size, alignment, position, rotation, letter and line spacing, color, outline,
glow, shadow (distance, angle, softness, color), background (color, margin, roundness), and the
way of drawing of the generators (over the picture by default, under it: a title behind a keyed
subject, inside, blend modes). **In the preview**, each title has a dashed box: dragged, it moves
the title; double-clicked, a field opens under it to type its text (Esc or a click elsewhere
closes it). **Insert → Title** puts a title at the cursor on a clip of its own (a transparent
picture shared by every title, one still long or the region), on a track of titles above the
selected one, its effect shown ready to type; being a clip, it takes the animations, masks,
transitions and blend modes of any other. A title dropped from the library on an empty spot of
a track also becomes a clip of its own there. Presets carry their text (`PresetValue::Text`, translated when applied):
clean, bold, outlined, hollow letters, neon, caption on a box, subtitle, lower third (two lines
on a blue box), cinematic, meme (Impact), typewriter (Courier New), handwritten (Segoe Script),
retro shadow, sticker, elegant serif (Georgia), title behind the subject; styles "Gold letters"
(a gradient inside), "Title that slides in", "Pop-up caption", "Neon sign" (flickering) and
"Bouncy sticker". Their thumbnails show the title alone over the sample, animated if it moves.

**Animated titles** (the "Animation" section of a title, folded until used: the inspector folds
the sections an effect declares, `fx::sections`). The text moves **letter by letter, word by
word or line by line**, as CapCut's and Premiere Pro's text animations and After Effects'
animators: each unit has a **pose** (`title::Pose`: offset, angle, scale, opacity, highlight,
around its own center), which `title::animate` computes from the time and the clip's length
(`FxContext::length`), and the segments of its glyphs are placed by it before the rasterizing.
The field has four channels per pixel (coverage, distance, opacity, highlight: the opacity and
the highlight of the letters covering it, else of the nearest), so a letter half faded or lit
keeps its outline, glow and shadow with it, on the CPU and on the GPU alike; the field's key
carries the poses, so a moving title is computed again each frame and a still one is not.
**Comes in** and **goes out** (each with its duration): typewriter (the letters appear one at a
time, a **typing cursor** after the last one, steady while typing and blinking after; going out,
it takes them back), fade, rise, drop, pop (overshooting), slam (from large), spin, spread
(from apart) and scramble (random characters that settle on the text, as a decoding). The
**order**: forward, backward, from the center, from the edges or random; the **overlap**: 100 %
all together, 0 % one after the other. **Letters keep moving**: wave, bounce, jitter, flicker
(with amount and speed). **Highlight**, karaoke style: the current word, the words or the
letters so far, in a color, sweeping the text over the clip (between its coming in and going
out). **Roll**: credits rise from below the frame to above it, a crawl crosses it to the left,
over the clip's length. Presets: letters fade in, rising words, pop-up letters, slam (Impact),
spinning letters, falling letters, letters come together, decode (Consolas, green), terminal
(a prompt typed with its cursor), typewriter (which types now), wavy text, bouncing letters,
shaky text, flickering neon, karaoke, word-by-word captions, end credits, news crawl; their
thumbnails show the moment of a 4-second clip where the move is best seen (`title::showcase`).

**Subtitles** (`rveg_engine::subtitles`). **File → Import subtitles…** (or a `.srt` / `.vtt`
file dropped on the editor) reads SubRip and WebVTT (UTF-8, UTF-16 with its mark, else
Windows-1252; the tags `<i>`, `{\an8}` and the entities are removed, the cue settings ignored)
and puts each cue on a title clip in the subtitle style, on a new "Subtitles" track at the top,
in one undo step: the times snapped to frames, a cue cut where the next one starts. Being clips,
they are moved, trimmed and restyled like any title, and retyped in the preview. **File → Export subtitles…** writes the title clips of the selected track (or of every
track) as a SubRip file, each clip's text on its times. Not yet: styles per speaker.

**Whether a track holds subtitles** is said on the track (`VideoTrack::subtitles`), with their language: by the import, which reads it
in the name of the file ("Trip.fr.srt"), by the automatic subtitles, which heard it, or by hand. A track from before, about which
nobody said anything, holds some if it is named so and has nothing but titles. That is what lets an export take them out of the picture and
leave the other titles in it (§ 5.3).

**Automatic subtitles** (**Insert → Automatic subtitles…**, or a right click on a sound clip;
`captions_ui`). A voice of the project is written down **on this computer**, without limit of
length, and its words become title clips on a track of their own, in one undo step.

- *Hearing* (`rveg_media::speech`). The `whisper` filter of FFmpeg (whisper.cpp, on the graphics
  card when it can; FFmpeg 8 or later, "full" build) runs as a separate process. The filter cuts
  its input wherever its length falls, unless a voice detector runs along, which makes the work
  twenty times longer. So the sound is cut beforehand in its silences, in pieces of 28 s at most
  (`rveg_audio::speech::pieces`), each filled up to the filter's own length. Ten minutes of voice
  under music take 20 s on an RTX 5070. A piece whose answer is doubtful (another language than the
  rest) is heard again in the main language, and the sentences a recognizer invents over silence or
  music are removed (`clean`, echoes).
- *Models*. **Precise** (large-v3-turbo, 574 MB) or **Lightweight** (small, 190 MB), in
  `%LOCALAPPDATA%\Rustyveg\models`. Nothing is downloaded by itself: the window has a button that
  says the size. The download goes on from where it stopped, and the file is only used once its
  SHA-256 is the expected one (`update::fetch`). The sound never leaves the computer.
- *Placing the words* (`rveg_audio::speech::place`). The recognizer writes well but is off by half
  a second or more on the words inside a sentence. Each word is placed again by the sound: it lasts
  about as long as its syllables, falls where the voice is and changes where the voice dips.
  Measured on voices whose words are known, alone and under music: 0.07 to 0.15 s off on average,
  against 0.6 to 0.8 s.
- *Keeping it* (`rveg_engine::speech`). What is said belongs to the media
  (`MediaItem::transcripts`: stream, language, model, part listened to, words, and what is heard
  between them), as its beat does, and is saved with the project. It is no step of the history
  (`Document::note`): undoing never makes the editor forget it (`listening` module, which this
  window and the transcript share). `said` finds the words a clip plays, whatever its cuts and its
  speed; `unheard` tells what is still to be listened to, so that another style, another pace or
  another cut costs nothing.
- *Writing* (`captions`, `Writing`). **Sentences** (two lines at most), **a few words** or **word by
  word**. Where to cut is the cheapest of all ways (dynamic programming): at the end of a sentence,
  where one breathes, never after a small word, with lines of similar lengths. Capitals and
  punctuation are optional. Eight styles, plus the user's own title presets, shown on their tiles
  with a sample sentence. In a style with a highlight, **each word lights up when it is said**:
  the title's "Highlight position" gets a keyframe per word. Upright pictures get narrower lines,
  higher above the bottom.

The window can be closed while it works (the status bar shows how far it is), and doing it again
can take the place of the last subtitles. A title clip shows its words on the timeline.
Not yet: telling speakers apart.

**Editing by the text** (`rveg_engine::by_text`; `text_ui`, the **Transcript** tab, Alt+T). What a
track says is read as a text: click a word to go there, drag to choose some, Delete to take them
out. The project is cut at the same time, on all its tracks.

- *Reading* (`read`). The words the clips of the track play, whatever was cut before, with what is
  heard between them: the pauses, the hesitations, and the other sounds (a laugh, a shout), which
  are kept from passing for a silence.
- *Hesitations*. The recognizer writes "um" in English but leaves out every "euh" in French, and
  shifts the words around it. So they are found by the sound (`rveg_audio::speech`): the timbre of a
  held sound changes less than half as fast as that of words. Where the voice holds and no word
  needs it, it is a hesitation, and the words keep out of it. On 84 hesitations placed at known
  moments in synthetic voices, 7 in 10 are found and 9 in 10 of those found are right; none is found
  in texts that have none, music included. Those the recognizer writes are known by their language's
  usual spellings.
- *Where to cut* (`without`, `tidied`). In the middle of the pauses, away from the words, whose
  edges are only known to a tenth of a second. Of the two pauses around what goes, about the longer
  one stays. **Silences** shortens those longer than a length to another; **Hesitations** takes them
  all out: one click and one undo step each. The mouse over the button strikes out what would go.
- *What is cut* (`cut_with`, `neat`, `take_out`). The clips of the voice, their groups, what the same
  recording shows and plays at that moment, and a camera that filmed it apart (it starts and ends
  with the voice; once cut, it is known by two pieces as far apart in both). The others go on over the
  cut and end sooner: a music does not jump, a picture over the voice hides the cut. Each track can be
  told to do otherwise. Cuts fall on frames, never leave a splinter of a clip, and the sound comes in
  and out in 10 ms so as not to click. Envelopes, markers, the region and the cursor follow. An hour
  of voice loses 1,500 silences in less than a second.

The word being said is underlined during playback and the text follows it; there is a search, and a
right click keeps only what is chosen, copies the text, sets the region on it or corrects a word,
for the subtitles too. The layout "Edit by the text" gives it the whole height on the left.
Not yet: moving a passage, subtitles already made that follow the cuts word by word.

Not yet: shaping for scripts that need it (Arabic, Indic: the glyphs are those of the character
map, one per character), color emoji (drawn in one color), text along a path.

**Vertical version** (**File → Vertical version…**; `rveg_engine::vertical`, `vertical_ui`). A project
in 16:9 becomes one in 9:16, 4:5 or 1:1 whose frame goes after whoever is filmed, in one undo step: in a
second timeline of the same project (§ 5.5), or in place of the first. What it leaves are ordinary clips with ordinary Pan/Crop keyframes.

- *Finding the faces* (`rveg_video::faces`). YuNet, a small network (Wu, Peng and Yu, 2023; MIT; its
  weights are `assets/yunet.f32`, 200 KB), is computed here, without any library: convolutions of 3 × 3
  and 1 × 1 on a picture 640 pixels wide. A picture where nothing is found is looked at again smaller,
  for faces larger than those it knows.
- *Watching* (`watch`). The part of each media that the clips play is read once, six pictures per
  second are looked at for faces, all of them for the cuts (the rules of `rveg_media::shots`). A minute
  of 720p takes two seconds. Someone who turns away stays followed for ten seconds by the colors of
  their head and shoulders (`lost`), forward and backward.
- *Whom to follow*. Faces are linked from look to look; the main person is the largest, surest and
  most central one over the shot, and changing for another has a cost. Those who fit in the frame with
  them are framed together. Without anyone, where it clearly moves, or the middle. A click on someone,
  or on a place, decides for the shot.
- *The hand* (`operator`). The path is that of a camera operator: at rest while the subject is well
  placed, then at an even speed, with gentle starts and stops. It is what comes out when speed, its
  changes and its jerks are each kept small by their size, not their square (Grundmann et al., 2011),
  solved by reweighted least squares on a band matrix. It is then drawn with the fewest keyframes and
  curves that stay within 1% of the frame's width; the frame jumps where the shot changes.
- *The player's camera* (`facecam`). A small face that never moves gives it away, and the straight
  edges that are there in every picture give its rectangle, to the pixel on test pictures. Someone cut
  out on the game has no edges: what surrounds the face is taken. It can be drawn by hand.
- *The layouts*. The subject; two people one above the other when they are too far apart; the player's
  camera above, below or over the game; the whole picture over itself, blurred. The camera and the
  second person are the same clip again on a track above, cut by the Crop effect and grouped with it.
- *What stays*. Zooms and tracked frames (each frame is cut from what the clip showed), a picture in a
  corner and its place, titles: their pictures take the new size, their letters keep theirs on screen
  or nearly, and their lines are cut evenly where they are too long.

The window shows what was filmed, with what is kept of it, the result and the six layouts on the
picture under the cursor. Not yet: text burnt in the picture is cut like the rest.

**Best moments** (**File → Best moments…**, or a right click on a recording; `rveg_engine::highlights`;
`highlights_ui`, the **Best moments** tab, Alt+H). Rustyveg listens to a long recording and proposes the
clips worth keeping. Everything is computed on the computer.

- *Hearing* (`rveg_audio::ears`). YAMNet, a network of Google (Apache 2.0; its weights are
  `assets/yamnet.i8`, 3.3 MB on 8 bits), is computed here, without any library. Twice a second it
  says how likely it is that someone speaks, shouts or laughs, that shots, explosions, cheers or music
  are heard. It tells a voice from a shot very well, a shout from a loud voice much less: how high and
  how loud the voice is, against what it usually is in this recording, is measured beside it. Five
  minutes are heard in less than half a second. When the microphone has its own sound, the voices of the
  game count for little.
- *Watching* (`rveg_media::kills`). Where shots are heard, the list of kills of Counter-Strike is looked
  at: the lines of the player have a red frame, whatever the language and the size of the interface.
  Nothing is read. The pictures the file holds whole are looked at first, then all of them around those
  that show a line. Five minutes of 1080p take six to ten seconds. The other games are only listened to.
- *Choosing* (`find`). What happens close together is one moment, from the calmer instant before it to
  the one after it. Kills count the most and those that follow one another are one feat; then how
  strong and how long the rest is. A moment longer than asked is cut around its best part.
- *The panel*. The recording as a strip with its moments, the higher the better; how many of the best to
  take, with one slider; and the list. A click plays a moment in the source viewer, where its in and
  out points are moved as for any media; the down and up arrows go from one to the next, X takes it or
  not. Those that are checked go to the timeline one after another, or are kept as parts of the media.
  What was decided stays when something else is looked for.

Not yet: the kills of other games. A menu with loud music or a video played on the desktop is not told
from the game.

**Templates** (the **Templates** tab, Alt+M; `rveg_engine::{slots, remusic, template, starters}`;
`templates_ui`, `spots_ui`). A montage is made again with other clips: its cuts, its speed ramps, its
effects, its transitions and its music stay.

- *Places* (`slots`). Every montage has them, template or not: the clips that come from files. Clips
  that show the same passage (the two halves of a cut clip, its blurred copy behind it, a replay) form
  one place and are filled together. A logo, a texture, a light leak are part of the template: they are
  recognized, and this can be changed (`MediaItem::stays`).
- *Filling one*. The new clip plays through the same speed ramp. Its best instant, when it is known (a
  highlight), falls in the slow motion of the place, or on the beat nearest to its middle; otherwise the
  middle of the file is taken. The framing is kept, for its own proportions. Too short, it is slowed down,
  to half its speed at most (`SLOWEST`), then starts again; the panel says so. What followed the old picture
  (stabilization, tracked masks, attached things) lets go of it. An empty place is a card with its number
  and how much footage it needs (`rveg.gen.slot`), drawn at the size it is asked for.
- *Another music* (`remusic`). What fell on the beats of the old music falls on those of the new one: the
  cuts, the keyframes, the ramps, the effects, the markers. The tempos are compared at the nearest beat,
  its double or its half, so a song twice as fast does not halve the montage. Without a clear beat, the
  cuts stay. A template without its music keeps the tempo with a metronome (`rveg.gen.metronome`), until
  another one takes its place.
- *The file* (`template`, `archive`). One `.rvegt` file: a ZIP archive, its contents stored as they are,
  with what the template is (`template.json`), its project, its cover and the files it needs (music, logo,
  LUT), each of which can be left out. The clips of its maker are not in it, nor any path. It may come from
  anyone: sizes are bounded before anything is read, only pictures, sounds, videos and LUTs are taken out,
  under names of their own, and the project goes through the same repair as any other (§ 6).
- *Those included* (`starters`): six, written in code, in the language of the interface, without any sound
  effect. Their covers are drawn by the engine, one after another, the first time the tab is seen.
- *The panel*. Its first page has the templates; their covers play under the mouse. Those of the user are
  the files of `%APPDATA%\Rustyveg\templates`. The second page is the montage: its music, whose part can
  be dragged, its titles to type, and a line for each place, with the passage it plays, dragged as well.
  Two lines are swapped by dropping one on the other. Several files fill the empty places in their order;
  a long recording gives its best moments instead. On the timeline, a clip dropped on a card fills it, and
  with Alt it replaces any clip.

Not yet: places of a duration that changes with the clip, and templates found online.

**Effects of time** (`rveg_video::time`, category Time). An effect sees one frame; these ask the
engine for others (`VideoFx::temporal`): the engine plans the clip again at those instants with
the effects **before** them in its chain (`plan_upto`, at most two effects of time within each
other), then combines the pictures. **Echo**: the picture and up to 30 echoes in the past
(delay, intensity, decay), averaged (trails that smear), screened (light trails) or laid behind
(ghosts of a cut-out subject); `Node::Echo`, `echo_acc` / `echo_end` on the GPU. **Choppy frame
rate**: the clip held at a lower rate (Premiere Pro's Posterize Time). **Strobe light**: flashes of
a color at a steady pace, some skipped at random (the same at every render). Their mix and mask
mix the picture received with the result (`Node::Mixed`). Presets: light trails, ghost trail,
stop motion, club strobe; style "Dance floor". Their thumbnails show the picture as a card moving
across a night scene, its trail or its steps behind it.

**Open Flare** (`rveg_video::flare`, `flare_looks`, the panel `flare_ui`): lens flares in the spirit of
the dedicated tools of the studios, with 61 of our own, in eight families (natural light, cinema,
gaming, energy, lamps, vintage, subtle, titles…).

- **A flare is a stack of elements**, 60 at most, of 18 kinds. Of the light: glow, light rays, glint,
  star of the iris, burst (a gunshot, new at each frame), streak, shimmer, sparks, plasma, diffraction
  star, picture. Of the lens: a ghost, a row of ghosts, halo, hoop, crescent, bokeh, dirty lens (dust,
  scratches, drops, smudges, frost, grime, fingerprints, hairs). Each has its settings, all animatable, and can be hidden, put in solo, named,
  moved. They are declared like those of an effect, so sliders, keyframe lanes ("Ghost 2 · Size"),
  history and damaged files need nothing special; in the project they are values of the effect
  (`03.kind`, `03.size`), and a setting at its default is not written.
- **Matter** (`flare_matter`): what is only computed looks too clean. The diffraction star is not drawn: it
  is the Fourier transform of an iris with its blades and the dust on its glass, larger for red than for
  blue, as in a real lens. Grime, fingerprints and hairs are pictures of a lens out of focus, revealed by
  the light near them. Each is made once, in several sizes.
- **The user's own pictures** (`ParamKind::Picture`, `rveg_core::pictures`): made small through FFmpeg
  (512 pixels), named by their content. A setting only holds the name; the content is once in memory,
  and goes with every file that names it (project, autosave, history, template, presets, shared flares).
- **The whole flare**: the light and the center of the lens (the ghosts line up through it), color,
  anamorphic stretch, color fringes, flicker (gentle, nervous, failing lamp), a flash as the light
  reaches the edge of the picture, how far out of it the light still shows.
- **It reacts to the picture** (`sense`): on 24 × 24 points around the light, it finds whether there is
  a light there (it lights up with a shot or a lamp, and goes out when something dark passes), where
  exactly (it sticks to it), of what color; or whether the light is behind the opaque part of its clip
  (letters, a cut-out character).
- **On every light**: with more than one light, the picture is cut in 64 × 64 cells; the brightest cells
  that stand out from what surrounds them are the lights, sixteen at most, the strongest first, those
  that touch counted as one. Each gets the whole flare, at the size and in the color of its light. "Where I
  put it", "On its light" and "On every light" set all of it at once; the zone shows on the stage.
- **It goes with an object** like any point of an effect (§ 4.3): a button on the stage of the panel, then
  a click on the object. The size of the flare can follow that of the object.
- **Rendering**: in linear light, without a ceiling, so that a strong colored light goes to white by itself,
  as on film. The processor places the shapes of the instant (a row of ghosts is one shape per ghost)
  and lists which ones reach each tile of the picture; the graphics card and the processor then add
  them up with the same formulas. Compared on all 61 flares, every kind and every reaction.
- **The panel** (Alt+O, or "Edit in Open Flare" in the Effects panel) opens in its own window and can be
  docked: the library (hover: seen in the preview; click: takes the place of the flare there is, its
  light and its keyframes kept; drag: onto a clip, a track, or an empty spot where it becomes an
  adjustment clip), the stage (the flare on the picture it goes over, with handles), the stack, the
  settings. An element is dragged to its place in the stack; one that is kept is there for the other flares
  ("My elements"). A die draws another flare like it; "My flares" keeps the user's own. Both can be given
  to someone in one `.rvegf` file, dropped on the window to be read: only flares are taken from it, and what
  has the name of another one gets a number. While the project
  plays, the stage stands still: reading its pictures too would slow the playback down.
- The **former lens flare** (`rveg.fx_lens_flare`) is no longer offered (`fx::retired`). A project that has
  one renders as before, and a button turns it into an Open Flare with its light, its brightness, its
  color and their keyframes.

**Presets** (`fx::FX_PRESETS`): one effect with ready-made settings (warm, cool, soft focus,
strong glow, censor, handheld camera, earthquake, whip pan, fast spin, punch-in blur, out of
focus, hexagon bokeh, halation, dream glow, god rays, lens fringe, RGB split, fisheye,
whirlpool, bubble, pinch, heat haze, water drop, reflection, mandala, fine and coarse grain,
heavy and subtle glitch, comic book, neon outlines, pencil sketch, blue screen,
clean key, remove black or white, rounded corners, capsule, cinema bars, soft edges, soft and
hard shadow, white outline, outer glow, strong light wrap, clear glass, light trails, ghost trail,
stop motion, club strobe, gentle snow, blizzard, heavy rain, glitter, confetti shower, floating
dust, dreamy bokeh, firefly night, golden and rainbow light leaks, film burn, psychedelic, muted
colors, faded and crushed blacks, bright and airy, swap red and blue, false color infrared,
warming and cooling filters, thermal camera, night vision, infrared, pink and blue duotone, gold
tone, keep the reds or the greens, autumn foliage, light and strong noise reduction, soft skin,
beauty glow, airbrush, strong clarity, soften, remove haze, light and thick fog, oil painting,
impasto, watercolor wash, newspaper, comic dots, magazine print, old TV, arcade monitor, 8-bit,
handheld game, 1-bit dither, stencil, photocopy, solarized, floating in 3D, spinning card, split
screen, grid 3 × 3, delayed grid, seamless wallpaper, little planet tunnel, zoom on a detail…),
some with a
ready mask that the preview offers to place
at once (blur or pixelate a face, blur the background, spotlight, dramatic sky), or a **style** of
several effects in order (old photo,
green screen composite, film noir, dreamy, faded film, punchy, miniature, old film, silent movie, home video,
underwater, pop art, floating card, sticker, bleach bypass, day for night, frosted glass panel,
dance floor, winter wonderland, party, golden hour, red accent, heat vision, night vision goggles,
faded summer, portrait retouch, landscape pop, low-light cleanup, misty morning, retro arcade,
comic print, old master, security monitor, photo card, TV wall, comic strip, dream planet,
carousel, card flip, gentle slideshow, bouncy title, film restoration, night video rescue,
time-lapse finish). The
user saves
their
own from the Effects panel: one effect (right-click its name) or the whole chain.

The **Video FX library** (`fx_library.rs`) works like the transitions library: a grid of
thumbnails computed in the background on the CPU, search (current language and English, by name,
category or the effects a preset is made of), favorites, the user's presets (both in
`%APPDATA%\Rustyveg\effects.json`). **Preview on**: the thumbnails show each effect on **the
clip** it would go on, at the timeline cursor (that clip rendered alone with its own effects, then
the tile's; the tiles follow the cursor once it rests), or on the sample picture. Under the mouse,
a tile splits before / after at the pointer. Hovering a tile for 0.15 s also shows its effects
**in the preview itself**, on the real frame (a copy of the project with them added, rendered under
a key no revision can take). Double-click applies to the selected clips, else the selected video
track, else the clip at the cursor (a title only if there is nothing under it), else the video
output — the panel says which; drag-and-drop onto a clip, a track header or outside the tracks;
right-click for the others. The **Effects panel** folds each effect, adds its Mix, ↺ back to the
defaults, Copy / Paste of the chain (kept across projects) and "Save as preset…".

All of them except the timecode also run on the GPU (§ 5.1).

**To do.** Timecode on the GPU (text); optical-flow frame blending for the choppy frame rate and
the echoes of slow clips; rolling-shutter correction in the stabilization;
out-of-process **OFX** hosting to reuse purchased plug-ins (Boris FX, NewBlue…). Color (LUTs,
linear pipeline, scopes) now has its own section, below.

### 4.6 Color grading: grade without leaving Rustyveg

This is what Vegas lacks most: a real color correction and grading tool. The goal is to never
again go through After Effects or DaVinci Resolve for color.

**Status (stage 5, complete)**: items 1 to 8 are done, including window tracking, ready-made
looks and HDR output. Additions that remain possible are noted item by item ("To do"). The engine
is `rveg_video::color`, `rveg_video::secondary`, `rveg_video::matching`
and `rveg_video::looks` (covered by accuracy tests). The interface is made of the editor's
`color_ui`, `layers_ui`, `looks_ui`, `gallery` and `scopes` modules. The grade is saved
in the `.rveg` (the `grade` field of an event or a track, the project's `video_output_grade`) and
follows cuts and trims.

1. **Exact color pipeline.** Floating-point computation, with no clipping inside the chain (only
   a LUT's input is clamped to its domain). Exposure and white balance are applied in linear
   light; offset, contrast and the log wheels in ACEScct.
   - Input — **done**: the color space is read from the file (HLG, PQ, Rec.2020, through ffprobe)
     or chosen by hand. Available choices: Rec.709, sRGB, Rec.2020, HLG, PQ, S-Log3 /
     S-Gamut3.Cine and S-Gamut3, V-Log / V-Gamut, Log C3 / AWG3, Log C4 / AWG4, Canon Log 2 and 3 /
     Cinema Gamut, D-Log / D-Gamut, N-Log, F-Log and F-Log2 / F-Gamut, Apple Log (iPhone),
     Blackmagic Film Gen 5 / Wide Gamut, RED Log3G10 / RED Wide Gamut, DaVinci Intermediate /
     Wide Gamut, ACEScct. Gamuts are converted to AP1 with exact matrices, with Bradford
     adaptation. The curves are tested: round trips, published 18% gray values, continuity at the
     joins.
   - Decoding: a source with more than 8 bits (log, HDR, ProRes, 10-bit HEVC) is read in 10 bits
     (`x2rgb10le`, same throughput as 8-bit, with no measurable overhead), or in 16 bits if it
     has transparency; still images in 16 bits. No more banding in graded gradients.
   - Log and HDR sources: a filmic rendering (approximated ACES curve) softens the highlights.
     It can be turned off.
   - Precision: exact computation for every pixel, with no intermediate LUT. A 33³ cube was off by
     0.2 on V-Log footage. Cost on 24 threads (Ryzen 9 9900X): ~26 ms for a 1080p frame with a
     full grade.
   - Output — **done**: SDR Rec.709, or HDR (project properties, the `hdr` field of the `.rveg`):
     HDR10 PQ or HLG, Rec.2020, peak from 600 to 4000 cd/m² (1000 by default).
     - Working image: same encoding as in SDR (Rec.709 primaries, gamma 2.4), 1.0 being reference
       white (203 cd/m², BT.2408); it goes above that up to the peak, and outside the Rec.709
       primaries through negative values. Titles, generators, effects and SDR sources have
       nothing to change: their white lands at 203 cd/m².
     - "Scene" sources are rendered toward the peak instead of the SDR filmic curve: PQ passes
       through unchanged, HLG goes through the BT.2100 OOTF (gamma 1.2 at 1000 cd/m²), log through
       a soft shoulder (linear up to half the peak); 18% gray lands at 26 cd/m². A PQ or HLG
       source comes out identical from a project with the same output (tested, end to end through
       the export).
     - Export (`Hdr::encode`): Rec.709 → Rec.2020, clipping at the peak, PQ or HLG (inverse OOTF),
       then 10-bit Y'CbCr (§ 5.3); HEVC Main 10 and AV1 in 4:2:0 or ProRes 422 HQ, BT.2020 /
       ST 2084 or ARIB B67 tags. In PQ, HDR10 metadata in the HEVC and AV1 streams: P3-D65
       mastering display at the peak, MaxCLL = peak (the image never exceeds it). H.264 stays SDR:
       the choice switches to HEVC.
     - Tags: set on the frames with `setparams`, because this FFmpeg replaces the output options
       with those of the filtered frames ("unknown"); SDR exports were not tagged BT.709 before.
     - Preview: the editor's display is SDR; above 0.75 × white, highlights are smoothly brought
       down below 1.0 (the peak right at 1.0, hues kept through the ratio between components).
       The eyedropper undoes this softening. Look thumbnails and the gallery show the image the
       same way.
     - **To do**: HDR10 metadata in ProRes (the MOV only has the tags), measured MaxFALL,
       Dolby Vision; real HDR display on an HDR monitor (egui's surface is 8-bit).
2. **"Color" panel** (dockable tab, Alt+G), on the event, the track or the output.
   **Done**, in full:
   - Lift / Gamma / Gain / Offset wheels;
   - log wheels (shadows, midtones, highlights) with adjustable ranges;
   - exposure, temperature / tint, contrast with pivot, saturation, vibrance;
   - white balance eyedropper, which recovers the source's color beneath the current grade
     (Newton inversion);
   - RGB + luma curves;
   - Hue vs Hue, Hue vs Saturation, Hue vs Luma, Luma vs Saturation and Saturation vs Saturation
     curves. A click in the preview places the curve point on the clicked color. The curves are
     monotonic (Fritsch–Carlson) and do not overshoot their points.
3. **Live scopes** (dockable tab, Ctrl+Shift+O). **Done**:
   - luma waveform and RGB parade;
   - vectorscope, with the 75% targets and the skin tone line;
   - histogram, with the share of the pixels that are black and of those cut at white;
   - the four of them together;
   - zebras on clipped highlights.

   They are measured where the frame is rendered, on every one of its floating-point pixels
   (`rveg_video::scope`): a `Plan` says what to count and where; the pixels are counted by column and
   level, by the `measure` pass on the graphics card or by `Plan::count` on the processor; then
   `Plan::measure` makes the light of each point from the counts, the same way for both. Only the
   counts come back from the card. Levels go from −5 to 115%: what is past black and white, on a
   tinted background, is cut in the file. HDR project: the waveform, parade and histogram are the
   luminance of each component on the PQ scale, graduated in cd/m² (10, 100, 1000…), with reference
   white and the peak highlighted, and the zebras mark what reaches the peak. The vectorscope keeps
   the image as viewed. The picture is that of the preview, at its quality.

   The measure comes with the picture (`gpu::Picture`), only while the Scopes tab is in sight
   (`Preview::set_scopes`). A frame made before, or kept by the RAM preview (pictures alone), is read
   from its 8-bit pixels in the meantime, and rendered again once at rest (`Preview::measured`).
   **To do**:
   - CIE diagram with the gamuts, and out-of-gamut warnings;
   - scopes overlaid on the preview;
   - measurement on the full-size image at rest, whatever the preview quality.
4. **Secondary corrections.**
   - **Done**: HSL qualifier. It isolates a color (skin, a sky) by ranges of hue (circular),
     saturation and luminance, with softened edges.
     - Eyedropper and "Expand" in the preview: the preview then shows the image going into the
       layer.
     - Mask refinement: blur (three box-blur passes, radius as a fraction of the height, so
       identical in the preview and the export), then black and white cleanup.
     - Inversion.
   - **Done**: soft-edged windows: ellipse, rectangle, gradient and free shapes (points and Bézier
     curves, § 4.5; signed distance, fixed-width edge).
     - Units: the image height, from its center. A window therefore depends neither on the
       resolution of the preview nor on that of the source.
     - Animatable, invertible, combined in order (add, subtract, intersect).
     - Placed with the mouse in the preview, through the clip's Pan/Crop.
   - **Done**: windows that go with an object (the tracking crosses, § 4.5): *Follow what it surrounds*
     in one click, or a click on any object of the picture. The motion is added on top of the window's
     animated placement, which stays adjustable: moving the window in the preview shifts it all along.
     Not yet: perspective; on a clip only, not on a track or the output.
5. **Correction layers** — **done**.
   - A stack under the primary correction, applied to the image already rendered (Rec.709).
   - Each layer has its own correction (wheels, adjustments, curves), an animatable opacity and a
     mask: the qualifier × the windows combined × the opacity.
   - In series, a layer reads the result of the previous one. In parallel, it reads the same
     image, and the differences add up.
   - The grade's strength also scales the layers.
   - Mask view in the preview (highlight or black and white), requested from the renderer through
     `Quality::mask_view`.
   - Easier to read than a node graph, and enough for most uses.
   - Limits: LUT export, the primary's white balance eyedropper and inversion only apply to the
     primary correction. A layer cannot hold a LUT.
   - Cost: ~70 ms for a 1080p frame with two layers (blurred secondary, two windows),
     versus ~25 ms for the primary alone. The reduced-size preview stays smooth.
6. **Compare and match.**
   - **Done**: split before / after, with a curtain you drag in the preview (the "before" render
     keeps the source's conversion).
   - **Done**: copy / paste the grade, including onto the whole selection.
   - **Done**: gallery of reference stills ("Gallery" tab, `gallery` module).
     - A still comes from the preview (Ctrl+Alt+G, with the clip's grade) or from a file (a
       photo, a frame from a film), read by FFmpeg.
     - Double-click: it replaces the curtain's "before", to compare a shot with the reference.
     - "Apply its grade" puts its grade on the clip or the selection.
     - Kept across projects in `%APPDATA%\Rustyveg\galerie` (a `.json` and raw 8-bit pixels,
       960 pixels on a side at most).
   - **Done**: "Match to this shot" (`rveg_video::matching`, `rveg_engine::match_event`).
     - An image is summarized by seven quantiles per channel, from shadows to highlights, and by
       its chroma (median, 90th percentile), measured on the image scaled down to 72 pixels on a
       side.
     - Matching searches, by least squares (Levenberg-Marquardt, numerical derivatives), for the
       lift, gamma and gain wheels and the saturation that give the shot the reference's
       statistics. The rest of the shot's grade (input, exposure, curves, LUT, layers) is kept and
       taken into account. The result is an ordinary adjustment, keyed at the cursor if it is
       animated.
     - The reference: a gallery still, or another clip with its grade (right-click that clip,
       with the clips to match selected along with it).
     - The computation runs on its own thread, in a fraction of a second. A single history step
       for the whole selection.
     - Limits: it compares the image of the graded clip, without its effects, its Pan/Crop, or the
       grade of its track or of the output. The wheels stay within their disc: two very different
       shots only partly converge (the remaining gap is displayed).
7. **`.cube` LUTs** — **done**:
   - 1D or 3D, tetrahedral interpolation;
   - before the grade (camera LUT) or after it (look);
   - animatable strength;
   - export of a shot's grade as a 33³ cube.

   **Ready-made looks** — **done** (`rveg_video::looks`, "Looks" section of the Color
   panel): Blockbuster, Soft Cinema, Warm Film, Faded, Bleach Bypass, Pop Colors,
   Summer, Winter, Day for Night, Thriller, Cross Process, Black and White, Sepia.
   - Made in-house with our own tools, not as LUTs: a look is a correction layer (two for
     sepia, the saturation coming after the wheels), named "Look: …", placed at the bottom of the
     stack. It stays exact on every source, and is adjusted and animated like a layer; its
     strength is the opacity of its layers. Choosing another one replaces it and keeps the
     strength; the other layers stay.
   - Contrast through S-curves and color toning through the lift / gamma / gain wheels, on the
     viewed image: no blacks crushed below zero and no saturated colors pushed out of gamut
     (tested on six colors, including a saturated green and a saturated blue).
   - Thumbnails computed on their own thread, from the image at the cursor without the applied
     look: the image of the graded clip (without effects or Pan/Crop), or that of the project for
     a track or the output.
8. **Animation** — **done**. Everything is animated with keyframes at the cursor, wheels included
   (◇ next to each control). Example: a grade that follows a change in lighting.

The reference computation runs on the CPU, covered by accuracy tests. The GPU engine
(stage 6, § 5.1) computes all of it in WGSL: decoding of the 19 camera spaces, wheels, curves,
1D / 3D LUTs, HDR output, and the correction layers with their qualifier (blurred and cleaned),
their windows, their parallel and serial groups, and the mask view.

### 4.7 Project media: see, trim, place

Vegas lists the media in one window and trims them in another, the Trimmer, where each file replaces
the previous one. Here a click on a thumbnail opens the media in place of the preview, and what is
taken from it is kept.

**The panel** (`media_ui`, the "Project media" tab). Thumbnails (three sizes) or a list, with a
search, a list of places (below) and five orders, each of them both ways. Moving
the mouse over a thumbnail skims through the whole media; a sound shows its waveform. Each tile says
how long it is and how many times the timeline uses it. Several can be picked, and dragged or placed
together, one after another. A missing file can be replaced: the others missing are looked for in
the same folder, and the clips keep their place. Importing opens the files in the background
(`Runtime::open_ahead`, then `adopt`), a few at a time; they join the project together, in order, as
one step of the history. A file already in the project is not added twice; a dropped folder brings
the media it contains.

**Folders, tags, colors and notes** (`rveg_engine::media_folders`, `media_places`, `labels_ui`). They
belong to the project (`MediaItem::{tags, color, note, folder}`, `Project::media_folders`) and to its
history; an older version opens the project without them.

- **One list for all there is to choose from.** Everything, a type, what is not used, what is not
  found, the folders in a tree, the automatic folders, the tags in use and the colors in use. The panel
  shows one place at a time, with the search within it. When the panel is narrow the list comes over the
  tiles, by itself when something is dragged.
- **A place is also where things go.** Media dragged on a folder, a tag or a color join it, files from
  Explorer too, and what is imported joins the folder being shown. Something added where it would not
  be seen changes the place shown (`make_visible`).
- **An automatic folder is a list of rules** (`Rules`: all of them, or at least one), out of sixteen
  kinds of `Test`. Nothing is stored about which media are in it: the panel asks again when the project,
  the open files or the texts of what is said have changed (`Census`), and then only. The facts about each
  media (`Facts`) are gathered once for all the folders, and only the tiles in sight are prepared: with
  3,000 media, 20 automatic folders and 47 tags, the panel takes 0.4 ms of a frame, and 9 ms once after
  a change. A rule about a file that cannot be found, or about something a sound does not have, is not
  met whichever way it is turned: "less than 30 fps" does not bring the music.
- **Folders wanted everywhere** are kept in `media_folders.json`, without the rules that only mean
  something in one project (a folder of it).
- The search of the timeline looks at the tags and the notes, after the names. A clip shows the color of
  its media as a line of three pixels under its title, where the color of a camera is.

**The source viewer** (`source_viewer`). The media is rendered by the project's renderer, at its own
size and frame rate: a project of its own with a single clip, sharing the open files. Under the
picture, a strip shows all of it (pictures, sound, what the timeline already uses), zoomed with the
wheel. The in and out points are set while it plays (`I`, `O`) or dragged; they fall on whole frames
of the media, and the frame shown when pressing `O` is included. What is between them is placed at
the cursor (`A`), inserted (`Shift+A`), added at the end (`E`) or dragged from the picture, with its
picture, its sound or both. After placing, the cursor is at the end of what was placed: choosing and
placing one piece after another builds an edit without leaving the viewer. Playback keys are the
viewer's while it is shown; a click on the timeline or `Esc` returns to the project.

**Parts** (`rveg_engine::pieces`). `M` keeps what is between the points as a *part* of the media: a
named piece with its own tile, placed as often as wanted, trimmed again later. Parts belong to the
project (`MediaItem::parts`) and to its history; clips made from one do not depend on it. The in and
out points themselves are kept in the `view` section of the `.rveg`, outside the history: setting a
point is not worth a Ctrl+Z.

**Several sounds in one recording** (`rveg_engine::streams`, `clip_sounds`). OBS and the recorders
of graphics cards can keep the game, the microphone and the chat apart, as several sound tracks of
one file. All of them are read, at the same time, and placed with the picture: one clip per sound,
in the same group, so that they are cut, moved and slowed down together. Each goes to a track of its
own, which takes the name given in OBS; the next recording finds the same tracks again (by name,
otherwise by number), and never lands on the music that is under the game. A clip says which sound it
plays (`AudioEvent::stream`, not written for the first one: older projects are read and saved as
before).

- **What would be heard twice is left aside** (`rveg_audio::together`). The first track is often the
  mix of all the others: with them, everything would be 6 dB louder, and other editors leave it to
  the user to notice. The tracks of a file start at the same sample, so the mix is their sum; it is
  found by least squares, at the loudest instants of each sound (a few words in an hour count too)
  and at others spread over the file, below 3 kHz. It must hold every other sound at its own level,
  and nothing else: at most 2 % of its energy unexplained, 6 % at any instant (measured: 0.03 % for
  AAC, 0.5 % for Opus after AAC, 1.5 % at the worst instant; a voice that is in no other track leaves
  40 % and more while it speaks). A track that is a copy of another one, or silent, is left aside as
  well; if the first one holds a voice found nowhere else, it is kept, and the sounds it already
  holds are left aside. The other languages of a film too.
- **Everything stays within reach.** The properties of the media and the source viewer tick the
  sounds that come with it (`MediaItem::sounds`), saying why one is not; the menu of a clip adds or
  takes away a sound, on all the selected clips at once. In a project made when only the first track
  was read, one button gives the others to all the clips of the recording.
- **In time with the picture.** A sound that starts after the picture (half a second later, in a
  test file) was heard too early by as much; silence now comes first, and fills the holes of a
  damaged recording. An ordinary file is decoded to the same bytes as before.
- Dragging a file from Explorer listens to its first 40 seconds, for the ghost to show the right
  tracks.
- Measured on ten minutes of 1080p60: one track, 1.03 GB of memory at the highest instead of 1.39
  (the samples are put in place as they come, without a copy of the whole), in the same time; four
  tracks, 2.0 GB, and one second more. Since then, sounds are read from the disk (§ 5.2).

**Finding the shots** (`rveg_media::find_shots`). A video already edited, or a long recording with
several takes, is split into its shots, one part each. The whole file is decoded at 16×9 pixels; a
cut is a difference that stands out from those around it, on both sides. A flash, which comes back
to the same picture, is not a cut. Gradual transitions are not detected.

Waveforms, in the panel, the viewer and the timeline, are the same one, kept with the sound
(§ 5.2): it is there as soon as the sound is.

Heavy videos get a proxy in the background (§ 5.2): a bar fills under the thumbnail while it is
made, and the menu of the media makes or deletes it.

### 4.8 The look of the interface

Every panel is made of the same pieces, taken from one module: a panel does not choose its own
shades, text sizes or spacing.

- **`theme`** holds the colors (each named after its role: panel, field, line, chosen, cursor,
  marker…), the text sizes, and the pieces themselves: title of what is edited, folding sections,
  rows of a name and its setting, search field, choices side by side, icon buttons, keyframe
  buttons, headers of the dialogs, main button of a window. One color for one meaning: blue
  is what is chosen, orange the cursor, yellow the markers and the fades, green the sound.
- **`icons`** draws the icons in code, on a 24 × 24 grid with strokes of one width, and turns them
  into a small TrueType font at start-up. An icon is a character: it goes wherever text goes, in the
  size and the color of that text. No emoji: Windows draws those each in its own style.
- **Room comes first.** Explanations are under an "i" or in a tooltip instead of taking lines. Names
  are cut with "…", never drawn over their neighbor; where there is no room, a button keeps only its
  icon, a choice goes on two rows, a low mixer drops the name under the pan and keeps the faders.
  Thin lines fall on whole pixels.
- **What is used most is in sight without scrolling.** In the Color panel, what is graded, the modes
  and the four wheels fit in the default layout of a 1680 × 1000 window: the buttons of a section
  are in its heading, the source and the looks are folded with what they are set to on the right,
  and the wheels carry their buttons in the corners the discs leave free.
- **A button looks like one.** What can be pressed has a frame, on or off; only the icon buttons are
  flat, and they are always icons. The values of the settings have one width, so that the keyframe
  buttons after them stay in line. The bar under the preview shows the size and the rate of the
  picture; the time a frame took is on hover.
- The timeline follows the same rules: the names of the clips stay in view when their start is
  scrolled away, the icons of a clip are quiet until the mouse is over it and give way to a name
  they would cut (those that say something, like "fx" on a clip that has effects, stay), and fades
  and crossfades never cover the names.

**Windows and egui's second pass.** egui may draw a frame twice before showing it. The other windows are
drawn within the main one: on the second pass, one could receive the letters added on the first before
the main window had given the graphics card the picture they go in, which stops the program. While there
are other windows, the frames are drawn once (`Dock::one_pass`).

Checked by captures of the whole window, from 1200 × 800 to 2560 × 1360, in several languages
(German and Russian for the length of the words, Japanese for the characters).

**Taking things with the mouse** (module `grip`). What is taken follows the mouse from its first pixel,
so that a small correction is a small move. Three things held it back, then let it go all at once:

- egui waits for 6 px (or 0.8 s) before it takes a press for a drag. A plugin that sees the events before
  egui does lowers that distance while the button is held: from 6 px to nothing in 0.2 s, so that a quick
  click, or a double-click, may still tremble. What is moved finely says so when it is pressed:
  `grip::point` (velocity and envelope points, keyframes, edges, corners, handles) or `grip::body`, which
  keeps 2 px where a click means something else (a clip, the picture of the preview). What says nothing
  keeps egui's own rule, and so do the rectangles of selection and what is dragged from a panel.
- A handle taken beside its middle jumped under the mouse. Each one keeps the distance it was taken at,
  and nothing changes until the mouse moves. The sliders go through `grip::slider`, which does the
  same: egui is told of a mouse on the middle of the handle.
- The magnets held what was already on them, such as a point at 100 % or an edge on a cut. Their strength
  is now at most half the way the mouse has gone since the press, up to the usual 9 px, along each axis:
  what leaves a place leaves at once, what comes to one is still caught.

*Edit > Hold before moving* (off by default, kept in the preferences) brings the wait and the full
strength of the magnets back. The tests move a simulated mouse by single pixels over the real timeline,
the Pan/Crop panel and the sliders.

**What moves by frames, and what does not** (module `rveg_engine::pace`). Nothing can be seen between two
frames, so a picture goes from one to the next; a sound has no such grid, and a frame is long for it (33 ms
at 30 fps). `Pace` says which rule an edit follows, from the clips it concerns:

- `Frames`: there is a picture among them or in their groups. That picture lands on a frame, and everything
  that goes with it moves by as much, so that a sound keeps its place against its picture, even if it is
  between two frames.
- `Free`: sounds alone. They stop on the place of what they are asked to join (a cut, a marker, a beat, the
  cursor), exactly; anywhere else on the nearest sample of the project, so that a sound cut in two is
  heard as if it had not been. The test compares both, sample by sample.

This holds for moving, trimming, slipping, sliding, rolling, splitting, stretching, dropping, pasting and
the numeric keypad, for fades, and for the points of volume, pan and velocity and the keyframes of the effects of a sound.
The cursor, the markers and the render region stay on frames. With ripple editing on all the tracks,
the pictures that follow a sound move too: the sound then goes by whole frames, and `edit` rounds what they
move by up to a whole frame where the edges of the sounds are between two (a gap that closes, a clip
put in). Tests run a dozen edits of a sound in the three scopes and check that every picture is still on a frame.

## 5. Target architecture

| Layer | Proposed choice | Why |
|---|---|---|
| Decoding / encoding | FFmpeg as **external programs** (`ffprobe`, `ffmpeg`), raw frames over pipes, in the samples of the video and of the encoder — done (§ 5.2, § 5.3). Encoding on the NVIDIA, AMD and Intel cards; decoding too, for the videos that weigh on the processor (§ 5.2) | Every format; no linking, so no license constraints, and FFmpeg is updated separately. |
| Frame access | Cache of decoded frames + **proxies** — done (§ 5.2) | Frame-accurate seeking; smooth scrubbing through long GOPs. |
| Rendering | `wgpu` (DX12 / Vulkan / Metal) + WGSL shaders, per-frame render graph — done (§ 5.1) | Cross-platform; the current CPU engine serves as a fallback and as the **test reference**. |
| Real-time audio | `cpal` + lock-free ring of slices (atomics, no `unsafe`), mixing on a separate render thread; no allocation or lock in the audio thread — done | The audio clock drives playback: no A/V drift, and a heavy project never makes the sound card crackle. |
| Interface | `egui` / `eframe` for v0, in-house dockable panels (`dock` module) | Fast iteration, `wgpu` texture displayed directly; the engine does not depend on the UI, so it can be replaced. |
| Project | Versioned text (JSON) + autosaves and earlier versions | Readable, diffable, schema migrations; what was not saved comes back after a crash (§ 6). |
| Plug-ins | CLAP + VST3 (audio), OFX (video), native effects = WGSL shader + parameter manifest | External plug-ins are isolated; native ones cannot crash the program. |
| Scripting | Embedded language (Rhai or Lua) | The equivalent of Vegas's C# scripts, without depending on .NET. |

Real-time playback: master audio thread → the clock requests frame *n* → cache or GPU render →
display. When falling behind, the preview quality is lowered (Draft / Preview / Good / Best,
full / half / quarter) as in Vegas, instead of letting the audio drift out of sync.
The sound card asks for its samples about every 10 ms, and the position used to move by such steps: at 60 fps, a
frame stayed on screen for 8 ms, the next one for 22. Between two buffers it now goes on with the time that passes
(`playback::follow`), held by what the card was given (the gap is made up for over a quarter of a second, and
it never goes back nor past the sound). At 60 fps on a 240 Hz screen, the spread went from 5.7 to 1.9 ms.

### 5.1 The GPU engine

**One graph, two executors.** `rveg_engine::plan_frame` / `plan_at` read the sources (decoding,
generators) and describe the rest of the frame as a graph (`Node`): preview downscaling,
color grading, effect, Pan/Crop, transition, fade gain, blend mode, track matte, track stack, the
picture beneath (adjustment clips), echoes and the mix of an effect of time, before / after,
the trail of a video between two frames, averaging of the instants of the motion blur. `rveg_engine::run` executes it on the CPU: that is the
reference. The editor's `gpu` module executes the same graph on the GPU (`wgpu`,
re-exported by eframe: no extra dependency). The WGSL shaders and the description of their
parameters are in `rveg_video::gpu` (prelude, passes, color grading, display). Each pass is a
port of a CPU function: effects describe their kernel (`VideoFx::kernel`), transitions
their built-in variant (`TransitionFx::builtin`), color grading its settings and tables
(`GradeOp::gpu`, a list of passes: the primary correction, then each group of layers).

**Fallback.** Whatever is not ported yet (timecode, plug-ins without a GPU kernel) goes through the CPU in the middle of the graph: the image goes
back down, is processed, and goes back up. With no usable GPU (or software rendering only), after a
GPU error (driver, memory, device lost) or by choice, everything goes through the CPU. The GPU
is opened on its own thread at startup; the GPU / CPU choice is under the preview, remembered in
`%APPDATA%\Rustyveg\preferences.txt` (`RUSTYVEG_GPU=0` / `1` forces it).

**Graphics API.** On Windows, the window and the render engine use DirectX 12 alone first
(`gpu::backends`); Vulkan, and OpenGL for the window, only when DirectX 12 finds no graphics
card (the window is then opened again on them). On some PCs, Vulkan froze Rustyveg before its
first frame: the graphics driver, or a program that hooks into Vulkan (game overlays, screen
recorders). The cost: FXC, the shader compiler of DirectX 12, is slow: 46 s of work for the 124
passes, up to 5 s for the largest. They are compiled on threads of their own (`gpu::Passes`), those of
nearly every frame first: the GPU is ready 1.5 s after the window, and every pass 4 s later. A frame
that needs one that is not there yet goes through the CPU, and that pass is compiled before the others.
`WGPU_BACKEND=vulkan` (`dx12`, `gl`) forces an API, for troubleshooting.

**Memory and uploads.** Images = `array<vec4<f32>>` buffers (premultiplied RGBA, like `Frame`),
sampled by hand to reproduce `Frame::sample`. Several render threads share the
GPU: each one reads and prepares its sources in parallel, then computes as long as the estimated
memory of the frames in flight fits within 1 GB. An identical source (motion blur of a still
image, the same frame of a video) is uploaded only once. Uploads go through reused 16 MB buffers:
fresh upload memory for every frame topped out at 1.3 GB/s in 4K, versus 12 GB/s.
The preview gets 8-bit pixels (and the HDR signal for the zebras) that stay on the card, see below; the
export reads back the samples the encoder takes (§ 5.3), 5 to 10 times less than the floating-point image.
The frames of the videos are sent as FFmpeg decodes them, in Y'CbCr, and turned into colors on the
card (`yuv_in.wgsl`): in 4K, 12 MB instead of 133.

**Straight to the screen** (`direct` module). A frame of the preview does not come back to the memory of
the computer: the window takes it on the card. The window and the engine each have a wgpu device and a
queue of their own, so the interface never waits behind the frames being computed, and a shader refused on
one side does not stop the other. But Direct3D 12 has a single device per card in a program: both are the
same one underneath (`same_card` checks it), and can read each other's memory. The `display` pass writes
the pixels in a buffer (`OnCard`); the render thread waits for the end of the computation; on the
interface's thread, `Window::show` sees that buffer as one of its own (`create_buffer_from_hal`), and a
small pass (`screen.wgsl`) copies it into a texture of egui. Only buffers go from one to the other: at the
end of each submission, Direct3D 12 considers them in no particular state, whereas a texture would have to
be handed over in the state the other one expects. The window holds the picture until its pass is over;
then its buffer goes back to the reserve of the engine.

The pictures left on the card take at most 1.5 GB, and half of what Windows leaves the program on it
(`Gpu::is_crowded`, looked at four times a second): a game that fills the card is not slowed down. During
playback, those that were played go first. Without room, without DirectX 12, with the window on another
card, or if the card refuses, pictures go through the memory as before; `RUSTYVEG_DIRECT=0` forces that.
The pixels are read back only when something asks for them (`Picture::pixels`): the eyedropper, the scopes
opened on a frame made without them. The zebras are drawn by the card from the same buffer. The RAM preview
keeps its pictures in the memory of the computer: those it computes never stay on the card, and those the
preview already has there are read back by the render threads.

**GPU = CPU tests** (20 tests, each case compared with the CPU engine): rotated and flipped Pan/Crop, its
motion blur, blurred and colored bars and a frame carried by its subject (also at ½ preview), fades,
the 54 transitions and their settings (3D stage, lens flare and rays included; also at ½
preview; the smooth cut on a real jump cut), optical-flow resampling (a clock slowed down to
25 %, each engine with its own flow, then one kept by the other; also at ½ preview), motion blur
along the flow (one frame, sped up, graded, and the effect at the start and inside a clip, with a Pan/Crop, at ½ size), the 26 blend modes of clips and tracks, clip
opacity, the 4 kinds of track matte, the light wrap, adjustment clips (with Pan/Crop, a fade, a
blend mode, at ½ preview), the echo in its three modes, the choppy frame rate and the strobe
(mixed and masked), the frosted glass, the 7 kinds of particles and the light leaks in every
style (also at ½ preview and on an adjustment clip), Open Flare (the 61 flares, each kind of
element, the eight marks on the lens, a picture of the user, the reactions to the picture, several
lights), the creative color effects in every palette,
filter and channel and their four styles, noise reduction, skin smoothing, clarity and dehaze both
ways (also at ½ preview) and their four styles, oil paint, watercolor, the halftone in its three
inks and three shapes, the retro screen with its three masks, pixel art in levels and palettes
with both ditherings, threshold and solarize (also at ½ preview) and their four styles, the 3D
transform (perspective, back shown or hidden, floating), the corner pin, the video wall (filled,
whole, mirrored, 4 × 4, with a delay between its screens, also mixed and at the start of the
clip), tiles, little planet and tunnel, the magnifier and flip (also at ½ preview) and their
styles, the gradients in every shape and repetition, fractal noise of every kind, turbulent
displace, the grid in its four patterns, cells in their four styles, the sunburst and fill, each
way of drawing (inside and under a keyed picture too, also at ½ preview), the entrance, exit and
looping animations of every kind and curve with their motion blur, wipe and blur (on a zoomed
Pan/Crop, also at ½ preview), the deflicker by regions and whole, dust and dead pixels (shown too),
temporal noise reduction still and along the flow under a panning camera (masked and mixed too),
the patch from another part, filled or half matched (also at ½ preview), windows added, subtracted
and intersected, a heart, an expanded edge, the Mask effect with its smart edge, its matte and part
of the outside kept (mixed, and at ½ preview), the titles (plain,
outlined on two lines, hollow and turned, glowing, soft and hard shadows, on a rounded background,
under the picture, a character from another font, filled by a gradient, half off the frame, on a
clip of their own; animated: typed with its cursor, letters popping outlined with a shadow, words
rising from the center lit and glowing, spinning out, scrambled with the highlight sweeping, lines
slammed in at random, credits rolling, a wave and a flicker; also at ½ preview), before / after, motion blur, the 13 effects at full quality
and at ½ preview, color grading from the 19 camera spaces (hue curves included), PQ / HLG HDR
output, input and output LUTs, correction layers and looks (groups, qualifiers, windows, every mask
view, at ½ preview), SDR and HDR display pixels, the scopes in SDR and HDR,
every layout of video samples read and written (8 and 10 bits, odd sizes, PQ and HLG),
shared sources and sources larger than 16 MB. And straight to the screen: what the window gets is the
picture to the pixel (odd sizes, HDR, zebras), also while four threads render others in the memory it
gives back, with a full card and with one that refuses. They pass on Vulkan and DX12 (RTX 5070) and
on Windows software rendering (WARP, with `RUSTYVEG_GPU_LOGICIEL=1`); without a GPU, they are
skipped. GitHub's CI machines, which have no GPU, run them on WARP in a separate, blocking
step; only one GPU test runs at a time (lock), because several software renderers opened
together crashed there (access violation).

**Measurements** (RTX 5070, Ryzen 9 9900X, 1080p, two tracks: color grading, rotated Pan/Crop,
crossfade): **13 ms per frame on the GPU versus 130 ms on the CPU**, display included
(10 ms versus 41 ms at ½ preview). About 10 ms of source reading remains on the CPU, which the
GPU does not speed up: exporting the demo project (generators, motion blur) takes 4.5 s,
limited by its generators. Color alone, one frame for the screen: a look took 48 ms in 1080p and 187 ms in
4K while the layers went through the CPU, and takes 5.4 and 22 ms; a color isolated by a qualifier
and a window, 6.2 and 27 ms. The four scopes add 3.5 ms in 1080p and 5 ms in 4K, off the interface's
thread. `cargo test --release -p rustyveg-app what_the_color_costs -- --ignored --nocapture`.
Left on the card, one frame takes 3.1 ms instead of 5.8 in 1080p, 12 instead of 21 in 4K, and 12 instead of
30 in 4K HDR (`what_showing_costs`); playing a 4K H.264 video at full quality, 8.3 ms instead of 18, and
8.3 instead of 30 in HDR. On the interface's thread, 0.12 ms instead of 1.3 in 4K.

**To do.** The command line still renders on the CPU (but encodes on the card with `--fast`).

### 5.2 Reading the videos and the sounds

Compressed videos are made to be read forward, from a keyframe. Anywhere else, FFmpeg has to be
started again (~0.5 s, most of it the start of the program itself) and to decode everything since
the last keyframe. A **proxy** (`rveg_media::proxy`) is a light copy of the video in which every
picture stands alone, read by Rustyveg without FFmpeg.

**The file.** Every frame of the video, with the same numbers, as a JPEG picture (4:2:0): a header,
the pictures one after another, then the place of each. Its size is the video's halved until the
longest side is 1920 at most, and at least once above 1280. The decoder (`rveg_media::jpeg`) is
ours, in safe Rust; damaged data gives no picture, never a crash. Any thread reads any frame, at the
same cost in both directions. A proxy is usable **while it is being made**, for the part already
there, and one that was interrupted goes on where it stopped. Unlike ordinary JPEG files, the
pictures hold video levels (16 to 235): FFmpeg rounds the full range wrongly. A picture shown small
(a camera among others, a thumbnail, a draft preview) is read small: each block of the file gives the
averages of its pixels at once, which is the picture one would get by reducing the whole one. From a
1920 × 1080 proxy, 11 ms for all of it, 3.4 ms at half its size, 1.7 ms at a quarter.

**When it is shown.** A frame plan has a quality and a rule on copies (`Copies`). An export never
uses them. In the preview, while something moves (playback, a drag), a copy serves when it is at
least as large as what is shown; backward and in fast playback, any copy does. So does it for a clip that
goes through its media faster than a decoder does: over 600 million pixels a second where it is the
fastest (`pixels_per_second`), as 2560 × 1100 at 600 fps does as soon as it is not in slow motion. At full
quality, such a clip showed 82 frames out of 182; it now shows 214 out of 217. And if the preview falls behind for
0.4 s all the same (`preview::Lateness`), any copy does until playback stops. Once at rest for
0.18 s, the frame is made again from the original: what is looked at closely, graded or measured is
always the real picture, and the RAM preview is made from the originals only. Hovering over the size
under the preview says "(proxy)" when the picture comes from one.

**Making them** (`proxies`, in the editor). One at a time, at a low priority, the clips on the
timeline first, and not during the first 1.5 s of playback, which needs the computer to take its
lead. By default for the heavy videos only: larger than Full HD, more than 60 fps, HEVC, AV1, VP9
or 10 bits. View → Proxies sets which videos get one and the space they may take (50 GB): beyond
it, those unused for the longest go first, and 8 GB always stay free on the disk. They are in
`%LOCALAPPDATA%\Rustyveg\proxies` (`RUSTYVEG_PROXIES` replaces it), named after the file, its size
and its date: a proxy is found again whatever the project, and a file that changed gets a new one.

**Without a proxy**, the frames are decoded at the size that is needed (½, ¼ or ⅛ of the original,
never smaller than what is shown), and playback that falls behind asks for the frames it can still
reach instead of running after those already past.

**Colors.** FFmpeg's default conversion to RGB is fast and slightly wrong: 1 to 2.3 levels (of 255)
too dark. All decoding now asks for the exact one (`accurate_rnd+full_chroma_int`), at the same
speed. Still images are read at their own depth (8 bits turned into 16 by FFmpeg lost up to a level):
an image comes in with its exact values. Tests check every level of an image, and that a video and
its proxy stay within one level of the picture that was encoded, on average.

**Without a proxy**, the usual videos come out of FFmpeg in their own samples (`yuv::Planes`: 4:2:0,
4:2:2 or 4:4:4, 8 to 12 bits), not in RGB: its conversion was the slowest part of the whole reading,
and it goes through 4 to 6 times fewer bytes. The colors are computed by the engine that needs them,
with the matrix and the range announced by the file, the chroma brought back by a cubic; they match
FFmpeg's to within a level (tested on 9 formats). What is shown smaller than it was filmed (4K in a
Full HD project) is read at the smallest whole fraction that still has a pixel for each one on the
screen, at full quality too, unless an effect works on the source itself. Clips that show the same
picture of a media at the same time (a video over its own blurred background) read it once, at the
largest size one of them wants. A picture is read at the size asked, even when a larger one is there:
shrunk, that one is not the very same, and an image would depend on what was looked at before it. Only
where speed comes first, with the copies, does a larger one do.

**Measurements** (Ryzen 9 9900X), for one frame read on one thread:

| Video | Jump, full size | Jump, reduced | Next frame, full size | Next frame, reduced | Proxy, any frame | Made at |
|---|---|---|---|---|---|---|
| 4K 60 fps H.264 | 1,099 ms | 1,088 ms | 5.6 ms | 4.3 ms | 12 ms | 162 fps, 6.6 MB/s |
| 4K 60 fps HEVC 10-bit | 1,096 ms | 1,035 ms | 13.6 ms | 6.9 ms | 12 ms | 130 fps, 6.4 MB/s |
| 1080p 60 fps H.264 | 679 ms | 682 ms | 1.5 ms | 1.5 ms | 2.7 ms | 368 fps, 2.4 MB/s |

(In RGB, the next frame took 43, 44 and 8.9 ms at full size, 9.2, 10 and 2.3 ms reduced.)

In the editor, a 4K 60 fps project at ½ preview: a jump shows its picture in 60 to 80 ms with a
proxy, 200 to 1,660 ms without.

**The pipe** (`rveg_media::pipe`). A frame in 4K weighs 12 to 33 MB. Through a pipe of the usual size
(64 KB at best), FFmpeg and Rustyveg wake each other up hundreds of times for each one; ours holds a
megabyte. The next frame of a 4K video in 10 bits, at full size, went from 13.5 to 9.6 ms in 4:2:0, and from
22 to 13 ms in 4:2:2. The frames given to the encoder go the same way.

**The graphics card** (`rveg_media::by_card`) decodes the videos that weigh on the processor: 4:2:2 and
4:4:4 in H.264 and HEVC, and HEVC, AV1 and VP9 in 4K. For H.264 in 4:2:0 it gains nothing: the start of FFmpeg and
the way back from the card cost what it saves.

- *The same picture, to the last bit*, whoever decodes: a clip cannot change color because another
  program took the card. So the first time a kind of video is met (codec, samples, size), four frames of
  that very file are decoded by both in the background, and their prints compared. The processor
  decodes meanwhile, and for good if they differ. NVIDIA is asked through `cuda`, then any card
  through Direct3D 11, which must not be slower than the processor either (a small graphics chip is).
- *Never more than it can hold.* A decoder in 4K takes about 650 MB of the card's memory, with two
  threads (1,100 MB with FFmpeg's own choice). There are at most four, fewer when the card has less than 4.3 GB
  free; the next ones use the processor. A game takes that memory when it starts and gives it back when it ends:
  what is left is looked at again every 20 seconds, when a decoder starts.
- *When it gives up* (no memory left, a driver that starts again), the frame is asked of the
  processor, and so are all the next ones of that file. A test kills the decoder on the way.
- Thumbnails and proxies stay on the processor. View → Read videos with the graphics card turns it off, and
  `RUSTYVEG_CARD=none` keeps away from all cards.

Measured with an RTX 5070, on videos full of noise at 60 frames a second:

| Video | Jump, by the processor | By the card | Next frame at ½, by the processor | By the card | Work of the processor for a frame |
|---|---|---|---|---|---|
| 4K HEVC 4:2:2 10-bit | 1,412 ms | 931 ms | 8.7 ms | 6.1 ms | 55 → 17 ms |
| 4K H.264 4:2:2 10-bit | 1,629 ms | 1,352 ms | 8.0 ms | 7.1 ms | 88 → 17 ms |
| 4K HEVC 4:2:0 10-bit | 1,193 ms | 849 ms | 6.8 ms | 5.5 ms | 40 → 11 ms |

**How a file is read** (`rveg_video::Reading`, `rveg_media::input`). A file is not always one video with
whole pictures and square pixels. What is chosen for a media is in the project (`MediaItem::reading`), and the
same file can be there twice, read in two ways.

- *Numbered pictures* (`rveg_media::numbered`). `shot_0001.png` to `shot_0100.png` are a video at
  the rate one gives. Dropped together, ten or more ask the question; a menu entry and a right-click do it
  for the others. FFmpeg is given the pictures from the wanted one on, so that a jump costs one picture: by their
  pattern when none is missing, otherwise as a list, where the one before stands for each
  one missing. In exports of the edit they go as a movie, a gathered project keeps them in a folder of
  their own, and a template brings them all.
- *The light of a render* (`exr`, `frame::from_light`). The values of an EXR or HDR file are light: they
  come as floats, get the curve of a screen here, and keep what is brighter than white. FFmpeg's own conversion
  would cut it.
- *Interlaced video.* Each frame of the file holds two moments. Both become whole pictures (`bwdif`), at
  twice the rate. The file says whether it is so and which half comes first; when it says nothing, as DV and
  some captures do, a few frames are looked at. A jump starts a frame earlier, since a half is rebuilt with
  what surrounds it, and gives the same picture as playing up to there.
- *Pixels that are not square* (camcorders, DVD): the picture is stretched to the shape it was filmed in.
- *A jump in the files of cameras and streams.* In a transport stream (`.mts`, `.ts`) in H.264 or HEVC, FFmpeg lands
  after the wanted frame, up to a whole group of pictures too late. The longest distance between two whole pictures
  is measured when the file is opened, and the jump asked for that much earlier; the frames in between are thrown
  away. At the very start of an FLV, it gives nothing at all: these are read from the first one. Tests
  go through such files frame by frame.

**The sounds** (`rveg_media::store`). An hour of stereo takes 1.4 GB once decoded, and a recording
may hold four such sounds. Each one is decoded once, in one go, to a file of its own, and read from
there: only what is being played is in memory, 64 MB at most for all of them together.

- *The file.* Blocks of 4096 samples (85 ms), each channel on a scale of its own, the smallest power
  of two that holds its loudest sample, in 16 bits for a compressed or 16-bit sound, 24 for the
  others. Files of 16 and 24 bits come back to the bit; AAC comes back 88 dB below itself. An hour
  of stereo is 0.7 GB on the disk; a silent block takes nothing, so a microphone or a chat is a
  fraction of that. An index gives the place and the loudest sample of each block: finding the mix
  among the tracks of a recording (§ 4.7) no longer reads them whole, and its answer is noted too.
- *Its waveform* (`rveg_audio::outline`), made meanwhile, is in the file as well: the lowest and the
  highest sample of every 256, 2.7 MB for an hour, read only when the sound is shown. The timeline,
  the media panel and the source viewer share it (`waves.rs`); the sounds that are not in a file are
  read in the background, on two threads. Coarser levels, each 16 times smaller, are made from it: a
  pixel that covers an hour is as quick to draw as one that covers a second, with the real peaks.
- *Reading.* Any thread, anywhere, in both directions. When blocks are read one after the other, the
  next two seconds are fetched in the background: a disk that takes its time is not heard. Long
  reads (waveforms, beats) go straight to the file and do not push out what is being played.
- *Keeping.* In `%LOCALAPPDATA%\Rustyveg\sounds` (`RUSTYVEG_SOUNDS` replaces it), named after the
  file, its size and its date, like the proxies: a project opens again without decoding anything. 20
  GB at most, those unused for the longest go first, and 2 GB always stay free. View → Proxies shows
  their size and deletes them. A file cut short by a power failure is recognized and made again.
- *In memory all the same*: sounds under five seconds (sound effects), and everything when the disk
  is full. The command line keeps nothing: its files go when it ends.

Measured on an hour with four sound tracks (Ryzen 9 9900X), the whole editor:

| | Before | Now |
|---|---|---|
| Memory at the highest | 7.1 GB | 0.7 GB, as with no sound at all |
| First opening, until the last waveform | 5.1 s | 7.2 s |
| Next ones | 5.1 s | 2.0 s |
| Memory of an export | 9.2 GB | 0.6 GB |

The first opening pays once for the 1.6 GB written meanwhile; the decoding itself is as fast as
FFmpeg alone (3.3 s for the four hours of sound). The slowest read while playing the four of them
ten times too fast: 1.4 ms.

**Opening a project** (`opening.rs`, in the editor). The window does not wait for the files:
`Runtime::sync_but_files` gives the project at once, its media waited for, and up to six threads open
them, those under the cursor first. Of each one the picture arrives first, then the sounds; what has
arrived is drawn again and playback takes it in as it goes. Meanwhile everything can be edited, except
that a media whose length is not known yet cannot be placed, that a clip cannot be framed or given a
camera move before the size of its picture is known, and that an export waits. The same goes
for a file found again, or a project whose sample rate changes: the picture already there stays until
the new one is ready. With 65 s cut from recordings of an hour never decoded before, the window is
there after 1.3 to 1.8 s (6 s when it waited), its picture a second later; after 1.1 s the next times.

### 5.3 Export

**One line, three stages at once** (`rveg_engine::export`). The sound is mixed first, into a file
that FFmpeg reads, never whole in memory. Then every core
renders frames ahead, within 512 MB, while one thread hands them in order to FFmpeg, which encodes in
its own process: none waits for the others as long as there is work ahead. A panic in a render ends
the export, it does not freeze it.

**What it takes in memory** (`export::Room`, `Node::weight`). A frame is only started if what its graph
holds fits in 1 GB with those already being made; the heavier the frames, the fewer at once. A `Frame`
shares its pixels with its clones until one of them is changed, so a photo is never copied for each
instant of a motion blur, and it is read reduced 2, 4 or 8 times when no more shows (like a video). The
uploads of a frame follow one another in the same buffers and count in what the graphics card is given.
Before that, a 24-megapixel photo in a Full HD project took more than 10 GB within a second and the
export could end the program; it now takes 2.1 GB, window included, and 2.3 s for 3 s of movie.
What is computed on the processor has its own share, 3 GB, for all the movies made at once (`export::render_coded`,
`Node::working`): the effects work at the size of the source, however small the result. And a plain color, the
background of every title, is no picture at all (`VideoSource::plain`): it was one of 33 MB for each instant of a motion
blur and each frame made at once, 14 GB for one edit with titles sent to another program, 1.3 GB now, in half the time.

The preview does the same (`preview.rs`). The frames it keeps ready around the cursor hold in a
sixteenth of the computer's memory (512 MB to 2 GB), and those it renders at the same time in an
eighth (1 to 4 GB), wherever they are (§ 5.1), counted from the size of the project and the quality
chosen: 150 frames and 8 at once in HD, some 60 frames in 4K with 32 GB, 15 in 8K. An 8K project at full
quality takes 4.3 GB instead of 10 and more.

**What the encoder takes** (`yuv::Coding`). The engine that rendered a frame also turns it into the
samples of its encoder: Y'CbCr with the colors halved, in 8 or 10 bits (`nv12`, `p010`, `p210`). On
the GPU, `yuv_out.wgsl`; on the CPU, the same computation (tested one against the other). The chroma
is reduced by a cubic across and an average of two lines, with the siting players expect. An odd
size is made even by doubling the last column or line, instead of a black edge.

**What is transparent** (`Coding::CLEAR`). WebM (VP9), ProRes 4444 and PNG can keep it. The frame is then turned into 16-bit R'G'B' with
its opacity, the colors no longer multiplied by it: the format does the rest. The output has no background to begin with, so nothing
has to be keyed. When the frame under the cursor has no transparent pixel, the window says it before an hour is spent on the movie. WebM hides
its opacity in a second stream that FFmpeg's own decoder does not read: ours asks for libvpx when the file says it has one.

**Formats to go on editing** have a grade instead of a quality (`Grade`): the five of ProRes, the five of DNxHR (LB to 444), 8 or 16 bits for
PNG. What the project needs decides first: transparency takes 4444, HDR takes 10 bits. The window says what a minute weighs, computed from
the size of the picture, and the tests compare it with real files.

**Several sounds** (`parts`, `render_audio::of_tracks`). Each bus, or each track, can have its own sound after the mix. A part is the mix with the
other tracks left out, not muted: it goes through the same buses, the same reverb and the master bus, and what lowers the music still hears the
voices. Added up, the parts are the mix to the rounding (without a limiter on the master). They get the gain of the mix when it is
brought to a loudness. In a movie they are tracks with a name, and only the mix is played by default; for a sound alone they are files.

**Six channels** (§ 4.2) stay six in every format but MP3 and GIF: AAC, AC-3 if asked (it is what goes through the cable of a television),
Opus, PCM and FLAC. A test writes a pitch for each speaker in each of them, and finds it back in its place. A movie that has to fit in a size is
in stereo: the picture needs the room.

**Who encodes** (`rveg_media::cards`). *Fast*: the graphics card, NVIDIA (NVENC), AMD (AMF) or Intel
(Quick Sync); *Best*: the processor (x264, x265, SVT-AV1; always, for ProRes). A card is not taken
at its word: each is asked once to encode a few frames with the very settings of an export, first the
best ones, then plainer ones for older models; the window does it in the background. If a card
refuses a movie (wider than 4096 pixels in H.264), the next encoder takes over by itself (pictures
below 144 pixels go straight to the processor: AMD's HEVC never ends on some of them), and the
window says who encoded. `RUSTYVEG_CARD=amd` (or `nvidia`, `intel`, `none`) keeps to one, to test.

**One quality for all** (`encode::level`). Each encoder has its own scale; the setting is x264's CRF,
and gives the same picture whoever encodes. Matched on a 1080p sequence of photos moved slowly,
whipped and shaken, with grain and titles (VMAF, mean and worst 5 % of the frames):

| At 18 | Size | VMAF | Worst 5 % |
|---|---|---|---|
| H.264, processor / NVIDIA / AMD | 38.7 / 34.7 / 38.2 Mb/s | 98.7 / 98.4 / 98.7 | 93 / 89 / 93 |
| HEVC, processor / NVIDIA / AMD | 24.3 / 27.3 / 29.5 Mb/s | 98.1 / 98.1 / 98.4 | 90 / 88 / 91 |
| AV1, processor / NVIDIA | 23.2 / 26.4 Mb/s | 98.3 / 98.0 | 89 / 85 |

What came out of it: without a ceiling of our own, NVENC silently keeps to about 20 Mb/s in Full HD and
spoils what moves; its adaptive quantization and lookahead lowered the score at the same size, so
they stay off; AV1 is always in 10 bits. Levels are those devices read (4.1 for a Full HD H.264).
**Not tested for lack of the hardware:** Intel, and AV1 on AMD, which follow their makers' scales.

**Measurements** (RTX 5070, Ryzen 9 9900X; one clip to 1080p, 30 fps, sound included):

| Source | Before | Fast | Best |
|---|---|---|---|
| 1080p 60 fps H.264, 40 s | 42 fps | 305 fps | 78 fps |
| 1080p 60 fps H.264, 10 s | 27 fps | 262 fps | 82 fps |
| 4K 60 fps H.264, 10 s | 15 fps | 119 fps | 75 fps |
| 4K 60 fps H.264, 40 s, to HEVC | | 115 fps | |

**What comes out** (`rveg_engine::order::Order`). A movie, a GIF or the sound alone; the shape and the
size of its picture, its frame rate, what it may weigh. The picture is not made at the size of the
project and stretched afterwards: `Quality::scale` goes above 1, the sources are read as finely as the
output needs, and what has no pixels of its own (titles, solids) is drawn at that size. Another shape
is one more `Node::Place` at the end, whole over blurred or black edges, or filling the frame. Another
frame rate, or SDR out of an HDR project, is a copy of the project with other settings. The CPU and
the GPU are tested one against the other on all of it.

**A movie that fits** (`rveg_media::convert::fit`). First exported at a high quality: if it is under
the limit, it is the result. Otherwise it is encoded again from that file, at a constant quality looked
for from one attempt to the next, until it uses most of the room without ever going over. An average
bitrate would be the usual way, but no encoder keeps to it on a short movie: x264 in two passes, asked
for 10 Mb/s over 6 s, gave 29. When the quality drops too low, the picture gets smaller, then loses one
frame in two: at 1 Mb/s, 540 lines score 85 (VMAF, back at 1080p) where 1080 lines score 70. A file over
the limit is never delivered: if even the smallest picture is too heavy, the export says so.

| Source | Limit | Result | VMAF | Time |
|---|---|---|---|---|
| Photos moved and shaken, 1080p 30 fps, 6 s | 3 MB | 2.78 MB, 1080p | 92.5 | |
| | 1.5 MB | 1.49 MB, 900p | 88.6 | |
| | 0.75 MB | 0.74 MB, 540p | 80.9 | |
| Action, 720p 60 fps, 10 s | 5 MB | 4.73 MB, 720p | 90.5 | |
| | 2.5 MB | 2.25 MB, 720p | 84.4 | |
| Recording, 1080p 60 fps, 40 s | 20 MB | 19.2 MB, 1080p | | 19 s |
| | 10 MB | 9.2 MB, 720p | | 37 s |

**GIF** (`convert::gif`). From a movie twice as large, with one palette for the whole and a pattern of
dots that stays still, so that only what changes is written again. The conversion to RGB is the exact
one: with the default of FFmpeg, a pure green came out at (45, 252, 21). Rates are those a GIF can
keep, which counts in hundredths of a second.

**Given up**, an export stops at once: no frame is begun any more, the trial of the encoders ends, and a watch
ends FFmpeg even while it is given a frame or finishes its file (`export::Guard`). The editor closes the same
way: its windows go first, then it ends what is under way, out of sight.

**The file** is written beside the one asked for, and takes its place at the very end: a canceled
export leaves the former one alone. If that one is open elsewhere, the new one goes beside it.

**What is said beside the picture** (`rveg_media::words`, `rveg_engine::chapters`, `subtitles::streams`). The chapters are the markers that
have a name, all of them or those of one color; the start of the file is one too, under the name of the marker before it. The subtitles that
leave the picture go in the file, one stream for each track, with its language, or in SubRip files beside it: the project that is
drawn is then a copy without these clips. FFmpeg reads both from files of a moment, deleted with the export.

- MP4 and MOV hold `mov_text`, WebM holds WebVTT. The name of a stream is `handler_name` for the first two and `title` for the last: both are
  given. The first one is shown by default.
- Chapters are counted in samples of the sound, which every format keeps exactly. `-map_metadata -1` must not be used with
  them: the titles of the chapters go with the rest. M4A and MP3 hold some, WAV and FLAC none.
- YouTube wants them in the description, from 00:00, three at least, of ten seconds or more
  ([its rules](https://support.google.com/youtube/answer/9884579)): it ignores them all otherwise. What is too short is left out,
  and it is said. A start that was only added gives way to a chapter that comes within ten seconds.
- A subtitle file that is there is replaced if it was written with the movie of that name, at the same moment. If not, someone wrote or
  corrected it: the new one gets a number.

**Its name** (`export_names`, `export_file`). After the name of the project come the pieces that were asked for, always in the same
order: the site, the date and the time as recording programs write them, the size with the frame rate, the format. They are worked
out when **Export** is pressed. A name given in the dialog is taken whole, for that site only. A file for each marker that lasts is as many exports in
the queue, of the same copy of the project.

**The window** (`export_ui`, `export_presets`, `export_queue`). On the left what the export is for
(video file, YouTube, upright sites, Discord, GIF, sound) and the user's own presets; on the right a
small picture of the frame at the cursor in the shape it will have, which is dragged to choose what is
kept, and the settings, remembered for each place (`exports.json`). Each export asked for joins a queue
with its own copy of the project; they are made one after another while editing goes on, the bar at the
bottom of the editor says how far they are, and closing the editor asks before giving them up. What the
sites ask for was looked up in December 2026: Discord takes 20 MB without a subscription (10 before
August 2026), YouTube encodes better what comes in 1440p or more, Shorts stop at 3 minutes.

**To do.** Rendering on the GPU from the command line; measured MaxFALL; an enlargement sharper than
bilinear.

### 5.4 The bench: what breaks, found before people find it

Tests check what someone thought of. The bench does what nobody thinks of, at random and for hours;
the same seed always gives the same session, so a failure can be replayed.

- **A robot in the engine** (`rveg-engine/tests/robot.rs`) knows every operation the editor can ask of
  a project and throws them one after another, at instants chosen to hurt: on the edge of a clip, a
  tick beside it, before zero, an hour away. After each one the project must still make sense; every
  few, a frame and a stretch of sound are rendered and must hold only numbers; the project is saved,
  read again, undone to its beginning and redone.
- **Damaged projects** (same file): values of a project file are removed, exchanged or made absurd,
  the file is opened, and the robot goes on editing it.
- **Damaged media** (`rveg-media/tests/damaged.rs`): 27 kinds of files cut short, emptied, with holes,
  changed bytes or a wrong name, pictures of one pixel, sounds of three samples, names that a command
  line would misread. Each must open, or say why not in words, within a minute.
- **A robot in the real editor** (`rustyveg-app/src/robot.rs`, `RUSTYVEG_ROBOT=SEED,MINUTES`) clicks,
  drags, types, turns the wheel and drops files, about 1,000 gestures a minute, on the GPU. It aims at
  the widgets that egui knows of, menus and windows first. It cannot reach the rest of the computer:
  its window is off the screen and silent, its settings, caches and exports are in a folder of its
  own, and file dialogs, links and File Explorer (`outside.rs`) answer from that folder or not at all.
  Now and then it gathers its project in a folder (§ 5.11), or opens one that was gathered, and exports
  it to another program (§ 5.9), to the empty CapCut folder of its own included, while it goes on editing.
  Its log holds each gesture before it is made, and notes every frame longer than 0.7 s.

- **Thousands of clips.** One command can make ten thousand (two hours of music cut on every beat).
  What changes many clips never looks each of them up in the tracks: `edit::with_groups` goes through
  the project once, and `edit::Aside` keeps in the tracks only the clips at hand. Laying two hours of
  clips on the beat takes 40 ms instead of 20 s.

A short session of the first three runs with the tests (`cargo test`), timelines made, nested, opened and
deleted included. For hours:
`RUSTYVEG_ROBOT_MINUTES=480 cargo test --release -p rveg-engine --test robot -- --nocapture`.

**The editor filmed** (`film.rs`). An automated capture (`RUSTYVEG_CAPTURE`) plays a script of the mouse and the
keyboard (`RUSTYVEG_SCRIPT`), one step per frame, in a window that nobody sees. With `RUSTYVEG_FILM=FILE,FPS` it
is filmed from the step `roll` to the step `wrap`: the three videos that present the editor are made this way, then
edited with it. A screen recorder would have needed the screen, would have shown a 4K window at the pace the card
can draw it, and would have missed or doubled frames. Here time belongs to the film: the interface and
`playback::clock` both move forward by one picture at each picture, whatever it took to draw, to decode and to
write, and a picture whose preview is not ready is drawn again before it is taken. An animation, a double-click
and the playback therefore last in the film exactly what they last on the screen.

### 5.5 Several timelines, one inside another

A project may hold several timelines (`rveg_engine::timelines`), and a timeline may be a clip of another
one, up to 8 deep (`rveg_engine::nested`).

- **The project is the timeline that is open.** What edits, draws or plays a project goes on without
  knowing that there are others: those wait in `Project::timelines`, each shared by the states of the
  history that did not change it. Opening one exchanges it with the open one (`timelines::go_to`). That is
  not an edit: an undo goes back to the timeline where its edit was made, and every timeline keeps its own
  cursor, region (`document::View`), zoom and scroll.
- **Each timeline is a media** (`MediaSource::Timeline`), which has its name. So its clips have nothing
  special: speed, Pan/Crop, effects, transitions, crosses, cuts all work. A timeline that would end up
  inside itself is refused wherever a media can be placed (`Project::can_place`).
- **Its size is its own**, with its motion blur, its output effects and its master bus; the frame rate, the
  sample rate and HDR are those of the project. That is how a vertical version lives beside the wide one.
- **Rendering goes through it.** The graph of a frame (§ 5.1) contains that of the timelines inside it. A
  clip zoomed in reads its sources at the size it needs, slow motion computes the very instants between two
  frames, and the motion blur of the project sees what moves inside. The CPU and the GPU have nothing to
  learn. A timeline shown as it is, over nothing, gives its own layers to the stack above it.
- **Its sound** is rendered by blocks, the last twenty seconds are kept, and each place it is played from
  has its own renderer, begun early enough for the tail of a reverb to be there.
- **Nesting keeps what one sees and hears** (`timelines::nest`): the clips go inside with the levels,
  mattes and effects of their tracks, and the clip that takes their place goes on a track of its own when
  theirs would change it. A blend mode they share becomes that of the clip. `unnest` puts them back, unless
  the clip was given something that would be lost.
- *What only reads frames* (thumbnails, tracking, matching of colors) sees an ordinary source.

Measured: an 18 s montage, flat then nested, gives the same movie to the last bit, at the same speed. Two
hours made of 10 timelines of 200 clips take 4 ms per displayed frame, whether playing, zooming or dragging.

### 5.6 Cameras of the same moment, by their sound

Several cameras and a recorder that ran at the same moment heard the same thing. `rveg_audio::align` finds
where two recordings belong, and `rveg_engine::same_moment` puts the clips there.

- **First roughly.** Each recording is reduced to what changes in each band of its sound, a few numbers per
  hundredth of a second, which neither the level nor the tone of a microphone alters much. Pieces of the
  shorter one are looked for in the longer one (cross-correlation), and the places that several pieces agree
  on are kept, along a line: its slope is the difference between the two clocks.
- **Then to the sample.** For the best places, dozens of short excerpts are compared on the sound itself,
  whitened, so that an echo louder than the direct sound does not win. Two devices never run at exactly the
  same speed: over an hour, 30 parts per million are already 0.1 s, so the slope is measured too.
- **Rather nothing than a wrong place.** The score is compared with what chance gives, near and far. A place
  that is no better than another one (a loop, the same song twice) is refused, and the clip stays put.
- **Every pair is compared**, and the strongest links are used first: two cameras too far apart to hear each
  other meet through the recorder. Clips of the same recording already know their places by their media time.
- **On the timeline**, the edges stay on frames and the content is moved by what is left, less than a frame.
  A clock that differs becomes the speed of the clip when it matters (more than 10 ms over the clip), and
  that speed is played without the time stretching of the slow motions, which nobody would want there.
- **A multicam timeline** (`same_moment::multicam`) is an ordinary timeline (§ 5.5): a track for each camera,
  the numbered files of one camera on the same track, one sound heard and the others muted.

Measured on synthetic rooms (echoes, noise, a phone that crackles) and 930 pairs of recordings: no wrong
place. From 10 s of sound in common, 99% are found when the noise is not louder than the sound, all from
20 s; the error stays below 0.2 ms. Two recordings of 48 minutes are compared in 0.2 s.

### 5.7 From one camera to another

A clip of a timeline can show a single track of it: `VideoEvent.camera`, the identifier of the track
(`rveg_engine::cameras`). That is all a multicam clip is. Nothing is copied: a camera that is graded or
reframed in the timeline is so in every piece that shows it, and every tool works on those pieces as on any
clip.

- **The cameras** are the tracks with something filmed on them, neither muted nor a matte. What has no camera
  (titles, adjustments, a logo above) is seen whichever is chosen. A clip without a camera shows its timeline
  as it is, as before; a camera that is gone counts as none.
- **To cut** (`cut_to`) is to split the picture and its sound at the cursor, like `S`, and to change the camera
  of what follows, up to the next cut. Two pieces that come to show the same camera are joined again, but only
  if splitting the result would give them back exactly: nothing that was set on one of them is ever lost.
- **The wall** of cameras (`cameras_ui`) is a preview of its own, of a project made for it (`cameras::wall`):
  one track per camera, each one the clip of the timeline with that camera, placed by Pan/Crop in its cell. Its
  frames are those of the *timeline*, not of the montage. So a cut changes nothing in what it shows: what was
  rendered ahead stays good, and playback goes on without a jump.
- **While it plays**, only the wall is rendered (and the montage where it has no cameras, or when it is shown
  beside). A cell is read at its own size, from the original or from its proxy (§ 5.2).
- **From clips already on the tracks** (`gathered`): they go inside a timeline, one sound is heard, and the clip
  that takes their place shows the first camera that films.
- A project with a camera chosen is written as version 3 (§ 6).

Measured with four cameras at 60 fps, cutting from one to another while it plays (Ryzen 9 9900X, RTX 5070): 9
pictures in 10 are ready in time from the first second, in Full HD H.264 as in 4K with its proxies, those of the
first instant being the missing ones. Before pictures were read at the size of a cell, 4K with proxies had almost
none. Without proxies, four 4K videos are more than the processor decodes: 3 in 10, the sound never waits.

### 5.8 Clips dot for dot

A picture that already fills the frame dot for dot, as most clips do, is no longer resampled by Pan/Crop:
the same picture, and exports computed on the processor are 17% faster.

### 5.9 Edits of other programs

`rveg_engine::exchange` opens the files other editors exchange: the XML of Final Cut Pro 7, which Premiere,
Resolve and Vegas write, that of Final Cut Pro (`.fcpxml`), edit decision lists (`.edl`) and OpenTimelineIO
(`.otio`), and writes them all. The projects of CapCut, which imports none of these, are read and written too: they
are plain JSON. No other project file is.

- **One description for all.** Each format has its reader (`fcp7`, `fcpx`, `edl`, `vegas`, `otio`, `capcut`), and all give the same
  `Edit`: tracks, clips, where they come from, their speed, frame, fades and volume. `build` alone turns it into
  a project, so a gap in one place is a gap to fill once.
- **What the files leave unsaid is asked to the media.** Every file is probed, several at a time, while a window
  shows how far it is. Its size gives the scale of a picture, its timecode the place of a clip in it, its rate that
  of a list that does not say its own. An EDL is read again when its media prove its rate wrong.
- **Files that moved** are looked for next to the edit, in its folders and their sub-folders, by name, then by name
  without extension since lists often leave it out. What is not found keeps its clips, which wait for it.
- **Nothing is lost in silence.** The effects of a program belong to it: they are left out, and `Report` says so,
  with their names. The same goes for titles without their look, transitions replaced by a crossfade, clips that
  were turned off. A window shows this list once, after opening.
- **In place of twins, one clip.** These formats write a stereo sound as two clips on two tracks. They are put
  back together; a sequence placed in another becomes a timeline in a timeline (§ 5.5), and the angles of a
  multicam clip its cameras (§ 5.7).
- **Saving never touches the edit**: it proposes a project of the same name, in the same folder.

Going the other way uses the same description:

- **One names the program, not the format.** `program` knows what each of them opens, how one opens it there, and
  what each format can say (`Skills`). `send` does the rest; `send_ui` is its window, and one goes on editing meanwhile.
- **What a format cannot say is rendered, clip by clip** (`bake`). Each such clip becomes a file that looks and sounds
  the same, just as long as the clip, with its transparency (ProRes 4444) when something shows beneath. The other clips
  stay the files they are. Then the project so changed is described, and what is left out is only what one chose to leave.
- **Three are made at once** (`export::together`): each one spends most of its time waiting for a file or for the
  encoder. The first failure stops the others, and nothing of what was made stays.
- **`clips` is for any program at all**: a finished video for each cut and the sounds beside, which need nothing but
  to be put one after the other.
- **`describe` makes the `Edit` of a project, the writers only spell it** (`write_fcp7`, `write_fcpx`, `write_otio`,
  `write_edl`, `write_capcut`). What stays behind is counted in `Left`, and a window shows it after the export.
- **What Rustyveg computes becomes plain data.** Attached and tracked things get keyframes (`settled`), a multicam
  clip becomes cuts between the files of its cameras, a loop becomes as many clips as it has turns. Curves are
  reduced to the few points that stay within a tolerance one cannot see.
- **Handles are found again, not copied** (`bends`). CapCut says how large a picture is, we say what part of it is seen: a zoom
  drawn by one cubic here is not one there. For what goes to CapCut, the movement is sampled at every picture and at its own
  keyframes, then the two handles of each part are looked for (the best heights for given instants are a small linear system,
  the instants a search in two dimensions). A part that no curve says within the tolerance is cut where both sides are best said. What
  is opened goes through the same search the other way, so a zoom that grows evenly there grows evenly here too. Final Cut Pro's files
  have no handles: there, the points stay. Measured on a 1080p film exported by CapCut 10.1:
  the place within a pixel of ours, the size within four, less than one on average.
- **What grows in CapCut says its width and its height**, with "one size for both" off, even when they are the same. With that box
  on, CapCut takes the width of each keyframe and leaves the height at 100 %: the picture is stretched.
- **A sound in mono is turned up by 3 dB for CapCut**, and down when one of its projects is opened (`MIDDLE_DB`). It gives each side 0.707 of it,
  as the resampler of FFmpeg that it comes with does; here, it is heard as it is. Measured on a film exported by CapCut 10.1: 3.03 dB. Premiere Pro is
  said to do the same: not measured, so not made up for.
- **Clips that overlap** are crossfades in those programs. When they are something else, they go to a track above.
- **Speeds that change** are written as Final Cut Pro 7 does, by the picture shown at each point.
- **An EDL holds one video track and two sounds**: each other track has its own list beside the first one. A file of
  the same name that is not one of ours is never replaced.

A CapCut project has no public format, and what one version writes another may refuse. So nothing about the version is
invented: `write_capcut` takes the newest real project of the folder as its model, keeps the names and the kinds of
its fields, empties what they say, and fills in ours. Without any, a small one that is known to open is used. What the
fields mean was measured by comparing the pictures of CapCut with ours: its times are those of the media, a scale of 1
fits the frame, and the size of a text is that of a line of its font, for a frame of a given width whatever its shape.
CapCut only looks for new projects when something is added to its folder, so a sign is made there once all is written.

These files come from anywhere: a test damages samples of each format, thousands of times on every run, and asks
that each result be refused or make a sound project. The robot that edits at random (§ 5.4) also writes what it made
and opens it again. An edit of 20,000 cuts opens in a second, once its media are known, and is written in less.
`rustyveg-render EDIT.xml --save PROJECT.rveg` does the same without a window, and `PROJECT.rveg --for PROGRAM --save
EDIT` the other way.

### 5.10 A big project, tidied: takes, folders, search

**Takes** (`rveg_engine::takes`, `takes_ui`). A clip may hold several versions of what it shows.

- *The clip is the take that plays.* The others wait in `takes`, each with what depends on its picture: its media,
  the moment it starts at, its camera, its framing, its stabilization, what the masks followed in it. The rest
  (length, speed, fades, transition, effects, colors, volume) is that of the clip and stays when the take changes.
  So nothing that draws, plays or exports a clip has to know about takes.
- A take remembers how much later than the playing one it starts, not where: the clip can be trimmed, cut or
  slipped, and all its takes go on from the same moment.
- The picture and its sounds change together: `family` finds, in a group, the sounds that go with a picture.
- `stack` makes several clips the takes of the first; `spread` gives each a track of its own again, below the one
  that plays, which stays in sight.
- A media that only waits in a take counts as used: it is neither offered for removal nor lost when saving.

**Folders of tracks** (`rveg_engine::folders`, `timeline/tracks.rs`). A track carries the identifier of its folder,
and the tracks of a folder always follow one another: `settle` keeps that true after each edit, so no list of
tracks has to be kept beside the tracks themselves.

- *Open or closed is a view*, not an edit: it is kept with the cursor and the zoom (`document::View::closed`), saved
  with the project, and undo does not touch it.
- Muting a folder remembers which of its tracks were muted before, and gives that back.
- `Timeline::layout` alone says where the lines are, folders included. Clicks, drags and drawing all read it, so
  what is hidden in a closed folder can never be grabbed. A closed folder draws its clips in small.

**Search** (`rveg_engine::search`, `search_ui`). `find` reads the project as it is: names of clips, words of titles,
effects under their name in the language of the interface and in English, takes, words that were heard, markers,
tracks and folders, on all the timelines. Accents and capitals do not count (`folded`). It keeps no index, which
could be wrong. The answers come in the order of the time, those of the open timeline first, and what was found
stays lit on the timeline while the rest dims.

### 5.11 A project and all its files, in one folder

`rveg_engine::gather` copies a project with what it needs, to keep it or to go on with it on another computer
(`gather_ui` is its window): `Media/`, `LUTs/`, `Fonts/`, and the project, which names them all from its own folder.

- *Nothing is touched*: neither the project that is open, nor its files, nor a folder that exists. The copy goes in a
  new folder; if it is stopped, or if the disk is full, that folder is removed.
- `look` finds the files (media, waiting takes, LUTs, fonts of the titles) and what is
  missing; `plan` says what goes in the folder and what it weighs, before anything is written.
- A file that cannot be copied is reported by name, and the copy goes on; the project still points at where it was.
- It works on the project as it was when it was asked for, in a thread of its own: editing goes on meanwhile. Closing
  the editor asks first, then waits until nothing half-made is left.

**Only what is shown.** Of an hour of recording, the moments that the timelines use can be kept alone, with a few
seconds around (`rveg_media::copies::copy_parts`). The packets are copied by FFmpeg, never encoded again, and *every
picture and every sound stays at its own time*: no clip, speed, keyframe or mask has to be shifted, and undoing works
as before.

- The parts are read with the concat demuxer from a second before each, since the first pictures after a key picture
  may need earlier ones, and written in a Matroska file, which allows holes. Both ends of the file are kept: they say
  when it starts and how long it is. Parts less than 12 s apart are joined.
- *The copy is checked before it is used*: the same size, rate, colors and tracks, the same pictures (compared one by
  one at the start, in the middle and at the end of the parts), the same sounds within a millisecond. If anything
  differs, the file is copied whole, and the report says so. This happens with transport streams, fragmented MP4 and
  AVI.
- A file under 20 MB, or of which most is used, is copied whole.
- Measured on an edit of eight clips from six recordings (H.264 with the uneven frame times of game recorders, HEVC,
  MP4, MOV and MKV): the 1,800 exported frames are identical to those of the original project.

**A project that has moved.** A path written from the folder of the project is found from wherever the project is.
What is imported later from that folder is written the same way (`as_written`). When such a project is saved elsewhere,
its paths follow, those of the undo history too (`Document::save_as`), and are put back if the save fails.

**Fonts.** `rveg_video::font::come_with` adds the fonts of the `Fonts` folder of a project to those of the computer
while the editor runs; an installed font of the same name wins. Nothing is installed in Windows. The window reminds
that a font may have a license.

### 5.12 The AI engine

`rveg_ai` runs AI models (ONNX graphs) for the tools of 0.11. A model may ask the driver of the graphics card for
something it cannot do, or take all the memory: it never runs in the editor.

**A process of its own.** The editor starts its own executable again (`--ai-engine`, looked at first in `main`), so that
both are always of the same version. They talk through pipes: a line of JSON, then the raw numbers. The engine knows
nothing of the tools; it loads a model, runs it, and keeps its outputs on the graphics card for the next model when it
is asked to. What to run, and in which order, is decided on the editor's side (`Engine::work`).

- It is started when there is work, by one tool at a time, and ends after a minute without any, or with the editor. The frames
  of slow motion have an engine to themselves (`between::Finder`): someone waits for them, while a cut-out lasts.
- *It falls*: the work is started again in a new one. It falls twice on the graphics card: the processor does the work.
- *It no longer answers*: it is ended after three minutes on the same request.
- *The driver of the card starts again*, because another program crashed it or held it too long: what is read back can then be
  zeros, while DirectML says that all went well. So the engine asks DirectX about the card after each run
  (`adapters::Card`), and falls if it was reset. An answer full of zeros is asked once more.
- *It is stopped*: at once if it can, otherwise the process is ended after two seconds.

**Which libraries.** ONNX Runtime 1.24.4 with DirectML 1.15.4, which works on any DirectX 12 card, NVIDIA, AMD or Intel,
for 26 MB. CUDA only knows NVIDIA cards and weighs up to 460 MB; the WebGPU module of ONNX Runtime could not build its
shaders on the test machine. The C interface of ONNX Runtime is called directly (`ort.rs`), without a crate.

They ship with Rustyveg, in the folder `ai-engine` beside the editor: nothing to download, nothing to turn on. DirectML is
free of charge but not open source; Microsoft's terms allow it in an application for Windows, and the `README.txt` of the
folder names the terms of each file. `packaging/ai-engine.ps1` makes that folder: it takes both libraries from the package
that Microsoft publishes, whose fingerprint it checks, and adds the C++ runtime they need, which Windows does not have by
itself. It also makes the files of the models (§ 5.13 to § 5.15). `package.ps1` calls it; after building from the sources, call it
once, or do without the AI tools.

**The preview first.** The graphics card serves the programs in the order of their priority
(`D3DKMTSetProcessSchedulingPriorityClass`). The engine is always behind the others, and while the video plays or the
mouse and keyboard are in use, it only has what they leave (`Engine::give_way`). It is told in the middle of its work.
With a card kept fully busy by another program, that program keeps the speed it has alone (9.4 s for a piece of work that
takes 17.2 s when both are equal). Exporting a 4K edit takes the same 4 s with or without the engine at work.

**Checks.** `rveg_ai::check` runs two small models whose answer is known, one fed by the other: this is the **Try it** of
the menu. `tests/engine.rs` makes the engine fall, freeze, answer late, print anything, and be stopped. `rustyveg --try-ai`
does the same check from the command line: the release is only published if the installed copy passes it.

### 5.13 An object cut out with one click

Someone clicks a person, a car or a weapon in the preview: its outline is found, then followed over the whole clip, and the
tracks beneath show around it. The model is SAM 2.1 (tiny), by Meta, under the Apache 2.0 license.

**What the model does, and what the editor does.** SAM 2.1 is four graphs: *look* at a picture, *find* the object in it,
*keep* what is worth remembering of it, *recall* that in the next picture. They come from a public ONNX export. What makes
them follow an object, the memory of the pictures before, is `rveg_ai::cutout`: a picture or two clicked on, the last ones
where the object was found, and what it looked like in the last fifteen. The model learned to remember six pictures; three are
enough. All of that stays on the graphics card from one graph to the next (`sam.rs` changes the graphs for it); only the masks
come back.

**Following is one graph.** Most of the time goes into each place of the picture asking each place remembered. So:
- Two of the pictures remembered keep all their places, 64 × 64: the nearest one clicked on and the last one. Without the first,
  one of two people cut out together is soon lost; without the second, the outline gets rough once the click is far behind. A
  third one, clicked on as well or the one before the last, has a quarter of its places, each worth four.
- *Recall*, *find* and *keep* are joined in one graph, `follow`, always of the same sizes (what is not there weighs nothing), so that
  DirectML prepares the whole of it once. What the pictures ask each other is written as `MultiHeadAttention` of ONNX Runtime,
  the turning of each place as two products.
- The next picture is asked for while the outline of this one is on its way back (`Job::ask`), so that the card never waits.
- The way back starts without a pause: the pictures around the click are kept for it, and its first ones are read during the
  last second of the way forward.

The masks are the same as before at 99.8 % on average. On pictures made for it, whose outline is known (people pasted over others, one
or two at a time, up to 8 s), it is as right as before, within 0.7 %.

**47 MB instead of 165.** `rveg-ai-pack` writes four graphs in one file (*look*, *find*, *keep*, *follow*): the weights on 8 bits, with a
scale for each number they give, once when several graphs have them, and only the parts that are used. The engine makes whole models of
them again when it reads the file, in 16 bits for a graphics card, in 32 bits for a processor. The file ships in the folder
`ai-engine`.

**What one click means.** The model answers with three masks: the whole of something, a part, a detail. The whole comes first,
even when the model is surer of a part: a person, before their coat. A right-click goes to the next one. A frame drawn
around the object has one answer only.

**A part more, or a part less.** Once an object is cut out, a click on what is not of it adds a part, a click on what is takes one
away; a frame does either. The model was taught to correct a mask with more clicks, but its memory of the object is so strong that
such a click hardly changes anything. So the click is looked at alone, in a picture without memory, and what it means is joined
to the outline that is known, or cut from it (`cutout::combined`): only what is of one piece with the click, and without the slit
that two outlines leave where they meet. To take away, the part that the model is surest of comes first, and what is nearly the
whole object last.

**Lost, and found again.** For each picture, the model says how sure it is that the object is there. Below a threshold it is
hidden, and that picture is not remembered. It takes much more to believe that it is back than to believe that it is still
there: after a cut, something else may look a bit like it. Less is enough when it looks like one of the last three pictures of it
(`Memory::believes`): someone who comes out from behind a pillar is known again sooner. What it looked like where it was
clicked does not count, or someone else would take its place after a cut. The masks are then tidied: specks and pinholes go away.

**In the project.** A mask is a grid of 256 × 256 values. What is kept is its outline (`rveg_core::outline`): on which side
each point is, and where the outline passes between two of them, written with an adaptive arithmetic coder. That is about 380 bytes
a picture, 30 pictures a second at most: 150 kB for 10 s. Like a cross, a cutout belongs to the *media*, by the numbers
of its pictures: cutting the clip, changing its speed or copying it breaks nothing. Rendering needs neither the engine nor the
model.

**Drawn as a window.** A window of kind `cutout` is one more shape of the masks (§ 4.5) and of the color layers: softness, expansion,
inversion and combinations work as with the others. It reads how far each place is from the outline (`Figure`), so its edge
is as sharp in 4K as in the preview. Between two outlines, the distances are mixed. The processor and the graphics card give the
same pictures (`gpu::tests`). *Smart edge* stays at 0 on such a window: the outline is already on the subject, and settling it by
the colors eats into faces.

**While it works.** The object is followed forward from the click, then backward. The pictures are read ahead, squashed to
1024 × 1024 without going through the colors of the preview. What is found enters the project every two seconds, inside the step
of the history that made the cut-out: undo takes everything back at once. A clip made longer has its object followed on by itself.

**What is corrected in a picture goes to the others.** An object is known by its outlines alone: a picture whose outline is
right is given to the memory as if it had been clicked there (the masks that follow are the same at 99.6 % or better). A
correction is one step of the history. It keeps the change in the picture where it was made (`Shown::changes`) and how far it was
carried (`Shown::carried`), so that it goes on after a pause, an undo, or in a project opened again. Followed both ways from there
(`cutout_work::Walker`):
- An outline that is the same but for its edge (`Outline::is_like`) stays as it was. After eight of them, pictures are skipped,
  up to fourteen at a time, until something differs again: then it goes back to the last one that was right.
- In another picture where the object was shown, what was changed there is done again on what is found. When something else
  altogether got there, what was shown holds and the way ends.
- Out of sight for who only knows the new picture, after a cut for instance: the outlines found from the others stay, unless
  they were just seen to be around something else.

The engine does one thing at a time. When the mouse asks what is under it, following stops after the picture in hand and goes on
when the mouse has rested for 0.6 s.

| Measured on an RTX 5070 | |
|---|---|
| The engine started and the models read, once | 0.9 s |
| A picture looked at when the mouse arrives, then each move of the mouse | 15 ms, then 6 ms |
| A picture followed | 33 ms |
| A 10 s clip at 60 pictures per second, 1080p or 1440p, from the click: right after the engine started, then later | 10.1 to 10.6 s, then 9.7 to 10.4 s |
| The same clip before following was one graph | 13.1 to 14.0 s, then 12.6 to 13.4 s |
| A picture followed on the processor (Ryzen 9 9900X), and on the small graphics chip inside it | 0.9 s, 2.9 s |

Tried without success to go faster: fewer remembered pictures loses thin slivers of a subject almost hidden; only one picture with
all its places, whichever it is; four places in one inside *look* (1.4 ms less, but it takes a coat without its sleeves, and loses
one of two people more often) or where a picture asks itself; `MultiHeadAttention` inside *look*, and two or four pictures at a
time, are no quicker.

**Checks.** `tests/cutout.rs` (ignored: it needs the models) measures it on pictures given to it, corrections included. The outlines,
what a click adds or takes away, the order in which corrections are carried, the object on a clip that is cut, sped up, reversed, reframed or stabilized, and the undo steps have ordinary tests.

### 5.14 Slow motion made by AI

Where a slowed-down clip has too few frames, RIFE 4.25 (by hzwer, MIT license) says what is between two of them.

**The network finds, the editor moves.** RIFE ends by moving the points of both pictures and mixing them, with nothing added
after that. So its graph stops one step before: for each place of the new picture, where it comes from in one picture, where in
the other, and how much of each (`rveg_ai::between`). `rveg_video::between::Ways` then moves the points of the pictures
themselves, on the processor or in the `between` kernel. The network sees 8 bits a color; the picture keeps its
full depth, its HDR and its transparency.

**A graph of our own.** The author publishes the weights as a PyTorch file. `rveg-ai-pack between` reads that file without running
anything in it (`rife.rs`: a zip whose tables are found by name), and writes the graph around them: 23 MB become 5.8, with
weights on 8 bits, like the cut-out. Positions stay in 32 bits on the graphics card, and the points are read in 32 bits: the
sampler of DirectML 1.15 gives numbers that are none when the picture is in 16 bits and the positions in 32.

What was tried, on 8 pairs of a film (one picture of two taken away, then made again) and 14 of a game at 600 frames per second;
nearness to the true picture, in dB and in likeness (SSIM):

| | Film | Game |
|---|---|---|
| Optical flow | 29.5 · 0.904 | 28.7 · 0.870 |
| RIFE, one place for 2 × 2 points, weights on 8 bits: **kept** | 31.4 · 0.932 | 29.1 · 0.875 |
| The same, weights on 16 bits | 31.4 · 0.932 | 29.1 · 0.877 |
| Pictures looked at in half their size | 31.1 · 0.931 | 28.1 · 0.849 |

So the pictures are looked at in full, up to 2560 × 1440 points; larger ones are reduced to that. Neither of them follows a blade that
crosses the picture in two frames. On an RTX 5070, a picture takes 0.03 s in 720p, 0.05 s in 1080p, 0.09 s in 1440p; on the processor, 1.2 s in 1080p.

**Who asks, and what if it cannot.** `rveg_engine` does not know the engine: the editor and `rustyveg-render` give it something that
makes these frames (`rveg_engine::between::make_with`), which both render engines call. It keeps what was found (256 MB) and
the last pairs of pictures. Without the folder `ai-engine`, or when the engine falls, the optical flow makes the frame; the engine is
tried again a minute later. The clip properties say so (**without AI**), and so does the end of an export, with the number of
frames: nothing is replaced in silence.

A project with such a clip is written as version 4 (§ 6): an older Rustyveg says it comes from a newer one.

### 5.15 A sound taken apart

Two networks, for two kinds of sounds (`rveg_ai::apart`), in one file of 14.6 MB with weights on 8 bits:

| | What it gives | License | At once |
|---|---|---|---|
| DBS-TIGER-DnR (B. Zhang, K. Li, X. Hu) | The voice, the music and the effects of a video | Apache 2.0 | 6 s |
| SCNet (W. Tong and others) | The voice, the drums, the bass and the rest of a song | MIT | 11 s |

Demucs was left out: its author keeps the weights for research. So was Mel-Band RoFormer, for its 913 MB. Some of the
sounds that these two learned from are themselves not free for every use; the weights are published under the licenses above.

As for the others (§ 5.13, § 5.14), `rveg-ai-pack apart` reads the published weights without running anything in their files
(`weights.rs`), and writes graphs of our own (`dbs.rs`, `scnet.rs`, on `draft.rs`). What goes from a sound to its frequencies and
back is computed by the editor (`rveg_audio::fourier`), and so are the bands that the first network chooses for each window: the
graphs always have the same shape.

**The parts add up to the sound.** What the networks leave out is shared between the parts, and the last part is what is left once the others
are taken away (`rveg_ai::separate`). So an edit does not change when its sound is separated, until one of the parts is.

**Shots are not music.** The first network takes the steady shots of a game for drums. Its music is listened to by the network that
finds the best moments: where it hears no music, all goes to the effects; and where it hears someone in the effects, to the voice.

How much each part stands out of the rest, in dB, in 12 s mixes of sounds whose parts are known (before → after):

| | Voice | Music | Effects |
|---|---|---|---|
| A commentary over music and a game | 2.6 → 14.2 | −9.5 → 4.7 | −4.6 → 7.0 |
| The same, with a loud game | −6.1 → 8.9 | | |
| A voice and a game, no music | 2.0 → 14.0 | | −2.0 → 12.0 |
| A voice and music | 6.0 → 21.3 | −6.0 → 15.0 | |

On an RTX 5070, a minute of video takes 10 s and a minute of a song 5 s; on the processor, 6 s of video take 14 s.

**In the project** (`rveg_engine::apart`), the parts are more sounds of the same recording, after its own: a clip plays them as it
plays the tracks of OBS (§ 4.7), and `Separate its sound` is one step of the history. They are written once, in one Matroska file with a FLAC track for each,
beside the recording, or in `Documents\Rustyveg` if nothing can be written there. That what was separated exists is not a step of the history: undoing the choice and making it again
costs nothing. Of a recording of more than ten minutes, only what the clips play is separated, with 30 s around it; when they need more, or when the file is gone, it is
done again by itself. A project with such parts is written as version 5 (§ 6).

### 5.16 A voice recorded on the timeline

**It is where it was said, whatever the devices.** What a sound card is given is heard later, and what a microphone gives was heard sooner. Both
say by how much, on one clock (`playback::clock`). During a recording, two lines are drawn from these instants
(`rveg_audio::recording::Clock`): when each place of the timeline was heard, and when each sample of the file was. The
clip is where they meet. An instant alone is often wrong by a few milliseconds; the line drawn through all of them is not. Nothing depends on
when a buffer came, on how busy the computer is, or on the length of the countdown.

Two devices never count a second alike. Where the difference would be heard over the length of the voice, the clip is given the speed that makes
up for it, as for two cameras (§ 5.6). A buffer that was lost leaves its length of silence in the file, so what
follows stays in place.

Measured with a made-up microphone that clicks at known instants, each click is less than 1 ms from its place. With a real sound card
listened to by its own loopback, 8.5 ms, always the same. What a device does not say cannot be known: the radio of a
wireless headset, for example. The bar has a setting for it.

**Nothing waits for the microphone** (`microphone` module). It is opened by a thread of its own, for some never answer. The thread of the
sound card only puts samples in a preallocated ring, without a lock; another one writes the file. It is a 24-bit WAV whose header
is brought up to date every second: after a crash, what was said can be opened. Unplugged, taken by another program, forbidden by
Windows, silent, or a disk that is full: each has its own words, and what was said until then is kept.

The microphone is only open while its bar is, and the system shows it. Many wireless headsets change their mode when their
microphone opens, and the sound card they were goes away: the playback takes the one there is then, from the same place
(`Playback::mend`). This also repairs a sound card unplugged at any time.

**Where it goes** (`rveg_engine::voice_over`): the chosen track if nothing is there, otherwise the track of the voices, otherwise a new one. Said again
from the start of a voice, it is another take of its clip (§ 5.10), and the first one is silent meanwhile; from the middle of
it, what comes before stays. A region that loops makes a take of each turn. All of it is one step of the history. The file also holds
the countdown and a moment after the end: a word that started too early is found again by pulling the edge.

Automated tests and robots never open a real microphone.

### 5.17 Markers

**A marker is something one holds** (`rveg_engine::markers`), like a clip: it has an identifier, so it stays the same one when others
are added before it, moved past it or undone. It has a moment, a name that may be empty, and a color. Its **number is not
written**: it is its place from the left, on its flag, in the lists and for the keys 1 to 0. Two markers never have the same one, and none is
missing.

Projects from before have markers without identifiers, named by their number when nobody named them. They get an identifier when
opened, and such a name is emptied, in every state of their history too: undo still works across the change. The usual
color is not written, and older versions ignore the rest: they open these projects too.

**On the ruler** (`timeline/flags.rs`), a flag is what is drawn, number and name, and what is drawn is what is clicked: the last
one drawn first, and those that are chosen over the others. A flag comes before the playhead and before the ruler, which moves the cursor everywhere
else. Those chosen move together by the flag that is held, from the first pixel (`grip`), and land on a frame or on what they snap to. The
preview shows the picture under the one that is held, as for the edge of a clip.

**One thing is chosen at a time** (`markers_ui.rs`): markers, or clips, or a track… Delete, the arrows of the numeric keypad and the Properties then have one
meaning. Once a frame, the markers give way to whatever else was chosen since.

**One that lasts** (`Marker::length`) marks a passage: a round, a scene, what is to be exported. Its end is no marker of its own, which
would take a number and could be left alone: it goes with the marker when it is moved, and by itself when it is pulled. A band of its color
goes from one to the other on the ruler, and over the tracks while it is chosen. An empty length is not written; a project
that has one says it needs a version that knows them. Other programs keep it when their file can say it (Final Cut Pro, Premiere, OTIO, and
Resolve through these), a list of cuts keeps the start alone.

M on a frame that has a marker asks for its name rather than putting a second one there, but not while playing: one taps along with the
music without looking.

**Escape gives a gesture up**, on the whole timeline. egui also ends the drag on that key: it is looked at first, or the
gesture would be taken for finished, and kept.

### 5.18 The audio plug-ins of others

**A plug-in that crashes must not take the edit with it.** So its code never runs in the editor. Each library is opened by a program of
its own (`rveg-plugins`): the executable of the editor started again with `--plug-in`, as for the AI engine (§ 5.12). The two talk through its
standard input and output: words in JSON for what is asked once, bare samples for the sound (`wire`). An instance is a *voice* of that program,
and has its own thread there. One of ours costs a few microseconds per block, one of theirs 20 to 110 more.

**CLAP and VST3 behind one trait.** `clap` and `vst3` describe what is in memory, written again from the two official descriptions (MIT);
`clap_host` and `vst3_host` bring both to the same few calls: list, make, set, play. `wiring` gives a plug-in the channels it wants. All are
asked for stereo: some say they take mono, then crash. Instruments, by what they say they are, are left out.

**An effect like the others** (`fx`). What a library says of its settings becomes a `ParamSpec`, so the Effects panel, the keyframes, the
presets, copying and undo work with nothing more. Values are written as the plug-in counts them, and shown in its own words, asked
when they are needed. Settings are sent block after block, with the time they change at, and the latency it announces is made up for like ours. The project keeps the name of the
plug-in beside its identifier: without it, one still knows what to install.

**Someone who listens never waits; a file never lacks anything.** The thread of the playback says that it is listened to
(`rveg_audio::fx::listen`): a plug-in that is late or not started yet lets the sound through. Everywhere else, the exact sound is waited
for.

**When it falls**, its program is started again, once. If it falls again, it is given up until someone asks for another try: the sound goes through it
unchanged, and its section of the Effects panel says why. One that no longer answers is ended after five seconds of playback, or a minute of export. An export says which plug-ins were
absent, failed or had to be started again (`rveg_engine::plugins::told_since`).

**Finding them** (`scan`). Opening an unknown library can crash as well: each is read by a program of its own, several at a time, in the background when the
editor starts. What they said is kept in `plugins.json` with the size and the date of the file: the next start reads only what changed. A library that failed is
not opened again before someone asks. The usual folders of Windows are searched (`Common Files\VST3` and `Common Files\CLAP`, those of the user, `CLAP_PATH`), and those that were added.

**The tests need no plug-in**: `toy` makes some, in both formats, through the same functions as real ones. Some are late, some crash, one hangs. They have windows, far from the screens, that the tests
pull with the messages a mouse would send. The robot of the interface has them too, and there the windows move by themselves. Real ones were tried by hand: 22 effects, the same figures in both formats.

**Their own window** (`window`, `serve`). It belongs to the program of the plug-in, never to the editor: Windows would tie the keyboard and the mouse
of the two together, and one that hangs would hold both. So a frame is kept above the editor by hand, each time another window comes to the
front, and hidden while the editor is minimized. A plug-in that can draw at the scale of the screen is told it; the others are enlarged by
Windows. A menu of a plug-in keeps the first thread of its program for as long as it is open: a timer goes on answering meanwhile, so the
sound and the other windows do not stop.

**What is seen is what is heard.** The window shows the very instance that plays, so its meters move and a knob is heard at once, before the
project knows. The mixer names the place of each effect (`AudioProcessor::placed`: its owner, its rank), `seats` holds the windows by
place, and the voice of a place plays with the plug-in of its window, whichever of the two comes first. Without any sound playing, the window has a silent voice of its own.
Several could move the same setting: the hand in the window comes first, until a moment after it lets go (`hands`), then the project.

**What it keeps beside its settings** (a drawn curve, a chosen preset) is a `Chunk`: bytes that only the plug-in understands, in base64 in the
project (`PluginRef::state`). It is asked for when it says that something changed, and a moment after each gesture for those that say
nothing. It is given back first, then the settings of the project, which have the last word. One that was damaged is left out rather than the whole
project refused.

**Back in the project** (`plugin_windows`, in the interface). A gesture is one step of the history. The chunk that follows it joins that step
(`Document::note`), and a change that is not a setting is a step of its own. An animated setting takes a keyframe at the cursor. A
window follows its effect when the chain is reordered, and closes when the effect goes. Space, undo, redo and save are passed on to the editor.

**Moving settings.** A plug-in that takes changes inside a block gets a number every 64 samples, and a switch or a choice at the very sample
of its keyframe. VST3 draws a line between two points, while a setting that begins to move has only one: a point is added just before, or the
plug-in would start moving from its last value, however long ago that was (`vst3_host::steps`).

**The music they hear** (`rveg_audio::fx::Pulse`, `rveg_engine::beats::pulse`). A plug-in is told the tempo, the beat and the bar found in the
music of the project at that instant, following a tempo that changes, and 120 while no beat was found. It is also told whether it has its time: many
have a finer way for exports.

**An export with no gap.** A plug-in that falls in the middle of an export is started again and hears once more the eight seconds before
(`fx::PAST`): its echo and its reverb are there again, and the file is what it would have been. Waiting for one that hangs stops as soon as
the export is cancelled (`rveg_audio::fx::unless`).

**Those that are not on this computer** (`plugins_ui`, `rveg_engine::plugins`). Once the search is over, a window says which ones a project
misses. The sound goes through them unchanged, their settings stay in the project, and exports, exports to another program and gathered
projects say so beforehand. The editor looks again when it comes back to the front: a plug-in just installed takes its place with nothing to do. If the same one is
there in the other format, it can take the place of the missing one everywhere, with the settings that go by the same name
(`replace`); VST3 counts everything from 0 to 1, so they are brought to its scale, keyframes included. What it kept beside its settings is left out: the two
formats do not write it the same way.

One thing is not exact: a setting that changes how late a plug-in is (the size of its window), animated. The plug-in then asks to be started again
whenever it can, so two exports may differ by a few milliseconds there.

VST is a trademark of Steinberg Media Technologies GmbH.

## 6. In-house project format

JSON text file (`.rveg` extension; a template, `.rvegt`, is one with the files it needs, § 4.5), versioned (`"version": 1` + migrations), readable
and comparable line by line. It contains only **data**: effects, transitions and
generators are referenced by plug-in identifier (`"rveg.gaussian_blur"`) with their
parameters; the program finds them in a registry. A file of another kind, or of a later version, is
refused with a clear message. A project with several timelines is written as version 2, since an earlier
Rustyveg would lose them, as version 3 when a clip shows one camera of a timeline (§ 5.7), as version 4 when an object is cut out (§ 5.13) or when the AI makes frames of a clip (§ 5.14), as version 5 when a sound was taken apart (§ 5.15), as version 6 when it has audio buses (§ 4.2), as version 7 when something goes down while someone speaks (§ 4.2), as version 8 when a timeline is brought to a loudness (§ 4.2), as version 9 when a plug-in keeps more than its settings (§ 5.18) or when a switch or a list is animated, as version 10 when a clip is off, as version 11 when a bus goes to another one or gets a part of something (§ 4.2), as version 12 when a media is read otherwise than by itself (§ 5.2), as version 13 when a sound has a place around who listens or a marker lasts, as version 14 when a cross goes with a whole object, as version 15 when it is a surface, or when a window lies on one, and as version 16 when it is known how a camera moved (§ 4.5); otherwise it
stays version 1.
New fields are optional and left out when empty (`transition_keys`, `fade_in_transition`,
`fade_out_transition`…), so a project that does not use them is saved as before and older
projects open unchanged.

- **Undo/redo** through snapshots of the document (300 steps, cheap copies),
  **saved with the project** in `.rveg.history`: each state is stored only as the pieces of its text
  that differ from the next one, and the file is only reused if it leads exactly to the opened
  project. On 2,000 clips, 300 steps take 1.7 MB and 0.3 s to save (714 MB and 23 s when each step
  was written line by line; those files still open).
- **Atomic save**: write to a temporary file, then rename — a crash during
  saving cannot damage the existing project. The text is read again before it takes the place of the
  former one: a project that could not be opened is never written over one that can.
- **A damaged file** (a full disk, a failing one, an edit by hand) opens with what is left of it. What
  would stop the editor or a rendering is put right (`repair.rs`): absurd sizes, rates and instants,
  identifiers used twice, clips of no length, media missing from the list. If it cannot be read at
  all, the previous save (`.rveg.bak`) opens in its place. Both say so, and leave the project to be
  saved.
- **Autosaves** (`rustyveg-app/src/autosave.rs`), in `%APPDATA%\Rustyveg\autosaves`, written by a
  thread of their own; each is a project file that opens as such.
  - The **work in progress** of each editor, at most 10 s after a change, and at once when a panic
    unwinds. Saving, or closing without saving, deletes it. If one is found at the start, its editor
    crashed, froze or lost its power: a dialog offers to recover it. Each editor holds a lock that
    Windows releases when the program ends, whatever the way, so several can be open together. The
    recovered work goes back into its project as one step of the history (`Document::recover`):
    Ctrl+Z gives the project as it was last saved. A crash message says that the work was kept.
  - "Don't save" and "Don't recover" put the work among the versions of the project.
  - Measured by crashing an editor 5 frames after a change, and by killing another one 12 s after:
    both came back whole.
- **Earlier versions** (File > Earlier versions; `rustyveg-app/src/versions.rs` keeps them, `versions_ui.rs` is
  their window), beside the autosaves and written by the same thread, in a folder for each project. A
  version is a project file named after its date; beside it, `.json` says why it was kept and the name it was
  given, `.png` is its picture: what was at the cursor, or elsewhere if that was black. Without them it is a version all the same: 0.12 and before wrote neither.
  - **When**: every 5 minutes while the project changes (1 to 30), at each save, when it is closed without saving,
    before going back to another one, and on demand. The state a project was *opened* in is kept too, at its first
    change, unless its last version is the same: a project from another computer has a past at once. The
    same state is never kept twice; the version that has it says why it matters instead.
  - **Which ones stay** (`versions::spare`): the last 20 whatever happens, all of the last three hours, then the last one
    of each hour for a week, of each day for three months, of each week. So the evening before is always there:
    a test edits for four months and checks it every day. 400 MB for a project at most, but for the last 20. Those with a name,
    or asked for, are never taken away.
  - **Another name** (`versions::follow`): saved as `match_02`, a project has the past of `match_01`, up to then.
    Nothing is copied: its folder says where it comes from. A montage never saved gives its versions to the project it
    becomes.
  - **What changed** (`rveg_engine::changes`): two states are compared by the identifiers of their tracks, clips and
    media. A clip is moved, trimmed, cut, on another track, with other effects…, and what happened to several is said once: "12 clips 0.40 s
    earlier". Each timeline is compared with itself. What no category knows is told as "Small settings": the list is empty only if
    nothing differs, which the engine robot checks every 7 steps on its random edits. Numbers read back from a file may
    differ by their last digit: they are compared with a hair of tolerance.
  - **The window** reads, compares and draws on threads. Sixty versions of a 2,400-clip project are listed, told and drawn in
    about 5 s, the first ones at once, and only once: the pictures stay on the disk.
  - **Going back** is one step of the history, on top of keeping the state of now: Ctrl+Z, or the list, gives it back.
    **Open it beside** (`timelines::bring`) puts the version in a timeline of its own in the project, with the media
    that were removed since, and the timelines nested in it if they are not the same any more.

## 7. Calibration against Vegas Pro 2026 (as a black box)

**Principle**: keep the Vegas way of working, what the hand and the ear expect, without taking its
flaws; where Vegas gets it wrong, do better and say so.

**Method** (December 18, 2026, Vegas Pro 2026.0.0.143): a C# script launched with
`vegas2026.exe -SCRIPT:fichier.cs` builds test projects with Vegas's public scripting
interface (`ScriptPortal.Vegas`), without saving or disassembling anything, and renders them:
a white image faded with each curve (uncompressed AVI 160 × 90, 30 fps), a constant signal
faded, crossfaded and panned (48 kHz 32-bit float WAV), luminance bars Y = 16 … 254, and
a video whose every frame carries its number (4 digits in base 4) played with velocity
envelopes. The measured values are in the tests (`shapes_match_vegas_2026_renders`,
`frames_match_vegas_2026_renders`, `default_crossfade_matches_vegas_2026`).

1. **Curves** — linear, smooth (3x² − 2x³) and sharp (½ + 4(x − ½)³) were already exact.
   Fast and slow are **parabolas** in Vegas (1 − (1 − x)², x²), not cubics:
   fixed, error < 1e-4. A fade-out is the complement (1 − curve), as here. Video
   fades (8-bit) and the velocity envelope follow the same shapes. *Ours go further for the
   velocity: they shape the line that is drawn, not the percents (§ 4.1).*
2. **Velocity** — the 300 measured frames (5 curves × 60 frames) are reproduced **to the exact
   frame**: Vegas integrates the speed exactly, as we do, and, with resampling disabled, shows
   the source frame that covers the instant (integer part), like `Resample::Nearest`.
3. **Default fades** — video: smooth. Audio: fast for the fade-in, slow for the fade-out;
   crossfade: fast for the incoming sound, its reciprocal (slow) for the outgoing one. Adopted: it
   is roughly constant power, which is also the default in Premiere and Resolve. Older
   projects keep their smooth crossfades (missing field = smooth). Video crossfades
   are now smooth by default too.
4. **Pan** — Vegas (in "add channels" mode, the default) folds the side being panned away from
   into the other one: hard left, left = L + R, right = 0. Nothing disappears (adopted: before,
   the right side was simply cut), but a centered sound rises by **+6 dB** and clips quickly: a
   flaw we **did not adopt**. Here the same split is divided by √(1 + pan²), which keeps exactly
   the power of a centered sound (+3 dB on the chosen side).
5. **Levels** — Vegas 2026 reads an H.264 video as computer RGB (Y = 16 → 0, 235 → 255) in
   every pixel mode, with the "full range in 8-bit" preference on by default; the
   super-whites are clipped. This is what Rustyveg already does. Vegas's old trap (studio RGB
   16–235 in 8-bit, washed-out renders) was never adopted.
6. **Audio event edges** — Vegas has a micro-fade preference (10 ms) at the edges, but
   the renders show none on these events: nothing to adopt.

**Still to measure**: the order of event FX ↔ Pan/Crop (here: FX **before** Pan/Crop); "smart"
resampling (frame blending) and the motion blur of the video bus; the
video crossfade (does Vegas composite A and B without a dip in brightness?).

## 8. Proposed roadmap

How the first version was built, stage by stage. What comes next, up to 1.0, is in the
[roadmap of the GitHub page](.github/README.md#roadmap).

The order favors what you **feel** while using it (the timeline) as early as possible, so that the
"Vegas feel" can be judged before investing in the rest.

| Stage | Deliverable | What it proves |
|---|---|---|
| 0 — done | Reference engine | The five priorities, exact rendering. |
| 1 — done | Declarative parameters + plug-in registry, `.rveg` format, undo/redo, atomic save | A project is safe data; the interface can generate the controls of any effect. |
| 2 — done (v0) | v0 interface: timeline (move, trim, `S`, fade handles, Ctrl + drag = speed, overlaps), preview, video + audio playback | The "Vegas feel" can be judged for real. |
| 3 — done (v0) | Import of real media (out-of-process FFmpeg: videos, images, sounds) + MP4/MOV export | Editing your own footage. |
| 4 — done | Tools: interactive Pan/Crop, FX chain with keyframes, velocity, volume, pan and opacity envelopes on the timeline, J/K/L shuttle, ripple editing, lock-free audio playback, drag-and-drop transitions, dockable panels, mixer | The five priorities usable with the mouse. |
| 5 — done | **Color grading** (§ 4.6): exact pipeline and log / HDR camera spaces (Log C4, Apple Log, F-Log2…), 10-bit decoding, Color panel (wheels, adjustments, eyedropper, curves), scopes, before / after, LUTs, animation, secondary corrections (qualifier, windows), series / parallel layers, reference gallery, shot matching, window motion tracking, ready-made looks, 10-bit HDR10 PQ / HLG output | Complete color grading happens in Rustyveg. |
| 6 — done (v1) | `wgpu` engine + WGSL port, GPU = CPU tests (§ 5.1): preview and export on the GPU, CPU fallback | Real-time 1080p preview and color grading (13 ms per frame versus 130). |
| 7 — done (v1) | Black-box calibration against Vegas 2026 (§ 7): curves, frame-accurate velocity, default fades and crossfades, pan without Vegas's +6 dB, levels | Curves, fades and levels identical to the Vegas feel, without its flaws. |
| 8 | Out-of-process CLAP/VST3/OFX plug-ins (optical flow and masks are done) | Advanced uses. |

Status as of December 18, 2026: the v0 editor works (Vegas-style timeline, multi-threaded preview
with Draft → Best qualities, playback locked to the audio clock, inspector with generated controls,
velocity envelope on the timeline, keyframed Pan/Crop) and edits real files: import through FFmpeg
(exact frame access verified by tests, up to 4 playback positions per file, thumbnails computed in
the background), project settings suggested from the first media file, H.264 / HEVC / AV1 / ProRes export
in the background (§ 5.3). Measurements on a 1080p clip at 29.97 fps (Ryzen 9 9900X): during playback, 11 /
18 / 43 ms per frame at ¼ / ½ / full quality; export at 110 to 300 fps on the graphics card. Known import limits: a jump far
into a video costs ~0.5 s in 1080p (FFmpeg restarts and decodes from the keyframe); audio is decoded
entirely into memory (~23 MB per minute). Proxies remove the cost of the jumps and make 4K play
smoothly (§ 5.2). Free project frame rate from 1 to 1000 fps (Ctrl+K): a 1000 fps
recording is imported, played back and exported frame-accurately, and plays in real time (one frame
in 9 is shown). During a drag (playhead, region, event, edge, fade), the timeline scrolls by itself near
the edges, faster as the mouse moves further out. Render region drawn on the timeline (empty track
area or top strip, handles at both ends; double-click on a clip: its extent, as in Vegas): the
export is limited to it, frame-accurately (`--from` / `--to` on the command line), and loop playback
repeats it — when playback starts inside it: started before or after, playback goes on from the
cursor; once drawn or chosen, the playhead goes to its start and playback stops at its end to go
back there ("▶" in the strip), until the cursor is placed elsewhere. The region of a double-clicked
clip is temporary (`region_of_clip`): it goes away when the cursor is placed outside it or when the
clip is no longer selected (unlike in Vegas, where it stays and pulls playback back to its start);
once moved or resized, it is an ordinary region and stays. During a drag (event, edge,
fade), the project is only replaced if it changes, and the preview shows the last finished frame,
even from a generation that was just superseded: it follows the gesture. The render region and the
cursor position are saved in the `.rveg` (`view` section, outside the history: Ctrl+Z does not undo
region changes; a changed region marks the project as modified, as do the in and out points of the
media, § 4.7;
`rustyveg-render --export film.mp4 --region` exports the saved region). Video clips carry their
Pan/Crop and FX icons, audio clips their FX icon; track headers carry M (mute), S (solo) and FX. All panels are dockable tabs
(`dock` module, no dependency: left / right columns of stacked groups, windows of their own, drag a
tab to move it, layout saved in `%APPDATA%\Rustyveg\disposition.txt`).

**A panel can leave for a window of its own**, on another screen if need be: its tab is dropped out
of the editor, or the arrow at the end of the tabs is clicked; the menu of a tab also makes it fill
another screen in one click. Such a window is a column of groups like those of the editor, so several
panels can share it. It stays above the main window and goes down with it; the arrow of its tabs puts
a panel back between its neighbors. A window comes back where it was at the next launch, and so does
that of a panel closed then asked for again, filling the screen if it did, or over the middle of the
editor if its screen is gone. The preview and the timeline stay in the main window.

`egui` draws these windows within the frame of the main one ("immediate viewports"), and gives each
its own mouse and keyboard. The `windows` module makes them one editor again:

- a key typed in any window goes through the shortcuts of the main one at its next frame; what they
  leave goes back to the window it was typed in. While typing in a field, only the shortcuts that work
  everywhere are taken;
- what is dragged from a panel is dropped on the timeline of the main window: the window it leaves
  from keeps the mouse, its place is passed on through the pixels of the desktop;
- a button held in any window is a gesture in progress: one step of the history, no autosave;
- the places are asked of Windows and given back in pixels (the screens may have different scales):
  each window is made out of sight, put in its place, then shown. The main one is its owner, and it
  answers `WM_SHOWWINDOW` itself: Windows would make a window that filled the screen small again after
  the editor was minimized. Elsewhere, the system is asked to place them.

**The picture alone** (`full_screen` module) fills this screen or another, or both at once, with nothing
but what the preview shows: no handles, no zebras, no curtain. At rest it gets the pixels the screen
has, whatever the quality of the preview (`Finer`, as when the preview is zoomed). A bar comes up with
the mouse and goes away with it.

These windows are not drawn like those of the panels. A window drawn within the frame of the main one
makes it wait for its screen: with the picture on a 75 Hz screen, the editor would follow the mouse 75
times a second on a 240 Hz one. So they are drawn on their own ("deferred viewports"), when what they
show changes: the main window leaves the textures and the place in the project in a `View` behind a
lock, and takes from it, before its next frame, the keys that were typed there and what was clicked.
Measured with the picture on: 246 frames a second for the editor at rest instead of 248, 233 instead of
240 while it plays. Filling a screen takes the keyboard: that of another screen gives it back at once.
Over the editor, a command that opens something beneath leaves the full screen first
(`needs_the_editor`), and what the status bar would say is said over the picture. While something
plays, the screen does not go to sleep (`windows::stay_awake`).

**A photo** (`photo` module) is rendered again apart, in the background: at the size of the project (or
of the media looked at), in full quality and from the originals. PNG or JPEG in 4:4:4, written beside
the file then renamed over it, never over a media of the project. With "Keep what is transparent", the
frame is rendered over nothing (`Quality::clear`), in 16 bits. An HDR project gives what its preview
shows: photos are seen on ordinary screens.

By default, all tabs are docked, arranged by use ("Sources | clip settings"): on the left, what you
drag onto the timeline, media and effects visible together; on the right, everything that adjusts the selected clip, then the mixer
and the scopes. Four other ready-made layouts (Window menu, Alt+D then 1 to 5); the column width
follows the window's width. A panel shortcut (Alt+Enter, Alt+3…) brings the tab to the front, then
gives the spot back to the previous one without taking it out of its group. Track envelopes (volume,
pan, opacity) are drawn and edited on the timeline (`V` / `P`; P on a video track acts on the pan of
its audio). **`J` / `K` / `L` shuttle** as in Vegas: forward, backward, ×1 → ×2 → ×4 → ×8, ×¼ slow
motion with K held down; the audio follows up to ×2 (higher or lower pitched, like a tape), beyond
that the shuttle is silent; the preview prepares frames in the direction and at the pace of
playback. **RAM preview** (Shift+B, as in Vegas, `preview` module): all the frames of the region
(otherwise of the 10 s that follow the cursor) are computed by the render threads, at preview
quality, on the same grid as playback (one in 9 at 1000 fps), and kept in memory; playback uses them
as they are, with the region looping. The most it takes (View → RAM preview memory, remembered in
`preferences.txt`): automatic, half of the free memory between 256 MB and 16 GB, or chosen by
half-gigabytes up to 90 % of the computer's memory; the menu shows the free memory and how many seconds
of the project it holds at the preview quality.

**It never fills the memory** (`memory` module). *Free* is the lesser of two figures of
`GlobalMemoryStatusEx`: the physical memory left, and what this program can still commit, page file
included. The second one runs out first beside a program that reserves more than it touches (a game
engine), and an allocation that fails ends the program that asked for it, Rustyveg or the other. A tenth
of the memory (768 MB to 4 GB) always stays free, for the other programs and the renders in progress.
Before the computation, a range that would not fit is shortened from the start (`Budget`). During it, no
more frames are asked for than the free memory holds, and the range ends where there is no room for the
next one (`Ram::heed`). Once ready, it gives its last frames back as soon as a quarter of what must stay
free is gone, as many as it takes: a thread looks every half second while there is a RAM preview
(`memory::Watch`) and wakes the interface up, which may be at rest or minimized. A shortened range does
not grow back by itself, it would go back and forth with the other programs: Shift+B computes what is
missing. `RUSTYVEG_SPARE_MB` leaves another amount free, to try a computer short of memory.

**Minimized**, the editor still works. `eframe` (0.38) no longer draws a window that cannot be seen, and
the interface is what everything is followed from: the autosaves, the next export of the queue, the
proxies, the end of the region that plays, the memory to give back. So whatever wakes it up then has it
drawn once all the same (`App::logic`, `RequestPaintWhileHidden`), ten times a second at most; at rest,
it costs nothing. Closed from the task bar, it comes back to ask whether to save.

The RAM preview **stays** until it
is removed (Ctrl+Shift+B, View, or the menu of the region bar), replaced by another one, whose shared
frames are kept, or until another project is opened. Each frame is kept with its *print*
(`rveg_engine::frame_prints`, module `prints`): a number made of everything its picture depends on —
format and quality, output bus, the tracks that show, the clips there at that instant, their fades and
transitions, their media. After an edit the prints of the range are made again, without rendering
anything (0.1 ms for ten seconds of a project of 2,000 clips): a frame whose print is the same is still
good, the others are not shown any more and are computed again, after a second without an edit, a press
or a move of the cursor; an undo makes them good at once. The print errs on the safe side (a keyframe
moved in a clip makes the whole clip new), and `prints` takes the project, the tracks and the clips
apart field by field, so that a new field does not compile until its place is decided there; the robot
of `tests/robot.rs` checks after its edits that a frame of the same print has the same picture. What is
tried for a moment (an effect hovered in the library, the before / after curtain) is shown over it and
leaves it as it is. The bar of the region shows it as a green line: bright where the frames are in
memory, faint where they are still to compute; its tooltip says how much it holds. The document revision number (key for the preview, the
runtime and the autosave) comes from a global counter: two documents never share one, so a new
project no longer shows the frames of the previous one. **Dragging from Explorer** (module
`file_drop`): during an OLE drag, Windows does not send the mouse position to the window; it is read
with `GetCursorPos`. Each file hovered over is probed by FFprobe in the background (~0.4 s) and the
timeline draws its ghost (image, audio, duration) where it will be dropped, as for a media file
dragged from the panel; a new project then offers to match its settings to the first media file.
**Dragging a clip to another track** (`edit::move_tracks`): past the last track, it makes one, of its
own type; a video above the first one, too; the track exists once the mouse is released. While its
track changes, the clip holds on to the moment it was at, even with snapping off: its old place stays
outlined, two lines link it to the new one, and it only lets go 28 pixels to the side, or with Shift.
The tracks scroll when the mouse goes past their edges, with a clip, a rectangle of selection, or media
brought from a panel or from File Explorer.
**Tracks out of sight.** As soon as they do not all fit, a bar at the right scrolls them, like the one
of the time below: its thumb shows the part in sight, and a press beside it brings it there. So do the
wheel over the track headers or over that bar, Ctrl + wheel anywhere, and the middle button held, which
moves the view both ways. The wheel alone zooms, as in Vegas; tilted, it goes sideways. A track that is
added comes into sight.
**Ripple editing** (Ctrl+L, `*_ripple` functions of `edit`, tested): deleting closes the gap without
pulling anything that comes before it, trimming an edge or moving pulls what follows along (a
trimmed start keeps the event in place), dropping media inserts it, splitting whatever straddles it;
scope "affected tracks" or "all tracks and markers"; track envelopes follow. **Vegas shortcuts**
(`keys` and `app::commands` modules): a single key table drives the keyboard, the menus, the tooltips
and the help (F1). **Profiles** (`keys::profiles`): Vegas Pro, Premiere Pro, DaVinci Resolve or CapCut,
asked at the first start (`user_file::nothing_yet`; an installation that already has settings keeps
Vegas's without a question) and at the top of the F1 window (`keys_ui`). A profile is a table of the
keys its editor gives to what Rustyveg does; a command it names loses its Vegas keys, the numeric
keypad aside; the others keep theirs if they are free, or move to a spare one (`SPARE`): tests check
that no key is given twice and that no command of the keyboard is lost. Every key can be changed in
place, except those that mean the same everywhere (`Chord::is_fixed`: Ctrl+Z, C, X, V, J K L, digits,
F1, Esc); the command that had the key loses it, with an undo in the window. The changes are kept per
profile in `preferences.txt`, by command and key names that depend neither on the language nor on the
keyboard. No text of the interface names a key itself: `keys::key_of`, `keys::said` and
`keys::with_key` ask the table. While a key is awaited, `keys::hold` silences the shortcuts and
`KeysWindow::listen` takes the keyboard before anything else. What the other editors do from the
keyboard and Vegas does not is in `edit`: `cut_away` (what a clip has before or after the cursor goes,
and the gap closes; one group is cut once), `room_after` (a duplicate slips in after its clip, and the
crossfade that followed is kept).
When Vegas uses a key for a feature that Rustyveg has, it does the same thing here; our own
shortcuts (Ctrl+I, Ctrl+E, Ctrl+K…) stay on keys with no equivalent. Modifiers are compared exactly;
keys are taken by their position on the keyboard (AZERTY: `[` = ^, `]` = $, `\` = *, `` ` `` = ²).
egui mixes up the numeric keypad and the top-row digits: a Windows keyboard hook specific to the
window's thread (`SetWindowsHookExW`, no dependency) records where each digit comes from.
Space goes back to where playback started (Vegas) or pauses in place (the other profiles): a button
under the preview and Ctrl+Shift+Space give the key to the other of the two commands
(`Choice::set_pause`), so the help and the menus always say what it does. Covered:
playback (Space, Enter, Esc, Q, numpad 0, Shift+B), cursor (markers 1–9, Ctrl+← →, edit points,
ruler ticks, Ctrl+G), region (I, O, Backspace = 5 previous regions, Ctrl+T), event clipboard (Ctrl+X
/ C / V, Ctrl+Shift+V to insert), numeric keypad (move by a frame, a pixel, a track) and keyboard
trimming (numpad 7 / 9, `[` / `]`, F3 / F9), tracks (Z / X mute and solo, exclusive with Shift,
Ctrl+Q, level and pan from the keyboard, Shift+V / Shift+P), view (Ctrl+Shift+C / W / E, heights, ²,
mouse wheel as in Vegas), windows (Alt+3…9, Ctrl+Alt+1…5, Alt+G, Alt+D then D). The features Vegas
has and Rustyveg does not have no
key. **Edit tools** (`tools` module: toolbar, menu, help and mouse cursors; gestures in `timeline`;
the operations are pure functions of `edit`, tested): Vegas's Normal, Envelope, Selection and Zoom
tools, picked from a small toolbar under the track headers, from Edit → Edit tool, or with D /
Shift+D / Ctrl+D (next, previous, back to Normal). The arrow of the Normal tool gives its modes:
Normal, Shuffle, Slip, Slide, Time stretch/compress, Split trim. Better than Vegas, the common modes
are also modifiers of the Normal tool, so one rarely switches: Alt + drag = slip (`edit::slip`; on
an edge, `slip_trim`), Ctrl+Alt + drag = slide (`edit::slide`: the neighbors that touch or overlap
follow), Ctrl+Alt on a cut or a crossfade = rolling edit (`edit::roll`), Ctrl + edge = time
stretch (`edit::stretch`) on picture and sound together: an audio event has a `playback_rate` as
well, and keeps its pitch or not (§ 4.1). Shuffle (`edit::shuffle`) takes the events out, closes their gap and puts them back
at the nearest cut, with no gap or overlap; split trim (`edit::split_trim`) splits under the mouse
and removes what the drag covers. The Selection, Envelope and Zoom rectangles cross tracks; a
right-click while dragging switches between rectangle, time range on all tracks and whole tracks
(the rectangle is followed by hand, since egui ends a drag on any button release, and the context
menu that the right-click would open is skipped). The Envelope tool locks the events and selects
points of several envelopes; dragging one moves them all by the same time and the same share of
the value range (`edit::move_keys` keeps each between the keys that stay); Delete / Ctrl+A / Esc
act on points. The Zoom rectangle also fits the heights of the tracks it covers to the view. The
mouse cursors are drawn in `tools` (a small SDF rasterizer, cached): an arrow, a resize or a
magnifier with a badge of the active tool or mode; the status bar names the tool. **Lock-free audio thread**: a render thread mixes the project (at the requested speed and
direction) and drops slices of 256 frames into a ring of 16 (~85 ms); the sound card callback only
copies them and discards those from before a jump. Stage 4 is complete. **Color grading** (stage 5,
§ 4.6): Color panel, scopes, secondary corrections, layers, reference gallery and shot matching,
window motion tracking, ready-made looks, 10-bit HDR10 PQ / HLG output delivered: stage 5 is
complete. **GPU engine** (stage 6, § 5.1): preview and export on the GPU, the same image as on the
CPU (GPU = CPU tests), automatic fallback; a graded two-track 1080p frame goes from 130 to 13 ms.

Honestly: a first daily use for simple edits (stages 1 to 4) represents **months** of full-time
work, not weeks. Each stage delivers something usable.

## 9. Legal matters and name

- **Clean-room rewrite**: we reproduce observable behavior, never Vegas's code, DLLs,
  icons, presets or texts. Do not disassemble Vegas.
- **The name**: **Rustyveg**, with `.rveg` projects (chosen on December 16, 2026, replacing the
  code name CSVEGAS). It does not reuse the "VEGAS" trademark. Before the first release, a
  prior-art search (trademarks, GitHub repositories, `.rveg` extension) remains a wise precaution.
- **License**: MIT or Apache-2.0 at your option, for all the code (decided on December 16, 2026, at
  the first release). FFmpeg is neither linked nor shipped: it is run separately if it is
  installed. The package includes `THIRD-PARTY-LICENSES.txt`, the licenses of the linked libraries.

## 10. Distribution and updates

- **Repository**: <https://github.com/synk1337/Rustyveg>, public.
- **Package**: `packaging/package.ps1` builds the `dist` profile (thin LTO; line tables in
  separate `.pdb` files), then produces in `target/paquet`:
  - a portable copy (zip);
  - an Inno Setup installer (`packaging/rustyveg.iss`), without administrator rights, which
    installs into `%LOCALAPPDATA%\Programs\Rustyveg`, associates `.rveg` files and offers FFmpeg
    through winget;
  - `SHA256SUMS.txt`;
  - `Rustyveg-x.y.z-symbols.zip`: the `.pdb` files, not shipped but published with the release
    (the automatic update ignores them). `packaging/symbolize.ps1 crash-report.txt -Symbols
    FOLDER` (the executable and its `.pdb` side by side) adds the function, file and line to
    each address of a crash report that falls in `rustyveg.exe`, through Windows' `dbghelp.dll`.

  The C runtime is linked into the executables (`.cargo/config.toml`, `+crt-static`):
  `vcruntime140.dll` is not part of Windows, and without it Rustyveg would not even start.
  `rustyveg.exe` carries its icon and version information, compiled by `build.rs` with the
  Windows SDK's `rc.exe`: no extra dependency.
- **Publishing a release**: `packaging/release.ps1 0.2.0`. The script changes the version, runs the
  tests, commits, sets the `v0.2.0` tag and pushes. The `release.yml` workflow then builds,
  tries out the installer (silent install, `--version`, uninstall), then creates the
  GitHub release with the notes from `packaging/notes/0.2.0.md`. Only prereleases
  (`1.0.0-beta.1`) are marked "pre-release"; since 0.2.0, the others are normal
  releases (0.1.0 and 0.1.1 were prereleases).
- **Automatic update** (`rustyveg-app/src/update.rs`):
  - at startup, the editor asks the GitHub API for the list of releases, through `curl.exe`
    (shipped with Windows), so there is no network stack or TLS to embed;
  - if a newer one exists, a green button announces it. "Update" downloads the
    installer and checks its SHA-256 against `SHA256SUMS.txt`;
  - the installer runs silently, once the project is saved and the editor closed. It
    reopens the editor on the project (`/OUVRIR=`);
  - a portable copy opens the release page;
  - the startup check can be turned off in the Help menu, and a release can be
    skipped;
  - only the address of the repository's published releases is accepted for the download.
- **To do**:
  - sign the executable and the installer (Authenticode), so that SmartScreen stops flagging them;
  - Linux and macOS packages;
  - signing of the checksums, so as not to rely solely on trust in GitHub.

## 11. Languages

The interface is written in English and translated into French, Spanish, Portuguese (Brazil),
German, Italian, Polish, Turkish, Russian, Japanese, Korean and Simplified Chinese.

- Translations are gettext catalogs in `translations/`, built into the program (module
  `rveg_core::i18n`: `tr!`, `trn!`, `n_`).
- The language follows Windows at first start and can be changed in the 🌐 menu without
  restarting.
- Japanese, Chinese and Korean use fonts that ship with Windows.
- Right-to-left scripts and scripts that need shaping (Arabic, Hebrew, Hindi, Thai) wait for text
  shaping support in the UI toolkit.

To help translate or correct a translation, see `translations/README.md`.
