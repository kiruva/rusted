// Compiles the in-process sampler used by the profiler (LD_PRELOAD on Linux, DYLD_INSERT_LIBRARIES on macOS).
// A missing C compiler only disables profiling.
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=prof/rusted_prof.c");
    println!("cargo:rerun-if-changed=prof/rusted_prof_macos.c");
    println!("cargo:rerun-if-changed=build.rs");
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("rusted_prof.lib");
    let mut cc = Command::new("cc");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        cc.args(["-O2", "-dynamiclib", "-o"]).arg(&out).arg("prof/rusted_prof_macos.c").arg("-lpthread");
    } else {
        cc.args(["-O2", "-fPIC", "-shared", "-o"]).arg(&out).arg("prof/rusted_prof.c").args(["-ldl", "-lpthread"]);
    }
    let ok = cc.status().map(|s| s.success()).unwrap_or(false);
    if !ok {
        println!("cargo:warning=could not compile the profiler's sampler library; the profiler will be unavailable");
        std::fs::write(&out, b"").unwrap();
    }
}
