// Embeds the icon and version info into the Windows .exe.
fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico")
            .set("ProductName", "ShareScreen")
            .set("FileDescription", "ShareScreen - local network screen sharing")
            .set("CompanyName", "ShareScreen")
            .set("LegalCopyright", "ShareScreen");
        match res.compile() {
            Ok(()) => {}
            // A real Windows build must have its icon.
            Err(e) if cfg!(windows) => panic!("failed to embed Windows resources: {e}"),
            // Type-checking from macOS/Linux has no resource compiler: skip.
            Err(e) => println!("cargo:warning=Windows icon not embedded: {e}"),
        }
    }
}
