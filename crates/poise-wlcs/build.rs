//! WLCS unloads the library when it ends. Threads that Poise started may still run then, for a moment,
//! and their code must stay.

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rustc-cdylib-link-arg=-Wl,-z,nodelete");
}
