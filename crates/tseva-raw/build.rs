use std::env;
use std::path::{Path, PathBuf};

fn collect_cpp(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read LibRaw src dir") {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            collect_cpp(&path, out);
        } else if path.extension().is_some_and(|e| e == "cpp")
            // *_ph.cpp are placeholders for stripped-down builds; they duplicate real symbols.
            && !path.file_stem().is_some_and(|s| s.to_string_lossy().ends_with("_ph"))
        {
            out.push(path);
        }
    }
}

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let root = env::var("TSEVA_LIBRAW_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| manifest.join("../../third_party/LibRaw"));

    if !root.join("libraw/libraw.h").exists() {
        panic!(
            "LibRaw source not found at {}. Run scripts/fetch-libraw.ps1 first \
             (or set TSEVA_LIBRAW_DIR).",
            root.display()
        );
    }

    let mut sources = Vec::new();
    collect_cpp(&root.join("src"), &mut sources);
    sources.sort();

    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();

    let mut build = cc::Build::new();
    build
        .cpp(true)
        .include(&root)
        .define("LIBRAW_NODLL", None)
        .define("_CRT_SECURE_NO_WARNINGS", None)
        // LibRaw is slow unoptimised; always build it optimised, even in debug.
        .opt_level(2)
        .warnings(false)
        .files(&sources)
        .file(manifest.join("shim/lumen_raw_shim.cpp"));
    if target_env == "msvc" {
        // OpenMP: LibRaw's demosaic, Canon CR3 decoding and colour conversion use every core.
        build.flag("/EHsc").flag("/bigobj").flag("/openmp").define("LIBRAW_FORCE_OPENMP", None);
    } else {
        build.flag("-fopenmp").define("LIBRAW_FORCE_OPENMP", None);
        println!("cargo:rustc-link-lib=gomp");
    }
    build.compile("lumen_libraw");

    if target_os == "windows" {
        println!("cargo:rustc-link-lib=ws2_32");
    } else {
        println!("cargo:rustc-link-lib=m");
    }
    println!("cargo:rerun-if-changed=shim/lumen_raw_shim.cpp");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=TSEVA_LIBRAW_DIR");
}
