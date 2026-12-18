fn main() {
    slint_build::compile_with_config(
        "ui/app.slint",
        slint_build::CompilerConfiguration::new().with_style("fluent".into()),
    )
    .unwrap();
    // Program icon, version details shown by Explorer, and the manifest; the version comes from Cargo.toml.
    let version = std::env::var("CARGO_PKG_VERSION").unwrap();
    let manifest_dir = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let assets = manifest_dir.join("assets");
    let path = |name: &str| assets.join(name).to_string_lossy().replace('\\', "\\\\");
    let rc = std::fs::read_to_string(assets.join("app.rc"))
        .unwrap()
        .replace("RPM_VER_COMMAS", &format!("{},0", version.replace('.', ",")))
        .replace("RPM_VER_DOTS", &version)
        .replace("RPM_ICON", &path("app.ico"))
        .replace("RPM_MANIFEST", &path("app.manifest"));
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("app.rc");
    std::fs::write(&out, rc).unwrap();
    embed_resource::compile(&out, embed_resource::NONE).manifest_optional().unwrap();
    for f in ["app.rc", "app.ico", "app.manifest"] {
        println!("cargo:rerun-if-changed=assets/{f}");
    }
}
