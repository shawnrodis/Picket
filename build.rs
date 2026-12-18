fn main() {
    #[cfg(windows)]
    {
        let _ = embed_resource::compile("assets/app.rc", embed_resource::NONE);
    }
    println!("cargo:rerun-if-changed=assets/icon.ico");
}
