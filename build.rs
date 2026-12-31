fn main() {
    println!("cargo:rerun-if-changed=assets/aether.ico");
    println!("cargo:rerun-if-changed=assets/app.manifest");
    println!("cargo:rerun-if-changed=fl_scripts/device_AetherBridge.py");
    println!("cargo:rerun-if-changed=fl_scripts/aether_apply.pyscript");
    println!("cargo:rerun-if-changed=skill/aether-desktop/SKILL.md");

    #[cfg(windows)]
    {
        if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
            let mut res = winresource::WindowsResource::new();
            res.set_icon("assets/aether.ico");
            res.set_manifest_file("assets/app.manifest");
            res.set("ProductName", "Aether");
            res.set(
                "FileDescription",
                "Aether v5.0 — Translucent Liquid Glass Skydive Desktop Engine",
            );
            res.set("FileVersion", "5.0.0.0");
            res.set("ProductVersion", "5.0.0.0");
            res.set("OriginalFilename", "Aether.exe");
            res.compile()
                .expect("Failed to compile Windows icon and DPI V2 manifest resources");
        }
    }

    // When cross-compiling on Linux for Windows GNU target, embed icon & manifest directly if windres is available.
    #[cfg(not(windows))]
    {
        if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
            && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu")
        {
            let has_windres = std::process::Command::new("x86_64-w64-mingw32-windres")
                .arg("--version")
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if has_windres {
                let out_dir = std::env::var("OUT_DIR").unwrap_or_else(|_| ".".to_string());
                let manifest_dir =
                    std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".to_string());
                let rc_path = format!("{out_dir}/aether_res.rc");
                let obj_path = format!("{out_dir}/aether_res.o");
                let ico_path = format!("{manifest_dir}/assets/aether.ico").replace('\\', "/");
                let mf_path = format!("{manifest_dir}/assets/app.manifest").replace('\\', "/");
                let rc_content = format!(
                    "1 ICON \"{ico_path}\"\n\
                     1 24 \"{mf_path}\"\n\
                     1 VERSIONINFO\n\
                     FILEVERSION 5,0,0,0\n\
                     PRODUCTVERSION 5,0,0,0\n\
                     BEGIN\n\
                       BLOCK \"StringFileInfo\"\n\
                       BEGIN\n\
                         BLOCK \"040904B0\"\n\
                         BEGIN\n\
                           VALUE \"ProductName\", \"Aether\"\n\
                           VALUE \"FileDescription\", \"Aether v5.0 - Translucent Liquid Glass Skydive Desktop Engine\"\n\
                           VALUE \"FileVersion\", \"5.0.0.0\"\n\
                           VALUE \"ProductVersion\", \"5.0.0.0\"\n\
                           VALUE \"OriginalFilename\", \"Aether.exe\"\n\
                         END\n\
                       END\n\
                       BLOCK \"VarFileInfo\"\n\
                       BEGIN\n\
                         VALUE \"Translation\", 0x0409, 1200\n\
                       END\n\
                     END\n"
                );
                if std::fs::write(&rc_path, rc_content).is_ok() {
                    let ok = std::process::Command::new("x86_64-w64-mingw32-windres")
                        .args(["-c", "65001", "-i", &rc_path, "-O", "coff", "-o", &obj_path])
                        .status()
                        .map(|s| s.success())
                        .unwrap_or(false);
                    if ok {
                        println!("cargo:rustc-link-arg-bins={obj_path}");
                    } else {
                        println!("cargo:warning=windres failed; continuing without embedded icon/manifest");
                    }
                }
            }
        }
    }
}
