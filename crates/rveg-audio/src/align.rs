//! Recordings of the same moment, placed in time by what they heard: the cameras of a concert, a
//! camera and the recorder on the table, a game and the webcam filmed beside it.
//!
//! The microphones are not the same, neither is where they stand: the levels, the timbre, the echo and
//! the noise differ. What stays is *when* things start and stop.
//!
//! 1. **Coarse** ([`Print`]): the energy of a few bands every 10 ms, how it changes, measured against
//!    how it usually changes around that moment. Each minute of the shorter sound is looked for
//!    everywhere in the longer one (cross-correlation, by blocks). A minute found by chance is alone;
//!    those of the same moment agree, on a line: its slope is the difference of the clocks.
//! 2. **Fine**: around that line, the sounds themselves are compared, all frequencies counting the same
//!    (generalized cross-correlation, phase transform; C. Knapp and G. Carter, 1976), in many places. The
//!    line that goes through them gives the shift to a fraction of a millisecond, and the drift: two
//!    recorders are apart by a frame or two after an hour.
//!
//! Nothing in common is an answer too ([`compare`] returns `None`): a wrong place would be worse.

use std::f32::consts::TAU;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use rveg_core::Time;

use crate::AudioSource;
use crate::ears::Slower;
use crate::speech::sound;
use crate::stretch::Fft;

/// Rows of a print per second, and its bands (two by two in the transforms).
const RATE: f64 = 100.0;
const BANDS: usize = 12;
/// Where the bands are (Hz): below, the wind and the hum; above, what compression loses.
const FROM: f64 = 150.0;
const TO: f64 = 7000.0;
/// How far around a row its usual changes are measured (rows).
const AROUND: usize = 150;
/// Length of what is looked for at once (rows), how often, and how much of it has to be there.
const PIECE: usize = 6000;
const MOST_PIECES: usize = 240;
const LEAST: usize = 200;
/// Places kept for each piece, and how much they must stand out from chance.
const PLACES: usize = 600;
const MOST_PLACES: usize = 2500;
const NOTICED: f32 = 3.5;
/// How much a line must stand out to be likely, and to be believed when the sounds themselves do not
/// confirm it.
const SURE: f32 = 9.0;
const ALONE: f32 = 18.0;
/// How close the second best answer may be to the best one.
const SAME: f32 = 0.95;
/// How many lines are listened to, and when the music repeats itself.
const LINES: usize = 48;
const MOST_LINES: usize = 500;
/// How much two sounds have to be the same for a music to be taken for one that repeats itself.
const REPEATS: f32 = 15.0;
/// The most two clocks differ (a cheap recorder: 100 millionths), and how far from the line a piece
/// may be (rows).
const DRIFT: f64 = 400e-6;
const ASIDE: f64 = 3.0;

/// What [`compare`] needs to know of a sound: how it changes, all along.
#[derive(Clone, Debug, Default)]
pub struct Print {
    rows: Vec<[f32; BANDS]>,
}

/// The real and the imaginary parts of a transform.
type Spectrum = (Vec<f32>, Vec<f32>);
/// A place that several pieces agree on, and what both share there (from, to, in the first one).
type Line = (Match, f64, f64);

/// How two recordings of the same moment go together.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Match {
    /// Where the start of the first one falls in the second one (seconds; negative: before it).
    pub shift: f64,
    /// How much faster the clock of the second one goes: at `t` of the first, the second is at
    /// `shift + (1 + drift) × t`. Zero when it cannot be told.
    pub drift: f64,
    /// How much it stands out from chance.
    pub score: f32,
}

impl Match {
    /// The same, seen from the second one.
    pub fn reversed(self) -> Match {
        Match { shift: -self.shift / (1.0 + self.drift), drift: 1.0 / (1.0 + self.drift) - 1.0, score: self.score }
    }
}

fn threads() -> usize {
    std::thread::available_parallelism().map_or(2, |n| n.get() * 2 / 3).clamp(1, 12)
}

/// `job` for each of `count`, on several threads; `false` when `each` (how far: 0..1) stopped it.
fn in_parallel(count: usize, each: &(dyn Fn(f32) -> bool + Sync), job: &(dyn Fn(usize) + Sync)) -> bool {
    let (next, done, stopped) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicBool::new(false));
    std::thread::scope(|s| {
        for _ in 0..threads().min(count) {
            s.spawn(|| {
                loop {
                    let k = next.fetch_add(1, Ordering::Relaxed);
                    if k >= count || stopped.load(Ordering::Relaxed) {
                        return;
                    }
                    job(k);
                    let done = done.fetch_add(1, Ordering::Relaxed) + 1;
                    if !each(done as f32 / count as f32) {
                        stopped.store(true, Ordering::Relaxed);
                    }
                }
            });
        }
    });
    !stopped.into_inner()
}

