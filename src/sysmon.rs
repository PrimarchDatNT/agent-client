//! A machine's load for the window's MACHINE section: CPU, memory, swap, GPU and temperatures, as claude-sessions
//! shows them (its `sysmon.rs`, without the process list). Each node samples its own machine, on a thread of its
//! own and only while someone wants it (a window, or a node that reaches this one: `ToService::Stats`): CPU,
//! memory and GPU every 2 s, the temperature sensors every 6 s (~50 ms to read on Apple silicon). sysinfo does
//! the work, but for a Linux GPU other than NVIDIA's: for Intel's it opens the Vulkan driver, and Mesa's brings
//! LLVM, ~90 MB that stay in the node for good. There the GPU is read from sysfs (`Card`): its name from the
//! PCI ID list, an AMD GPU's load and memory from its files, an Intel GPU's load from the engine time in the
//! DRM fdinfo of this user's processes (`DrmBusy`).

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sysinfo::{Components, Gpus, System};

#[derive(Serialize, Deserialize, Clone, Default, Debug, PartialEq)]
#[serde(default)]
pub struct Stats {
    /// "Apple M4", "Intel(R) Core(TM) i5-14400"
    pub cpu_name: String,
    pub cores: usize,
    /// %
    pub cpu: f32,
    /// the hottest CPU sensor (Apple silicon: SoC die), °C
    pub cpu_temp: Option<f32>,
    pub mem_used: u64,
    pub mem_total: u64,
    pub swap_used: u64,
    pub swap_total: u64,
    pub gpu_name: Option<String>,
    /// %
    pub gpu: Option<f32>,
    pub gpu_temp: Option<f32>,
    /// a discrete GPU's own memory: used, total (unified or shared memory isn't counted here)
    pub vram: Option<(u64, u64)>,
}

/// Starts the sampler: `out` gets each sample while the flag returned is set.
pub fn start(out: impl Fn(Stats) + Send + 'static) -> Arc<AtomicBool> {
    let wanted = Arc::new(AtomicBool::new(false));
    let on = wanted.clone();
    std::thread::Builder::new().name("sysmon".into()).spawn(move || sample_loop(&on, out)).ok();
    wanted
}

