use std::path::Path;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    // OUT_DIR is <target>/<profile>/build/<package>-<hash>/out. The browser
    // host is built into <target>/<profile>, and Graft is often run from a
    // copy installed elsewhere, so remember where to find the host.
    let Ok(out_dir) = std::env::var("OUT_DIR") else {
        return;
    };
    if let Some(profile_dir) = Path::new(&out_dir).ancestors().nth(3) {
        println!(
            "cargo::rustc-env=GRAFT_BUILD_PROFILE_DIR={}",
            profile_dir.display()
        );
    }
}
