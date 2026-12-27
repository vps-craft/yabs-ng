use crate::hist::LatencyHistogram;
use crate::prng::ChaCha8Rng;
use serde_json::Value;
use std::alloc::{alloc_zeroed, dealloc, handle_alloc_error, Layout};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::ops::{Deref, DerefMut};
use std::os::unix::fs::{DirBuilderExt, FileExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Barrier, OnceLock};
use std::thread;
use std::time::{Duration, Instant};
use yabs_core::bench_model::{DiskAccessPattern, DiskBenchResult, DiskBlockResult, DiskEngineTier, DiskLatencyProbe};
use yabs_core::metric::{Metric, UnavailReason};
use yabs_telemetry::reader::HotReaders;
mod adaptive;
mod cache;
pub use adaptive::{probe_storage, DiskEstimate};
use yabs_pal::storage::{is_tmpfs, DiskSpace};

#[cfg(target_os = "linux")]
use crate::cmd::{command_exists, run_with_timeout};
use crate::uring;
#[cfg(target_os = "linux")]
use std::os::unix::fs::OpenOptionsExt;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::os::unix::io::AsRawFd;

const ALIGNMENT: usize = 4096;
const LATENCY_IO_ALLOWANCE: Duration = Duration::from_secs(1);

/// fio 引擎自动探测顺序：(引擎名称, 是否支持高并发异步队列深度)
pub const FIO_ENGINE_CANDIDATES: &[(&str, bool)] = &[
    ("io_uring", true),
    ("libaio", true),
    ("psync", false),
];

pub(crate) struct AlignedBuf {
    ptr: *mut u8,
    layout: Layout,
}

impl AlignedBuf {
    pub(crate) fn new(size: usize) -> Self {
        assert!(size > 0 && size.is_multiple_of(ALIGNMENT));
        let alignment = ALIGNMENT.max(yabs_pal::pages::page_size());
        let layout = Layout::from_size_align(size, alignment).expect("invalid aligned layout");
        // SAFETY: layout is nonzero and page-aligned; handle_alloc_error guards null
        let ptr = unsafe { alloc_zeroed(layout) };
        if ptr.is_null() {
            handle_alloc_error(layout);
        }
        Self { ptr, layout }
    }
}

impl Deref for AlignedBuf {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        // SAFETY: valid allocation for layout.size() bytes
        unsafe { std::slice::from_raw_parts(self.ptr, self.layout.size()) }
    }
}

impl DerefMut for AlignedBuf {
    fn deref_mut(&mut self) -> &mut [u8] {
        // SAFETY: exclusive mutable access to valid allocation
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.layout.size()) }
    }
}

impl Drop for AlignedBuf {
    fn drop(&mut self) {
        // SAFETY: ptr/layout match allocation
        unsafe { dealloc(self.ptr, self.layout) };
    }
}

pub struct DiskWorkdir(PathBuf);