fn sample_loop(wanted: &AtomicBool, out: impl Fn(Stats)) {
    let Ok(mut sys) = System::new() else { return };
    let mut comps = Components::new_with_refreshed_list().ok();
    // Linux: sysfs's GPU, sysinfo's list only for NVIDIA's (NVML)
    let card = Card::find();
    let mut gpus = if cfg!(target_os = "linux") && !card.as_ref().is_some_and(|c| c.vendor == NVIDIA) { None } else { Gpus::new_with_refreshed_list().ok() };
    // sysinfo's GPU list keeps the PCI ID database it took the GPU's name from (~2.5 MB): once read, kept only
    // where it tells more than the name (the load, the GPU's own memory: AMD, NVIDIA); Intel's load comes from
    // DRM, Apple's from nowhere
    let mut gpu_named: Option<Option<String>> = None;
    let mut drm = DrmBusy::new();
    let mut temps_at: Option<Instant> = None;
    let (mut cpu_temp, mut gpu_temp) = (None, None);
    let mut primed = false;
    loop {
        if !wanted.load(Ordering::Relaxed) {
            primed = false;
            std::thread::sleep(Duration::from_millis(400));
            continue;
        }
        // loads are measured between two readings: the first one now rather than a 0 % for the first 2 s
        if !primed {
            sys.refresh_cpu_all();
            if let Some(d) = drm.as_mut() {
                d.busy();
            }
            primed = true;
            std::thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL.max(Duration::from_millis(250)));
        }
        sys.refresh_cpu_all();
        sys.refresh_memory();
        if let Some(g) = gpus.as_mut() {
            g.refresh(false);
        }
        if temps_at.is_none_or(|t| t.elapsed() >= Duration::from_secs(6)) {
            temps_at = Some(Instant::now());
            if let Some(c) = comps.as_mut() {
                c.refresh(false);
                let temps: Vec<(String, f32)> = c.iter().filter_map(|c| Some((c.label().to_string(), c.temperature()?))).collect();
                (cpu_temp, gpu_temp) = pick_temps(&temps);
            }
        }
        let gpu = gpus.as_ref().and_then(|g| g.iter().max_by_key(|g| g.total_memory().unwrap_or(0)));
        let has_gpu = gpu.is_some() || gpu_named.is_some() || card.is_some();
        let stats = Stats {
            cpu_name: sys.cpus().first().map(|c| c.brand().trim().to_string()).unwrap_or_default(),
            cores: sys.cpus().len(),
            cpu: sys.global_cpu_usage(),
            cpu_temp,
            mem_used: sys.used_memory(),
            mem_total: sys.total_memory(),
            swap_used: sys.used_swap(),
            swap_total: sys.total_swap(),
            gpu_name: gpu.and_then(|g| g.model()).map(str::to_string).or_else(|| gpu_named.clone().flatten()).or_else(|| card.as_ref().and_then(|c| c.name.clone())),
            gpu: gpu
                .and_then(|g| g.usage())
                .or_else(|| card.as_ref().and_then(Card::busy))
                .or_else(|| drm.as_mut().filter(|_| has_gpu).and_then(DrmBusy::busy)),
            gpu_temp,
            vram: gpu
                .filter(|g| !g.vendor().is_some_and(|v| ["apple", "intel"].iter().any(|n| v.to_ascii_lowercase().contains(n))))
                .and_then(|g| Some((g.used_memory()?, g.total_memory()?)))
                .or_else(|| card.as_ref().and_then(Card::vram))
                .filter(|&(used, total)| used > 0 && total > 0),
        };
        if gpu.is_some_and(|g| g.usage().is_none()) && stats.vram.is_none() {
            gpu_named = Some(stats.gpu_name.clone());
            gpus = None;
        }
        out(stats);
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// CPU: Intel's package, AMD's Tctl/Tdie, else the hottest sensor saying cpu; Apple silicon: the hottest SoC die
/// sensor (PMU tdie*). GPU: an AMD/NVIDIA sensor (Apple silicon and Intel iGPUs have none of their own).
fn pick_temps(temps: &[(String, f32)]) -> (Option<f32>, Option<f32>) {
    let hottest = |pred: &dyn Fn(&str) -> bool| temps.iter().filter(|(l, t)| pred(&l.to_ascii_lowercase()) && *t > 0.0 && *t < 150.0).map(|(_, t)| *t).reduce(f32::max);
    let cpu = hottest(&|l| l.contains("package id"))
        .or_else(|| hottest(&|l| l.contains("tctl") || l.contains("tdie") && !l.starts_with("pmu")))
        .or_else(|| hottest(&|l| l.starts_with("pmu") && l.contains("tdie")))
        .or_else(|| hottest(&|l| l.contains("cpu") && !l.contains("tin")));
    let gpu = hottest(&|l| l.contains("amdgpu") || l.contains("nvidia") || l.contains("gpu"));
    (cpu, gpu)
}

const NVIDIA: u32 = 0x10de;
const AMD: u32 = 0x1002;

/// A Linux GPU as sysfs has it (/sys/class/drm/cardN/device): the discrete one when there are two.
struct Card {
    vendor: u32,
    name: Option<String>,
    device: std::path::PathBuf,
}

impl Card {
    fn find() -> Option<Card> {
        if !cfg!(target_os = "linux") {
            return None;
        }
        let hex = |p: std::path::PathBuf| std::fs::read_to_string(p).ok().and_then(|t| u32::from_str_radix(t.trim().trim_start_matches("0x"), 16).ok());
        let mut cards: Vec<(u32, u32, std::path::PathBuf)> = vec![];
        for e in std::fs::read_dir("/sys/class/drm").ok()?.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if !name.starts_with("card") || name.contains('-') {
                continue;
            }
            let device = e.path().join("device");
            // display controllers only (PCI class 0x03…)
            if !hex(device.join("class")).is_some_and(|c| c >> 16 == 0x03) {
                continue;
            }
            let (Some(vendor), Some(id)) = (hex(device.join("vendor")), hex(device.join("device"))) else { continue };
            cards.push((vendor, id, device));
        }
        cards.sort_by_key(|c| c.0 != NVIDIA && c.0 != AMD);
        let (vendor, id, device) = cards.into_iter().next()?;
        let ids = ["/usr/share/hwdata/pci.ids", "/usr/share/misc/pci.ids", "/usr/share/pci.ids"].iter().find_map(|p| std::fs::read_to_string(p).ok());
        Some(Card { vendor, name: ids.and_then(|t| pci_name(&t, vendor, id)), device })
    }

    /// an AMD GPU's load, %
    fn busy(&self) -> Option<f32> {
        (self.vendor == AMD).then(|| std::fs::read_to_string(self.device.join("gpu_busy_percent")).ok()?.trim().parse().ok()).flatten()
    }

    /// an AMD GPU's own memory: used, total
    fn vram(&self) -> Option<(u64, u64)> {
        let n = |f: &str| std::fs::read_to_string(self.device.join(f)).ok()?.trim().parse::<u64>().ok();
        (self.vendor == AMD).then(|| Some((n("mem_info_vram_used")?, n("mem_info_vram_total")?))).flatten()
    }
}

