fn main() {
    // Releases are numbered by tag, not in Cargo.toml.
    println!("cargo:rerun-if-env-changed=OPS_DESK_RELEASE");
    println!("cargo:rerun-if-env-changed=OPS_DESK_DEFAULT_SERVER_URL");
    let version = std::env::var("OPS_DESK_RELEASE").unwrap_or_else(|_| "development".into());
    println!("cargo:rustc-env=OPS_DESK_VERSION={version}");
    slint_build::compile("ui/app.slint").expect("the screens in ui/app.slint must compile");
}
