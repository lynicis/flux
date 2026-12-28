use anyhow::Result;
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Default)]
pub(super) struct Toolchain {
    pub(super) compiler: Option<Value>,
    pub(super) inputs: Vec<PathBuf>,
}

#[cfg(target_os = "macos")]
pub(super) fn discover(root: &Path, scratch: &Path) -> Result<Toolchain> {
    let Some(xcrun) = on_path(root, "xcrun") else {
        return Ok(Toolchain::default());
    };
    let mut result = Toolchain {
        compiler: None,
        inputs: vec![xcrun.clone()],
    };
    let locate = |args: &[&str]| -> Result<Option<PathBuf>> {
        Ok(invoke(&xcrun, args, root, scratch)?
            .map(|path| PathBuf::from(path.trim()))
            .filter(|path| path.is_absolute()))
    };
    if let Some(sdk) = locate(&["--show-sdk-path", "--sdk", "macosx"])? {
        result.inputs.extend([
            sdk.join("SDKSettings.json"),
            sdk.join("SDKSettings.plist"),
            sdk.join("System/Library/CoreServices/SystemVersion.plist"),
            sdk,
        ]);
    }
    if let (Some(cc), Some(ar), Some(ld)) = (
        locate(&["--find", "clang"])?,
        locate(&["--find", "ar"])?,
        locate(&["--find", "ld"])?,
    ) && [&cc, &ar, &ld].iter().all(|path| path.is_file())
    {
        result.compiler = Some(serde_json::json!({"cc": cc, "ar": ar, "ld": ld}));
        result.inputs.extend([cc, ar, ld]);
    }
    Ok(result)
}

#[cfg(target_os = "linux")]
pub(super) fn discover(root: &Path, _scratch: &Path) -> Result<Toolchain> {
    // The tester supplies no CMake toolchain. Hooks resolve the compiler on their own PATH.
    let inputs = ["cc", "clang", "gcc", "c++", "clang++", "g++", "ar", "ld"]
        .into_iter()
        .filter_map(|name| on_path(root, name))
        .collect();
    Ok(Toolchain {
        compiler: None,
        inputs,
    })
}

#[cfg(target_os = "windows")]
pub(super) fn discover(root: &Path, scratch: &Path) -> Result<Toolchain> {
    use serde_json::json;
    let Some(program_files) = std::env::var_os("ProgramFiles(x86)").map(PathBuf::from) else {
        return Ok(Toolchain::default());
    };
    let kits = program_files.join("Windows Kits/10");
    let mut result = Toolchain {
        compiler: None,
        inputs: vec![kits.join("Include"), kits.join("Lib")],
    };
    let vswhere = program_files.join("Microsoft Visual Studio/Installer/vswhere.exe");
    if !vswhere.is_file() {
        return Ok(result);
    }
    result.inputs.push(vswhere.clone());
    let arm = cfg!(target_arch = "aarch64");
    let component = if arm {
        "Microsoft.VisualStudio.Component.VC.Tools.ARM64"
    } else {
        "Microsoft.VisualStudio.Component.VC.Tools.x86.x64"
    };
    let Some(found) = invoke(
        &vswhere,
        &[
            "-products",
            "*",
            "-version",
            "[16.0,)",
            "-requires",
            component,
            "-latest",
            "-property",
            "installationPath",
            "-utf8",
        ],
        root,
        scratch,
    )?
    else {
        return Ok(result);
    };
    let installation = Path::new(found.trim());
    if !installation.is_absolute() {
        return Ok(result);
    }
    let auxiliary = installation.join("VC/Auxiliary/Build");
    let version_file = auxiliary.join("Microsoft.VCToolsVersion.default.txt");
    let Ok(version) = std::fs::read_to_string(&version_file) else {
        return Ok(result);
    };
    let version = version.trim();
    if version.is_empty()
        || !version
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'.')
    {
        return Ok(result);
    }
    let arch = if arm { "arm64" } else { "x64" };
    let tools = installation
        .join("VC/Tools/MSVC")
        .join(version)
        .join(format!("bin/Host{arch}/{arch}"));
    let [cc, ar, ld] = ["cl.exe", "lib.exe", "link.exe"].map(|name| tools.join(name));
    let script = auxiliary.join(if arm {
        "vcvarsarm64.bat"
    } else {
        "vcvars64.bat"
    });
    if [&cc, &ar, &ld, &script].iter().all(|path| path.is_file()) {
        result.compiler = Some(json!({
            "cc": cc, "ar": ar, "ld": ld, "windows": {
                "developer_command_prompt": {"script": script, "arguments": []},
            },
        }));
        result.inputs.extend([
            cc,
            ar,
            ld,
            script,
            auxiliary.join("vcvarsall.bat"),
            version_file,
        ]);
    }
    Ok(result)
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
pub(super) fn discover(_root: &Path, _scratch: &Path) -> Result<Toolchain> {
    Ok(Toolchain::default())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn on_path(root: &Path, name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| root.join(dir).join(name))
        .find(|path| path.is_file())
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
fn invoke(executable: &Path, args: &[&str], root: &Path, scratch: &Path) -> Result<Option<String>> {
    use super::process::{self, Process};
    use std::io::{Read, Seek};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let mut stdout = tempfile::tempfile_in(scratch)?;
    let mut command = Command::new(executable);
    command
        .args(args)
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(stdout.try_clone()?)
        .stderr(Stdio::null());
    let result = Process::spawn(&mut command)
        .and_then(|mut child| child.wait(Instant::now() + Duration::from_secs(5)));
    process::check(None)?;
    if !result.is_ok_and(|status| status.success()) {
        return Ok(None);
    }
    stdout.rewind()?;
    let mut output = String::new();
    stdout.read_to_string(&mut output)?;
    Ok(Some(output))
}
