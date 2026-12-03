fn main() {
    // `libcef.so` se instala junto al ejecutable. Con `rpath` relativo al ejecutable no hace
    // falta `LD_LIBRARY_PATH`, que Flatpak descarta al lanzar los subprocesos del sandbox.
    println!("cargo::rustc-link-arg-bins=-Wl,-rpath,$ORIGIN");
}
