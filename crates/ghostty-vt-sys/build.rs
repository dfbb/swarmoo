use std::env;
use std::path::{Path, PathBuf};

fn main() {
    println!("cargo::rustc-check-cfg=cfg(has_libghostty_vt)");
    println!("cargo::rerun-if-env-changed=SWARMOO_GHOSTTY_VT_LIB_DIR");

    let target = env::var("TARGET").unwrap_or_else(|_| "unknown".to_string());
    println!("cargo::rustc-env=SWARMOO_VT_BUILD_ID=vt-1.1.0-{target}");

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let workspace_root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .unwrap_or(&manifest_dir);

    let Some((lib_dir, lib_file, link_name)) = find_static_lib(workspace_root, &target) else {
        println!("cargo::metadata=has_lib=0");
        return;
    };

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let static_dir = out_dir.join("static-lib");
    if let Err(err) = std::fs::create_dir_all(&static_dir) {
        println!("cargo::warning=failed to create {}: {err}", static_dir.display());
        println!("cargo::metadata=has_lib=0");
        return;
    }
    let src = lib_dir.join(lib_file);
    let dst = static_dir.join(lib_file);
    if let Err(err) = std::fs::copy(&src, &dst) {
        println!(
            "cargo::warning=failed to stage {} -> {}: {err}",
            src.display(),
            dst.display()
        );
        println!("cargo::metadata=has_lib=0");
        return;
    }

    println!("cargo::rustc-link-search=native={}", static_dir.display());
    println!("cargo::rustc-link-lib=static={link_name}");
    if target.contains("windows") {
        println!("cargo::rustc-link-lib=ntdll");
        println!("cargo::rustc-link-lib=kernel32");
    }
    println!("cargo::rustc-cfg=has_libghostty_vt");
    println!("cargo::metadata=has_lib=1");
}

fn find_static_lib(
    workspace_root: &Path,
    target: &str,
) -> Option<(PathBuf, &'static str, &'static str)> {
    let (lib_file, link_name) = if target.contains("windows") {
        ("ghostty-vt-static.lib", "ghostty-vt-static")
    } else {
        ("libghostty-vt.a", "ghostty-vt")
    };

    let mut candidates = Vec::new();
    if let Ok(dir) = env::var("SWARMOO_GHOSTTY_VT_LIB_DIR") {
        let p = PathBuf::from(dir);
        candidates.push(p.join("lib"));
        candidates.push(p);
    }
    candidates.push(
        workspace_root
            .join("target")
            .join("ghostty-vt")
            .join(target)
            .join("lib"),
    );

    candidates
        .into_iter()
        .find(|dir| dir.join(lib_file).is_file())
        .map(|dir| (dir, lib_file, link_name))
}
