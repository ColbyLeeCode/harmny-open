fn main() {
    embed_icon();
}

#[cfg(target_os = "windows")]
fn embed_icon() {
    let mut res = winresource::WindowsResource::new();

    // Resolve icon path relative to the workspace root (two levels up from crates/gui/)
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR not set");
    let icon_path = std::path::PathBuf::from(&manifest_dir)
        .join("../../assets/icons/app-icon.ico")
        .canonicalize()
        .expect("app-icon.ico not found");

    res.set_icon(icon_path.to_str().expect("icon path is not valid UTF-8"));
    res.compile().expect("failed to compile Windows resources");
}

#[cfg(not(target_os = "windows"))]
fn embed_icon() {}
