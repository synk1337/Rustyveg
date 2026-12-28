//! Makes the files of the models that come with the AI engine, from what their authors publish (see
//! `packaging/ai-engine.ps1`): those of the cutout tool, from a folder; that of the slow motion, from a file; those that
//! take a sound apart, from two files.

use std::path::Path;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let file = |path: &str| std::fs::read(path).map_err(|e| format!("{path}: {e}"));
    let (made, to) = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["cutout", from, to] => {
            let read = |name: &str| std::fs::read(Path::new(from).join(name).with_extension("onnx")).map_err(|e| format!("{name}: {e}"));
            (rveg_ai::pack_sam(read), to)
        }
        ["between", from, to] => (file(from).and_then(|b| rveg_ai::pack_rife(&b)), to),
        ["apart", video, song, to] => (file(video).and_then(|v| rveg_ai::pack_apart(&v, &file(song)?)), to),
        _ => {
            eprintln!("rveg-ai-pack cutout FOLDER FILE\nrveg-ai-pack between flownet.pkl FILE\nrveg-ai-pack apart model.safetensors checkpoint.th FILE");
            std::process::exit(2);
        }
    };
    let done = made.and_then(|file| std::fs::write(to, &file).map(|()| file.len()).map_err(|e| e.to_string()));
    match done {
        Ok(size) => println!("{to}: {:.1} MB", size as f64 / 1e6),
        Err(why) => {
            eprintln!("{why}");
            std::process::exit(1);
        }
    }
}
