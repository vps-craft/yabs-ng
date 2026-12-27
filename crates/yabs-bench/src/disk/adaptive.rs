use super::{create_disk_file, open_direct_rw, read_exact_at, retry_buffered_io, AlignedBuf};
use crate::cmd::is_aborted;
use crate::prng::ChaCha8Rng;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::time::{Duration, Instant};
use yabs_core::bench_model::DiskAdaptiveProfile;
use yabs_core::metric::{Metric, UnavailReason};

const MIN_FILE_MIB: u64 = 4;
const SLOW_MAX_FILE_MIB: u64 = 32;

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct DiskEstimate {
    pub write_mbps: Option<f64>,
    pub read_iops: Option<f64>,
    pub fdatasync_ms: Option<f64>,
    // Only a successful uncached write can provide a pre-barrier baseline.
    pub direct_write_mbps: Option<f64>,
}

pub(super) fn select_profile(
    estimate: DiskEstimate,
    requested_mib: u64,
    explicit: bool,
    audit: bool,
    max_safe_mib: u64,
) -> DiskAdaptiveProfile {
    let (speed_class, adaptive_size) = match (estimate.write_mbps, estimate.read_iops) {
        (Some(bw), Some(iops)) if bw >= 150.0 && iops >= 500.0 => {
            ("standard", if audit { 1024 } else { 256 })
        }
        (Some(bw), Some(iops)) if bw >= 30.0 && iops >= 500.0 => {
            ("medium", if audit { 512 } else { 128 })
        }
        (Some(_), Some(_)) => ("slow", small_working_set(estimate.write_mbps)),
        _ => ("unverified", small_working_set(estimate.write_mbps)),
    };
    let selected = if explicit {
        requested_mib
    } else {
        requested_mib.min(adaptive_size)
    };
    let actual_mib = selected.min(max_safe_mib);
    DiskAdaptiveProfile {
        requested_mib,
        low_ram_scaled_from_mib: None,
        actual_mib,
        estimated_write_mbps: estimate
            .write_mbps
            .map(Metric::Measured)
            .unwrap_or(Metric::Unavailable(UnavailReason::InsufficientSamples)),
        estimated_read_iops: estimate
            .read_iops
            .map(Metric::Measured)
            .unwrap_or(Metric::Unavailable(UnavailReason::InsufficientSamples)),
        speed_class: speed_class.into(),
        adaptive_downscaled: selected < requested_mib,
        space_limited: actual_mib < selected,
    }
}

fn small_working_set(write_mbps: Option<f64>) -> u64 {
    // Target four seconds of prefill at the observed write rate. Leave time
    // for mixed I/O and writeback even if the probe overestimated throughput.
    write_mbps.map_or(SLOW_MAX_FILE_MIB, |mbps| {
        let mib = (mbps * 4_000_000.0 / (1024.0 * 1024.0)) as u64;
        mib.clamp(MIN_FILE_MIB, SLOW_MAX_FILE_MIB)
    })
}

pub fn probe_storage(workdir: &Path, seed: u64) -> DiskEstimate {
    if !yabs_pal::storage::DiskSpace::at(workdir).is_ok_and(|space| space.skip_reason().is_none())
        || yabs_pal::storage::is_tmpfs(workdir)
    {
        return DiskEstimate::default();
    }
    let probe = workdir.join("probe.bin");
    let result = do_probe(&probe, seed, Instant::now, open_direct_rw, |file, buf, offset, _| {
        read_exact_at(file, buf, offset)
    }).unwrap_or_default();
    let _ = std::fs::remove_file(probe);
    result
}

fn do_probe(
    path: &Path,
    seed: u64,
    now: impl Fn() -> Instant,
    open: impl FnOnce(&Path) -> std::io::Result<(File, bool)>,
    mut read_at: impl FnMut(&File, &mut [u8], u64, bool) -> std::io::Result<()>,
) -> std::io::Result<DiskEstimate> {
    let mut rng = ChaCha8Rng::new(seed, 0x0D15_C500);
    let mut buf = AlignedBuf::new(64 * 1024);
    rng.fill_bytes(&mut buf);
    let (mut estimate, bytes) = probe_writes(
        path, create_disk_file(path, false)?, &mut buf, &now,
        |file, buf, _| file.write_all(buf),
    )?;
    if bytes == 0 || is_aborted() {
        return Ok(estimate);
    }
    let (_, direct, (reads, elapsed)) = retry_buffered_io(path, open(path)?, |reader, direct| {
        // Keep time for returning the estimate even after slow writes or a retry.
        let window = probe_window(Duration::from_millis(150), crate::cmd::worker_time_remaining());
        if window.is_zero() {
            return Ok((0, Duration::ZERO));
        }
        let read_started = now();
        let read_end = read_started + window;
        let mut reads = 0_u64;
        while bytes >= 4096 && !is_aborted() && (reads == 0 || now() < read_end) {
            let offset = (rng.next_u64() % (bytes / 4096)) * 4096;
            read_at(reader, &mut buf[..4096], offset, direct)?;
            reads += 1;
        }
        Ok((reads, now() - read_started))
    })?;
    // Cache hits cannot size a physical-disk workload.
    let read_iops = (direct && reads > 0)
        .then(|| reads as f64 / elapsed.as_secs_f64().max(1e-6));
    estimate.read_iops = read_iops;
    Ok(estimate)
}

