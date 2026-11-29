fn main() {
    let target = std::env::var("TARGET").unwrap_or_default();
    if target.contains("windows") {
        println!("cargo:rerun-if-changed=assets/Chromee.ico");
        let mut resources = winres::WindowsResource::new();
        resources.set_icon("assets/Chromee.ico");
        resources
            .compile()
            .expect("failed to embed the Chromee application icon");
    }
}
