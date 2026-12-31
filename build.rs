//! Icon, manifest and version of the exe. windres comes with the same msys2 gcc that links the program.
fn main() {
    println!("cargo:rerun-if-changed=res");
    let out = format!("{}/app.o", std::env::var("OUT_DIR").unwrap());
    let ok = std::process::Command::new("windres").args(["--include-dir", "res", "res/app.rc", "-O", "coff", "-o", &out]).status().is_ok_and(|s| s.success());
    if ok { println!("cargo:rustc-link-arg-bins={out}"); } else { println!("cargo:warning=windres not found: the exe gets no icon and no manifest"); }
}