impl Print {
    /// Listens to the whole of `src`. `each`: how far it is (0..1), and whether to go on; `None`:
    /// stopped.
    pub fn of(src: &dyn AudioSource, each: &(dyn Fn(f32) -> bool + Sync)) -> Option<Print> {
        const TOGETHER: usize = 1000;
        let length = src.duration().unwrap_or(Time::ZERO).seconds();
        let count = (length * RATE).ceil() as usize;
        let sr = f64::from(src.sample_rate());
        let size = (src.sample_rate() as usize / 50).next_power_of_two();
        let window: Vec<f32> = (0..size).map(|i| 0.5 - 0.5 * (TAU * i as f32 / size as f32).cos()).collect();
        let edge = |b: usize| (FROM * (TO / FROM).powf(b as f64 / BANDS as f64) * size as f64 / sr).round() as usize;
        let edges: Vec<(usize, usize)> = (0..BANDS).map(|b| (edge(b).max(1), edge(b + 1).max(edge(b) + 1).min(size / 2))).collect();
        let at = |n: usize| (n as f64 * sr / RATE).round() as i64 - size as i64 / 2;
        let fft = Fft::new(size);
        let parts: Mutex<Vec<(usize, Vec<[f32; BANDS]>)>> = Mutex::new(Vec::new());
        let whole = in_parallel(count.div_ceil(TOGETHER), each, &|k| {
            let first = k * TOGETHER;
            let n = TOGETHER.min(count - first);
            let samples = sound(src, at(first), (at(first + n - 1) - at(first)) as usize + size);
            let mut rows = vec![[0.0; BANDS]; n];
            let (mut re, mut im) = (vec![0.0f32; size], vec![0.0f32; size]);
            // Two instants at a time: one is the real part, the other the imaginary part.
            for (j, pair) in rows.chunks_mut(2).enumerate() {
                let from = |i: usize| (at(first + 2 * j + i) - at(first)) as usize;
                re.iter_mut().zip(&samples[from(0)..]).zip(&window).for_each(|((r, x), w)| *r = x * w);
                match pair.len() {
                    2 => im.iter_mut().zip(&samples[from(1)..]).zip(&window).for_each(|((r, x), w)| *r = x * w),
                    _ => im.fill(0.0),
                }
                fft.run(&mut re, &mut im, false);
                for (b, (lo, hi)) in edges.iter().enumerate() {
                    let (mut one, mut two) = (0.0, 0.0);
                    for i in *lo..*hi {
                        let (a, b, c, d) = (re[i], im[i], re[size - i], im[size - i]);
                        one += (a + c) * (a + c) + (b - d) * (b - d);
                        two += (b + d) * (b + d) + (c - a) * (c - a);
                    }
                    let level = |x: f32| (x / (4 * (hi - lo) * size) as f32 + 1e-10).ln();
                    pair[0][b] = level(one);
                    if let Some(p) = pair.get_mut(1) {
                        p[b] = level(two);
                    }
                }
            }
            parts.lock().unwrap_or_else(|e| e.into_inner()).push((first, rows));
        });
        if !whole {
            return None;
        }
        let mut parts = parts.into_inner().unwrap_or_else(|e| e.into_inner());
        parts.sort_by_key(|p| p.0);
        let mut rows: Vec<[f32; BANDS]> = parts.into_iter().flat_map(|p| p.1).collect();
        for b in 0..BANDS {
            changes(&mut rows, b);
        }
        Some(Print { rows })
    }

    /// How long the sound is.
    pub fn length(&self) -> Time {
        Time::from_seconds(self.rows.len() as f64 / RATE)
    }

    fn part(&self, from: Time, to: Time) -> std::ops::Range<usize> {
        let row = |t: Time| ((t.seconds() * RATE).round().max(0.0) as usize).min(self.rows.len());
        row(from)..row(to).max(row(from))
    }
}

/// The levels of band `b` become how they change, against how much they usually do around.
fn changes(rows: &mut [[f32; BANDS]], b: usize) {
    let n = rows.len();
    let level: Vec<f32> = rows.iter().map(|r| r[b]).collect();
    let change = |i: usize| level[(i + 1).min(n - 1)] - level[i.saturating_sub(1)];
    let mut sums = vec![0.0f64; n + 1];
    for i in 0..n {
        sums[i + 1] = sums[i] + f64::from(change(i)).powi(2);
    }
    for (i, r) in rows.iter_mut().enumerate() {
        let (a, z) = (i.saturating_sub(AROUND), (i + AROUND + 1).min(n));
        let usual = ((sums[z] - sums[a]) / (z - a) as f64).sqrt() as f32;
        // A silence that the recorder writes as zeros changes nothing, and says nothing.
        r[b] = if usual > 0.02 { (change(i) / usual).clamp(-2.5, 2.5) } else { 0.0 };
    }
}

/// A place where a piece of the shorter sound might be: `at` and `lag` in rows.
#[derive(Copy, Clone, Debug)]
struct Place {
    /// The middle of what they share, in the first one.
    at: f64,
    /// What to add to be in the second one.
    lag: f64,
    score: f32,
}

