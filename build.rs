use std::path::Path;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/prism.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let ico = match Path::new("assets/prism.ico").canonicalize() {
        Ok(p) => p,
        Err(_) => return,
    };
    let rc_cmd = std::env::var("PRISM_WINDRES")
        .or_else(|_| std::env::var("WINDRES"))
        .unwrap_or_else(|_| match std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
            Ok("aarch64") => "aarch64-w64-mingw32-windres".to_string(),
            Ok("x86_64") => "x86_64-w64-mingw32-windres".to_string(),
            _ => "windres".to_string(),
        });
    let out_dir = match std::env::var("OUT_DIR") {
        Ok(v) => v,
        Err(_) => return,
    };
    let rc_path = Path::new(&out_dir).join("prism_icon.rc");
    let obj_path = Path::new(&out_dir).join("prism_icon.o");
    let ico_escaped = ico.to_string_lossy().replace('\\', "/");
    if std::fs::write(&rc_path, format!("1 ICON \"{ico_escaped}\"\n")).is_err() {
        return;
    }
    let ok = Command::new(&rc_cmd)
        .arg("-i")
        .arg(&rc_path)
        .arg("-o")
        .arg(&obj_path)
        .arg("-O")
        .arg("coff")
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if ok {
        println!("cargo:rustc-link-arg-bins={}", obj_path.display());
    } else {
        println!("cargo:warning=未找到可用的 windres，Windows exe 不嵌入图标（ZIP 内仍带 prism.ico）");
    }
}
