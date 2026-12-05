// Compiles proto/telemetry.proto with a pure-Rust protobuf compiler (no protoc needed).
fn main() {
    let proto_dir = std::env::var("RP_PROTO_DIR").unwrap_or_else(|_| "../../../proto".into());
    let file = format!("{proto_dir}/telemetry.proto");
    println!("cargo:rerun-if-changed={file}");
    let fds = protox::compile([&file], [&proto_dir]).expect("compile telemetry.proto");
    prost_build::Config::new()
        .compile_fds(fds)
        .expect("generate rust code from telemetry.proto");
}
