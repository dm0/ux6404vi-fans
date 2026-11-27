fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=native");
    println!("cargo:rerun-if-changed=proto");
    cc::Build::new()
        .files([
            "native/ec.c",
            "native/healthy.c",
            "native/util.c",
            "native/backend.c",
        ])
        .flag("-std=c11")
        .compile("healthy_table");
    tonic_prost_build::configure().compile_protos(
        &["proto/coolercontrol/device_service/v1/device_service.proto"],
        &["proto"],
    )?;
    Ok(())
}
