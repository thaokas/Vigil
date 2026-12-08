use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const MANIFEST_XML: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity
    version="0.0.1.0"
    processorArchitecture="*"
    name="Vigil.StatusStrip"
    type="win32"
  />
  <description>VIGIL - Portrait top-edge system status strip for Windows</description>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false" />
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <!-- Windows 10 / Windows 11 -->
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}" />
    </application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2, PerMonitor</dpiAwareness>
      <longPathAware xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">true</longPathAware>
    </windowsSettings>
  </application>
</assembly>
"#;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/icon.ico");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "windows" {
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR must be set by Cargo"));
    let manifest_dir =
        PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR must be set"));
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();

    // 1. Write Per-Monitor DPI v2 + asInvoker application manifest into OUT_DIR.
    let manifest_path = out_dir.join("vigil.manifest");
    write_if_changed(&manifest_path, MANIFEST_XML.as_bytes())
        .expect("failed to write vigil.manifest");

    if target_env == "msvc" {
        // Embed the manifest directly into the `vigil` binary via MSVC link.exe
        // (avoids external build-dependency crates while keeping tests/examples unaffected).
        println!("cargo:rustc-link-arg-bin=vigil=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bin=vigil=/MANIFESTINPUT:{}",
            manifest_path.display()
        );
        println!("cargo:rustc-link-arg-bin=vigil=/MANIFESTUAC:NO");
    }

    // 2. Icon resource hook: automatically compile and link `assets/icon.ico` when present
    //    (reserved for T17 formal icon asset; skipped cleanly until the file exists).
    let icon_path = manifest_dir.join("assets").join("icon.ico");
    if icon_path.is_file() {
        if let Err(err) = compile_and_link_icon_resource(&out_dir, &icon_path, &target_env) {
            println!("cargo:warning=Failed to embed assets/icon.ico resource: {err}");
        }
    }
}

fn write_if_changed(path: &Path, content: &[u8]) -> std::io::Result<()> {
    if let Ok(existing) = fs::read(path) {
        if existing == content {
            return Ok(());
        }
    }
    fs::write(path, content)
}

fn compile_and_link_icon_resource(
    out_dir: &Path,
    icon_path: &Path,
    target_env: &str,
) -> Result<(), String> {
    if target_env != "msvc" {
        return Ok(());
    }

    let rc_exe =
        find_rc_exe().ok_or_else(|| "rc.exe not found in PATH or Windows Kits".to_string())?;
    let escaped_icon = icon_path.to_string_lossy().replace('\\', "\\\\");
    let rc_content = format!("1 ICON \"{escaped_icon}\"\r\n");

    let rc_path = out_dir.join("vigil_icon.rc");
    let res_path = out_dir.join("vigil_icon.res");
    write_if_changed(&rc_path, rc_content.as_bytes())
        .map_err(|e| format!("failed to write {}: {e}", rc_path.display()))?;

    let status = Command::new(&rc_exe)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_path)
        .arg(&rc_path)
        .status()
        .map_err(|e| format!("failed to spawn {}: {e}", rc_exe.display()))?;

    if !status.success() {
        return Err(format!("rc.exe exited with status {status}"));
    }

    println!("cargo:rustc-link-arg-bin=vigil={}", res_path.display());
    Ok(())
}

fn find_rc_exe() -> Option<PathBuf> {
    // 1. Check PATH first.
    if let Ok(path_var) = env::var("PATH") {
        for dir in env::split_paths(&path_var) {
            let candidate = dir.join("rc.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    // 2. Scan standard Windows 10/11 SDK installation directories (newest version first).
    let arch = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "arm64",
        Ok("x86") => "x86",
        _ => "x64",
    };

    let mut roots = Vec::new();
    if let Ok(sdk_dir) = env::var("WindowsSdkDir") {
        roots.push(PathBuf::from(sdk_dir).join("bin"));
    }
    roots.push(PathBuf::from(r"C:\Program Files (x86)\Windows Kits\10\bin"));
    roots.push(PathBuf::from(r"C:\Program Files\Windows Kits\10\bin"));

    for bin_root in roots {
        if let Ok(entries) = fs::read_dir(&bin_root) {
            let mut versions: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            versions.sort();
            versions.reverse();
            for ver_dir in versions {
                let candidate = ver_dir.join(arch).join("rc.exe");
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }

    None
}
