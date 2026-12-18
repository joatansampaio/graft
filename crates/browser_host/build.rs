fn main() {
    println!("cargo::rerun-if-env-changed=DEP_CEF_DLL_WRAPPER_CEF_DIR");
    let Ok(cef_dir) = std::env::var("DEP_CEF_DLL_WRAPPER_CEF_DIR") else {
        panic!("cef-dll-sys didn't say where it unpacked CEF");
    };
    // The helper loads libcef and Chromium's resources from the unpacked CEF
    // distribution in the target directory.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        // Windows has no rpath. Delay-loading libcef.dll lets the host add
        // the CEF directory to the DLL search path before the first CEF call
        // (see `platform::prepare_cef_library`).
        println!("cargo::rustc-link-arg-bins=/DELAYLOAD:libcef.dll");
        println!("cargo::rustc-link-arg-bins=delayimp.lib");
    } else {
        println!("cargo::rustc-link-arg-bins=-Wl,-rpath,{cef_dir}");
    }
    println!("cargo::rustc-env=GRAFT_CEF_DIR={cef_dir}");
}
