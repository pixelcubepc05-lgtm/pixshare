//! Windows: put PixShare's icon and version details into the exe (Explorer, the taskbar, the window).

fn main() {
    println!("cargo:rerun-if-changed=../pixshare.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../pixshare.ico") // resource 1: the window loads it from here
            .set("FileDescription", "PixShare")
            .set("ProductName", "PixShare")
            .set("CompanyName", "PixShare");
        res.compile().expect("couldn't add the icon to the exe");
    }
}