/// A device's name in the PCI ID list (`pci.ids`): its line under its vendor's ("8086  Intel Corporation",
/// then a tab and "a782  Raptor Lake-S UHD Graphics").
fn pci_name(ids: &str, vendor: u32, device: u32) -> Option<String> {
    let (v, d) = (format!("{vendor:04x}  "), format!("\t{device:04x}  "));
    let mut lines = ids.lines().skip_while(|l| !l.starts_with(&v));
    lines.next()?;
    lines.take_while(|l| l.starts_with('\t') || l.starts_with('#')).find_map(|l| l.strip_prefix(&d)).map(|n| n.trim().to_string())
}

/// A GPU's load on Linux when sysinfo has none (Intel's i915 and xe): the engine time its clients used, from the
/// DRM fdinfo of this user's processes (/proc/<pid>/fdinfo/<fd>, as intel_gpu_top and nvtop read it), for the
/// busiest engine class, as Task Manager shows it.
struct DrmBusy {
    /// fdinfo of the DRM files open at the last look for them (every 10 s)
    fds: Vec<std::path::PathBuf>,
    found_at: Option<Instant>,
    last: Option<(Snapshot, Instant)>,
    /// a client gave its engine time: the driver reports it (i915 before Gen 8, the HP's Sandy Bridge, doesn't,
    /// and its load is then unknown rather than 0 %)
    engines: bool,
}

/// per client (device + client id): engine class → (busy ns or cycles, the GPU's total cycles for xe)
type Snapshot = HashMap<String, HashMap<String, (u64, Option<u64>)>>;

impl DrmBusy {
    fn new() -> Option<Self> {
        cfg!(target_os = "linux").then(|| DrmBusy { fds: vec![], found_at: None, last: None, engines: false })
    }

    fn find_fds(&mut self) {
        self.fds.clear();
        let Ok(procs) = std::fs::read_dir("/proc") else { return };
        for p in procs.flatten() {
            let pid = p.file_name();
            if !pid.to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let Ok(fds) = std::fs::read_dir(p.path().join("fd")) else { continue }; // another user's
            for fd in fds.flatten() {
                if std::fs::read_link(fd.path()).is_ok_and(|t| t.starts_with("/dev/dri/")) {
                    self.fds.push(p.path().join("fdinfo").join(fd.file_name()));
                }
            }
        }
        self.found_at = Some(Instant::now());
    }

