//! Optional NVIDIA enrichment via nvidia-smi (name, util %, temperature).
//! Everything degrades gracefully when nvidia-smi is missing.

#[derive(Clone)]
pub struct GpuInfo {
    pub name: String,
    pub used_mib: u64,
    pub total_mib: u64,
    pub util_pct: u64,
    pub temp_c: u64,
}

#[derive(Clone, Default)]
pub struct NvState {
    pub gpus: Vec<GpuInfo>,
    pub err: Option<String>,
}

pub fn query() -> NvState {
    use std::process::Command;
    #[cfg(windows)]
    use std::os::windows::process::CommandExt;

    let mut cmd = Command::new("nvidia-smi");
    cmd.args([
        "--query-gpu=name,memory.used,memory.total,utilization.gpu,temperature.gpu",
        "--format=csv,noheader,nounits",
    ]);
    #[cfg(windows)]
    unsafe {
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    match cmd.output() {
        Ok(out) if out.status.success() => {
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            let gpus = text
                .lines()
                .filter(|l| !l.trim().is_empty())
                .filter_map(parse_line)
                .collect();
            NvState { gpus, err: None }
        }
        Ok(out) => {
            let e = String::from_utf8_lossy(&out.stderr).trim().to_string();
            NvState { gpus: vec![], err: Some(if e.is_empty() { "nvidia-smi failed".into() } else { e }) }
        }
        Err(e) => NvState { gpus: vec![], err: Some(format!("nvidia-smi not available ({e})")) },
    }
}

fn num(s: &str) -> u64 {
    s.trim().parse().unwrap_or(0)
}

fn parse_line(line: &str) -> Option<GpuInfo> {
    let f: Vec<&str> = line.split(',').map(|s| s.trim()).collect();
    if f.len() < 5 {
        return None;
    }
    Some(GpuInfo {
        name: f[0].to_string(),
        used_mib: num(f[1]),
        total_mib: num(f[2]),
        util_pct: num(f[3]),
        temp_c: num(f[4]),
    })
}
