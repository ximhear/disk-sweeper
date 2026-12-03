// Embeds the app icon into the Windows .exe. Other platforms need nothing here
// (macOS gets its icon from the .app bundle, see scripts/bundle-macos.sh).
fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("ProductName", "Disk Sweeper");
        res.set("FileDescription", "Disk Sweeper");
        if let Err(e) = res.compile() {
            println!("cargo:warning=could not embed app icon: {e}");
        }
    }
}
