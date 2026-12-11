//! Embeds the otter icon and version info into the Windows .exe, so Explorer,
//! the taskbar and Alt-Tab show it. Other targets need nothing here: Linux takes
//! the icon from the desktop entry, macOS from an app bundle.

fn main() {
    println!("cargo:rerun-if-changed=assets/otter.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/otter.ico");
        res.set("ProductName", "Project Otter");
        res.set("FileDescription", "Project Otter");
        if let Err(e) = res.compile() {
            // A missing resource compiler should not break the build, only the icon.
            println!("cargo:warning=could not embed the Windows icon: {e}");
        }
    }
}
