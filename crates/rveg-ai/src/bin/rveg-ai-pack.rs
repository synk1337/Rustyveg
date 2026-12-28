//! Makes the files of the models that come with the AI engine, from what their authors publish (see
//! `packaging/ai-engine.ps1`): those of the cutout tool, from a folder; that of the slow motion, from a file.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [what @ ("cutout" | "between"), from, to] = args.iter().map(String::as_str).collect::<Vec<_>>()[..] else {
        eprintln!("rveg-ai-pack cutout FOLDER FILE\nrveg-ai-pack between flownet.pkl FILE");
        std::process::exit(2);
    };
    let read = |name: &str| std::fs::read(std::path::Path::new(from).join(name).with_extension("onnx")).map_err(|e| format!("{name}: {e}"));
    let made = if what == "cutout" { rveg_ai::pack_sam(read) } else { std::fs::read(from).map_err(|e| format!("{from}: {e}")).and_then(|b| rveg_ai::pack_rife(&b)) };
    let done = made.and_then(|file| std::fs::write(to, &file).map(|()| file.len()).map_err(|e| e.to_string()));
    match done {
        Ok(size) => println!("{to}: {:.1} MB", size as f64 / 1e6),
        Err(why) => {
            eprintln!("{why}");
            std::process::exit(1);
        }
    }
}
