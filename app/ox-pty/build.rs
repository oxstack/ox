use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo::rerun-if-env-changed=OX_GHOSTTY_VT_LIB_DIR");
    println!("cargo::rerun-if-changed=../ci/ghostty-vt.sh");
    println!("cargo::rerun-if-changed=../ci/fetch-verified.sh");
    let directory = if let Some(directory) = env::var_os("OX_GHOSTTY_VT_LIB_DIR") {
        let directory = PathBuf::from(directory)
            .canonicalize()
            .expect("OX_GHOSTTY_VT_LIB_DIR must point to an existing directory");
        println!(
            "cargo::rerun-if-changed={}",
            directory.join("libghostty-vt.a").display()
        );
        directory
    } else {
        let directory = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
        let status = Command::new("sh")
            .arg("../ci/ghostty-vt.sh")
            .arg(env::var_os("HOST").expect("Cargo sets HOST"))
            .arg(env::var_os("TARGET").expect("Cargo sets TARGET"))
            .arg(&directory)
            .status()
            .expect("start libghostty-vt preparation");
        assert!(status.success(), "libghostty-vt preparation failed");
        directory
    };
    let archive = directory.join("libghostty-vt.a");
    assert!(archive.is_file(), "cannot find {}", archive.display());
    println!("cargo::rustc-link-search=native={}", directory.display());
    println!("cargo::rustc-link-lib=static=ghostty-vt");
}
