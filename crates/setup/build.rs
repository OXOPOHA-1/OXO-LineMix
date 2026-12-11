//! Embeds the installer's icon and version information.

#[allow(dead_code)]
mod logo {
    include!("../look/src/logo.rs");
}

fn main() {
    println!("cargo:rerun-if-changed=../look/src/logo.rs");
    println!("cargo:rerun-if-changed=build.rs");
    let out_dir = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    let icon = out_dir.join("setup.ico");
    std::fs::write(&icon, logo::ico()).expect("write icon");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut resource = winresource::WindowsResource::new();
        resource.set_icon(icon.to_str().expect("icon path is unicode"));
        resource.set("ProductName", "OXO LineMix");
        resource.set("FileDescription", "OXO LineMix Setup");
        // The installer works as administrator, and an update is started
        // from the folder for temporary files. With no manifest inside the
        // file, Windows takes one lying beside it, or a folder named
        // `<installer>.exe.local`, as word on where to load libraries from.
        // This one asks for nothing: it is there so that those are not
        // looked at.
        resource.set_manifest(MANIFEST);
        if let Err(error) = resource.compile() {
            println!("cargo:warning=could not embed the resources: {error}");
        }
    }
    // For the same reason the libraries the installer is linked to (the
    // window's, OpenGL) are looked for in System32 alone, not first in the
    // folder the installer lies in: 0x800 is LOAD_LIBRARY_SEARCH_SYSTEM32.
    // Libraries loaded later are seen to in `main`.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
        // That holds for the libraries named in the installer itself, not
        // for those they load in turn: OpenGL's asks for glu32.dll, which
        // was still taken from beside the installer, before `main` ran. So
        // OpenGL is loaded on first use, which is after `main` has said
        // where libraries may come from.
        println!("cargo:rustc-link-arg-bins=/DELAYLOAD:opengl32.dll");
        println!("cargo:rustc-link-lib=delayimp");
    }
}

const MANIFEST: &str = r#"<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
<trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
<security>
<requestedPrivileges>
<requestedExecutionLevel level="asInvoker" uiAccess="false" />
</requestedPrivileges>
</security>
</trustInfo>
</assembly>"#;
