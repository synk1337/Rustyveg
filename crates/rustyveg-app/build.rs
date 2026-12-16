//! Sous Windows (MSVC) : icône et informations de version de `rustyveg.exe`, compilées par le
//! `rc.exe` du kit Windows puis passées à l'éditeur de liens. Sans `rc.exe`, l'exécutable est
//! construit sans icône (la fenêtre garde la sienne).

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let ico = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/rustyveg.ico");
    println!("cargo:rerun-if-changed={}", ico.display());
    println!("cargo:rerun-if-env-changed=RC");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") || env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    let Some(rc) = find_rc() else {
        println!("cargo:warning=rc.exe introuvable (kit Windows) : rustyveg.exe sera sans icône");
        return;
    };
    let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let version = env::var("CARGO_PKG_VERSION").expect("version");
    let mut n: Vec<u16> = version.split(['.', '-', '+']).take(3).map(|p| p.parse().unwrap_or(0)).collect();
    n.resize(3, 0);
    let numbers = format!("{},{},{},0", n[0], n[1], n[2]);
    let script = format!(
        r#"#pragma code_page(65001)
1 ICON "{ico}"
1 VERSIONINFO
FILEVERSION {numbers}
PRODUCTVERSION {numbers}
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040C04B0"
    BEGIN
      VALUE "CompanyName", "Rustyveg"
      VALUE "FileDescription", "Rustyveg, éditeur vidéo"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "rustyveg"
      VALUE "LegalCopyright", "Les contributeurs de Rustyveg (MIT OR Apache-2.0)"
      VALUE "OriginalFilename", "rustyveg.exe"
      VALUE "ProductName", "Rustyveg"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x040C, 1200
  END
END
"#,
        ico = ico.display().to_string().replace('\\', "\\\\"),
    );
    let rc_file = out.join("rustyveg.rc");
    let res_file = out.join("rustyveg.res");
    std::fs::write(&rc_file, script).expect("écriture du .rc");
    let ok = Command::new(&rc).args(["/nologo", "/fo"]).arg(&res_file).arg(&rc_file).status().is_ok_and(|s| s.success());
    if ok {
        println!("cargo:rustc-link-arg-bins={}", res_file.display());
    } else {
        println!("cargo:warning=rc.exe a échoué : rustyveg.exe sera sans icône");
    }
}

/// `RC`, sinon le `rc.exe` x64 le plus récent du kit Windows 10/11.
fn find_rc() -> Option<PathBuf> {
    if let Some(rc) = env::var_os("RC").map(PathBuf::from).filter(|p| p.is_file()) {
        return Some(rc);
    }
    let base = env::var_os("ProgramFiles(x86)").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Program Files (x86)"));
    let bin = base.join(r"Windows Kits\10\bin");
    let mut versions: Vec<PathBuf> = std::fs::read_dir(&bin).ok()?.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.join(r"x64\rc.exe").is_file()).collect();
    // Les dossiers sont nommés 10.0.N.0 : on compare les nombres, pas le texte.
    versions.sort_by_key(|p| p.file_name().and_then(|n| n.to_str()).map(|n| n.split('.').map(|x| x.parse::<u32>().unwrap_or(0)).collect::<Vec<_>>()));
    versions.pop().map(|p| p.join(r"x64\rc.exe"))
}
