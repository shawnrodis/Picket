fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    std::fs::write(out.join("picket.rc"), "1 ICON \"assets/icon2.ico\"\n").unwrap();
    let status = std::process::Command::new("windres")
        .args(["--input-format=rc", "--output-format=coff", "--target=pe-x86-64"])
        .arg(out.join("picket.rc"))
        .arg(out.join("resource.o"))
        .status()
        .expect("failed to run windres (is mingw-w64 installed?)");
    assert!(status.success(), "windres failed");
    println!("cargo:rustc-link-arg={}", out.join("resource.o").display());
    println!("cargo:rerun-if-changed=assets/icon2.ico");
}
