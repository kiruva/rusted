// Compiles the in-process sampler used by the profiler (LD_PRELOAD on Linux, DYLD_INSERT_LIBRARIES on macOS).
// A missing C compiler only disables profiling.
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=prof/rusted_prof.c");
    println!("cargo:rerun-if-changed=prof/rusted_prof_macos.c");
    println!("cargo:rerun-if-changed=build.rs");
    about_info();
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

/// Version details shown in Settings → About.
fn about_info() {
    let run = |prog: &str, args: &[&str]| {
        Command::new(prog).args(args).output().ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
    };
    let mut git = run("git", &["rev-parse", "--short", "HEAD"]).unwrap_or_else(|| "unknown".into());
    if run("git", &["status", "--porcelain", "--untracked-files=no"]).is_some_and(|s| !s.is_empty()) {
        git += "-dirty";
    }
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    println!("cargo:rustc-env=RUSTED_GIT={git}");
    // CI sets RUSTED_VERSION from GitVersion; local builds say they're dev builds
    println!("cargo:rerun-if-env-changed=RUSTED_VERSION");
    let version = std::env::var("RUSTED_VERSION").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| format!("{}-dev", std::env::var("CARGO_PKG_VERSION").unwrap()));
    println!("cargo:rustc-env=RUSTED_VERSION={version}");
    println!("cargo:rustc-env=RUSTED_RUSTC={}", run(&rustc, &["--version"]).unwrap_or_default());
    println!("cargo:rustc-env=RUSTED_BUILT={}", run("date", &["+%Y-%m-%d %H:%M"]).unwrap_or_default());
    for p in [".git/HEAD", ".git/index"] {
        if std::path::Path::new(p).exists() {
            println!("cargo:rerun-if-changed={p}");
        }
    }
}
