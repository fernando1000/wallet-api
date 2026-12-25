fn main() -> Result<(), Box<dyn std::error::Error>> {
    // SAFETY: the build script runs on a single thread.
    unsafe { std::env::set_var("PROTOC", protoc_bin_vendored::protoc_bin_path()?) };
    tonic_prost_build::compile_protos("proto/ledger.proto")?;
    Ok(())
}
