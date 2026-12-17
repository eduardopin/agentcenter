//! Deterministic GPU/VRAM probes.
//!
//! The NVIDIA probe runs an explicit argv (never a shell) with a hard timeout, kills the child
//! process group on expiry, bounds the captured output and fails closed to an empty list when
//! the tool is absent. The AMD probe reads sysfs under a configurable root so fixtures can test
//! the parser without a GPU.

use super::GpuMetrics;
use std::fs::File;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

mod sys {
    unsafe extern "C" {
        pub fn kill(pid: i32, sig: i32) -> i32;
    }
}

/// SIGKILL e 9 em toda arquitetura Linux.
const SIGKILL: i32 = 9;

/// Teto de tempo de uma consulta ao `nvidia-smi`.
pub const SMI_TIMEOUT: Duration = Duration::from_secs(1);

const MIB: u64 = 1024 * 1024;
const MAX_NAME_CHARS: usize = 128;
const MAX_SMI_OUTPUT_BYTES: usize = 64 * 1024;
const SYSFS_READ_BYTES: u64 = 64;

/// Fonte de telemetria de GPU.
pub trait GpuProbe {
    /// Amostra todas as GPUs visiveis; lista vazia quando nao ha GPU ou a ferramenta falha.
    fn sample_gpus(&self) -> Vec<GpuMetrics>;

    /// Indice da GPU em que `pid` roda, quando o sistema informa.
    fn pid_gpu_index(&self, pid: u32) -> Option<u32>;
}

/// Parser puro do `nvidia-smi` em CSV sem cabecalho e sem unidades.
pub fn parse_nvidia_smi_csv(stdout: &str) -> Vec<GpuMetrics> {
    stdout.lines().filter_map(parse_gpu_line).collect()
}

/// Parser puro de `--query-compute-apps=pid,used_gpu_memory`.
pub fn parse_nvidia_compute_apps(stdout: &str) -> Vec<(u32, u64)> {
    stdout
        .lines()
        .filter_map(|line| {
            let mut fields = line.split(',');
            let pid = fields.next()?.trim().parse::<u32>().ok()?;
            let used = fields.next().and_then(mib).unwrap_or(0);
            Some((pid, used))
        })
        .collect()
}

fn parse_gpu_line(line: &str) -> Option<GpuMetrics> {
    let fields: Vec<&str> = line.split(',').map(str::trim).collect();
    if fields.len() < 4 {
        return None;
    }
    let index = fields[0].parse::<u32>().ok()?;
    let name = sanitize_name(fields[1]);
    let vram_used_bytes = mib(fields[2]).unwrap_or(0);
    let vram_total_bytes = mib(fields[3]).unwrap_or(0);
    let utilization_pct = fields
        .get(4)
        .and_then(|value| number(value))
        .map(|value| value.clamp(0.0, 100.0) as f32);
    let temperature_c = fields
        .get(5)
        .and_then(|value| number(value))
        .filter(|value| *value >= 0.0)
        .map(|value| value.round() as u32);
    let power_watts = fields
        .get(6)
        .and_then(|value| number(value))
        .map(|value| value as f32);
    Some(GpuMetrics {
        index,
        name,
        vram_used_bytes,
        vram_total_bytes,
        utilization_pct,
        temperature_c,
        power_watts,
    })
}

fn number(value: &str) -> Option<f64> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("n/a") || trimmed == "[N/A]" {
        return None;
    }
    trimmed
        .parse::<f64>()
        .ok()
        .filter(|number| number.is_finite())
}

fn mib(value: &str) -> Option<u64> {
    number(value).map(|value| (value.max(0.0) * MIB as f64).round() as u64)
}

fn sanitize_name(name: &str) -> String {
    if name == "[N/A]" {
        return String::new();
    }
    name.chars()
        .filter(|c| !c.is_control())
        .take(MAX_NAME_CHARS)
        .collect::<String>()
        .trim()
        .to_string()
}

/// Sonda baseada em `nvidia-smi`. Nunca roda em teste sem pedido explicito do teste.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NvidiaSmiProbe {
    program: PathBuf,
}

impl Default for NvidiaSmiProbe {
    fn default() -> Self {
        Self::new()
    }
}

impl NvidiaSmiProbe {
    /// Usa o `nvidia-smi` do PATH.
    pub fn new() -> Self {
        Self {
            program: PathBuf::from("nvidia-smi"),
        }
    }

    /// Usa um binario alternativo; util para testes com fixture.
    pub fn with_program(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
        }
    }

    fn query(&self, args: &[&str]) -> Option<String> {
        run_with_timeout(&self.program, args)
    }
}

