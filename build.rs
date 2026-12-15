// I1: the one form of the app's version, shared with the app.
#[path = "src/version_form.rs"]
mod version_form;

fn main() {
    // I1: the app's version, from ONE source. A version given at build time
    // (NEXUS_RELEASE_VERSION, by scripts/package-windows when scripts/release-beta is given one),
    // else Cargo.toml's: a plain build, the tests and the gate are as before. Everything in the
    // app reads NEXUS_APP_VERSION (src/version.rs); the exe's version resource is set from it
    // below. A version not in the form stops the build.
    println!("cargo:rerun-if-env-changed=NEXUS_RELEASE_VERSION");
    let cargo_version = std::env::var("CARGO_PKG_VERSION").expect("cargo gives the package's version");
    let app_version = match std::env::var("NEXUS_RELEASE_VERSION") {
        Ok(given) if !given.is_empty() => given,
        _ => cargo_version,
    };
    let Some([major, minor, patch]) = version_form::plain(&app_version) else {
        panic!("the app's version ({app_version:?}) isn't three plain numbers, each at most 65535");
    };
    println!("cargo:rustc-env=NEXUS_APP_VERSION={app_version}");
    println!("cargo:rustc-env=NEXUS_APP_VERSION_MAJOR={major}");
    println!("cargo:rustc-env=NEXUS_APP_VERSION_MINOR={minor}");
    println!("cargo:rustc-env=NEXUS_APP_VERSION_PATCH={patch}");

    // C54: the crash record names Rust's standard library by the compiler's version.
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    let version = std::process::Command::new(rustc).arg("-V").output().ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .and_then(|text| text.split_whitespace().nth(1).map(str::to_owned))
        .unwrap_or_else(|| "unknown".into());
    println!("cargo:rustc-env=NEXUS_RUST_VERSION={version}");
    let config = slint_build::CompilerConfiguration::new().with_style("fluent-dark".into());
    slint_build::compile_with_config("ui/app.slint", config).expect("failed to compile the Slint UI");

    // Give the Windows executable its icon and version details.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut resource = winresource::WindowsResource::new();
        resource.set_icon("assets/app-icon.ico");
        resource.set("ProductName", "Nexus Music");
        resource.set("FileDescription", "Nexus Music");
        // The app's version (above), not the crate's, which is all winresource would read.
        let packed = (u64::from(major) << 48) | (u64::from(minor) << 32) | (u64::from(patch) << 16);
        resource.set("FileVersion", &app_version);
        resource.set("ProductVersion", &app_version);
        resource.set_version_info(winresource::VersionInfo::FILEVERSION, packed);
        resource.set_version_info(winresource::VersionInfo::PRODUCTVERSION, packed);
        if let Err(error) = resource.compile() {
            println!("cargo:warning=couldn't embed the Windows icon: {error}");
        }
    }
}
