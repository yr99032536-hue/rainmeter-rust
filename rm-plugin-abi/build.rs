fn main() {
    println!("cargo:rerun-if-changed=src/log_format.c");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        cc::Build::new()
            .file("src/log_format.c")
            .compile("rm_log_format");
    }
}
