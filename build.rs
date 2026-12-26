fn main() {
    println!("cargo:rerun-if-changed=src/printf_float.c");
    cc::Build::new()
        .file("src/printf_float.c")
        .compile("jsh_printf_float");
}