    fn snapshot(&self) -> (Snapshot, HashMap<String, u64>) {
        let (mut snap, mut capacity) = (Snapshot::new(), HashMap::new());
        for path in &self.fds {
            let Ok(text) = std::fs::read_to_string(path) else { continue }; // closed since
            let field = |k: &str| text.lines().find_map(|l| l.strip_prefix(k)?.strip_prefix(':')).map(str::trim);
            let Some(id) = field("drm-client-id") else { continue };
            let client = format!("{}/{id}", field("drm-pdev").unwrap_or(""));
            if snap.contains_key(&client) {
                continue; // the same client through another fd
            }
            let mut engines = HashMap::new();
            for l in text.lines() {
                let Some((k, v)) = l.split_once(':') else { continue };
                let n = |v: &str| v.split_whitespace().next()?.parse::<u64>().ok();
                if let Some(class) = k.strip_prefix("drm-engine-capacity-") {
                    capacity.insert(class.to_string(), n(v).unwrap_or(1).max(1));
                } else if let Some(class) = k.strip_prefix("drm-engine-") {
                    engines.entry(class.to_string()).or_insert((0, None)).0 = n(v).unwrap_or(0);
                } else if let Some(class) = k.strip_prefix("drm-total-cycles-") {
                    engines.entry(class.to_string()).or_insert((0, None)).1 = n(v);
                } else if let Some(class) = k.strip_prefix("drm-cycles-") {
                    engines.entry(class.to_string()).or_insert((0, None)).0 = n(v).unwrap_or(0);
                }
            }
            snap.insert(client, engines);
        }
        (snap, capacity)
    }

    fn busy(&mut self) -> Option<f32> {
        if self.found_at.is_none_or(|t| t.elapsed() >= Duration::from_secs(10)) {
            self.find_fds();
        }
        let (now, capacity) = self.snapshot();
        self.engines |= now.values().any(|e| !e.is_empty());
        let at = Instant::now();
        let (prev, t0) = self.last.replace((now.clone(), at))?;
        let wall_ns = at.duration_since(t0).as_nanos() as f64;
        if !self.engines {
            return None;
        }
        busiest(&prev, &now, &capacity, wall_ns)
    }
}

/// the busiest engine class between two snapshots, %; clients that came or went meanwhile are left out
fn busiest(prev: &Snapshot, now: &Snapshot, capacity: &HashMap<String, u64>, wall_ns: f64) -> Option<f32> {
    let mut used: HashMap<&str, (f64, f64)> = HashMap::new(); // class → (busy, out of)
    for (client, engines) in now {
        let Some(before) = prev.get(client) else { continue };
        for (class, &(busy, total)) in engines {
            let Some(&(busy0, total0)) = before.get(class) else { continue };
            let cap = *capacity.get(class).unwrap_or(&1) as f64;
            let e = used.entry(class).or_default();
            e.0 += busy.saturating_sub(busy0) as f64;
            e.1 = match (total, total0) {
                (Some(t), Some(t0)) => e.1.max(t.saturating_sub(t0) as f64 * cap), // xe: GPU cycles
                _ => wall_ns * cap,                                                 // i915: ns
            };
        }
    }
    if wall_ns <= 0.0 {
        return None;
    }
    let pct = used.values().filter(|(_, of)| *of > 0.0).map(|(b, of)| (b / of * 100.0) as f32).fold(0.0, f32::max);
    Some(pct.clamp(0.0, 100.0))
}

/// memory in GB as the OS shows it (GiB): 12.6, 16, 5.4
pub fn gb(bytes: u64) -> String {
    let g = bytes as f64 / (1u64 << 30) as f64;
    let s = if g >= 99.95 { format!("{g:.0}") } else { format!("{g:.1}") };
    s.strip_suffix(".0").map(str::to_string).unwrap_or(s)
}