fn probe_window(limit: Duration, remaining: Option<Duration>) -> Duration {
    remaining.map_or(limit, |left| limit.min(left.saturating_sub(Duration::from_millis(50))))
}

fn probe_writes(
    path: &Path,
    access: (File, bool),
    buf: &mut AlignedBuf,
    now: impl Fn() -> Instant,
    mut write: impl FnMut(&mut File, &[u8], bool) -> std::io::Result<()>,
) -> std::io::Result<(DiskEstimate, u64)> {
    // A filesystem may accept O_DIRECT at open but reject an aligned write.
    // Retry from offset zero on a fresh descriptor, sharing the original cutoff.
    let mut cutoff = None;
    let (file, direct, (bytes, started, written)) = retry_buffered_io(path, access, |file, direct| {
        let started = now();
        let deadline = *cutoff.get_or_insert_with(|| {
            started + probe_window(Duration::from_millis(300), crate::cmd::worker_time_remaining())
        });
        let mut bytes = 0;
        let mut written = started;
        for _ in 0..64 {
            if is_aborted() || written >= deadline {
                break;
            }
            super::scramble_pages(buf, bytes);
            write(file, buf, direct)?;
            bytes += buf.len() as u64;
            written = now();
        }
        Ok((bytes, started, written))
    })?;
    // The isolated DiskProbe supervisor bounds any blocking kernel call.
    if bytes == 0 || is_aborted() || crate::cmd::worker_time_remaining()
        .is_some_and(|left| left < Duration::from_millis(10)) {
        return Ok((DiskEstimate::default(), 0));
    }
    file.sync_data()?;
    let synced = now();
    Ok((write_estimate(bytes, written - started, synced - written, direct), bytes))
}

