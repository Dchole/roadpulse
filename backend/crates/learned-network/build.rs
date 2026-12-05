// OSM PBF file format (subset needed to write nodes and ways), compiled without protoc.
fn main() {
    println!("cargo:rerun-if-changed=proto/osmpbf.proto");
    let fds = protox::compile(["proto/osmpbf.proto"], ["proto"]).expect("compile osmpbf.proto");
    prost_build::Config::new().compile_fds(fds).expect("generate osmpbf code");
}