/// Every piece of `short` looked for in `long`.
fn places(short: &[[f32; BANDS]], long: &[[f32; BANDS]], each: &(dyn Fn(f32) -> bool + Sync)) -> Option<Vec<Place>> {
    let piece = if short.len() < PIECE * 3 / 2 { short.len() } else { PIECE };
    let count = if piece == short.len() { 1 } else { (2 * (short.len() - piece)).div_ceil(PIECE).clamp(2, MOST_PIECES) };
    let size = (2 * piece).max(1024).next_power_of_two().max((piece + long.len().min(20_000)).next_power_of_two());
    let step = size - piece + 1;
    let fft = Fft::new(size);
    let spectra = |rows: &[[f32; BANDS]], from: i64, n: usize| -> Vec<Spectrum> {
        let value = |i: usize, b: usize| usize::try_from(from + i as i64).ok().and_then(|i| rows.get(i)).map_or(0.0, |r| r[b]);
        (0..BANDS / 2)
            .map(|k| {
                let (mut re, mut im) = (vec![0.0; size], vec![0.0; size]);
                for i in 0..n {
                    (re[i], im[i]) = (value(i, 2 * k), value(i, 2 * k + 1));
                }
                fft.run(&mut re, &mut im, false);
                (re, im)
            })
            .collect()
    };
    // Lags from −piece to the end of the long one, block after block.
    let blocks = (long.len() + piece).div_ceil(step);
    let long_spectra: Vec<Mutex<Vec<Spectrum>>> = (0..blocks).map(|_| Mutex::default()).collect();
    let first = |block: usize| (block * step) as i64 - piece as i64;
    in_parallel(blocks, &|_| true, &|k| *long_spectra[k].lock().unwrap_or_else(|e| e.into_inner()) = spectra(long, first(k), size));
    let long_spectra: Vec<_> = long_spectra.into_iter().map(|m| m.into_inner().unwrap_or_else(|e| e.into_inner())).collect();

    let found: Mutex<Vec<Place>> = Mutex::new(Vec::new());
    let whole = in_parallel(count, each, &|k| {
        let start = if count == 1 { 0 } else { k * (short.len() - piece) / (count - 1) };
        let ours = spectra(&short[start..start + piece], 0, piece);
        let mut likeness = vec![0.0f32; blocks * step];
        let (mut re, mut im) = (vec![0.0; size], vec![0.0; size]);
        for (theirs, out) in long_spectra.iter().zip(likeness.chunks_mut(step)) {
            re.fill(0.0);
            im.fill(0.0);
            for ((ar, ai), (br, bi)) in ours.iter().zip(theirs) {
                for i in 0..size {
                    re[i] += ar[i] * br[i] + ai[i] * bi[i];
                    im[i] += ar[i] * bi[i] - ai[i] * br[i];
                }
            }
            fft.run(&mut re, &mut im, true);
            out.iter_mut().zip(&re).for_each(|(o, x)| *o = x / size as f32);
        }
        // Chance: about the same for each row they share.
        let shared = |i: usize| {
            let lag = i as i64 - piece as i64;
            (lag + piece as i64).min(long.len() as i64) - lag.max(0)
        };
        let mut scores: Vec<f32> = likeness.iter().enumerate().map(|(i, x)| if shared(i) >= LEAST.min(piece / 2) as i64 { x / (shared(i) as f32).sqrt() } else { 0.0 }).collect();
        let mut sizes: Vec<f32> = scores.iter().filter(|x| **x != 0.0).map(|x| x.abs()).collect();
        if sizes.is_empty() {
            return;
        }
        let middle = sizes.len() / 2;
        let chance = (*sizes.select_nth_unstable_by(middle, f32::total_cmp).1 / 0.6745).max((BANDS as f32).sqrt() * 0.2);
        scores.iter_mut().for_each(|x| *x /= chance);
        let near = |i: usize, k: i64| scores.get((i as i64 + k) as usize).copied().unwrap_or(0.0);
        let mut tops: Vec<usize> = (0..scores.len()).filter(|i| scores[*i] >= NOTICED && (-3..=3).all(|k| near(*i, k) <= scores[*i])).collect();
        tops.sort_by(|a, b| scores[*b].total_cmp(&scores[*a]));
        tops.truncate(PLACES);
        let places = tops.into_iter().map(|i| {
            let (l, score, r) = (near(i, -1), scores[i], near(i, 1));
            let bend = l - 2.0 * score + r;
            let top = if bend < 0.0 { (0.5 * (l - r) / bend).clamp(-0.5, 0.5) } else { 0.0 };
            let lag = i as i64 - piece as i64;
            let middle = (lag.max(0) + (lag + piece as i64).min(long.len() as i64)) as f64 / 2.0 - lag as f64;
            Place { at: start as f64 + middle, lag: lag as f64 + f64::from(top) - start as f64, score }
        });
        found.lock().unwrap_or_else(|e| e.into_inner()).extend(places);
    });
    whole.then(|| found.into_inner().unwrap_or_else(|e| e.into_inner()))
}

