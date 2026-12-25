//! Embeds a Windows application manifest: long paths (over 260 characters)
//! in the Win32 and shell calls that honour it, per-monitor DPI and UTF-8.

fn main() {
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        use embed_manifest::manifest::{DpiAwareness, Setting};
        let manifest = embed_manifest::new_manifest("Ferrite")
            .long_path_aware(Setting::Enabled)
            .dpi_awareness(DpiAwareness::PerMonitorV2);
        embed_manifest::embed_manifest(manifest).expect("unable to embed the manifest");
    }
    println!("cargo:rerun-if-changed=build.rs");
}
