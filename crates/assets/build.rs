fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    // Release builds embed the assets, and Cargo doesn't notice a new file there by itself: the
    // app would then lack it. Dev builds read the assets from the checkout and need no rebuild.
    if std::env::var("PROFILE").is_ok_and(|profile| profile == "release") {
        println!("cargo::rerun-if-changed=../../assets");
    }
}
