//! Pipes wide enough for pictures.
//!
//! A frame in 4K weighs 12 to 33 MB. Through a pipe of the usual 64 KB, FFmpeg and Rustyveg wake each other
//! up hundreds of times for each one, and that takes longer than decoding it: with a megabyte, frames come
//! twice as fast.

use std::io::{self, Read, Write};
use std::process::{Child, Command, Stdio};

pub(crate) type From = Box<dyn Read + Send + Sync>;
pub(crate) type To = Box<dyn Write + Send + Sync>;

/// Starts a command whose pictures are read (its standard output).
pub(crate) fn read(cmd: &mut Command, start: impl FnOnce(&mut Command) -> io::Result<Child>) -> io::Result<(Child, From)> {
    if let Some((ours, theirs)) = wide() {
        let child = start(cmd.stdout(theirs));
        // As long as someone here holds its end too, what is read has no end.
        cmd.stdout(Stdio::null());
        return child.map(|c| (c, Box::new(ours) as From));
    }
    let mut child = start(cmd.stdout(Stdio::piped()))?;
    let out = child.stdout.take().ok_or_else(|| io::Error::other(rveg_core::tr!("ffmpeg: no output")))?;
    Ok((child, Box::new(out)))
}

/// Starts a command that is given pictures (its standard input).
pub(crate) fn write(cmd: &mut Command) -> io::Result<(Child, To)> {
    if let Some((theirs, ours)) = wide() {
        let child = cmd.stdin(theirs).spawn();
        cmd.stdin(Stdio::null());
        return child.map(|c| (c, Box::new(ours) as To));
    }
    let mut child = cmd.stdin(Stdio::piped()).spawn()?;
    let to = child.stdin.take().ok_or_else(|| io::Error::other("no input"))?;
    Ok((child, Box::new(to)))
}

/// The end that is read, and the one that is written.
#[cfg(windows)]
fn wide() -> Option<(std::fs::File, std::fs::File)> {
    use std::os::windows::io::{FromRawHandle, RawHandle};
    const BYTES: u32 = 1 << 20;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreatePipe(read: *mut RawHandle, write: *mut RawHandle, attributes: *const std::ffi::c_void, bytes: u32) -> i32;
    }
    let (mut read, mut write): (RawHandle, RawHandle) = (std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: two places for the handles; without attributes, no other program gets them.
    if unsafe { CreatePipe(&mut read, &mut write, std::ptr::null(), BYTES) } == 0 {
        return None;
    }
    // SAFETY: both were just opened, and nobody else closes them.
    Some(unsafe { (std::fs::File::from_raw_handle(read), std::fs::File::from_raw_handle(write)) })
}

/// The pipes of Linux and macOS grow by themselves.
#[cfg(not(windows))]
fn wide() -> Option<(std::fs::File, std::fs::File)> {
    None
}
