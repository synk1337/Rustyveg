//! The memory of the computer: what is free, and how much of it the RAM preview may take.
//!
//! A program that finds no memory is stopped by Windows or by itself, whichever program took the
//! rest: the RAM preview, which would fill any amount of it, always leaves some. What counts as
//! free is the lesser of two figures: the memory chips have left, and what Windows still accepts to
//! promise (the *commit*, page file included), which programs often use up first: they reserve much
//! more than they touch.

use std::sync::OnceLock;
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::time::Duration;

const MB: usize = 1 << 20;
const GB: usize = 1 << 30;

/// The computer's memory at a given moment (bytes).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Memory {
    /// What a program can still take.
    pub free: usize,
    pub total: usize,
    /// What the RAM preview leaves free, for the other programs and the renders in progress.
    pub spare: usize,
}

impl Memory {
    pub fn now() -> Option<Memory> {
        let (free, total) = os::memory()?;
        Some(Memory { free, total, spare: chosen_spare().unwrap_or_else(|| Memory::spare_of(total)) })
    }

    /// A tenth of the memory, between 768 MB and 4 GB.
    fn spare_of(total: usize) -> usize {
        (total / 10).clamp(768 * MB, 4 * GB)
    }

    /// What the RAM preview may still take.
    pub fn room(&self) -> usize {
        self.free.saturating_sub(self.spare)
    }

    /// What it has to give back: nothing until a quarter of what must stay free is gone, so that it
    /// does not go back and forth with every program that starts.
    pub fn owed(&self) -> usize {
        if self.free < self.spare / 4 * 3 { self.spare - self.free } else { 0 }
    }
}

/// The memory of the computer in all (bytes), if known.
pub fn total() -> Option<usize> {
    os::memory().map(|(_, total)| total)
}

/// `RUSTYVEG_SPARE_MB`: another amount to leave free, to try a computer short of memory.
fn chosen_spare() -> Option<usize> {
    static CHOSEN: OnceLock<Option<usize>> = OnceLock::new();
    *CHOSEN.get_or_init(|| std::env::var("RUSTYVEG_SPARE_MB").ok()?.trim().parse::<usize>().ok().map(|mb| mb.saturating_mul(MB)))
}

/// What the RAM preview may take (bytes).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Budget {
    /// At most: chosen, or automatic.
    pub most: usize,
    /// With the memory that is free now.
    pub now: usize,
}

impl Budget {
    /// `chosen_mb`: at most 90 % of the computer's memory; 0: automatic, half of the free memory,
    /// between 256 MB and 16 GB. `held`: what the RAM preview takes already, which counts as free.
    pub fn of(chosen_mb: u32, held: usize, memory: Option<Memory>) -> Budget {
        let most = match chosen_mb {
            0 => (memory.map_or(4 * GB, |m| m.free + held) / 2).clamp(256 * MB, 16 * GB),
            mb => (mb as usize).saturating_mul(MB).min(memory.map_or(usize::MAX, |m| m.total / 10 * 9)).max(256 * MB),
        };
        Budget { most, now: memory.map_or(most, |m| most.min(held + m.room())) }
    }
}

/// How often the memory is looked at while something could be given back.
const EVERY: Duration = Duration::from_millis(500);

