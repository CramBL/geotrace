// Embed the app icon and version metadata into the Windows executable (winres
// is Windows-only, so this compiles away elsewhere). A failure here would ship
// a Windows release without its icon/metadata, so panic and fail loudly.
#![allow(
    clippy::expect_used,
    reason = "a build script must fail loudly if embedding Windows resources fails"
)]

fn main() {
    // Without this, cargo reruns the script when any file of the repository changes.
    println!("cargo::rerun-if-changed=assets/geotrace_icon.ico");
    #[cfg(windows)]
    {
        let mut res = winres::WindowsResource::new();
        res.set_icon("assets/geotrace_icon.ico");
        // winres fills version/company from Cargo metadata. Set the display
        // strings explicitly so they read "GeoTrace".
        res.set("ProductName", "GeoTrace");
        res.set(
            "FileDescription",
            "GeoTrace - GNSS navigation data visualizer",
        );
        res.compile()
            .expect("failed to embed the Windows app icon and metadata");
    }
}
