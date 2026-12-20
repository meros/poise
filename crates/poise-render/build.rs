use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

const SHADERS: &[&str] = &[
    "solid_squircle",
    "surface_composite",
    "crossfade_surface",
    "kawase_blur",
    "backdrop_blur",
    "window_shadow",
    "liquid_glass",
    "text_glyph",
    "tonemap_present",
];

fn main() {
    println!("cargo:rerun-if-env-changed=GLSLANG_VALIDATOR");
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let shader_dir = manifest_dir.join("shaders").join("vulkan");
    let prebuilt_dir = shader_dir.join("spv");

    let compiler = env::var("GLSLANG_VALIDATOR")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            Command::new("glslangValidator")
                .arg("--version")
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|_| "glslangValidator".to_string())
        });

    for name in SHADERS {
        let src = shader_dir.join(format!("{name}.comp"));
        let prebuilt = prebuilt_dir.join(format!("{name}.spv"));
        let dst = out_dir.join(format!("{name}.spv"));
        println!("cargo:rerun-if-changed={}", src.display());
        println!("cargo:rerun-if-changed={}", prebuilt.display());

        if let Some(ref bin) = compiler {
            let status = Command::new(bin)
                .args(["-V", "--target-env", "vulkan1.3"])
                .arg(&src)
                .arg("-o")
                .arg(&dst)
                .status()
                .expect("failed to execute glslangValidator");
            assert!(
                status.success(),
                "glslangValidator failed compiling {}",
                src.display()
            );
        } else {
            fs::copy(&prebuilt, &dst).unwrap_or_else(|e| {
                panic!(
                    "failed to copy prebuilt SPIR-V {} -> {}: {e}",
                    prebuilt.display(),
                    dst.display()
                )
            });
        }
    }
}
