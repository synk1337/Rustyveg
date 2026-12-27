//! Makes the file of the models of the cutout tool, from the folder where they were downloaded (see
//! `packaging/ai-engine.ps1`).

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [from, to] = &args[..] else {
        eprintln!("rveg-ai-pack FOLDER FILE");
        std::process::exit(2);
    };
    let read = |name: &str| std::fs::read(std::path::Path::new(from).join(name).with_extension("onnx")).map_err(|e| format!("{name}: {e}"));
    let done = rveg_ai::pack_sam(read).and_then(|file| std::fs::write(to, &file).map(|()| file.len()).map_err(|e| e.to_string()));
    match done {
        Ok(size) => println!("{to}: {:.1} MB", size as f64 / 1e6),
        Err(why) => {
            eprintln!("{why}");
            std::process::exit(1);
        }
    }
}
