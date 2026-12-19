//! Windows: put PixShare's icon and version details into the exe (Explorer, the taskbar, the window).

fn main() {
    println!("cargo:rerun-if-changed=../pixshare.ico");
    // release builds: GitHub sets the version from the tag (v2.0.0 -> 2.0.0); anything else is "dev" and never updates
    println!("cargo:rerun-if-env-changed=PIXSHARE_VERSION");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../pixshare.ico") // resource 1: the window loads it from here
            .set("FileDescription", "PixShare")
            .set("ProductName", "PixShare")
            .set("CompanyName", "PixShare")
            .set(
                "ProductVersion",
                &std::env::var("PIXSHARE_VERSION").unwrap_or_else(|_| "dev".into()),
            );
        res.compile().expect("couldn't add the icon to the exe");
    }
}
