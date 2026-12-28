//! Compiles the crash guard around calls into plugins for Windows builds and sets `cfg(guarded)`:
//! `src/guard.c` (structured exception handling) with MSVC, `src/guard_gnu.c` with GNU on x86-64.
//! Elsewhere, or without a C compiler, plugin calls are made directly.

fn main() {
    println!("cargo::rustc-check-cfg=cfg(guarded)");
    println!("cargo:rerun-if-changed=src/guard.c");
    println!("cargo:rerun-if-changed=src/guard_gnu.c");
    let target = |name: &str| std::env::var(format!("CARGO_CFG_TARGET_{name}")).unwrap_or_default();
    if target("OS") != "windows" {
        return;
    }
    let file = match (target("ENV").as_str(), target("ARCH").as_str()) {
        ("msvc", _) => "src/guard.c",
        ("gnu", "x86_64") => "src/guard_gnu.c",
        _ => return,
    };
    match cc::Build::new().file(file).try_compile("loopcraft_plugin_guard") {
        Ok(()) => println!("cargo::rustc-cfg=guarded"),
        Err(e) => println!("cargo:warning=no C compiler for the plugin crash guard ({e}): a plugin that crashes takes the app with it"),
    }
}
