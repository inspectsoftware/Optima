fn main() {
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
