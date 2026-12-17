use std::{env, fs, path::PathBuf, process::Command};

// 普通 PowerShell 未必加载了 Visual Studio 的开发环境。按 SDK 版本选择最新的 rc.exe。
fn resource_compiler() -> PathBuf {
    if let Some(rc) = env::var_os("RC") {
        return rc.into();
    }
    let path = env::var_os("PATH").unwrap_or_default();
    if let Some(rc) = env::split_paths(&path)
        .map(|p| p.join("rc.exe"))
        .find(|p| p.is_file())
    {
        return rc;
    }

    let sdk = env::var_os("WindowsSdkDir")
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os("ProgramFiles(x86)").map(|p| PathBuf::from(p).join("Windows Kits/10"))
        })
        .expect("Set RC to the full path of the Windows SDK resource compiler (rc.exe)");
    fs::read_dir(sdk.join("bin"))
        .expect("Windows SDK bin directory not found; set RC to the path of rc.exe")
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let rc = entry.path().join("x64/rc.exe");
            let version = entry
                .file_name()
                .to_str()?
                .split('.')
                .map(str::parse::<u32>)
                .collect::<Result<Vec<_>, _>>()
                .ok()?;
            rc.is_file().then_some((version, rc))
        })
        .max_by_key(|(version, _)| version.clone())
        .expect("x64 rc.exe not found; install the Windows SDK or set RC")
        .1
}

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows")
        || env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc")
    {
        return;
    }
    for name in ["RC", "PATH", "WindowsSdkDir", "ProgramFiles(x86)"] {
        println!("cargo::rerun-if-env-changed={name}");
    }
    for file in [
        "app.rc",
        "banner.rc",
        "history.rc",
        "app.manifest",
        "assets/app.ico",
        "assets/online.ico",
        "assets/retry.ico",
        "assets/paused.ico",
    ] {
        println!("cargo::rerun-if-changed={file}");
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("wifi-guard.res");
    let status = Command::new(resource_compiler())
        .args(["/nologo", "/fo"])
        .arg(&out)
        .arg("app.rc")
        .status()
        .expect("Failed to run Windows SDK rc.exe");
    assert!(status.success(), "Resource compilation failed ({status})");
    // app.rc 已提供 ID 1 的 RT_MANIFEST，禁止链接器再生成一份同名资源。
    println!("cargo::rustc-link-arg=/MANIFEST:NO");
    println!("cargo::rustc-link-arg={}", out.display());
}
