//! The kills found in a whole video: the list of Counter-Strike drawn by FFmpeg on a moving picture.
//! Nothing runs without FFmpeg.

use rveg_media::{kills, probe, tools};

#[test]
fn the_kills_of_a_video_are_found_to_a_fraction_of_a_second() {
    let Some(tools) = tools() else { return };
    let dir = std::env::temp_dir().join(format!("rustyveg-kills-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("folder");
    let path = dir.join("match.mp4");
    // Where a line is, when, and whether it has the red frame or is filled with it.
    let line = |top: u32, from: f64, to: f64, color: &str, thick: &str| format!("drawbox=x=1040:y={top}:w=210:h=20:color={color}:t={thick}:enable='between(t,{from},{to})'");
    let (red, dark, dead) = ("0xE1140A", "0x28231E", "0x781E14");
    let mut draw = Vec::new();
    // Two kills in a row, the second one under the first then in its place; someone else's kill; a
    // death; and a last kill.
    for (top, from, to, frame) in [(50, 10.0, 17.0, true), (74, 12.0, 17.0, true), (50, 17.1, 19.0, true), (50, 20.0, 27.0, false), (50, 31.0, 38.0, true)] {
        draw.push(line(top, from, to, dark, "fill"));
        if frame {
            draw.push(line(top, from, to, red, "2"));
        }
    }
    draw.push(line(74, 22.0, 29.0, dead, "fill"));
    let made = rveg_media::command(&tools.ffmpeg)
        .args(["-v", "error", "-y", "-f", "lavfi", "-i", "gradients=s=1280x720:r=30:d=42:c0=0x203040:c1=0x506050:speed=0.02", "-vf", &draw.join(","), "-g", "60", "-pix_fmt", "yuv420p"])
        .arg(&path)
        .status()
        .is_ok_and(|s| s.success());
    if made {
        let info = probe(&path).expect("read").video.expect("a picture");
        let found = kills(&path, &info, 42.0, &|_| true).expect("watched").expect("to the end");
        let right = found.len() == 3 && found.iter().zip([10.0, 12.0, 31.0]).all(|(f, wanted)| (f - wanted).abs() < 0.4);
        assert!(right, "{found:?}");
        assert_eq!(kills(&path, &info, 42.0, &|_| false), Ok(None), "stopped");
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(made, "FFmpeg could not make the video");
}
