//! Embeds the application manifest in the windowed program.
//!
//! The manifest asks for the current look of the standard controls and for
//! sharp text on high resolution displays. The linker embeds it, so no
//! resource compiler is needed.

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=woa-deployer-gui.manifest");
    let folder = std::env::var("CARGO_MANIFEST_DIR").expect("Cargo sets CARGO_MANIFEST_DIR");
    let manifest = std::path::Path::new(&folder).join("woa-deployer-gui.manifest");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        for argument in ["/MANIFEST:EMBED".to_string(), format!("/MANIFESTINPUT:{}", manifest.display()), "/MANIFESTUAC:NO".to_string()] {
            println!("cargo::rustc-link-arg-bin=woa-deployer-gui={argument}");
        }
    } else {
        println!("cargo::warning=the manifest is only embedded by the MSVC linker; the window will have the old look");
    }
}
