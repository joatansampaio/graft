fn main() {
    println!("cargo::rerun-if-env-changed=DEP_CEF_DLL_WRAPPER_CEF_DIR");
    let Ok(cef_dir) = std::env::var("DEP_CEF_DLL_WRAPPER_CEF_DIR") else {
        panic!("cef-dll-sys didn't say where it unpacked CEF");
    };
    // The helper loads libcef.so and Chromium's resources from the unpacked
    // CEF distribution in the target directory.
    println!("cargo::rustc-link-arg-bins=-Wl,-rpath,{cef_dir}");
    println!("cargo::rustc-env=GRAFT_CEF_DIR={cef_dir}");
}
