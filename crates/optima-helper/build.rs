use std::path::Path;

use sha2::{Digest, Sha256};

fn main() {
    // The helper starts Optima Shield only when the file beside it is the one this build was made
    // with, so that file's SHA-256 is baked in here. Without the file (a build from source) nothing
    // is baked in, and the helper refuses LaunchShield.
    let shield_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../vendor/shield");
    println!("cargo:rerun-if-changed={}", shield_dir.display());
    if let Ok(bytes) = std::fs::read(shield_dir.join("Optima.Shield.exe")) {
        let hex: String = Sha256::digest(&bytes).iter().map(|b| format!("{b:02X}")).collect();
        println!("cargo:rustc-env=OPTIMA_SHIELD_SHA256={hex}");
    }

    println!("cargo:rerun-if-changed=optima-helper.manifest");
    let mut resource = winresource::WindowsResource::new();
    resource
        .set_manifest_file("optima-helper.manifest")
        .set("CompanyName", "Inspect Software")
        .set("ProductName", "Optima")
        .set("FileDescription", "Optima elevated helper")
        .set("InternalName", "Optima.Watchdog")
        .set("OriginalFilename", "Optima.Watchdog.exe");
    resource.compile_for("optima-helper").expect("compile the helper's manifest and version info");
}
