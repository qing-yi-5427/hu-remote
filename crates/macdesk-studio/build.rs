fn main() {
    println!("cargo:rustc-check-cfg=cfg(hu_bundled_codec)");
    println!("cargo:rerun-if-env-changed=HU_BUNDLED_CODEC");
    println!("cargo:rerun-if-env-changed=HU_CODEC_DIGEST");
    if let Some(file) = std::env::var_os("HU_BUNDLED_CODEC") {
        let file = std::path::Path::new(&file);
        assert!(file.is_absolute() && file.is_file());
        let digest = std::env::var("HU_CODEC_DIGEST").expect("missing codec cache key");
        assert!(digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()));
        println!("cargo:rerun-if-changed={}", file.display());
        println!("cargo:rustc-cfg=hu_bundled_codec");
    }
}
