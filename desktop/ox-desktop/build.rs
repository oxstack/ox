fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rerun-if-changed=src/platform/weather_location.m");
        cc::Build::new()
            .file("src/platform/weather_location.m")
            .flag("-fobjc-arc")
            .compile("ox_weather_location");
        println!("cargo:rustc-link-lib=framework=CoreLocation");
        println!("cargo:rustc-link-lib=framework=Foundation");
    }
}
