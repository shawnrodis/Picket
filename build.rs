fn main() {
    // Build stamp for startup/crash diagnostics: same version,
    // different patch builds must be tellable apart.
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs()).unwrap_or(0);
    println!("cargo:rustc-env=PICKET_BUILD_STAMP={stamp}");
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    std::fs::write(out.join("picket.rc"), "1 ICON \"assets/icon5.ico\"\n").unwrap();
    let status = std::process::Command::new("windres")
        .args(["--input-format=rc", "--output-format=coff", "--target=pe-x86-64"])
        .arg(out.join("picket.rc"))
        .arg(out.join("resource.o"))
        .status()
        .expect("failed to run windres (is mingw-w64 installed?)");
    assert!(status.success(), "windres failed");
    println!("cargo:rustc-link-arg={}", out.join("resource.o").display());
    println!("cargo:rerun-if-changed=assets/icon5.ico");
}
