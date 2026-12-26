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
                "Aether v3.0 — 120fps Liquid Glass Multi-Cursor Engine for Antigravity",
            );
            res.set("FileVersion", "3.0.0.0");
            res.set("ProductVersion", "3.0.0.0");
            res.set("OriginalFilename", "Aether.exe");
            res.compile()
                .expect("Failed to compile Windows icon and DPI V2 manifest resources");
        }
    }
}
