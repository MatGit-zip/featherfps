fn main() {
    // The program runs elevated: only load DLLs from System32, never from the
    // folder the exe happens to sit in.
    println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    println!("cargo:rerun-if-changed=build.rs");
}