/// "12.9/16 GB": the total rounded to whole GB from 10 GB on, so a row stays short
pub fn used_of(used: u64, total: u64) -> String {
    let t = total as f64 / (1u64 << 30) as f64;
    let total = if t >= 10.0 { format!("{t:.0}") } else { gb(total) };
    format!("{}/{total} GB", gb(used))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(l: &str, v: f32) -> (String, f32) {
        (l.to_string(), v)
    }

    #[test]
    fn temperatures_picked() {
        let intel = [t("acpitz temp1", 27.8), t("coretemp Package id 0", 39.0), t("coretemp Core 8", 41.0), t("nct6798 CPUTIN", 34.5), t("nct6798 AUXTIN4", 75.0)];
        assert_eq!(pick_temps(&intel), (Some(39.0), None));
        let apple = [t("PMU tdie3", 41.1), t("PMU tdie8", 42.2), t("PMU tdev1", 40.2), t("PMU tcal", 51.8), t("NAND CH0 temp", 37.0)];
        assert_eq!(pick_temps(&apple), (Some(42.2), None));
        let amd = [t("k10temp Tctl", 61.0), t("amdgpu edge", 55.0), t("nvme Composite", 44.0)];
        assert_eq!(pick_temps(&amd), (Some(61.0), Some(55.0)));
    }

    #[test]
    fn gpu_engines() {
        let snap = |v: &[(&str, &str, u64, Option<u64>)]| {
            let mut s = Snapshot::new();
            for (c, class, b, t) in v {
                s.entry(c.to_string()).or_default().insert(class.to_string(), (*b, *t));
            }
            s
        };
        // i915, ns over 2 s: render 0.5 s of two clients (25 %), video 1 s on 2 engines (25 %), a client gone
        let cap = HashMap::from([("video".to_string(), 2)]);
        let a = snap(&[("k/1", "render", 100, None), ("k/2", "render", 0, None), ("k/2", "video", 0, None), ("k/3", "render", 9, None)]);
        let b = snap(&[("k/1", "render", 300_000_100, None), ("k/2", "render", 200_000_000, None), ("k/2", "video", 1_000_000_000, None)]);
        assert_eq!(busiest(&a, &b, &cap, 2e9), Some(25.0));
        // xe, cycles: 30 of 100 GPU cycles
        let a = snap(&[("k/1", "rcs", 10, Some(1000))]);
        let b = snap(&[("k/1", "rcs", 40, Some(1100))]);
        assert_eq!(busiest(&a, &b, &HashMap::new(), 2e9), Some(30.0));
    }

    #[test]
    fn gpu_names() {
        let ids = "# comment\n8086  Intel Corporation\n\t0126  2nd Generation Core Processor Family Integrated Graphics Controller\n\t\t1028 04b2  sub\n\ta782  Raptor Lake-S UHD Graphics\n8087  Intel Corporation\n\ta782  not this one\n";
        assert_eq!(pci_name(ids, 0x8086, 0xa782).as_deref(), Some("Raptor Lake-S UHD Graphics"));
        assert_eq!(pci_name(ids, 0x8086, 0x0126).as_deref(), Some("2nd Generation Core Processor Family Integrated Graphics Controller"));
        assert_eq!(pci_name(ids, 0x8086, 0x9999), None);
        assert_eq!(pci_name(ids, 0x1002, 0xa782), None);
    }

    #[test]
    fn sizes() {
        assert_eq!((gb(13_542_604_800), gb(17_179_869_184), gb(5_791_285_248)), ("12.6".into(), "16".into(), "5.4".into()));
        assert_eq!(used_of(1_288_490_189, 27_703_301_734), "1.2/26 GB");
        assert_eq!(used_of(3_865_470_566, 5_368_709_120), "3.6/5 GB");
    }

    #[test]
    fn a_sample_reads_this_machine() {
        let (tx, rx) = std::sync::mpsc::channel();
        let on = start(move |s| {
            let _ = tx.send(s);
        });
        on.store(true, Ordering::Relaxed);
        let s = rx.recv_timeout(Duration::from_secs(10)).expect("a sample");
        on.store(false, Ordering::Relaxed);
        assert!(s.cores > 0 && s.mem_total > 0 && s.mem_used <= s.mem_total, "{s:?}");
    }
}
