//! Gives the Windows programs their icon and version details, and prepares what Tauri needs for `atlas-app`. Does
//! nothing in a plain build of `atlas`.

fn main() {
    #[cfg(all(windows, feature = "app"))]
    {
        // The page gets no access to Tauri, so there are no capabilities. Naming the place anyway keeps Cargo from
        // watching for a folder that is not there, which would rebuild everything every time.
        let attributes = tauri_build::Attributes::new()
            .config_path("app/tauri.conf.json")
            .capabilities_path_pattern("app/capabilities/*.json");
        tauri_build::try_build(attributes).expect("preparing the desktop app");
        println!("cargo:rerun-if-changed=app/icons");
    }
    println!("cargo:rerun-if-changed=build.rs");
}
