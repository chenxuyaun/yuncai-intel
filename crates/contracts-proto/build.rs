use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let proto_root = PathBuf::from("../../proto");
    let protos = [
        proto_root.join("intel/v1/ingestion.proto"),
        proto_root.join("intel/v1/orchestrator.proto"),
    ];
    for p in &protos {
        println!("cargo:rerun-if-changed={}", p.display());
    }

    // Pure-Rust protobuf compilation via protox — compiles real tonic gRPC stubs without requiring system `protoc`.
    let fds = protox::compile(protos, [proto_root])?;
    tonic_build::configure()
        .build_server(true)
        .build_client(true)
        .compile_fds(fds)?;
    Ok(())
}
