//! Windows: put the app icon (assets/juggle65.ico) into the .exe.
fn main() {
    println!("cargo:rerun-if-changed=assets/juggle65.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/juggle65.ico");
        res.set("ProductName", "Juggle65");
        res.set("FileDescription", "Juggle65 encoder app");
        res.compile().expect("compiling the Windows resources (icon)");
    }
}