fn write_estimate(bytes: u64, writes: Duration, flush: Duration, direct: bool) -> DiskEstimate {
    let rate = |elapsed: Duration| bytes as f64 / elapsed.as_secs_f64().max(1e-6) / 1e6;
    DiskEstimate {
        // The historical sizing rate already includes sync_data.
        write_mbps: Some(rate(writes + flush)),
        direct_write_mbps: direct.then(|| rate(writes)),
        fdatasync_ms: Some(flush.as_secs_f64() * 1000.0),
        read_iops: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_counts_the_data_barrier_exactly_once() {
        let estimate = write_estimate(4_000_000, Duration::from_millis(10), Duration::from_millis(90), true);
        assert_eq!(estimate.direct_write_mbps, Some(400.0));
        assert_eq!(estimate.fdatasync_ms, Some(90.0));
        assert_eq!(estimate.write_mbps, Some(40.0));
    }

    #[test]
    fn direct_write_rejection_restarts_buffered_without_extending_the_cutoff() {
        let work = super::super::DiskWorkdir::new(&std::env::temp_dir()).unwrap();
        let path = work.path().join("probe.bin");
        let (file, _) = create_disk_file(&path, true).unwrap();
        let mut buf = AlignedBuf::new(64 * 1024);
        let clock = std::cell::Cell::new(Instant::now());
        let tick = |ms| clock.set(clock.get() + Duration::from_millis(ms));
        let mut attempts = Vec::new();
        let (estimate, bytes) = probe_writes(
            &path, (file, true), &mut buf, || clock.get(),
            |file, buf, direct| {
                attempts.push(direct);
                tick(100);
                if attempts.len() == 2 {
                    return Err(std::io::Error::from_raw_os_error(libc::EINVAL));
                }
                file.write_all(buf)
            },
        ).unwrap();
        assert_eq!(attempts, [true, true, false]);
        assert_eq!(bytes, 64 * 1024);
        assert_eq!(path.metadata().unwrap().len(), bytes);
        assert_eq!(estimate.write_mbps, Some(0.65536));
        assert_eq!(estimate.direct_write_mbps, None);
    }

    #[test]
    fn probe_windows_reserve_time_to_sync_and_reply() {
        let ms = Duration::from_millis;
        assert_eq!(probe_window(ms(300), Some(ms(480))), ms(300));
        assert_eq!(probe_window(ms(150), Some(ms(100))), ms(50));
        assert_eq!(probe_window(ms(150), Some(ms(35))), Duration::ZERO);
        let buffered = write_estimate(4_000_000, ms(1), ms(110), false);
        assert_eq!(buffered.direct_write_mbps, None);
        assert_eq!(buffered.fdatasync_ms, Some(110.0));
        assert_eq!(buffered.write_mbps, Some(4_000_000.0 / 0.111 / 1e6));
    }

    #[test]
    fn slow_disk_and_storage_limits_have_separate_causes() {
        let slow = DiskEstimate {
            write_mbps: Some(10.0),
            read_iops: Some(200.0),
            ..Default::default()
        };
        let profile = select_profile(slow, 256, false, false, 4096);
        assert_eq!(profile.actual_mib, 32);
        assert!(profile.adaptive_downscaled && !profile.space_limited);
        let profile = select_profile(slow, 256, true, true, 52);
        assert_eq!(profile.actual_mib, 52);
        assert!(!profile.adaptive_downscaled && profile.space_limited);
        assert_eq!(select_profile(slow, 256, false, false, 0).actual_mib, 0);
    }

    #[test]
    fn kvm_1t_slow_full_prefill_fits_in_four_seconds_at_the_observed_rate() {
        let estimate = DiskEstimate { write_mbps: Some(7.0), read_iops: Some(200.0), ..Default::default() };
        let full = select_profile(estimate, 256, false, true, 4096);
        let quick = select_profile(estimate, 256, false, false, 4096);
        assert_eq!(full.speed_class, "slow");
        assert_eq!(full.actual_mib, 26);
        assert_eq!(full.actual_mib, quick.actual_mib);
        assert!(full.adaptive_downscaled && !full.space_limited);
        assert!(full.actual_mib * (1 << 20) <= 28_000_000);
        assert_eq!(select_profile(DiskEstimate::default(), 256, false, true, 4096).actual_mib, 32);
    }

    #[test]
    fn probe_retries_einval_without_using_buffered_iops_as_a_disk_estimate() {
        let work = super::super::DiskWorkdir::new(&std::env::temp_dir()).unwrap();
        let path = work.path().join("probe.bin");
        let mut rejected = 0;
        let mut buffered_reads = 0;
        let estimate = do_probe(&path, 7, Instant::now, |path| Ok((File::open(path)?, true)), |file, buf, offset, direct| {
            if direct {
                rejected += 1;
                Err(std::io::Error::from_raw_os_error(libc::EINVAL))
            } else {
                buffered_reads += 1;
                read_exact_at(file, buf, offset)
            }
        }).unwrap();
        assert_eq!(rejected, 1);
        assert!(buffered_reads > 0);
        assert!(estimate.write_mbps.is_some_and(|value| value > 0.0));
        assert_eq!(estimate.read_iops, None);
        assert_eq!(select_profile(estimate, 256, false, false, 4096).speed_class, "unverified");
    }

    #[test]
    fn slow_sync_and_preemption_cannot_starve_either_read_attempt() {
        let work = super::super::DiskWorkdir::new(&std::env::temp_dir()).unwrap();
        for reject_direct in [false, true] {
            let path = work.path().join(format!("slow-{reject_direct}"));
            // Each clock observation is 500 ms apart, longer than even the old
            // combined deadline. No real sleeps or scheduler assumptions.
            let clock = std::cell::Cell::new(Instant::now());
            let now = || clock.replace(clock.get() + Duration::from_millis(500));
            let mut attempts = Vec::new();
            let estimate = do_probe(
                &path, 7, now,
                |path| Ok((File::open(path)?, true)),
                |file, buf, offset, direct| {
                    attempts.push(direct);
                    if direct && reject_direct {
                        return Err(std::io::Error::from_raw_os_error(libc::EINVAL));
                    }
                    read_exact_at(file, buf, offset)
                },
            ).unwrap();
            assert_eq!(path.metadata().unwrap().len(), 64 * 1024);
            assert_eq!(estimate.write_mbps, Some(65536.0 / 1e6));
            if reject_direct {
                assert_eq!(attempts, [true, false]);
                assert_eq!(estimate.read_iops, None);
            } else {
                assert_eq!(attempts, [true]);
                // One read over 1 s, excluding the 1 s write/sync window.
                assert_eq!(estimate.read_iops, Some(1.0));
            }
        }
    }
}
