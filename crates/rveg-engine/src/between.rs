//! The frames a slowed-down clip lacks, made by something better than the optical flow when there is one:
//! the AI engine of the editor ([`Resample::Ai`](crate::Resample)). This crate does not know it: the
//! program that renders says who makes them ([`make_with`]), and both render engines ask here where
//! the points of such a frame come from ([`ways`]). Without anyone, or when it cannot, the optical flow
//! makes them.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use rveg_video::Frame;
use rveg_video::between::Ways;

use crate::render_video::FlowKey;

/// Two neighboring frames of a clip, as they are looked at: red, green and blue of each point (bytes).
pub struct Pair {
    pub width: u32,
    pub height: u32,
    pub pictures: [Vec<u8>; 2],
}

type Maker = dyn Fn(&Pair, f32) -> Option<Ways> + Send + Sync;

/// The size at which frames of `width × height` are looked at.
type Size = fn(u32, u32) -> (u32, u32);

static MAKER: RwLock<Option<(Arc<Maker>, Size)>> = RwLock::new(None);

/// From now on, the frame a part of the way between two others is made by `maker`; `size`: how large it
/// wants to see them.
pub fn make_with(size: Size, maker: impl Fn(&Pair, f32) -> Option<Ways> + Send + Sync + 'static) {
    *MAKER.write().unwrap_or_else(PoisonError::into_inner) = Some((Arc::new(maker), size));
}

/// Does someone make them?
pub fn is_made() -> bool {
    MAKER.read().unwrap_or_else(PoisonError::into_inner).is_some()
}

static MISSED: AtomicU64 = AtomicU64::new(0);

/// How many frames were asked for that no one made: the optical flow did.
pub fn missed() -> u64 {
    MISSED.load(Ordering::Relaxed)
}

/// What was found, most recent last: a frame at rest is rendered again at each change of its clip.
static FOUND: Mutex<Vec<(FlowKey, u32, Arc<Ways>)>> = Mutex::new(Vec::new());
/// The pairs they are from: at 25 %, three frames in a row are between the same two.
static PAIRS: Mutex<Vec<(FlowKey, Arc<Pair>)>> = Mutex::new(Vec::new());
/// Memory of the first ones (bytes); how many of the others.
const FOUND_MOST: usize = 256 << 20;
const PAIRS_KEPT: usize = 4;

/// Forgets what was found: the tests.
pub fn forget() {
    FOUND.lock().unwrap_or_else(PoisonError::into_inner).clear();
    PAIRS.lock().unwrap_or_else(PoisonError::into_inner).clear();
}

/// Takes the one `is` tells to the end of the list: it was just used.
fn used<T>(list: &mut Vec<T>, is: impl Fn(&T) -> bool) -> Option<&T> {
    let i = list.iter().position(is)?;
    let it = list.remove(i);
    list.push(it);
    list.last()
}

/// Where the points of the frame at `progress` between two others come from. `key`: those two, `size`
/// theirs; `small` gives both at the size asked for. `None`: no one makes such frames, or not this one.
pub fn ways<E>(key: FlowKey, progress: f32, (width, height): (u32, u32), small: impl FnOnce(u32, u32) -> Result<[Frame; 2], E>) -> Result<Option<Arc<Ways>>, E> {
    let none = || {
        MISSED.fetch_add(1, Ordering::Relaxed);
        Ok(None)
    };
    let Some((maker, size)) = MAKER.read().unwrap_or_else(PoisonError::into_inner).clone() else { return none() };
    let at = progress.to_bits();
    if let Some((_, _, found)) = used(&mut FOUND.lock().unwrap_or_else(PoisonError::into_inner), |f| f.0 == key && f.1 == at) {
        return Ok(Some(found.clone()));
    }
    let known = used(&mut PAIRS.lock().unwrap_or_else(PoisonError::into_inner), |p| p.0 == key).map(|p| p.1.clone());
    let pair = match known {
        Some(pair) => pair,
        None => {
            let (w, h) = size(width, height);
            let bytes = |f: &Frame| f.pixels().iter().flat_map(|p| [p.r, p.g, p.b].map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8)).collect();
            let pair = Arc::new(Pair { width: w, height: h, pictures: small(w, h)?.each_ref().map(bytes) });
            let mut pairs = PAIRS.lock().unwrap_or_else(PoisonError::into_inner);
            if pairs.iter().all(|p| p.0 != key) {
                if pairs.len() >= PAIRS_KEPT {
                    pairs.remove(0);
                }
                pairs.push((key, pair.clone()));
            }
            pair
        }
    };
    let Some(found) = maker(&pair, progress).map(Arc::new) else { return none() };
    let mut kept = FOUND.lock().unwrap_or_else(PoisonError::into_inner);
    if kept.iter().all(|f| (f.0, f.1) != (key, at)) {
        kept.push((key, at, found.clone()));
        while kept.len() > 1 && kept.iter().map(|f| f.2.bytes()).sum::<usize>() > FOUND_MOST {
            kept.remove(0);
        }
    }
    Ok(Some(found))
}
