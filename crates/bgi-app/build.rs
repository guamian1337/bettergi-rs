use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn parse_version_quad(version: &str) -> (u16, u16, u16, u16) {
    let base = version.split(['-', '+']).next().unwrap_or(version);
    let mut parts = base.split('.').map(|p| p.parse::<u16>().unwrap_or(0));
    let major = parts.next().unwrap_or(0);
    let minor = parts.next().unwrap_or(0);
    let patch = parts.next().unwrap_or(0);
    let build = parts.next().unwrap_or(0);
    (major, minor, patch, build)
}

fn find_rc_exe() -> Option<PathBuf> {
    if let Some(bin_dir) = env::var_os("WindowsSdkVerBinPath") {
        let bin_dir = PathBuf::from(bin_dir);
        let cand = bin_dir.join("x64").join("rc.exe");
        if cand.is_file() {
            return Some(cand);
        }
        let cand_direct = bin_dir.join("rc.exe");
        if cand_direct.is_file() {
            return Some(cand_direct);
        }
    }
    if let Some(sdk_dir) = env::var_os("WindowsSdkDir") {
        let bin_root = PathBuf::from(sdk_dir).join("bin");
        if let Some(found) = newest_sdk_rc(&bin_root) {
            return Some(found);
        }
    }
    if let Ok(output) = Command::new("where.exe").arg("rc.exe").output()
        && output.status.success()
        && let Some(line) = String::from_utf8_lossy(&output.stdout).lines().next()
    {
        let p = PathBuf::from(line.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    let default_kits = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    newest_sdk_rc(default_kits)
}

fn newest_sdk_rc(bin_root: &Path) -> Option<PathBuf> {
    let mut versions: Vec<PathBuf> = fs::read_dir(bin_root)
        .ok()?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    versions.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
    for dir in versions {
        let cand = dir.join("x64").join("rc.exe");
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

fn rc_escape_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    stripped.replace('\\', "\\\\")
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let icon_path = manifest_dir.join("../../assets/logo.ico");
    println!("cargo:rerun-if-changed={}", icon_path.display());
    let icon_path = fs::canonicalize(&icon_path).unwrap_or(icon_path);
    if !icon_path.is_file() {
        panic!("Missing application icon: {}", icon_path.display());
    }

    let version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".to_string());
    let (v1, v2, v3, v4) = parse_version_quad(&version);
    let version_str = format!("{v1}.{v2}.{v3}.{v4}");

    let manifest_file = out_dir.join("bettergi.manifest");
    let manifest_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity version="{version_str}" processorArchitecture="amd64" name="BetterGI.RS" type="win32"/>
  <description>BetterGI-RS</description>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}}"/>
    </application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
      <longPathAware xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">true</longPathAware>
    </windowsSettings>
  </application>
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
</assembly>
"#
    );
    fs::write(&manifest_file, manifest_xml).expect("Failed to write bettergi.manifest");

    let rc_file = out_dir.join("bettergi.rc");
    let rc_content = format!(
        r#"#pragma code_page(65001)
1 ICON "{icon}"
1 24 "{manifest}"
1 VERSIONINFO
FILEVERSION {v1},{v2},{v3},{v4}
PRODUCTVERSION {v1},{v2},{v3},{v4}
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x00040004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "BetterGI\0"
      VALUE "FileDescription", "BetterGI-RS\0"
      VALUE "FileVersion", "{version}\0"
      VALUE "InternalName", "bettergi\0"
      VALUE "LegalCopyright", "GPL-3.0-only\0"
      VALUE "OriginalFilename", "bettergi.exe\0"
      VALUE "ProductName", "BetterGI-RS\0"
      VALUE "ProductVersion", "{version}\0"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x0409, 1200
  END
END
"#,
        icon = rc_escape_path(&icon_path),
        manifest = rc_escape_path(&manifest_file),
    );
    fs::write(&rc_file, rc_content).expect("Failed to write bettergi.rc");

    let rc_exe = find_rc_exe().expect("Windows SDK rc.exe not found; required to embed icon, version info, and manifest");
    let res_file = out_dir.join("bettergi.res");
    let status = Command::new(&rc_exe)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_file)
        .arg(&rc_file)
        .status()
        .expect("Failed to execute rc.exe");
    if !status.success() {
        panic!("rc.exe failed with status {status}");
    }
    println!("cargo:rustc-link-arg-bins={}", res_file.display());
}
