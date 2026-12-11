fn main() {
    println!("cargo::rerun-if-env-changed=DEP_CEF_DLL_WRAPPER_CEF_DIR");
    if let Ok(cef_dir) = std::env::var("DEP_CEF_DLL_WRAPPER_CEF_DIR") {
        // The helper loads libcef.so and Chromium's resources from the unpacked
        // CEF distribution, so it can run straight from the target directory.
        println!("cargo::rustc-link-arg-bins=-Wl,-rpath,{cef_dir}");
        println!("cargo::rustc-env=GRAFT_CEF_DIR={cef_dir}");
    }
}
