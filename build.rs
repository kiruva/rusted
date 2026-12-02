// Compiles the LD_PRELOAD sampler used by the profiler. A missing C compiler only disables profiling.
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=prof/rusted_prof.c");
    println!("cargo:rerun-if-changed=build.rs");
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("librusted_prof.so");
    let ok = Command::new("cc")
        .args(["-O2", "-fPIC", "-shared", "-o"])
        .arg(&out)
        .arg("prof/rusted_prof.c")
        .args(["-ldl", "-lpthread"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        println!("cargo:warning=could not compile prof/rusted_prof.c; the profiler will be unavailable");
        std::fs::write(&out, b"").unwrap();
    }
}