/// The lines that places agree on, the best first: (lag at zero, slope, score).
fn agreements(places: &[Place]) -> Vec<(f64, f64, f32)> {
    let mut lines: Vec<(Vec<Place>, f32)> = Vec::new();
    let mut places = places.to_vec();
    places.sort_by(|a, b| b.score.total_cmp(&a.score));
    places.truncate(MOST_PLACES);
    for p in &places {
        // One place per piece at most, near enough for two clocks that differ.
        let mut with: Vec<Place> = Vec::new();
        for q in places.iter().filter(|q| (q.lag - p.lag).abs() <= ASIDE + DRIFT * (q.at - p.at).abs()) {
            match with.iter_mut().find(|w| (w.at - q.at).abs() < 1.0) {
                Some(w) if w.score < q.score => *w = *q,
                Some(_) => {}
                None => with.push(*q),
            }
        }
        let score = with.iter().map(|q| q.score * q.score).sum::<f32>().sqrt();
        lines.push((with, score));
    }
    lines.sort_by(|a, b| b.1.total_cmp(&a.1));
    let least = lines.first().map_or(0.0, |l| if l.1 > SURE { l.1 * 0.5 } else { 0.0 });
    let mut best: Vec<(f64, f64, f32)> = Vec::new();
    for (with, score) in lines.into_iter().filter(|l| l.1 >= least) {
        let points: Vec<(f64, f64, f64)> = with.iter().map(|p| (p.at, p.lag, f64::from(p.score))).collect();
        let (zero, slope, _) = line(&points, 60.0 * RATE);
        let middle = points.iter().map(|p| p.0).sum::<f64>() / points.len().max(1) as f64;
        if best.iter().all(|b| (b.0 + b.1 * middle - zero - slope * middle).abs() > ASIDE) {
            best.push((zero, slope, score));
            if best.len() == MOST_LINES {
                break;
            }
        }
    }
    best
}

/// The straight line through `points` (x, y, weight), those far from it left aside: value at zero,
/// slope, and how sure the slope is (its standard error). Flat when they are less than `least` apart.
fn line(points: &[(f64, f64, f64)], least: f64) -> (f64, f64, f64) {
    let mut kept: Vec<(f64, f64, f64)> = points.to_vec();
    let mut found = (0.0, 0.0, f64::INFINITY);
    for _ in 0..6 {
        let w: f64 = kept.iter().map(|p| p.2).sum();
        if kept.is_empty() || w <= 0.0 {
            break;
        }
        let (mx, my) = (kept.iter().map(|p| p.0 * p.2).sum::<f64>() / w, kept.iter().map(|p| p.1 * p.2).sum::<f64>() / w);
        let wide = kept.iter().map(|p| p.2 * (p.0 - mx).powi(2)).sum::<f64>();
        let far = kept.iter().map(|p| p.0).fold(f64::MIN, f64::max) - kept.iter().map(|p| p.0).fold(f64::MAX, f64::min);
        let sloped = kept.len() >= 3 && far >= least && wide > 0.0;
        let slope = if sloped { kept.iter().map(|p| p.2 * (p.0 - mx) * (p.1 - my)).sum::<f64>() / wide } else { 0.0 };
        let zero = my - slope * mx;
        let aside = |p: &(f64, f64, f64)| (p.1 - zero - slope * p.0).abs();
        let spread = (kept.iter().map(|p| p.2 * aside(p).powi(2)).sum::<f64>() / w).sqrt();
        let error = if sloped { spread / (wide / w * (kept.len() - 2).max(1) as f64).sqrt() } else { f64::INFINITY };
        found = (zero, slope, error);
        let before = kept.len();
        kept.retain(|p| aside(p) <= (2.5 * spread).max(1e-9));
        if kept.len() == before {
            break;
        }
    }
    found
}

/// Looks for the part of `a` (from, to) in that of `b`. `None`: they have nothing in common, or `each`
/// stopped it.
pub fn compare(a: (&dyn AudioSource, &Print), of_a: (Time, Time), b: (&dyn AudioSource, &Print), of_b: (Time, Time), each: &(dyn Fn(f32) -> bool + Sync)) -> Option<Match> {
    let (ra, rb) = (a.1.part(of_a.0, of_a.1), b.1.part(of_b.0, of_b.1));
    if ra.len() > rb.len() {
        return compare(b, of_b, a, of_a, each).map(Match::reversed);
    }
    if ra.len() < 50 {
        return None;
    }
    let (from_a, from_b) = (ra.start as f64, rb.start as f64);
    let found = places(&a.1.rows[ra.clone()], &b.1.rows[rb.clone()], &|x| each(x * 0.7))?;
    let lines = agreements(&found);
    // In seconds of each sound, with what they share in the first one.
    let lines: Vec<Line> = lines
        .into_iter()
        .map(|(zero, slope, score)| {
            let zero = (zero + from_b - from_a - slope * from_a) / RATE;
            let start = (from_a / RATE).max((from_b / RATE - zero) / (1.0 + slope));
            let end = (ra.end as f64 / RATE).min((rb.end as f64 / RATE - zero) / (1.0 + slope));
            (Match { shift: zero, drift: slope, score }, start, end)
        })
        .collect();
    let fine = Fine::new(a.0, b.0);
    // Those worth a closer look, by a few excerpts.
    let glance = |lines: &[Line], from: f32, to: f32| -> Option<Vec<(Line, f32)>> {
        let heard: Mutex<Vec<(Line, f32)>> = Mutex::new(Vec::new());
        let whole = in_parallel(lines.len(), &|x| each(from + (to - from) * x), &|k| {
            let (coarse, start, end) = lines[k];
            let sound = fine.look(coarse, start, end, 12, false).1.0;
            heard.lock().unwrap_or_else(|e| e.into_inner()).push((lines[k], sound));
        });
        whole.then(|| heard.into_inner().unwrap_or_else(|e| e.into_inner()))
    };
    let mut close: Vec<(Line, f32)> = lines.iter().take(1).map(|l| (*l, 0.0)).collect();
    if lines.len() > 1 {
        let first = lines.len().min(LINES);
        close = glance(&lines[..first], 0.7, 0.8)?;
        // Many places that sound the same: the music repeats itself, and only one is the right one.
        if close.iter().filter(|c| c.1 > REPEATS).count() >= 3 {
            close.extend(glance(&lines[first..], 0.8, 0.9)?);
        }
        close.sort_by(|a, b| b.1.hypot(b.0.0.score).total_cmp(&a.1.hypot(a.0.0.score)));
    }
    let (mut best, mut next): (Option<Match>, f32) = (None, 0.0);
    for ((coarse, start, end), _) in close.into_iter().take(3) {
        let (exact, (sound, sure)) = fine.look(coarse, start, end, EXCERPTS, true);
        let score = coarse.score.hypot(sound);
        // Either of them alone, or both a little less.
        let both = coarse.score >= 7.5 && sound >= SOUND && sure >= 4.5;
        if coarse.score < ALONE && sure < SURE_SOUND && !both {
            continue;
        }
        match best {
            Some(b) if score <= b.score => next = next.max(score),
            _ => (best, next) = (Some(Match { score, ..exact }), best.map_or(next, |b| b.score)),
        }
    }
    // The same thing word for word at two places: nothing says which one.
    best.filter(|b| next < SAME * b.score)
}

