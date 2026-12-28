#[cfg(not(target_os = "macos"))]
use anyhow::Context;
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::process::Command;

pub fn identity() -> Result<Value> {
    let output = |program, args: &[&str]| -> Result<String> {
        let output = Command::new(program).args(args).output()?;
        ensure!(
            output.status.success(),
            "host metadata command failed: {program}"
        );
        Ok(String::from_utf8(output.stdout)?.trim().to_owned())
    };
    #[cfg(target_os = "macos")]
    let (release, cpu, memory_bytes) = (
        output("sw_vers", &["-productVersion"])?,
        output("sysctl", &["-n", "machdep.cpu.brand_string"])?,
        output("sysctl", &["-n", "hw.memsize"])?.parse::<u64>()?,
    );
    #[cfg(target_os = "linux")]
    let (release, cpu, memory_bytes) = (
        output("uname", &["-r"])?,
        std::fs::read_to_string("/proc/cpuinfo")?
            .lines()
            .find_map(|line| {
                let (key, value) = line.split_once(':')?;
                matches!(key.trim(), "model name" | "Hardware" | "Processor")
                    .then(|| value.trim().to_owned())
            })
            .unwrap_or_else(|| std::env::consts::ARCH.to_owned()),
        std::fs::read_to_string("/proc/meminfo")?
            .lines()
            .find_map(|line| {
                line.strip_prefix("MemTotal:")?
                    .split_ascii_whitespace()
                    .next()?
                    .parse::<u64>()
                    .ok()
            })
            .context("missing host memory")?
            * 1024,
    );
    #[cfg(windows)]
    let (release, cpu, memory_bytes) = {
        let info = output(
            "powershell.exe",
            &[
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "$ErrorActionPreference='Stop'; $os=Get-CimInstance Win32_OperatingSystem; $cs=Get-CimInstance Win32_ComputerSystem; $cpu=Get-CimInstance Win32_Processor | Select-Object -First 1; @{release=$os.Version; cpu=$cpu.Name; memory=$cs.TotalPhysicalMemory} | ConvertTo-Json -Compress",
            ],
        )?;
        let value: Value = serde_json::from_str(&info)?;
        (
            value["release"]
                .as_str()
                .context("missing Windows release")?
                .to_owned(),
            value["cpu"]
                .as_str()
                .context("missing host CPU")?
                .to_owned(),
            value["memory"].as_u64().context("missing host memory")?,
        )
    };
    ensure!(
        !release.is_empty() && !cpu.is_empty() && memory_bytes > 0,
        "incomplete host identity"
    );
    Ok(
        json!({"os": std::env::consts::OS, "arch": std::env::consts::ARCH, "release": release,
        "cpu": cpu, "memory_bytes": memory_bytes, "available_parallelism": std::thread::available_parallelism()?.get()}),
    )
}
