//! Tells the linker where `scripts/fetch-windows.ps1` puts `mpv.lib`.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        println!(
            "cargo:rustc-link-search=native={}",
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("vendor")
                .display()
        );
    }
}
