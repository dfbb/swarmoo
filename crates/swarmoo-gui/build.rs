use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let sprites_dir = manifest_dir.join("../../assets/sprites");
    let atlas_src = sprites_dir.join("jrpg_atlas.bgra.zlib");
    let layout_src = sprites_dir.join("jrpg_atlas_layout.rs");

    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed={}", atlas_src.display());
    println!("cargo::rerun-if-changed={}", layout_src.display());

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    fs::copy(&atlas_src, out_dir.join("jrpg_atlas.bgra.zlib"))
        .expect("copy embedded jrpg_atlas.bgra.zlib");
    fs::copy(&layout_src, out_dir.join("jrpg_atlas_layout.rs"))
        .expect("copy embedded jrpg_atlas_layout.rs");
}
