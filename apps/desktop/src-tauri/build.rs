use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    if Path::new("../dist/index.html").exists() {
        println!("cargo:rerun-if-changed=../dist/index.html");
    }

    #[cfg(target_os = "macos")]
    compile_macos_audio_bridge();

    tauri_build::build();
}

#[cfg(target_os = "macos")]
fn compile_macos_audio_bridge() {
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "macos" {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let swift_src = manifest_dir.join("swift").join("MoteAudioBridge.swift");
    let dialog_swift_src = manifest_dir.join("swift").join("MoteMacDialog.swift");
    println!("cargo:rerun-if-changed={}", swift_src.display());
    println!("cargo:rerun-if-changed={}", dialog_swift_src.display());

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let static_lib = out_dir.join("libmote_audio_bridge.a");

    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_else(|_| "aarch64".to_string());
    let swift_arch = match arch.as_str() {
        "aarch64" => "arm64",
        "x86_64" => "x86_64",
        other => other,
    };
    let swift_target = format!("{}-apple-macosx14.2", swift_arch);

    let sdk_out = Command::new("xcrun")
        .args(["--show-sdk-path"])
        .output()
        .expect("无法执行 xcrun 获取 macOS SDK 路径");
    if !sdk_out.status.success() {
        panic!(
            "xcrun --show-sdk-path 执行失败: {}",
            String::from_utf8_lossy(&sdk_out.stderr)
        );
    }
    let sdk_path = String::from_utf8_lossy(&sdk_out.stdout).trim().to_string();

    let status = Command::new("swiftc")
        .args([
            "-emit-library",
            "-static",
            "-parse-as-library",
            "-module-name",
            "MoteAudioBridge",
            "-O",
            "-target",
            &swift_target,
            "-sdk",
            &sdk_path,
            "-o",
        ])
        .arg(&static_lib)
        .arg(&swift_src)
        .arg(&dialog_swift_src)
        .status()
        .expect("无法调用 swiftc 编译 MoteAudioBridge.swift / MoteMacDialog.swift，请确认已安装 Xcode Command Line Tools");

    if !status.success() {
        panic!(
            "swiftc 编译 MoteAudioBridge.swift / MoteMacDialog.swift 失败，退出码: {:?}",
            status.code()
        );
    }

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=mote_audio_bridge");

    // 链接 macOS 音频、对话框与基础系统框架
    println!("cargo:rustc-link-lib=framework=CoreAudio");
    println!("cargo:rustc-link-lib=framework=AVFoundation");
    println!("cargo:rustc-link-lib=framework=AudioToolbox");
    println!("cargo:rustc-link-lib=framework=AppKit");
    println!("cargo:rustc-link-lib=framework=PDFKit");
    println!("cargo:rustc-link-lib=framework=UniformTypeIdentifiers");
    println!("cargo:rustc-link-lib=framework=Foundation");

    // 链接 Swift 运行时搜索路径（兼容 Xcode / CommandLineTools 两种工具链）
    println!("cargo:rustc-link-search=native=/usr/lib/swift");
    println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");

    if let Ok(swiftc_path_out) = Command::new("xcrun").args(["--find", "swiftc"]).output() {
        if swiftc_path_out.status.success() {
            let swiftc_path = PathBuf::from(String::from_utf8_lossy(&swiftc_path_out.stdout).trim());
            if let Some(lib_dir) = swiftc_path
                .parent()
                .and_then(|p| p.parent())
                .map(|p| p.join("lib").join("swift").join("macosx"))
            {
                if lib_dir.exists() {
                    println!("cargo:rustc-link-search=native={}", lib_dir.display());
                }
            }
        }
    }
}