/// Samples per second and per excerpt of the fine comparison, the most excerpts, and how far around
/// the coarse answer (samples).
const FINE_RATE: u32 = 16_000;
const FINE: usize = 1 << 15;
const EXCERPTS: usize = 72;
const REACH: usize = 640;
/// How far around a lag chance is measured (samples).
const NEAR: usize = 160;
/// How much the excerpts together must stand out from chance to be believed. (Among 1700 comparisons
/// of sounds with nothing in common, the best reached 5.4.)
const SURE_SOUND: f32 = 6.5;
/// The same against chance over all of the excerpts, knocks included.
const SOUND: f32 = 12.0;
/// The slopes tried around the coarse one.
const SLOPES: f64 = 120e-6;

/// The sounds themselves, all their frequencies counting the same.
struct Fine<'a> {
    sounds: [&'a dyn AudioSource; 2],
    slower: [Slower; 2],
    fft: Fft,
    window: Vec<f32>,
}

/// How alike two excerpts are, for each lag from −[`REACH`] to [`REACH`] around where they should be.
struct Excerpt {
    /// Its middle in the first sound (seconds), and what to add to be in the second one with no lag.
    at: f64,
    there: f64,
    /// 1: what chance gives; and what it gives around each lag.
    likeness: Vec<f32>,
    chance: Vec<f32>,
}