impl GpuProbe for NvidiaSmiProbe {
    fn sample_gpus(&self) -> Vec<GpuMetrics> {
        self.query(&[
            "--query-gpu=index,name,memory.used,memory.total,utilization.gpu,temperature.gpu,power.draw",
            "--format=csv,noheader,nounits",
        ])
        .map(|stdout| parse_nvidia_smi_csv(&stdout))
        .unwrap_or_default()
    }

    fn pid_gpu_index(&self, pid: u32) -> Option<u32> {
        let gpus = self.query(&["--query-gpu=index,uuid", "--format=csv,noheader,nounits"])?;
        let apps = self.query(&[
            "--query-compute-apps=pid,gpu_uuid",
            "--format=csv,noheader,nounits",
        ])?;
        app_gpu_index(&gpus, &apps, pid)
    }
}

fn app_gpu_index(gpus: &str, apps: &str, pid: u32) -> Option<u32> {
    let mut uuid = None;
    for line in apps.lines() {
        let Some((process, gpu)) = line.split_once(',') else {
            continue;
        };
        if process.trim().parse::<u32>().ok() == Some(pid) {
            uuid = Some(gpu.trim().to_string());
            break;
        }
    }
    let uuid = uuid?;
    for line in gpus.lines() {
        let Some((index, gpu)) = line.split_once(',') else {
            continue;
        };
        if gpu.trim() == uuid {
            return index.trim().parse::<u32>().ok();
        }
    }
    None
}

fn run_with_timeout(program: &Path, args: &[&str]) -> Option<String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let reader = thread::spawn(move || {
        let mut buffer = Vec::new();
        let mut bounded = stdout.take(MAX_SMI_OUTPUT_BYTES as u64 + 1);
        let _ = bounded.read_to_end(&mut buffer);
        buffer
    });
    let deadline = Instant::now() + SMI_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() >= deadline => {
                kill_group(child.id());
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return None;
            }
            Ok(None) => thread::sleep(Duration::from_millis(5)),
            Err(_) => {
                kill_group(child.id());
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return None;
            }
        }
    }
    let buffer = reader.join().ok()?;
    if buffer.len() > MAX_SMI_OUTPUT_BYTES {
        return None;
    }
    String::from_utf8(buffer).ok()
}

fn kill_group(pid: u32) {
    let Ok(pid) = i32::try_from(pid) else {
        return;
    };
    unsafe {
        sys::kill(-pid, SIGKILL);
    }
}

/// Sonda de sysfs `amdgpu`, com raiz configuravel para testes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SysfsAmdProbe {
    root: PathBuf,
}

impl Default for SysfsAmdProbe {
    fn default() -> Self {
        Self::new("/sys/class/drm")
    }
}

impl SysfsAmdProbe {
    /// Le os `card*` sob `root`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Raiz usada pela sonda.
    pub fn root(&self) -> &Path {
        &self.root
    }
}

impl GpuProbe for SysfsAmdProbe {
    fn sample_gpus(&self) -> Vec<GpuMetrics> {
        let Ok(entries) = std::fs::read_dir(&self.root) else {
            return Vec::new();
        };
        let mut gpus = Vec::new();
        for entry in entries.flatten() {
            let Some(index) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.strip_prefix("card"))
                .and_then(|rest| rest.parse::<u32>().ok())
            else {
                continue;
            };
            let device = entry.path().join("device");
            let Some(vram_used_bytes) = read_u64(&device.join("mem_info_vram_used")) else {
                continue;
            };
            let Some(vram_total_bytes) = read_u64(&device.join("mem_info_vram_total")) else {
                continue;
            };
            let utilization_pct =
                read_u64(&device.join("gpu_busy_percent")).map(|value| value.min(100) as f32);
            let temperature_c =
                hwmon_value(&device, "temp1_input").map(|value| (value / 1000) as u32);
            let power_watts =
                hwmon_value(&device, "power1_average").map(|value| value as f32 / 1_000_000.0);
            gpus.push(GpuMetrics {
                index,
                name: format!("card{index}"),
                vram_used_bytes,
                vram_total_bytes,
                utilization_pct,
                temperature_c,
                power_watts,
            });
        }
        gpus.sort_by_key(|gpu| gpu.index);
        gpus
    }

    fn pid_gpu_index(&self, _pid: u32) -> Option<u32> {
        None
    }
}

fn read_u64(path: &Path) -> Option<u64> {
    let file = File::open(path).ok()?;
    let mut text = String::new();
    file.take(SYSFS_READ_BYTES).read_to_string(&mut text).ok()?;
    text.trim().parse().ok()
}

fn hwmon_value(device: &Path, file: &str) -> Option<u64> {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(device.join("hwmon"))
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .collect();
    dirs.sort();
    dirs.into_iter().find_map(|dir| read_u64(&dir.join(file)))
}
