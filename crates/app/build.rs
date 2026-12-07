//! Embeds the application icon and version information into the executable.

#[allow(dead_code)]
mod logo {
    include!("../look/src/logo.rs");
}

fn main() {
    println!("cargo:rerun-if-changed=../look/src/logo.rs");
    println!("cargo:rerun-if-changed=build.rs");

    let out_dir = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    let icon = out_dir.join("linemix.ico");
    std::fs::write(&icon, logo::ico()).expect("write icon");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut resource = winresource::WindowsResource::new();
        resource.set_icon(icon.to_str().expect("icon path is unicode"));
        resource.set("ProductName", "OXO LineMix");
        resource.set("FileDescription", "OXO LineMix");
        if let Err(error) = resource.compile() {
            // The icon is cosmetic; a missing resource compiler must not
            // stop the build.
            println!("cargo:warning=could not embed the icon: {error}");
        }
    }
}