/// Calls `wake` when memory has to be given back, as long as it lives: the interface may be at rest,
/// or its window minimized, while another program fills the memory.
pub struct Watch(#[allow(dead_code)] Sender<()>);

impl Watch {
    pub fn new(wake: impl Fn() + Send + 'static) -> Watch {
        let (tx, rx) = channel::<()>();
        // Without a thread, the memory is still looked at whenever the interface is drawn.
        let _ = std::thread::Builder::new().name("memory".into()).spawn(move || {
            while rx.recv_timeout(EVERY) == Err(RecvTimeoutError::Timeout) {
                if Memory::now().is_some_and(|m| m.owed() > 0) {
                    wake();
                }
            }
        });
        Watch(tx)
    }
}

#[cfg(windows)]
mod os {
    #[repr(C)]
    struct MemoryStatusEx {
        length: u32,
        memory_load: u32,
        total_phys: u64,
        avail_phys: u64,
        total_page_file: u64,
        avail_page_file: u64,
        total_virtual: u64,
        avail_virtual: u64,
        avail_extended_virtual: u64,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalMemoryStatusEx(status: *mut MemoryStatusEx) -> i32;
    }

    /// What can still be taken, and the physical memory in all (bytes). Despite its name,
    /// `avail_page_file` is what this program can still commit, memory included.
    pub fn memory() -> Option<(usize, usize)> {
        let mut s = MemoryStatusEx { length: std::mem::size_of::<MemoryStatusEx>() as u32, memory_load: 0, total_phys: 0, avail_phys: 0, total_page_file: 0, avail_page_file: 0, total_virtual: 0, avail_virtual: 0, avail_extended_virtual: 0 };
        // SAFETY: valid MEMORYSTATUSEX, its size filled in as Windows requires.
        (unsafe { GlobalMemoryStatusEx(&mut s) } != 0).then_some((s.avail_phys.min(s.avail_page_file) as usize, s.total_phys as usize))
    }
}

#[cfg(not(windows))]
mod os {
    pub fn memory() -> Option<(usize, usize)> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memory(free: usize, total: usize) -> Memory {
        Memory { free, total, spare: Memory::spare_of(total) }
    }

    #[test]
    fn some_memory_always_stays_free() {
        // A small computer, a usual one, a large one.
        assert_eq!([4 * GB, 20 * GB, 128 * GB].map(Memory::spare_of), [768 * MB, 2 * GB, 4 * GB]);
        let m = memory(10 * GB, 20 * GB);
        assert_eq!((m.room(), m.owed()), (8 * GB, 0));
        // Down to what must stay free: nothing more to take, nothing to give back yet.
        assert_eq!((memory(2 * GB, 20 * GB).room(), memory(1600 * MB, 20 * GB).owed()), (0, 0));
        assert_eq!((memory(GB, 20 * GB).room(), memory(GB, 20 * GB).owed()), (0, GB));
    }

    #[test]
    fn the_size_chosen_is_a_maximum() {
        let m = Some(memory(10 * GB, 20 * GB));
        assert_eq!(Budget::of(4096, 0, m), Budget { most: 4 * GB, now: 4 * GB });
        // More than what is free: what is, with what it has already.
        assert_eq!(Budget::of(16 * 1024, 0, m), Budget { most: 16 * GB, now: 8 * GB });
        assert_eq!(Budget::of(16 * 1024, 3 * GB, m), Budget { most: 16 * GB, now: 11 * GB });
        // Never below 256 MB nor above 90 % of the computer's.
        assert_eq!(Budget::of(10, 0, m).most, 256 * MB);
        assert_eq!(Budget::of(u32::MAX, 0, m).most, 20 * GB / 10 * 9);
        // Automatic: half of what is free.
        assert_eq!(Budget::of(0, 0, m), Budget { most: 5 * GB, now: 5 * GB });
        assert_eq!(Budget::of(0, 2 * GB, m).most, 6 * GB);
        assert_eq!(Budget::of(0, 0, Some(memory(200 * GB, 256 * GB))).most, 16 * GB);
        // Nothing to spare; memory unknown.
        assert_eq!(Budget::of(0, 0, Some(memory(GB, 20 * GB))), Budget { most: 512 * MB, now: 0 });
        assert_eq!(Budget::of(1024, 0, None), Budget { most: GB, now: GB });
    }

    #[cfg(windows)]
    #[test]
    fn windows_tells_the_memory() {
        let m = Memory::now().unwrap();
        assert!(m.total > GB && m.free > 0 && m.free <= m.total, "{m:?}");
        assert_eq!(total(), Some(m.total));
    }

    #[test]
    fn the_watch_ends_with_its_owner() {
        let alive = std::sync::Arc::new(());
        let held = alive.clone();
        let watch = Watch::new(move || {
            let _ = &held;
        });
        drop(watch);
        let t0 = std::time::Instant::now();
        while std::sync::Arc::strong_count(&alive) > 1 {
            assert!(t0.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