impl<'a> Fine<'a> {
    fn new(a: &'a dyn AudioSource, b: &'a dyn AudioSource) -> Fine<'a> {
        let window = (0..FINE).map(|i| (std::f32::consts::PI * (i as f32 + 0.5) / FINE as f32).sin().powi(2)).collect();
        Fine { sounds: [a, b], slower: [a, b].map(|s| Slower::new(s.sample_rate())), fft: Fft::new(FINE), window }
    }

    /// `coarse` made exact by what they share between `start` and `end` (in the first one), in at most
    /// `most` excerpts, and how much the sounds are the same there: against chance over the excerpts,
    /// then around that place. `slopes`: other drifts are tried.
    fn look(&self, coarse: Match, start: f64, end: f64, most: usize, slopes: bool) -> (Match, (f32, f32)) {
        let rate = f64::from(FINE_RATE);
        let long = FINE as f64 / rate;
        let count = (((end - start) / (long / 2.0)).floor() as usize).clamp(1, most);
        let found: Mutex<Vec<Excerpt>> = Mutex::new(Vec::new());
        let listen = |k: usize| {
            let middle = if count == 1 { (start + end) / 2.0 } else { start + long / 2.0 + (end - start - long).max(0.0) * k as f64 / (count - 1) as f64 };
            let from_a = ((middle - long / 2.0) * rate).round() as i64;
            let from_b = ((coarse.shift + (1.0 + coarse.drift) * middle - long / 2.0) * rate).round() as i64;
            let excerpts = [from_a, from_b].iter().enumerate().map(|(i, from)| self.slower[i].read(self.sounds[i], *from, FINE)).collect::<Vec<_>>();
            if let Some((likeness, chance)) = self.likeness(&excerpts[0], &excerpts[1]) {
                let one = Excerpt { at: from_a as f64 / rate + long / 2.0, there: (from_b - from_a) as f64 / rate, likeness, chance };
                found.lock().unwrap_or_else(|e| e.into_inner()).push(one);
            }
        };
        if slopes {
            in_parallel(count, &|_| true, &listen);
        } else {
            (0..count).for_each(listen);
        }
        let mut found = found.into_inner().unwrap_or_else(|e| e.into_inner());
        found.sort_by(|a, b| a.at.total_cmp(&b.at));
        let (Some(first), Some(last)) = (found.first(), found.last()) else { return (coarse, (0.0, 0.0)) };
        // All of them together, along every line: a voice lost in the noise at each place is not in
        // forty of them.
        let (middle, half) = ((first.at + last.at) / 2.0, (last.at - first.at) / 2.0);
        let told = slopes && half >= 20.0 && found.len() >= 6;
        // (Over hours, the coarse slope is already good.)
        let most = SLOPES.min(REACH as f64 / 2.0 / (half * rate).max(1.0));
        let steps = if slopes && half >= 2.0 { (most * half * rate).ceil() as i64 } else { 0 };
        let by = if steps > 0 { most / steps as f64 } else { 0.0 };
        let around: Vec<i64> = (-steps..=steps).collect();
        let best: Mutex<(f32, f64, i64)> = Mutex::new((0.0, 0.0, 0));
        let along = |k: usize| {
            let mut sum = vec![0.0f32; 2 * REACH + 1];
            for step in around.iter().skip(k * 16).take(16) {
                let slope = *step as f64 * by;
                sum.fill(0.0);
                for e in &found {
                    // Where the line goes in this excerpt, against its own place.
                    let moved = self.moved(&coarse, e, slope, middle);
                    let (from, to) = (moved.max(0) as usize, (2 * REACH as i64 + 1 + moved.min(0)).max(0) as usize);
                    let shift = (-moved).clamp(0, sum.len() as i64) as usize;
                    sum[shift..].iter_mut().zip(e.likeness.get(from..).unwrap_or_default()).take(to).for_each(|(s, x)| *s += x);
                }
                let likely = |i: usize| 1.0 - 0.2 * ((i as f32 - REACH as f32) / REACH as f32).powi(2);
                let Some((i, top)) = sum.iter().enumerate().map(|(i, x)| (i, x * likely(i))).max_by(|a, b| a.1.total_cmp(&b.1)) else { continue };
                let mut best = best.lock().unwrap_or_else(|e| e.into_inner());
                if top > best.0 {
                    *best = (top, slope, i as i64 - REACH as i64);
                }
            }
        };
        if around.len() > 1 {
            in_parallel(around.len().div_ceil(16), &|_| true, &along);
        } else {
            along(0);
        }
        let (top, slope, lag) = best.into_inner().unwrap_or_else(|e| e.into_inner());
        let many = (found.len() as f32).sqrt();
        let sure: f32 = found.iter().map(|e| usize::try_from(self.moved(&coarse, e, slope, middle) + lag + REACH as i64).ok().and_then(|i| Some(e.likeness.get(i)? / e.chance[i])).unwrap_or(0.0)).sum();
        let score = (top / many, sure / many);
        if score.0 < SOUND && score.1 < SURE_SOUND {
            return (coarse, score);
        }
        // The top of each excerpt near that line, where it has one: the line through them is exact.
        let mut points: Vec<(f64, f64, f64)> = Vec::new();
        for e in &found {
            let expected = self.moved(&coarse, e, slope, middle) + lag;
            let near = (expected - 24).max(1 - REACH as i64)..=(expected + 24).min(REACH as i64 - 1);
            let at = |l: i64| e.likeness[(l + REACH as i64) as usize];
            let Some((l, top)) = near.map(|l| (l, at(l))).max_by(|a, b| a.1.total_cmp(&b.1)) else { continue };
            if top >= 4.5 {
                let (before, after) = (at(l - 1), at(l + 1));
                let bend = before - 2.0 * top + after;
                let between = if bend < 0.0 { (0.5 * (before - after) / bend).clamp(-0.5, 0.5) } else { 0.0 };
                points.push((e.at - middle, e.there + (l as f64 + f64::from(between)) / rate, f64::from(top)));
            }
        }
        let on_line = |slope: f64| coarse.shift + coarse.drift * middle + lag as f64 / rate - slope * middle;
        if points.len() < 3 {
            let drift = if told { coarse.drift + slope } else { 0.0 };
            return (Match { shift: if told { on_line(drift) } else { points.first().map_or(on_line(0.0), |p| p.1) }, drift, ..coarse }, score);
        }
        let (there, slope, error) = line(&points, 45.0);
        if slope.abs() > 3.0 * error && slope.abs() < DRIFT {
            return (Match { shift: there - slope * middle, drift: slope, ..coarse }, score);
        }
        // The same clock, or too short to tell.
        let (there, _, _) = line(&points, f64::INFINITY);
        (Match { shift: there, drift: 0.0, ..coarse }, score)
    }

    /// The lag of an excerpt when the slope is `slope` more than the coarse one, around `middle`.
    fn moved(&self, coarse: &Match, e: &Excerpt, slope: f64, middle: f64) -> i64 {
        let line = coarse.shift + coarse.drift * e.at + slope * (e.at - middle);
        ((line - e.there) * f64::from(FINE_RATE)).round() as i64
    }

    /// How alike they are for each lag of `y` on `x`, 1 being what chance gives, and what it gives
    /// around that lag; `None`: nothing to hear.
    fn likeness(&self, x: &[f32], y: &[f32]) -> Option<(Vec<f32>, Vec<f32>)> {
        let n = FINE;
        let mut re: Vec<f32> = x.iter().zip(&self.window).map(|(x, w)| x * w).collect();
        let mut im: Vec<f32> = y.iter().zip(&self.window).map(|(x, w)| x * w).collect();
        self.fft.run(&mut re, &mut im, false);
        let bin = |f: f64| (f * n as f64 / f64::from(FINE_RATE)) as usize;
        let (mut cr, mut ci) = (vec![0.0f32; n], vec![0.0f32; n]);
        for k in bin(FROM)..bin(TO) {
            let m = n - k;
            let (ar, ai) = ((re[k] + re[m]) * 0.5, (im[k] - im[m]) * 0.5);
            let (br, bi) = ((im[k] + im[m]) * 0.5, (re[m] - re[k]) * 0.5);
            let (r, i) = (ar * br + ai * bi, ar * bi - ai * br);
            let size = (r * r + i * i).sqrt();
            if size > 1e-12 {
                // The highest ones count less: they do not survive half a sample of difference.
                let much = (std::f32::consts::FRAC_PI_2 * k as f32 / (n / 2) as f32).cos().powi(2);
                (cr[k], ci[k]) = (much * r / size, much * i / size);
                (cr[m], ci[m]) = (cr[k], -ci[k]);
            }
        }
        self.fft.run(&mut cr, &mut ci, true);
        let chance = cr.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>() / n as f64;
        // Two knocks that have nothing in common are alike all around where they meet: chance is
        // more generous there.
        let (reach, around) = (REACH as i64, NEAR as i64);
        let at = |l: i64| cr[l.rem_euclid(n as i64) as usize];
        let mut sums = vec![0.0f64];
        for l in -reach - around..=reach + around {
            sums.push(sums[sums.len() - 1] + f64::from(at(l)).powi(2));
        }
        let here = |i: usize| (sums[i + 2 * NEAR + 1] - sums[i]) / (2 * NEAR + 1) as f64;
        (chance > 0.0).then(|| (0..=2 * REACH).map(|i| (at(i as i64 - reach) / chance.sqrt() as f32, (here(i) / chance).sqrt().max(1.0) as f32)).unzip())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AudioBuffer;
    use crate::source::Clip;

    const SR: u32 = 48_000;

    struct Dice(u32);
    impl Dice {
        fn next(&mut self) -> f32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 17;
            self.0 ^= self.0 << 5;
            self.0 as f32 / u32::MAX as f32
        }
    }

    /// Somebody who talks: syllables of a changing pitch, breaths, consonants. The clock runs
    /// `ppm` millionths faster than it should.
    fn talk(seconds: f32, seed: u32, ppm: f64) -> Vec<f32> {
        let mut dice = Dice(seed);
        let mut out = vec![0.0; (seconds * SR as f32) as usize];
        let mut at = 0.1f64;
        while at < f64::from(seconds) {
            let (long, pitch, loud) = (0.08 + 0.2 * dice.next(), 90.0 + 120.0 * dice.next(), 0.05 + 0.2 * dice.next());
            let (hiss, bright) = (dice.next() < 0.4, 300.0 + 2500.0 * dice.next());
            let from = (at * f64::from(SR) * (1.0 + ppm * 1e-6)).round() as usize;
            let mut before = 0.0;
            for (i, o) in out.iter_mut().skip(from).take((long * SR as f32) as usize).enumerate() {
                let t = i as f32 / SR as f32;
                let shape = (t / 0.01).min(1.0) * ((long - t) / 0.03).clamp(0.0, 1.0);
                let voice: f32 = (1..24).map(|h| h as f32 * pitch).map(|f| (TAU * f * t).sin() * (-((f - bright) / 700.0).powi(2)).exp()).sum();
                let breath = dice.next() * 2.0 - 1.0;
                *o += shape * loud * if hiss && t < 0.06 { breath - before } else { voice };
                before = breath;
            }
            at += f64::from(long + if dice.next() < 0.15 { 0.3 + dice.next() } else { 0.02 });
        }
        out
    }

    /// The same, from the other end of a room: echoes, and the noise of the microphone.
    fn far(sound: &[f32], noise: f32, seed: u32) -> Vec<f32> {
        let mut dice = Dice(seed);
        let echoes: Vec<(usize, f32)> = (0..40).map(|_| ((dice.next() * 0.25 * SR as f32) as usize + 200, dice.next() - 0.5)).collect();
        (0..sound.len())
            .map(|i| {
                let echo: f32 = echoes.iter().filter(|e| e.0 <= i).map(|(late, much)| sound[i - late] * much * (-(*late as f32) / (0.08 * SR as f32)).exp()).sum();
                0.4 * (sound[i] + echo) + noise * (dice.next() - 0.5)
            })
            .collect()
    }

    fn clip(samples: Vec<f32>) -> (Clip, Print) {
        let mut data = AudioBuffer::new(1, samples.len());
        data.channel_mut(0).copy_from_slice(&samples);
        let clip = Clip { sample_rate: SR, data };
        let print = Print::of(&clip, &|_| true).unwrap();
        (clip, print)
    }

    fn all(a: &(Clip, Print), b: &(Clip, Print)) -> Option<Match> {
        compare((&a.0, &a.1), (Time::ZERO, a.1.length()), (&b.0, &b.1), (Time::ZERO, b.1.length()), &|_| true)
    }

    fn close(m: Option<Match>, at: f64, there: f64) {
        let m = m.expect("the same moment");
        let off = m.shift + (1.0 + m.drift) * at - there;
        assert!(off.abs() < 0.0005, "{:.2} ms aside: {m:?}", off * 1e3);
    }

    #[test]
    fn two_microphones_of_the_same_moment() {
        let scene = talk(40.0, 7, 0.0);
        // The second one started 6.3 s later, and is far from the voice.
        let near = clip(scene[..30 * SR as usize].to_vec());
        let second = clip(far(&scene, 0.02, 3)[(6.3 * SR as f32) as usize..].to_vec());
        close(all(&near, &second), 15.0, 8.7);
        close(all(&second, &near), 8.7, 15.0);
        // Only what a clip plays of it.
        let s = Time::from_seconds;
        let m = compare((&near.0, &near.1), (s(12.0), s(17.0)), (&second.0, &second.1), (s(2.0), s(20.0)), &|_| true);
        close(m, 14.5, 8.2);
        let elsewhere = compare((&near.0, &near.1), (s(0.0), s(6.0)), (&second.0, &second.1), (s(5.0), s(30.0)), &|_| true);
        assert_eq!(elsewhere, None);
    }

    #[test]
    fn two_clocks() {
        let one = clip(talk(150.0, 11, 0.0));
        let other = clip(far(&talk(150.0, 11, 70.0), 0.01, 5));
        let m = all(&one, &other).unwrap();
        assert!((m.drift * 1e6 - 70.0).abs() < 2.0, "{:.1} ppm", m.drift * 1e6);
        close(Some(m), 140.0, 140.0 * (1.0 + 70e-6));
        let back = m.reversed();
        assert!((back.shift + (1.0 + back.drift) * (m.shift + (1.0 + m.drift) * 33.0) - 33.0).abs() < 1e-9);
    }

    #[test]
    fn nothing_in_common() {
        let one = clip(talk(30.0, 21, 0.0));
        for seed in 31..37 {
            assert_eq!(all(&one, &clip(far(&talk(20.0, seed, 0.0), 0.01, seed))), None, "voice {seed}");
        }
        let mut dice = Dice(9);
        let noise = clip((0..20 * SR).map(|_| 0.1 * (dice.next() - 0.5)).collect());
        assert_eq!(all(&one, &noise), None);
        assert_eq!(all(&one, &clip(vec![0.0; 20 * SR as usize])), None);
        assert_eq!(all(&one, &clip(Vec::new())), None);
        assert_eq!(all(&one, &clip(vec![0.3; 100])), None);
    }

    #[test]
    fn the_same_thing_twice_says_nothing() {
        let jingle = talk(6.0, 41, 0.0);
        let show = [talk(9.0, 42, 0.0), jingle.clone(), talk(8.0, 43, 0.0), jingle.clone(), talk(5.0, 44, 0.0)].concat();
        assert_eq!(all(&clip(jingle), &clip(show.clone())), None);
        // With what comes before it, only one place is right.
        close(all(&clip(show[5 * SR as usize..15 * SR as usize].to_vec()), &clip(show)), 5.0, 10.0);
    }

    #[test]
    fn can_be_stopped() {
        let one = clip(talk(10.0, 51, 0.0));
        assert!(Print::of(&one.0, &|_| false).is_none());
        let whole = (Time::ZERO, one.1.length());
        assert_eq!(compare((&one.0, &one.1), whole, (&one.0, &one.1), whole, &|_| false), None);
        close(all(&one, &one), 5.0, 5.0);
    }

    /// Real sounds, in a file: `label first from to second from to shift drift(millionths)`, `-` for
    /// nothing in common; the sounds are in `w`, beside it.
    #[test]
    #[ignore = "needs sounds"]
    fn on_files() {
        let list = std::path::PathBuf::from(std::env::var("RUSTYVEG_ALIGN").unwrap());
        let mut known: std::collections::HashMap<String, (Clip, Print)> = Default::default();
        let mut results: std::collections::BTreeMap<String, (usize, usize, usize, f64)> = Default::default();
        for l in std::fs::read_to_string(&list).unwrap().lines() {
            let w: Vec<&str> = l.split_whitespace().collect();
            for name in [w[1], w[4]] {
                known.entry(name.into()).or_insert_with(|| {
                    let clip = crate::wav::decode_wav(&std::fs::read(list.with_file_name(format!("w/{name}.wav"))).unwrap()).unwrap();
                    let print = Print::of(&clip, &|_| true).unwrap();
                    (clip, print)
                });
            }
            let n = |k: usize| w[k].parse::<f64>().unwrap();
            let time = |k: usize| Time::from_seconds(n(k));
            let (a, b) = (&known[w[1]], &known[w[4]]);
            let found = compare((&a.0, &a.1), (time(2), time(3)), (&b.0, &b.1), (time(5), time(6)), &|_| true);
            let r = results.entry(w[0].into()).or_default();
            let at = (n(2) + n(3)) / 2.0;
            let off = found.filter(|_| w[7] != "-").map(|m| (m.shift + m.drift * at - n(7) - n(8) * 1e-6 * at).abs());
            match (found, off) {
                (None, _) if w[7] == "-" => r.0 += 1,
                (None, _) => r.1 += 1,
                (_, Some(off)) if off < 0.02 => (r.0, r.3) = (r.0 + 1, r.3.max(off)),
                (m, _) => {
                    r.2 += 1;
                    println!("WRONG {l}: {m:?}");
                }
            }
        }
        for (label, (right, missed, wrong, off)) in results {
            println!("{label:12} right {right:3}  missed {missed:3}  WRONG {wrong:3}  worst {:.2} ms", off * 1e3);
        }
    }
}