impl DiskWorkdir {
    pub fn new(base: &Path) -> std::io::Result<Self> {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        loop {
            let seq = SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = base.join(format!(".yabs-ng-disk-{}-{seq}", std::process::id()));
            match fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => {
                    crate::cmd::register_dir(&path);
                    return Ok(Self(path));
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err),
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for DiskWorkdir {
    fn drop(&mut self) {
        crate::cmd::remove_dir(&self.0);
    }
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct DiskBenchConfig {
    pub workdir: PathBuf,
    pub seed: u64,
    pub file_size_mb: u64,
    pub explicit_size: bool,
    pub audit: bool,
    pub max_size_mib: Option<u64>,
    pub estimate: Option<DiskEstimate>,
    pub iodepth: usize,
    pub secs_per_block_size: u64,
    pub force_native: bool,
    pub fio_bin: Option<String>,
}

/// 三级磁盘基准调度：
/// 1) Linux 存在 fio 且未强制原生时优先调用 fio（io_uring -> libaio -> psync）；
/// 2) 否则在 Linux 5.1+ 优先使用内置 `io_uring`（吞吐工作负载最高 QD=32）；
/// 3) 在旧内核（如 Rocky 8 4.18）、禁用 io_uring 的容器或 macOS 上，无缝回退至多线程并发 O_DIRECT（QD=8）。
pub fn run_disk_benchmark(cfg: &DiskBenchConfig) -> DiskBenchResult {
    if let Some(reason) = DiskSpace::at(&cfg.workdir).unwrap_or_default().skip_reason() {
        let mut result = disk_unavailable(0, reason);
        result.unavailable_reason = Some(UnavailReason::InsufficientDiskSpace);
        return result;
    }
    let workdir = match DiskWorkdir::new(&cfg.workdir) {
        Ok(guard) => guard,
        Err(err) => {
            return disk_unavailable(
                cfg.file_size_mb,
                format!("could not create disk workspace: {err}"),
            )
        }
    };
    run_in_disk_workspace(cfg, workdir.path())
}

pub fn run_in_disk_workspace(cfg: &DiskBenchConfig, workdir: &Path) -> DiskBenchResult {
    run_disk_with_updates(cfg, workdir, |_, _| {})
}

pub fn run_disk_with_updates(
    cfg: &DiskBenchConfig, workdir: &Path, mut update: impl FnMut(DiskBenchResult, Option<u64>),
) -> DiskBenchResult {
    let space = DiskSpace::at(workdir).unwrap_or_default();
    if let Some(reason) = space.skip_reason() {
        let mut result = disk_unavailable(0, reason);
        result.unavailable_reason = Some(UnavailReason::InsufficientDiskSpace);
        return result;
    }
    let estimate = cfg.estimate.unwrap_or_else(|| probe_storage(workdir, cfg.seed));
    let space = DiskSpace::at(workdir).unwrap_or_default();
    if let Some(reason) = space.skip_reason() {
        let mut result = disk_unavailable(0, reason);
        result.unavailable_reason = Some(UnavailReason::InsufficientDiskSpace);
        return result;
    }
    let buffered = is_tmpfs(workdir);
    let limit = space.workload_mib(buffered).min(cfg.max_size_mib.unwrap_or(u64::MAX));
    let profile = adaptive::select_profile(estimate, cfg.file_size_mb, cfg.explicit_size, cfg.audit, limit);
    let mut run_cfg = cfg.clone();
    run_cfg.file_size_mb = profile.actual_mib;
    run_cfg.force_native |= buffered;
    let slow = matches!(profile.speed_class.as_str(), "slow" | "unverified");
    if slow {
        run_cfg.force_native = true;
        run_cfg.iodepth = run_cfg.iodepth.min(8);
        run_cfg.secs_per_block_size = 1;
    }
    let mut snapshot = disk_unavailable(profile.actual_mib, "Disk preparation did not complete".into());
    snapshot.adaptive_profile = Some(profile.clone());
    cache::annotate(&mut snapshot, estimate);
    update(snapshot, None);
    let mut result = run_selected_engine(
        &run_cfg, workdir, slow, buffered, EngineProbes::system(),
        &mut |mut partial, limit| {
            partial.adaptive_profile = Some(profile.clone());
            cache::annotate(&mut partial, estimate);
            update(partial, limit);
        },
    );
    result.adaptive_profile = Some(profile);
    cache::annotate(&mut result, estimate);
    result
}

#[derive(Clone, Copy)]
pub(crate) struct Window {
    pub duration: Duration,
    pub ramp: Duration,
}

fn throughput_window(duration: Duration, index: usize, left: Option<Duration>) -> Window {
    // Reserve every outstanding measured block, low-queue probes (before
    // 512K), and setup/cleanup. Never borrow the base ring drain reserve.
    let outstanding = duration * (4 - index as u32);
    let probes = if index < 2 { 5 } else { 0 };
    let floor = outstanding + Duration::from_secs(probes + 3);
    let reserve = if index < 2 {
        floor.max(duration + uring::MIN_DRAIN_GRACE + uring::fallback_reserve(duration))
    } else {
        floor
    };
    let ramp = if duration >= Duration::from_secs(2)
        && left.is_none_or(|time| time >= reserve + Duration::from_secs(1)) {
        Duration::from_secs(1)
    } else {
        Duration::ZERO
    };
    Window { duration, ramp }
}

pub(crate) fn write_decay(first: f64, second: f64) -> Option<f64> {
    (first > 0.0 && second >= 0.0).then(|| round2(100.0 * (1.0 - second / first).max(0.0)))
}

pub(crate) fn half_decay(window: Window, first: u64, total: u64) -> Option<f64> {
    if window.duration < Duration::from_secs(2) || total < 100 {
        return None;
    }
    write_decay(first as f64, (total - first) as f64)
}

#[derive(Default)]
struct WriteStats {
    decay: Option<f64>,
    flush_ms: Option<f64>,
}

impl WriteStats {
    fn observe(&mut self, decay: Option<f64>, flush_ms: f64) {
        self.decay = self.decay.into_iter().chain(decay).reduce(f64::max);
        self.flush_ms = Some(self.flush_ms.unwrap_or_default().max(flush_ms));
    }

    fn apply(&self, report: &mut DiskBenchResult) {
        report.write_burst_decay_pct = self.decay;
        report.large_write_fdatasync_ms = self.flush_ms;
    }
}

const LARGE_SYNC_LIMIT_MS: u64 = 2_000;

// A worker supervisor bounds blocking I/O. Do not initiate another barrier
// after cancellation or when there is no time left to report the sample.
fn sync_ms(file: &File) -> std::io::Result<f64> {
    if crate::cmd::is_aborted() || crate::cmd::worker_time_remaining()
        .is_some_and(|left| left < Duration::from_millis(20)) {
        return Err(std::io::ErrorKind::Interrupted.into());
    }
    let start = Instant::now();
    file.sync_data()?;
    Ok(round2(start.elapsed().as_secs_f64() * 1000.0))
}

type UringRun = fn(&File, u64, (&str, usize), u64, &[u8], usize, Window) -> uring::UringOutcome;

struct EngineProbes {
    #[cfg(target_os = "linux")]
    fio_on_path: fn() -> bool,
    native_uring: Option<fn() -> Result<(), uring::UringFailure>>,
    run_uring: Option<UringRun>,
}

impl EngineProbes {
    fn system() -> Self {
        Self {
            #[cfg(target_os = "linux")]
            fio_on_path: || command_exists("fio"),
            #[cfg(target_os = "linux")]
            native_uring: Some(uring::probe),
            #[cfg(not(target_os = "linux"))]
            native_uring: None,
            #[cfg(target_os = "linux")]
            run_uring: Some(uring::run_uring_mixed_random_rw),
            #[cfg(not(target_os = "linux"))]
            run_uring: None,
        }
    }
}

fn run_selected_engine(
    cfg: &DiskBenchConfig, workdir: &Path, slow: bool, buffered: bool,
    probes: EngineProbes,
    update: &mut impl FnMut(DiskBenchResult, Option<u64>),
) -> DiskBenchResult {
    #[cfg(target_os = "linux")]
    if !cfg.force_native {
        let fio_cmd = cfg
            .fio_bin
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| (probes.fio_on_path)().then_some("fio"));
        if let Some(cmd) = fio_cmd {
            let path = workdir.join("fio.bin");
            if let Some(fio_res) = run_fio_benchmark(cfg, cmd, &path, update) {
                return fio_res;
            }
            let _ = fs::remove_file(path);
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = &cfg.fio_bin;

    run_native_disk_benchmark(cfg, &workdir.join("native.bin"), slow, buffered, probes, update)
}

#[cfg(target_os = "linux")]
fn select_fio_ioengine(fio_cmd: &str, path_str: &str) -> Option<(&'static str, bool)> {
    let file_arg = format!("--filename={path_str}");
    for &(engine, async_qd) in FIO_ENGINE_CANDIDATES {
        let eng_arg = format!("--ioengine={engine}");
        let probe_args = [
            "--name=yabs_probe",
            &eng_arg,
            "--rw=randread",
            "--bs=4k",
            "--iodepth=4",
            "--size=1M",
            "--io_size=64k",
            "--direct=1",
            &file_arg,
            "--output-format=json+",
        ];
        if let Ok(out) = run_with_timeout(fio_cmd, &probe_args, Duration::from_secs(5)) {
            if out.success && parse_fio_json("4K", &out.stdout).is_some() {
                return Some((engine, async_qd));
            }
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn run_fio_benchmark(
    cfg: &DiskBenchConfig,
    fio_cmd: &str,
    test_path: &Path,
    update: &mut impl FnMut(DiskBenchResult, Option<u64>),
) -> Option<DiskBenchResult> {
    let file_size_mb = cfg.file_size_mb.max(4);
    let runtime_s = cfg.secs_per_block_size.max(1);
    let path_str = test_path.to_str()?;
    let (ioengine, async_qd) = select_fio_ioengine(fio_cmd, path_str)?;
    fs::remove_file(test_path).ok()?;
    let mut pool = AlignedBuf::new(4 * 1024 * 1024);
    ChaCha8Rng::new(cfg.seed, 0xD15C_0001).fill_bytes(&mut pool);
    let file_bytes = file_size_mb.checked_mul(1024 * 1024)?;
    let (file, direct) = create_incompressible_file(test_path, file_bytes, &pool, false).ok()?;
    if !direct {
        return None;
    }
    drop(pool);
    let tier = if async_qd {
        DiskEngineTier::FioAsync
    } else {
        DiskEngineTier::FioPsync
    };
    let size_arg = format!("--size={file_size_mb}M");
    let rt_arg = format!("--runtime={runtime_s}");
    let file_arg = format!("--filename={path_str}");
    let seed_arg = format!("--randseed={}", cfg.seed & 0xffff_ffff);
    let eng_arg = format!("--ioengine={ioengine}");

    let depth = |label| {
        let total = throughput_qd(cfg.iodepth, label);
        if async_qd { total } else { total.min(8) }
    };
    let effective_iodepth = depth("4K");
    let mut report = DiskBenchResult {
        fdatasync_ms: None,
        probe_sync_write_mbps: None,
        large_write_fdatasync_ms: None,
        write_burst_decay_pct: None,
        host_cache_suspected: None,
        host_cache_signals: None,
        adaptive_profile: None,
        unavailable_reason: None,
        engine: "fio (YABS-compat, incompressible)".into(),
        engine_fallback_reason: None,
        queue_depth: format!("{ioengine}, 4K QD={effective_iodepth}"),
        effective_iodepth,
        engine_tier: tier,
        test_file_size_mb: file_size_mb,
        direct_io_requested: true,
        direct_io_effective: true,
        idle_io_psi_pct: None,
        psi_io_some_pct: Metric::default(),
        skipped_reason: None,
        blocks: Vec::new(),
        latency_4k: Vec::new(),
    };

    let mut psi_reader = HotReaders::open(None, &[]);
    let psi_start = psi_reader.sample_psi_io_some_us();
    let wall_start = Instant::now();

    let mut stats = WriteStats::default();
    let duration = Duration::from_secs(runtime_s);
    for (index, label) in ["4K", "64K", "512K", "1M"].into_iter().enumerate() {
        if crate::cmd::is_aborted() {
            break;
        }
        if index == 2 && has_base_throughput(&report.blocks) {
            report.latency_4k = measure_low_queue_latency(&file, file_bytes, cfg.seed, |probes, limit| {
                let mut partial = report.clone();
                partial.latency_4k = probes.to_vec();
                update(partial, limit);
            });
        }
        let left = crate::cmd::worker_time_remaining();
        if crate::cmd::is_aborted() || left.is_some_and(|t| t < duration) {
            break;
        }
        let window = throughput_window(duration, index, left);
        let qd = depth(label);
        let depth_arg = format!("--iodepth={}", if async_qd { qd } else { 1 });
        let jobs_arg = format!("--numjobs={}", if async_qd { 1 } else { qd });
        let bs_arg = format!("--bs={}", label.to_ascii_lowercase());
        let ramp_arg = format!("--ramp_time={}", window.ramp.as_secs());
        let log_arg = format!("--write_bw_log={path_str}-{label}");
        let log_path = format!("{path_str}-{label}_bw.log");
        let mut args = vec![
            "--name=yabs_randrw", &eng_arg, "--rw=randrw", "--rwmixread=50",
            &bs_arg, &depth_arg, &jobs_arg, &size_arg, &rt_arg, "--time_based",
            "--direct=1", "--group_reporting", "--allow_file_create=0",
            "--norandommap", "--scramble_buffers=1", &seed_arg, &file_arg,
            "--output-format=json+",
        ];
        if !window.ramp.is_zero() {
            args.push(&ramp_arg);
        }
        let log = async_qd && index >= 2 && runtime_s >= 2;
        if log {
            args.extend([log_arg.as_str(), "--log_avg_msec=100", "--per_job_logs=0"]);
        }
        let timeout = duration + window.ramp + Duration::from_secs(15);
        let block = run_with_timeout(fio_cmd, &args, left.map_or(timeout, |t| t.min(timeout)))
            .ok()
            .filter(|out| out.success)
            .and_then(|out| parse_fio_json(label, &out.stdout));
        let Some(mut block) = block else {
            if crate::cmd::is_aborted() && !report.blocks.is_empty() {
                break;
            }
            return None;
        };
        block.effective_iodepth = Some(qd);
        block.engine_tier = Some(tier);
        block.access_pattern = Some(DiskAccessPattern::Random);
        report.blocks.push(block);
        // Preserve the completed observation if the supervised flush stalls.
        update(report.clone(), (index >= 2).then_some(LARGE_SYNC_LIMIT_MS));
        let Ok(flush) = sync_ms(&file) else { break };
        if index >= 2 {
            let decay = log.then(|| fs::read_to_string(log_path).ok()).flatten()
                .and_then(|text| fio_decay(&text, duration));
            stats.observe(decay, flush);
            stats.apply(&mut report);
            update(report.clone(), None);
        }
    }

    report.psi_io_some_pct = compute_psi_io_pct(
        psi_start,
        psi_reader.sample_psi_io_some_us(),
        wall_start.elapsed(),
    );
    Some(report)
}

pub fn parse_fio_json(label: &str, raw_json: &str) -> Option<DiskBlockResult> {
    let start = raw_json.find('{')?;
    let val: Value = serde_json::from_str(&raw_json[start..]).ok()?;
    let job = val.get("jobs")?.as_array()?.first()?;
    if job["error"].as_i64().is_some_and(|code| code != 0) {
        return None;
    }
    let read = job.get("read")?;
    let write = job.get("write")?;

    let read_bw_bytes = read
        .get("bw_bytes")
        .and_then(|v| v.as_f64())
        .or_else(|| read.get("bw").and_then(|v| v.as_f64()).map(|k| k * 1024.0))?;
    let write_bw_bytes = write
        .get("bw_bytes")
        .and_then(|v| v.as_f64())
        .or_else(|| write.get("bw").and_then(|v| v.as_f64()).map(|k| k * 1024.0))?;

    let read_iops = read.get("iops").and_then(|v| v.as_f64()).unwrap_or(0.0);
    let write_iops = write.get("iops").and_then(|v| v.as_f64()).unwrap_or(0.0);

    // json+ exposes the operation counts needed for exact pooled ranks.
    // Directional percentiles alone cannot reconstruct either combined rank.
    let mut hist = LatencyHistogram::clat();
    for (direction, bw) in [(read, read_bw_bytes), (write, write_bw_bytes)] {
        let clat = &direction["clat_ns"];
        let before = hist.count();
        if let Some(bins) = clat["bins"].as_object() {
            for (ns, count) in bins {
                let count = count.as_u64()?;
                hist.count().checked_add(count)?;
                hist.record_ns(ns.parse().ok()?, count);
            }
        }
        let samples = hist.count() - before;
        if clat["N"].as_u64().is_some_and(|n| n != samples)
            || (samples == 0 && bw > 0.0)
        {
            return None;
        }
    }
    if hist.count() == 0 {
        return None;
    }

    Some(DiskBlockResult {
        block_size: label.to_string(),
        read_bw_mbps: round2(read_bw_bytes / 1_000_000.0),
        write_bw_mbps: round2(write_bw_bytes / 1_000_000.0),
        read_iops: round1(read_iops),
        write_iops: round1(write_iops),
        latency_p50_ms: hist.percentile_ms(0.50),
        latency_p99_ms: hist.percentile_ms(0.99),
        effective_iodepth: None,
        engine_tier: None,
        access_pattern: None,
    })
}

#[cfg(any(target_os = "linux", test))]
fn fio_decay(log: &str, duration: Duration) -> Option<f64> {
    // fio timestamps each average at the end of its interval. Scheduler
    // jitter can stretch a sample across the midpoint or delay the last bin.
    let half = duration.as_millis() as u64 / 2;
    let mut sums = [0.0; 2];
    let mut covered = [0_u64; 2];
    let mut previous = 0;
    for line in log.lines() {
        let mut fields = line.split(',').map(str::trim);
        let end = fields.next()?.parse::<u64>().ok()?;
        let rate = fields.next()?.parse::<f64>().ok()?;
        if fields.next()? != "1" {
            continue;
        }
        if !rate.is_finite() || rate < 0.0 || end > half * 2 + 50 || end <= previous {
            return None;
        }
        // Leave gaps in sparse logs unobserved rather than assuming zero I/O.
        let start = previous.max(end.saturating_sub(250));
        for side in 0..2 {
            let lo = start.max(side * half);
            let hi = end.min((side + 1) * half);
            let span = hi.saturating_sub(lo);
            sums[side as usize] += rate * span as f64;
            covered[side as usize] += span;
        }
        previous = end;
    }
    if half < 1000 || covered.iter().any(|n| *n < half * 3 / 4) {
        return None;
    }
    write_decay(sums[0] / covered[0] as f64, sums[1] / covered[1] as f64)
}

/// Convert the delta of the kernel's cumulative I/O PSI counter to a wall-time percentage.
pub fn compute_psi_io_pct(start: Metric<u64>, end: Metric<u64>, duration: Duration) -> Metric<f64> {
    end.and_then(|end| {
        start.and_then(|start| {
            end.checked_sub(start)
                .map(|delta| {
                    Metric::Measured(round1(
                        delta as f64 / duration.as_micros().max(1) as f64 * 100.0,
                    ))
                })
                .unwrap_or(Metric::Unavailable(UnavailReason::CounterReset))
        })
    })
}

pub fn disk_unavailable(file_size_mb: u64, reason: String) -> DiskBenchResult {
    DiskBenchResult {
        fdatasync_ms: None,
        probe_sync_write_mbps: None,
        large_write_fdatasync_ms: None,
        write_burst_decay_pct: None,
        host_cache_suspected: None,
        host_cache_signals: None,
        adaptive_profile: None,
        unavailable_reason: None,
        engine: "unavailable".into(),
        engine_fallback_reason: None,
        queue_depth: "N/A".into(),
        effective_iodepth: 0,
        engine_tier: DiskEngineTier::Unknown,
        test_file_size_mb: file_size_mb,
        direct_io_requested: true,
        direct_io_effective: false,
        idle_io_psi_pct: None,
        psi_io_some_pct: Metric::Unavailable(UnavailReason::NotApplicable),
        skipped_reason: Some(reason),
        blocks: Vec::new(),
        latency_4k: Vec::new(),
    }
}

fn run_native_disk_benchmark(
    cfg: &DiskBenchConfig, test_path: &Path, slow: bool, buffered: bool,
    probes: EngineProbes,
    update: &mut impl FnMut(DiskBenchResult, Option<u64>),
) -> DiskBenchResult {
    let file_size_mb = cfg.file_size_mb.max(4);
    let Some(file_bytes) = file_size_mb.checked_mul(1024 * 1024) else {
        return disk_unavailable(file_size_mb, "disk test size is out of range".into());
    };
    let mut pool = AlignedBuf::new(4 * 1024 * 1024);
    let mut rng = ChaCha8Rng::new(cfg.seed, 0xD15C_0001);
    rng.fill_bytes(&mut pool);

    let (mut file, mut direct_effective) = match create_incompressible_file(test_path, file_bytes, &pool, buffered) {
        Ok(pair) => pair,
        Err(err) => {
            return disk_unavailable(
                file_size_mb,
                format!("failed to prepare disk test file: {err}"),
            )
        }
    };

    let mut psi_reader = HotReaders::open(None, &[]);
    let psi_start = psi_reader.sample_psi_io_some_us();
    let wall_start = Instant::now();

    let specs: &[(&str, usize)] = &[
        ("4K", 4096),
        ("64K", 65_536),
        ("512K", 524_288),
        ("1M", 1_048_576),
    ];
    let dur = Duration::from_secs(cfg.secs_per_block_size.max(1));

    // 优先尝试 Linux 原生 io_uring 高队列引擎；不可用时无缝回退至多线程并发 pread/pwrite
    let uring_probe = probes.native_uring.filter(|_| direct_effective).map(|probe| probe());
    let mut run_uring = probes.run_uring.filter(|_| matches!(uring_probe, Some(Ok(()))));
    let mut engine_fallback_reason = uring_probe.and_then(Result::err).map(|reason| reason.to_string());
    let workspace = test_path.parent().unwrap_or(&cfg.workdir);
    let space_for_replacement = || {
        DiskSpace::at(workspace).is_ok_and(|space| {
            space.available_bytes.saturating_sub(space.reserve()) >= file_bytes
        })
    };
    if run_uring.is_some() && !space_for_replacement() {
        run_uring = None;
        engine_fallback_reason = Some("insufficient disk headroom for an io_uring fallback file".into());
    }

    let mut blocks = Vec::new();
    let mut latency_4k = Vec::new();
    let mut stats = WriteStats::default();

    for (index, &(label, bs)) in specs.iter().enumerate() {
        if crate::cmd::is_aborted() {
            break;
        }
        // Publish both base throughput blocks before any QD1 warmup or flush.
        if direct_effective && label == "512K" && has_base_throughput(&blocks) {
            latency_4k = measure_low_queue_latency(&file, file_bytes, cfg.seed, |probes, limit| {
                update(native_report(file_size_mb, direct_effective, blocks.clone(), probes.to_vec(),
                    engine_fallback_reason.clone(), Metric::default(), &stats), limit);
            });
            if crate::cmd::is_aborted() {
                break;
            }
        }
        let qd = throughput_qd(cfg.iodepth, label);
        if (bs as u64) > file_bytes {
            continue;
        }
        let base = matches!(label, "4K" | "64K");
        if base && run_uring.is_some() && crate::cmd::worker_time_remaining().is_some_and(|left| {
            left < dur + uring::MIN_DRAIN_GRACE + uring::fallback_reserve(dur)
        }) {
            run_uring = None;
            engine_fallback_reason = Some("disk stage had insufficient time for io_uring drain and synchronous fallback".into());
        }
        // Optional native ring workloads still need their full drain allowance.
        // The supervisor also enforces the unchanged outer stage deadline.
        if slow && !base {
            let limit = if run_uring.is_some() {
                (dur + uring::MAX_DRAIN_GRACE + Duration::from_secs(2)).as_millis() as u64
            } else {
                2500
            };
            update(native_report(file_size_mb, direct_effective, blocks.clone(), latency_4k.clone(),
                engine_fallback_reason.clone(), Metric::default(), &stats), Some(limit));
        }
        let remaining = crate::cmd::worker_time_remaining();
        if remaining.is_some_and(|time| time < dur) {
            break;
        }
        let window = throughput_window(dur, index, remaining);
        let mut completed = None;
        if let Some(run) = run_uring {
            match run(
                &file, file_bytes, (label, bs), cfg.seed, &pool, qd, window,
            ) {
                uring::UringOutcome::Completed(res, decay) => completed = Some((res, decay)),
                uring::UringOutcome::Failed(reason) => {
                    run_uring = None;
                    engine_fallback_reason = Some(reason.to_string());
                }
                uring::UringOutcome::TeardownPending => {
                    run_uring = None;
                    let reason = "io_uring did not finish draining requests";
                    engine_fallback_reason = Some(reason.into());
                    if crate::cmd::is_aborted() {
                        break;
                    }
                    // Ring close can complete cancellation asynchronously. Do
                    // not time synchronous I/O against the abandoned inode.
                    let _ = fs::remove_file(test_path);
                    drop(file);
                    let replacement = test_path.with_extension("sync.bin");
                    if !space_for_replacement() {
                        engine_fallback_reason = Some(format!("{reason}; insufficient space for a fresh fallback file"));
                        break;
                    }
                    match create_incompressible_file(&replacement, file_bytes, &pool, buffered) {
                        Ok((new_file, direct)) => {
                            file = new_file;
                            direct_effective = direct;
                        }
                        Err(error) => {
                            engine_fallback_reason = Some(format!("{reason}; fallback file preparation failed: {error}"));
                            break;
                        }
                    }
                }
            }
        }

        let Some((res, decay)) = completed.or_else(|| {
            let left = crate::cmd::worker_time_remaining();
            if crate::cmd::is_aborted() || left.is_some_and(|time| time < dur) {
                return None;
            }
            run_mt_mixed_random_rw(
                &file, file_bytes, (label, bs), cfg.seed, &pool, qd.clamp(1, 8),
                throughput_window(dur, index, left),
            ).map(|(block, _, decay)| (block, decay))
        }) else { continue };
        blocks.push(res);
        // Publish before the barrier, even on slow disks where it may stall.
        update(native_report(file_size_mb, direct_effective, blocks.clone(), latency_4k.clone(),
            engine_fallback_reason.clone(), Metric::default(), &stats), (!base).then_some(LARGE_SYNC_LIMIT_MS));
        let Ok(flush) = sync_ms(&file) else { break };
        if !base {
            if direct_effective {
                stats.observe(decay, flush);
            }
            update(native_report(file_size_mb, direct_effective, blocks.clone(), latency_4k.clone(),
                engine_fallback_reason.clone(), Metric::default(), &stats), None);
        }
    }

    let psi_io_pct = compute_psi_io_pct(
        psi_start,
        psi_reader.sample_psi_io_some_us(),
        wall_start.elapsed(),
    );
    native_report(file_size_mb, direct_effective, blocks, latency_4k, engine_fallback_reason, psi_io_pct, &stats)
}

fn native_report(file_size_mb: u64, direct_effective: bool, blocks: Vec<DiskBlockResult>,
    latency_4k: Vec<DiskLatencyProbe>, engine_fallback_reason: Option<String>, psi_io_pct: Metric<f64>, stats: &WriteStats,
) -> DiskBenchResult {
    let four_k = blocks.iter().find(|block| block.block_size == "4K");
    let effective_iodepth = four_k
        .and_then(|block| block.effective_iodepth)
        .unwrap_or(0);
    let engine_tier = four_k
        .or_else(|| blocks.first())
        .and_then(|block| block.engine_tier)
        .unwrap_or_default();
    let skipped_reason = blocks
        .is_empty()
        .then(|| "no disk throughput workloads completed".into());

    let mut report = DiskBenchResult {
        fdatasync_ms: None,
        probe_sync_write_mbps: None,
        large_write_fdatasync_ms: None,
        write_burst_decay_pct: None,
        host_cache_suspected: None,
        host_cache_signals: None,
        adaptive_profile: None,
        unavailable_reason: None,
        engine: if direct_effective {
            "native-direct-mt (incompressible-chacha8)".into()
        } else {
            "native-buffered-mt (incompressible-chacha8)".into()
        },
        engine_fallback_reason,
        queue_depth: format!("4K QD={effective_iodepth}, depth varies by workload"),
        effective_iodepth,
        engine_tier,
        test_file_size_mb: file_size_mb,
        direct_io_requested: true,
        direct_io_effective: direct_effective,
        idle_io_psi_pct: None,
        psi_io_some_pct: psi_io_pct,
        skipped_reason,
        blocks,
        latency_4k,
    };
    stats.apply(&mut report);
    report.engine = report.result_engine().into();
    report
}

fn throughput_qd(planned: usize, label: &str) -> usize {
    let maximum = if label == "1M" { 4 } else { 32 };
    planned.clamp(1, maximum)
}

fn has_base_throughput(blocks: &[DiskBlockResult]) -> bool {
    ["4K", "64K"].into_iter().all(|label| blocks.iter().any(|block| block.block_size == label))
}

fn measure_low_queue_latency(
    file: &File,
    bytes: u64,
    seed: u64,
    checkpoint: impl FnMut(&[DiskLatencyProbe], Option<u64>),
) -> Vec<DiskLatencyProbe> {
    let mut rng = ChaCha8Rng::new(seed, 0xD15C_4000);
    let mut pool = vec![0; 16 * 1024];
    rng.fill_bytes(&mut pool);
    collect_low_queue_probes(
        crate::cmd::worker_time_remaining,
        |iodepth| warm_low_queue(file, bytes, seed ^ iodepth as u64).is_ok(),
        |iodepth, duration| {
            run_mt_mixed_random_rw(file, bytes, ("4K", ALIGNMENT), seed, &pool, iodepth,
                Window { duration, ramp: Duration::ZERO })
                .and_then(|(block, count, _)| sync_ms(file).ok().map(|_| (block, count)))
        },
        checkpoint,
    )
}

fn warm_low_queue(file: &File, bytes: u64, seed: u64) -> std::io::Result<()> {
    let block_size = ALIGNMENT as u64;
    let blocks = bytes / block_size;
    if blocks == 0 {
        return Err(std::io::ErrorKind::UnexpectedEof.into());
    }
    let mut rng = ChaCha8Rng::new(seed, 0xD15C_4100);
    let mut buffer = AlignedBuf::new(ALIGNMENT);
    // Exercise both direct I/O paths without counting startup latency.
    // Rewriting the same bytes preserves the incompressible working set.
    for _ in 0..2 {
        if crate::cmd::is_aborted() {
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        let offset = (rng.next_u64() % blocks) * block_size;
        read_exact_at(file, &mut buffer, offset)?;
        write_all_at(file, &buffer, offset)?;
    }
    // Drain our warmup writes (and any earlier fio writes) before sample timing.
    file.sync_data()
}

fn collect_low_queue_probes(
    mut remaining: impl FnMut() -> Option<Duration>,
    mut prepare: impl FnMut(usize) -> bool,
    mut measure: impl FnMut(usize, Duration) -> Option<(DiskBlockResult, u64)>,
    mut checkpoint: impl FnMut(&[DiskLatencyProbe], Option<u64>),
) -> Vec<DiskLatencyProbe> {
    let mut probes = Vec::new();
    let mut guarded = false;
    for (iodepth, seconds) in [(1, 2), (4, 1)] {
        let duration = Duration::from_secs(seconds);
        let allowance = duration + LATENCY_IO_ALLOWANCE;
        if crate::cmd::is_aborted() || remaining().is_some_and(|left| left < allowance) {
            break;
        }
        guarded = true;
        checkpoint(&probes, Some(allowance.as_millis() as u64));
        let deadline = Instant::now() + allowance;
        if !prepare(iodepth)
            || crate::cmd::is_aborted()
            || deadline.saturating_duration_since(Instant::now()) < duration
            || remaining().is_some_and(|left| left < duration)
        {
            break;
        }
        let Some((result, operations)) = measure(iodepth, duration) else {
            break;
        };
        if crate::cmd::is_aborted() || Instant::now() >= deadline {
            break;
        }
        // Below 100 operations the nearest-rank P99 collapses to a maximum.
        if operations >= 100 {
            probes.push(DiskLatencyProbe {
                iodepth,
                p50_ms: result.latency_p50_ms,
                p99_ms: result.latency_p99_ms,
                operations,
            });
            checkpoint(&probes, None);
            guarded = false;
        }
    }
    if guarded {
        checkpoint(&probes, None);
    }
    probes
}

fn create_disk_file(path: &Path, buffered: bool) -> std::io::Result<(File, bool)> {
    let file = OpenOptions::new().read(true).write(true).create_new(true).open(path)?;
    if buffered {
        return Ok((file, false));
    }
    drop(file);
    open_direct_rw(path)
}

fn create_incompressible_file(
    path: &Path,
    total_bytes: u64,
    pool: &AlignedBuf,
    buffered: bool,
) -> std::io::Result<(File, bool)> {
    let access = create_disk_file(path, buffered)?;
    let (file, direct, ()) = retry_buffered_io(path, access, |file, direct| {
        fill_disk_file(file, total_bytes, pool, direct)
    })?;
    if !direct {
        return Ok((file, false));
    }
    // Check the read side before selecting io_uring or recording direct I/O.
    let mut sample = AlignedBuf::new(ALIGNMENT);
    let (file, direct, ()) = retry_buffered_io(path, (file, direct), |file, _| {
        read_exact_at(file, &mut sample, 0)
    })?;
    Ok((file, direct))
}

fn retry_buffered_io<T>(
    path: &Path,
    (mut file, direct): (File, bool),
    mut operation: impl FnMut(&mut File, bool) -> std::io::Result<T>,
) -> std::io::Result<(File, bool, T)> {
    match operation(&mut file, direct) {
        Err(error) if direct && error.raw_os_error().is_some_and(|code|
            code == libc::EINVAL || code == libc::EOPNOTSUPP || code == libc::ENOTSUP
        ) => {
            drop(file);
            let mut buffered = OpenOptions::new().read(true).write(true).open(path)?;
            let result = operation(&mut buffered, false)?;
            Ok((buffered, false, result))
        }
        result => result.map(|value| (file, direct, value)),
    }
}

fn fill_disk_file(
    file: &mut File,
    total_bytes: u64,
    pool: &AlignedBuf,
    direct: bool,
) -> std::io::Result<()> {
    let mut written = 0u64;
    let mut shift = 0;
    while written < total_bytes {
        if crate::cmd::is_aborted() {
            return Err(std::io::Error::from(std::io::ErrorKind::Interrupted));
        }
        let to_write = (total_bytes - written).min(pool.len() as u64) as usize;
        let first = (pool.len() - shift).min(to_write);
        file.write_all(&pool[shift..shift + first])?;
        if first < to_write {
            file.write_all(&pool[..to_write - first])?;
        }
        if !direct {
            // Keep dirty page-cache growth bounded on filesystems without direct I/O.
            file.sync_data()?;
            #[cfg(target_os = "linux")]
            if let Ok(offset) = libc::off_t::try_from(written) {
                // SAFETY: live descriptor and the range just flushed by this process.
                unsafe {
                    libc::posix_fadvise(
                        file.as_raw_fd(),
                        offset,
                        to_write as libc::off_t,
                        libc::POSIX_FADV_DONTNEED,
                    );
                }
            }
        }
        written += to_write as u64;
        shift = (shift + ALIGNMENT) % pool.len();
    }
    if direct {
        file.sync_data()?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn open_direct_rw(path: &Path) -> std::io::Result<(File, bool)> {
    let direct_attempt = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_DIRECT)
        .open(path);
    match direct_attempt {
        Ok(f) => Ok((f, true)),
        Err(_) => {
            let f = OpenOptions::new().read(true).write(true).open(path)?;
            Ok((f, false))
        }
    }
}

#[cfg(target_os = "macos")]
fn open_direct_rw(path: &Path) -> std::io::Result<(File, bool)> {
    let f = OpenOptions::new().read(true).write(true).open(path)?;
    // SAFETY: valid open fd; F_NOCACHE bypasses macOS buffer cache
    let rc = unsafe { libc::fcntl(f.as_raw_fd(), libc::F_NOCACHE, 1) };
    Ok((f, rc == 0))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn open_direct_rw(path: &Path) -> std::io::Result<(File, bool)> {
    let f = OpenOptions::new().read(true).write(true).open(path)?;
    Ok((f, false))
}

/// 跨平台多线程并发 pread/pwrite 引擎（在禁用 io_uring 的容器、旧内核或 macOS 上提供并发高吞吐）
fn run_mt_mixed_random_rw(
    file: &File,
    file_bytes: u64,
    workload: (&str, usize),
    seed: u64,
    pool: &[u8],
    threads: usize,
    window: Window,
) -> Option<(DiskBlockResult, u64, Option<f64>)> {
    let (label, bs) = workload;
    let num_blocks = file_bytes / bs as u64;
    if num_blocks == 0 {
        return None;
    }

    let n_threads = threads.clamp(1, 8);
    let barrier = Arc::new(Barrier::new(n_threads));
    let epoch = OnceLock::new();

    let per_thread: Vec<_> = thread::scope(|s| {
        let mut handles = Vec::with_capacity(n_threads);
        for tid in 0..n_threads {
            let bar = Arc::clone(&barrier);
            let epoch = &epoch;
            handles.push(s.spawn(move || {
                let mut io_buf = AlignedBuf::new(bs);
                let shift = (tid * 4096) % pool.len();
                let first = (pool.len() - shift).min(bs);
                io_buf[..first].copy_from_slice(&pool[shift..shift + first]);
                if first < bs {
                    io_buf[first..bs].copy_from_slice(&pool[..bs - first]);
                }

                let mut rng = ChaCha8Rng::new(seed, 0xD15C_2000 ^ (bs as u64) ^ ((tid as u64) << 24));
                let mut hist = LatencyHistogram::clat();
                let mut early_writes = 0;
                let mut reads = 0u64;
                let mut writes = 0u64;

                bar.wait();
                let start = *epoch.get_or_init(Instant::now) + window.ramp;
                let midpoint = start + window.duration / 2;
                let deadline = start + window.duration;

                while Instant::now() < deadline && !crate::cmd::is_aborted() {
                    let r = rng.next_u64();
                    let blk_idx = (r >> 1) % num_blocks;
                    let offset = blk_idx * bs as u64;
                    let is_read = (r & 1) == 0;

                    if !is_read {
                        scramble_pages(&mut io_buf, r);
                    }
                    let op_t0 = Instant::now();
                    let ok = if is_read {
                        read_exact_at(file, &mut io_buf, offset).is_ok()
                    } else {
                        write_all_at(file, &io_buf, offset).is_ok()
                    };
                    if !ok {
                        return None;
                    }
                    if op_t0 < start {
                        continue;
                    }
                    let completed = Instant::now();
                    hist.record_ns((completed - op_t0).as_nanos() as u64, 1);
                    if is_read {
                        reads += 1;
                    } else {
                        writes += 1;
                        early_writes += u64::from(completed < midpoint);
                    }
                }
                Some((reads, writes, early_writes, hist, start.elapsed()))
            }));
        }
        handles
            .into_iter()
            .map(|h| h.join().ok().flatten())
            .collect()
    });

    let mut early = 0;
    let mut elapsed = Duration::ZERO;
    let mut total_reads = 0u64;
    let mut total_writes = 0u64;
    let mut merged_hist = LatencyHistogram::clat();
    for worker in per_thread {
        let (r, w, first, h, duration) = worker?;
        early += first;
        elapsed = elapsed.max(duration);
        total_reads += r;
        total_writes += w;
        merged_hist.merge(&h);
    }

    if total_reads + total_writes == 0 || crate::cmd::is_aborted() {
        return None;
    }

    let elapsed_s = elapsed.as_secs_f64().max(0.001);
    let mb_per_op = bs as f64 / 1_000_000.0;

    Some((
        DiskBlockResult {
            block_size: label.to_string(),
            read_bw_mbps: round2(total_reads as f64 * mb_per_op / elapsed_s),
            write_bw_mbps: round2(total_writes as f64 * mb_per_op / elapsed_s),
            read_iops: round1(total_reads as f64 / elapsed_s),
            write_iops: round1(total_writes as f64 / elapsed_s),
            latency_p50_ms: merged_hist.percentile_ms(0.50),
            latency_p99_ms: merged_hist.percentile_ms(0.99),
            effective_iodepth: Some(n_threads),
            engine_tier: Some(DiskEngineTier::NativeMt),
            access_pattern: Some(DiskAccessPattern::Random),
        },
        total_reads + total_writes,
        half_decay(window, early, total_writes),
    ))
}

// Change every page before a write, including buffers recycled from reads.
// This keeps the hot path comparable to fio scramble_buffers.
pub(crate) fn scramble_pages(buffer: &mut [u8], nonce: u64) {
    for (i, page) in buffer.as_chunks_mut::<ALIGNMENT>().0.iter_mut().enumerate() {
        page[..8].copy_from_slice(&nonce.wrapping_add(i as u64).to_ne_bytes());
    }
}

fn read_exact_at(file: &File, mut buf: &mut [u8], mut offset: u64) -> std::io::Result<()> {
    while !buf.is_empty() {
        let n = file.read_at(buf, offset)?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "short read_at",
            ));
        }
        buf = &mut buf[n..];
        offset += n as u64;
    }
    Ok(())
}

fn write_all_at(file: &File, mut buf: &[u8], mut offset: u64) -> std::io::Result<()> {
    while !buf.is_empty() {
        let n = file.write_at(buf, offset)?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "short write_at",
            ));
        }
        buf = &buf[n..];
        offset += n as u64;
    }
    Ok(())
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn low_queue_warmup_and_flush_precede_each_measured_window() {
        use std::cell::RefCell;

        let events = RefCell::new(Vec::new());
        let probes = collect_low_queue_probes(
            || None,
            |qd| { events.borrow_mut().push(("warm/flush", qd, 0)); true },
            |qd, duration| {
                events.borrow_mut().push(("sample", qd, duration.as_secs()));
                let mut hist = LatencyHistogram::new();
                // A single cold operation belongs to the setup phase. The
                // measured tail still includes all repeated slow operations.
                for _ in 0..116 { hist.record(1000); }
                if qd == 1 {
                    for _ in 0..4 { hist.record(25_000); }
                }
                let result = DiskBlockResult {
                    block_size: "4K".into(), read_bw_mbps: 0.0, write_bw_mbps: 0.0,
                    read_iops: 0.0, write_iops: 0.0, latency_p50_ms: hist.percentile_ms(0.5),
                    latency_p99_ms: hist.percentile_ms(0.99), effective_iodepth: Some(qd),
                    engine_tier: Some(DiskEngineTier::NativeMt), access_pattern: Some(DiskAccessPattern::Random),
                };
                Some((result, hist.count()))
            },
            |_, _| {},
        );
        assert_eq!(events.into_inner(), [("warm/flush", 1, 0), ("sample", 1, 2),
            ("warm/flush", 4, 0), ("sample", 4, 1)]);
        assert!(probes[0].p99_ms > 20.0);
        assert_eq!(probes[1].p99_ms, 1.0);
        assert!(probes.iter().all(|probe| probe.operations >= 100));

        let invalid = collect_low_queue_probes(|| None, |_| false, |_, _| panic!("sync failed"), |_, _| {});
        assert!(invalid.is_empty());
    }

    #[test]
    fn low_queue_budget_and_failures_leave_the_throughput_checkpoint_intact() {
        use std::cell::Cell;
        let report = native_report(
            32, true,
            ["4K", "64K"].map(|label| DiskBlockResult {
                block_size: label.into(),
                read_bw_mbps: 10.0,
                write_bw_mbps: 8.0,
                read_iops: 10.0,
                write_iops: 8.0,
                latency_p50_ms: 1.0,
                latency_p99_ms: 2.0,
                effective_iodepth: Some(8),
                engine_tier: Some(DiskEngineTier::NativeMt),
                access_pattern: Some(DiskAccessPattern::Random),
            }).to_vec(),
            Vec::new(), None, Metric::default(), &WriteStats::default(),
        );
        for (initial, after_warmup, warmed) in [
            (2, 2, true), // too short to attempt warmup
            (3, 3, false), // write/flush failed
            (3, 1, true), // warmup exhausted the remaining measurement time
            (3, 3, true), // I/O failed during the measured window
        ] {
            let mut saved = report.clone();
            let budget = Cell::new(Duration::from_secs(initial));
            let mut guards = Vec::new();
            let samples = collect_low_queue_probes(
                || Some(budget.get()),
                |_| {
                    assert!(initial >= 3);
                    budget.set(Duration::from_secs(after_warmup));
                    warmed
                },
                |_, _| {
                    assert!(warmed && after_warmup >= 2);
                    None
                },
                |probes, limit| {
                    saved.latency_4k = probes.to_vec();
                    guards.push(limit);
                },
            );
            assert!(samples.is_empty() && saved.latency_4k.is_empty());
            assert!(has_base_throughput(&saved.blocks));
            if initial < 3 {
                assert!(guards.is_empty());
            } else {
                assert_eq!(guards, [Some(3000), None]);
            }
        }
    }

    #[test]
    fn native_report_uses_completed_workloads_even_when_4k_is_missing() {
        let template = DiskBlockResult {
            block_size: "64K".into(), read_bw_mbps: 10.0, write_bw_mbps: 8.0,
            read_iops: 10.0, write_iops: 8.0, latency_p50_ms: 1.0, latency_p99_ms: 2.0,
            effective_iodepth: Some(8), engine_tier: Some(DiskEngineTier::NativeMt),
            access_pattern: Some(DiskAccessPattern::Random),
        };
        let report = native_report(32, true, vec![template.clone()], vec![],
            Some("io_uring did not finish draining requests".into()), Metric::default(), &WriteStats::default());
        assert!(report.engine.starts_with("native-direct-mt"));
        assert_eq!(report.engine_tier, DiskEngineTier::NativeMt);
        assert!(report.engine_fallback_reason.is_some());

        let mut uring = template.clone();
        uring.block_size = "4K".into();
        uring.engine_tier = Some(DiskEngineTier::NativeUring);
        let report = native_report(32, true, vec![uring, template], vec![], None, Metric::default(), &WriteStats::default());
        assert!(report.engine.starts_with("native mixed engines"));
        assert_eq!(report.engine_tier, DiskEngineTier::NativeUring);
    }

    #[test]
    fn direct_io_einval_reopens_buffered_and_preserves_throughput() {
        let work = DiskWorkdir::new(&std::env::temp_dir()).unwrap();
        let path = work.path().join("buffered.bin");
        let file = OpenOptions::new().read(true).write(true).create_new(true).open(&path).unwrap();
        let pool = AlignedBuf::new(16 * 1024);
        let mut attempts = Vec::new();
        let (file, direct, ()) = retry_buffered_io(&path, (file, true), |f, direct| {
            attempts.push(direct);
            if direct {
                Err(std::io::Error::from_raw_os_error(libc::EINVAL))
            } else {
                fill_disk_file(f, pool.len() as u64, &pool, false)
            }
        }).unwrap();
        assert_eq!(attempts, [true, false]);
        let (block, _, _) = run_mt_mixed_random_rw(
            &file, pool.len() as u64, ("4K", ALIGNMENT), 7, &pool, 1, Window { duration: Duration::from_millis(40), ramp: Duration::ZERO },
        ).unwrap();
        let report = native_report(4, direct, vec![block], Vec::new(), None, Metric::default(), &WriteStats::default());
        assert!(report.engine.starts_with("native-buffered-mt"));
        assert!(report.direct_io_requested);
        assert!(!report.direct_io_effective);
        assert!(report.skipped_reason.is_none());
    }

    #[test]
    fn parses_fio_json_output_accurately() {
        let sample = r#"{
          "jobs": [{
            "read": {
              "bw_bytes": 142400000,
              "iops": 36400.5,
              "clat_ns": { "N": 100, "bins": {"420000":50,"440000":47,"1820000":3},
                "percentile": { "50.000000": 420000, "99.000000": 1820000 } }
            },
            "write": {
              "bw_bytes": 138100000,
              "iops": 35300.2,
              "clat_ns": { "N": 100, "bins": {"440000":10,"460000":88,"1650000":2},
                "percentile": { "50.000000": 460000, "99.000000": 1650000 } }
            }
          }]
        }"#;
        let blk = parse_fio_json("4K", sample).unwrap();
        assert_eq!(blk.read_bw_mbps, 142.4);
        assert_eq!(blk.write_bw_mbps, 138.1);
        assert_eq!(blk.latency_p50_ms, 0.44);
        // The 1,820,000 ns sample falls in the bin centered at 1,826,816 ns.
        assert_eq!(blk.latency_p99_ms, 1.83);
    }

    #[test]
    fn fio_and_native_pool_asymmetric_clat_by_operation_count() {
        for (reads, writes) in [(50, 50), (1, 99), (99, 1)] {
            let mut job = serde_json::json!({"jobs": [{
                "read": {"bw": 1, "clat_ns": {"bins": {"10027008": reads}, "N": reads}},
                "write": {"bw": 1, "clat_ns": {"bins": {"99840": writes}, "N": writes}}
            }]});
            let block = parse_fio_json("4K", &job.to_string()).unwrap();
            let mut native = LatencyHistogram::clat();
            native.record_ns(10_000_000, reads);
            let mut fast = LatencyHistogram::clat();
            fast.record_ns(100_000, writes);
            native.merge(&fast);
            assert_eq!(block.latency_p50_ms, native.percentile_ms(0.50));
            assert_eq!(block.latency_p99_ms, native.percentile_ms(0.99));
            assert_eq!(block.latency_p50_ms, if reads > 50 { 10.03 } else { 0.1 });
            assert_eq!(block.latency_p99_ms, if reads > 1 { 10.03 } else { 0.1 });
            job["jobs"][0]["write"]["clat_ns"]["N"] = 123.into();
            assert!(parse_fio_json("4K", &job.to_string()).is_none());
            job["jobs"][0]["write"]["clat_ns"] = serde_json::json!({"percentile":{"99.000000":99840}});
            assert!(parse_fio_json("4K", &job.to_string()).is_none());
        }
    }

    #[test]
    fn throughput_ramp_preserves_measurement_and_fallback_reserves() {
        let seconds = Duration::from_secs;
        for index in 0..4 {
            assert_eq!(throughput_window(seconds(2), index, Some(seconds(25))).ramp, seconds(1));
            assert_eq!(throughput_window(seconds(1), index, None).ramp, Duration::ZERO);
            assert_eq!(throughput_window(seconds(2), index, Some(seconds(5))).ramp, Duration::ZERO);
        }
        assert_eq!(throughput_window(seconds(2), 0, Some(seconds(16))).ramp, Duration::ZERO);
    }

    #[test]
    fn decay_uses_only_complete_steady_write_samples() {
        let window = Window { duration: Duration::from_secs(2), ramp: Duration::from_secs(1) };
        assert_eq!(half_decay(window, 200, 300), Some(50.0));
        assert_eq!(half_decay(window, 100, 300), Some(0.0));
        assert_eq!(half_decay(window, 60, 90), None);
        let mut log = String::new();
        for end in (100..=2000).step_by(100) {
            if end == 1200 { continue; }
            let rate = if end <= 1000 { 200 } else { 100 };
            log.push_str(&format!("{end}, 700, 0, 0\n{end}, {rate}, 1, 0\n"));
        }
        assert_eq!(fio_decay(&log, window.duration), Some(50.0));
        assert_eq!(fio_decay(&log, Duration::from_secs(4)), None);
    }

    #[test]
    fn aligned_disk_smoke_test_cleans_up() {
        let dir = std::env::temp_dir();
        let res = run_disk_benchmark(&DiskBenchConfig {
            workdir: dir,
            seed: 0x5941_4253,
            file_size_mb: 8,
            explicit_size: true,
            audit: false,
            max_size_mib: None,
            estimate: None,
            iodepth: 16,
            secs_per_block_size: 1,
            force_native: true,
            fio_bin: None,
        });
        assert!(res.skipped_reason.is_none());
        assert_eq!(res.blocks.len(), 4);
        assert!(res.blocks[0].read_iops + res.blocks[0].write_iops > 0.0);
    }

    #[test]
    fn absent_fio_and_unsupported_uring_use_native_direct_threads() {
        type Probe = fn() -> Result<(), uring::UringFailure>;
        fn unsupported(errno: i32) -> Result<(), uring::UringFailure> {
            Err(uring::UringFailure::Initialization(std::io::Error::from_raw_os_error(errno)))
        }
        let failures: [(&str, Probe); 2] = [
            ("ENOSYS", || unsupported(libc::ENOSYS)),
            ("EPERM", || unsupported(libc::EPERM)),
        ];
        for (errno, probe) in failures {
            let cfg = DiskBenchConfig {
                workdir: std::env::temp_dir(), seed: 0x5941_4253, file_size_mb: 8,
                explicit_size: true, audit: true, max_size_mib: None, estimate: None,
                iodepth: 32, secs_per_block_size: 1, force_native: false, fio_bin: None,
            };
            let workspace = DiskWorkdir::new(&cfg.workdir).unwrap();
            let path = workspace.path().to_owned();
            let probes = EngineProbes {
                #[cfg(target_os = "linux")]
                fio_on_path: || false,
                native_uring: Some(probe),
                run_uring: None,
            };
            let result = run_selected_engine(&cfg, &path, false, false, probes, &mut |_, _| {});
            assert_eq!(result.engine_fallback_reason.as_deref(), Some(format!("io_uring initialization failed: {errno}").as_str()));
            assert_eq!(result.result_engine(), "native-direct-mt (incompressible-chacha8)");
            assert!(result.direct_io_effective);
            assert_eq!(result.blocks.len(), 4);
            assert!(result.blocks.iter().all(|block| {
                block.engine_tier == Some(DiskEngineTier::NativeMt)
                    && block.read_iops > 0.0 && block.write_iops > 0.0
                    && block.latency_p50_ms.is_finite() && block.latency_p99_ms >= block.latency_p50_ms
            }));
            assert!(!path.join("fio.bin").exists());
            drop(workspace);
            assert!(!path.exists());
        }
    }

    #[test]
    fn runtime_uring_drain_failure_restarts_on_a_fresh_file() {
        let cfg = DiskBenchConfig {
            workdir: std::env::temp_dir(), seed: 7, file_size_mb: 8,
            explicit_size: true, audit: false, max_size_mib: None, estimate: None,
            iodepth: 16, secs_per_block_size: 1, force_native: true, fio_bin: None,
        };
        let workspace = DiskWorkdir::new(&cfg.workdir).unwrap();
        let path = workspace.path().to_owned();
        let probes = EngineProbes {
            #[cfg(target_os = "linux")]
            fio_on_path: || false,
            native_uring: Some(|| Ok(())),
            run_uring: Some(|_, _, (label, _), _, _, _, _| {
                assert_eq!(label, "4K", "the ring must be disabled after teardown");
                uring::UringOutcome::TeardownPending
            }),
        };
        let result = run_selected_engine(&cfg, &path, false, false, probes, &mut |_, _| {});
        assert!(result.skipped_reason.is_none());
        assert_eq!(result.engine_fallback_reason.as_deref(), Some("io_uring did not finish draining requests"));
        assert_eq!(result.result_engine(), "native-direct-mt (incompressible-chacha8)");
        assert_eq!(result.blocks.iter().map(|block| block.block_size.as_str()).collect::<Vec<_>>(),
            ["4K", "64K", "512K", "1M"]);
        assert!(result.blocks.iter().all(|block| {
            block.engine_tier == Some(DiskEngineTier::NativeMt)
                && block.read_iops > 0.0 && block.write_iops > 0.0
        }));
        assert!(!path.join("native.bin").exists());
        assert!(path.join("native.sync.bin").is_file());
        drop(workspace);
        assert!(!path.exists());
    }

    #[test]
    fn slow_full_checkpoints_base_throughput_before_latency_and_optional_workloads() {
        let root = std::env::temp_dir();
        let workspace = DiskWorkdir::new(&root).unwrap();
        let dir = workspace.path().to_owned();
        let mut base_pair_checkpointed = false;
        let mut optional_guards = 0;
        let result = run_disk_with_updates(&DiskBenchConfig {
            workdir: root,
            seed: 7,
            file_size_mb: 256,
            explicit_size: false,
            audit: true,
            max_size_mib: None,
            estimate: Some(DiskEstimate { write_mbps: Some(7.0), read_iops: Some(200.0), ..Default::default() }),
            iodepth: 16,
            secs_per_block_size: 2,
            force_native: false,
            fio_bin: None,
        }, &dir, |report, limit| {
            if limit.is_some() || !report.latency_4k.is_empty() {
                assert!(base_pair_checkpointed);
            }
            // QD1/QD4 have their own guards. Each optional workload uses
            // the active engine after the preceding throughput checkpoint.
            if let Some(ms) = limit.filter(|ms| !matches!(ms, 3000 | 2000)) {
                assert_eq!(report.blocks.len(), 2 + optional_guards);
                let tier = report.blocks.last().unwrap().engine_tier;
                match tier {
                    Some(DiskEngineTier::NativeUring) => assert_eq!(ms, 13_000),
                    Some(DiskEngineTier::NativeMt) => assert_eq!(ms, 2500),
                    _ => panic!("unexpected native engine: {tier:?}"),
                }
                optional_guards += 1;
            }
            if limit.is_none() && report.blocks.len() == 2 {
                assert_eq!(report.blocks[0].block_size, "4K");
                assert_eq!(report.blocks[1].block_size, "64K");
                base_pair_checkpointed = true;
            }
        });
        assert!(base_pair_checkpointed);
        assert_eq!(optional_guards, 2);
        assert_eq!(result.test_file_size_mb, 26);
        drop(workspace);
        assert!(!dir.exists());
    }

    #[test]
    fn disk_prefill_writes_shifted_aligned_chunks() {
        let workdir = DiskWorkdir::new(&std::env::temp_dir()).unwrap();
        let mut pool = AlignedBuf::new(2 * ALIGNMENT);
        pool[..ALIGNMENT].fill(0x18);
        pool[ALIGNMENT..].fill(0xa3);
        let size = (2 * pool.len() + ALIGNMENT) as u64;

        let path = workdir.path().join("direct.bin");
        let (direct, _) = create_incompressible_file(&path, size, &pool, false).unwrap();
        let buffered_path = workdir.path().join("buffered.bin");
        let mut buffered = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(buffered_path)
            .unwrap();
        fill_disk_file(&mut buffered, size, &pool, false).unwrap();

        let mut chunk = AlignedBuf::new(ALIGNMENT);
        for file in [direct, buffered] {
            assert_eq!(file.metadata().unwrap().len(), size);
            for (block, value) in [0x18, 0xa3, 0xa3, 0x18, 0x18].into_iter().enumerate() {
                read_exact_at(&file, &mut chunk, (block * ALIGNMENT) as u64).unwrap();
                assert!(chunk.iter().all(|byte| *byte == value));
            }
        }
    }

    #[test]
    fn fio_engine_fallback_order_prefers_async_engines() {
        let names: Vec<&str> = FIO_ENGINE_CANDIDATES.iter().map(|(n, _)| *n).collect();
        assert_eq!(names, vec!["io_uring", "libaio", "psync"]);
    }
}
