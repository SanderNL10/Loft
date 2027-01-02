fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    let config = slint_build::CompilerConfiguration::new()
        .with_style("fluent-dark".into())
        .embed_resources(slint_build::EmbedResourcesKind::EmbedFiles);
    slint_build::compile_with_config("ui/app.slint", config).expect("the interface should compile");

    let mut res = winresource::WindowsResource::new();
    res.set_icon_with_id("assets/icon.ico", "1");
    // Without a manifest inside, Windows reads one next to the exe, and that can make it load a planted DLL.
    res.set_manifest(include_str!("assets/app.manifest"));
    res.set("ProductName", "Loft");
    res.set("FileDescription", "Loft");
    res.set("CompanyName", "Kite Software");
    res.compile().expect("the Windows resources should compile");
}
