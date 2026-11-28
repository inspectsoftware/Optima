fn main() {
    // Recompile when publish.ps1 toggles whether Optima.Shield.exe ships alongside Optima.exe.
    println!("cargo:rerun-if-env-changed=OPTIMA_SHIELD_BUNDLED");

    // The component gallery (examples/gallery.rs includes it from OUT_DIR); compiling it here also
    // checks every component in ui/components on each build.
    let manifest = std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("run by cargo"));
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("run by cargo"));
    let config = slint_build::CompilerConfiguration::new().embed_resources(slint_build::EmbedResourcesKind::EmbedFiles);
    let deps = slint_build::compile_with_output_path(manifest.join("ui/gallery.slint"), out.join("gallery.rs"), config)
        .expect("slint build (gallery)");
    for dep in deps {
        println!("cargo:rerun-if-changed={}", dep.display());
    }

    slint_build::compile("ui/app.slint").expect("slint build");

    println!("cargo:rerun-if-changed=optima.manifest");
    println!("cargo:rerun-if-changed=assets/optima.ico");
    let mut resource = winresource::WindowsResource::new();
    resource
        .set_icon("assets/optima.ico")
        .set_manifest_file("optima.manifest")
        .set("CompanyName", "Inspect Software")
        .set("ProductName", "Optima")
        .set("FileDescription", "Optima")
        .set("InternalName", "Optima")
        .set("OriginalFilename", "Optima.exe");
    resource.compile_for("optima").expect("compile optima's icon, manifest and version info");
}
