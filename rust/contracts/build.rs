use std::io;
use std::path::Path;

fn main() -> io::Result<()> {
    let schema_dir = Path::new("../../contracts/proto");
    let schemas =
        ["telemetry.proto", "registry.proto", "control.proto"].map(|file| schema_dir.join(file));
    for schema in &schemas {
        println!("cargo:rerun-if-changed={}", schema.display());
    }
    println!("cargo:rerun-if-env-changed=PROTOC");
    prost_build::compile_protos(&schemas, &[schema_dir])
}
