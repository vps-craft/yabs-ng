use super::{round2, DiskBenchResult, DiskEstimate};

// Compare independent observations. Queueing alone can make direct writes
// much faster than a short, single-stream, sync-inclusive preparation probe.
pub(super) fn annotate(report: &mut DiskBenchResult, estimate: DiskEstimate) {
    report.fdatasync_ms = estimate.fdatasync_ms.map(round2);
    let sync = estimate.write_mbps.filter(|v| v.is_finite() && *v > 0.0);
    if estimate.fdatasync_ms.is_some() {
        // Match the existing sizing metric exactly. Rounding here and
        // again for display can make the two rates disagree by 0.1 MB/s.
        report.probe_sync_write_mbps = sync;
    }
    if !report.direct_io_effective {
        return;
    }
    let large = report
        .blocks
        .iter()
        .filter(|b| matches!(b.block_size.as_str(), "512K" | "1M"))
        .max_by(|a, b| a.write_bw_mbps.total_cmp(&b.write_bw_mbps));
    let mut signals = Vec::new();
    let mut delayed = false;
    if let (Some(ms), Some(before), Some(after)) =
        (estimate.fdatasync_ms, estimate.direct_write_mbps, sync)
    {
        delayed = ms >= 25.0 && after <= before * 0.5;
        if delayed {
            signals.push(format!(
                "direct probe fdatasync {ms:.1} ms, write {before:.0} to {after:.1} MB/s"
            ));
        }
    }
    let mut ratio = 0.0;
    let mut independent_inversion = false;
    if let (Some(block), Some(rate)) = (large, sync.filter(|_| estimate.fdatasync_ms.is_some())) {
        ratio = block.write_bw_mbps / rate;
        if ratio >= 4.0 {
            // A single long flush both lowers the synced rate and inflates
            // this ratio. Require an inversion even before that flush, or
            // corroboration from a separate large-block barrier.
            independent_inversion = estimate
                .direct_write_mbps
                .is_some_and(|before| before > 0.0 && block.write_bw_mbps >= 4.0 * before);
            signals.push(format!(
                "{} write {:.0} MB/s ({ratio:.1}x sync probe)",
                block.block_size, block.write_bw_mbps
            ));
            if delayed && !independent_inversion {
                if let Some(ms) = report.large_write_fdatasync_ms.filter(|ms| *ms >= 25.0) {
                    independent_inversion = true;
                    signals.push(format!("large write sync {ms:.1} ms"));
                }
            }
        }
    }
    let decay = report.write_burst_decay_pct.unwrap_or_default();
    if decay >= 30.0 {
        signals.push(format!("large write decay {decay:.1}%"));
    }
    let slow_tail = report
        .latency_4k
        .iter()
        .any(|p| p.iodepth == 1 && p.p99_ms > 20.0);
    let weak_4k = report
        .blocks
        .iter()
        .any(|b| b.block_size == "4K" && b.read_iops + b.write_iops < 2000.0);
    let mismatch = ratio >= 10.0 && weak_4k && slow_tail;
    if mismatch {
        signals.push("4K below 2k IOPS and QD1 P99 above 20 ms".into());
    }
    if report.fdatasync_ms.is_some() || !signals.is_empty() {
        report.host_cache_suspected =
            Some((delayed && (independent_inversion || decay >= 30.0)) || mismatch);
    }
    report.host_cache_signals = (!signals.is_empty()).then_some(signals);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disk::disk_unavailable;
    use yabs_core::bench_model::{DiskBlockResult, DiskLatencyProbe};

    fn sample(large: f64, decay: f64) -> DiskBenchResult {
        let mut report = disk_unavailable(256, String::new());
        report.direct_io_effective = true;
        report.write_burst_decay_pct = Some(decay);
        report.blocks.push(DiskBlockResult {
            block_size: "512K".into(),
            write_bw_mbps: large,
            read_bw_mbps: 1500.0,
            read_iops: 3000.0,
            write_iops: 3000.0,
            latency_p50_ms: 0.4,
            latency_p99_ms: 1.0,
            effective_iodepth: Some(32),
            engine_tier: None,
            access_pattern: None,
        });
        report
    }

    fn probe(before: f64, after: f64, ms: f64) -> DiskEstimate {
        DiskEstimate {
            direct_write_mbps: Some(before),
            write_mbps: Some(after),
            fdatasync_ms: Some(ms),
            read_iops: Some(3000.0),
        }
    }

    #[test]
    fn buffered_azure_probes_cannot_imply_a_direct_write_slowdown() {
        for (synced, flush) in [(120.7, 33.9), (76.0, 54.3), (37.8, 110.1), (37.8, 110.0)] {
            let mut disk = sample(120.0, 0.0);
            annotate(
                &mut disk,
                DiskEstimate {
                    write_mbps: Some(synced),
                    fdatasync_ms: Some(flush),
                    ..Default::default()
                },
            );
            assert_eq!(disk.probe_sync_write_mbps, Some(synced));
            assert_eq!(disk.fdatasync_ms, Some(flush));
            assert_eq!(disk.host_cache_suspected, Some(false));
            assert_eq!(disk.host_cache_signals, None);
        }
    }

    #[test]
    fn write_through_direct_probe_has_no_cache_signals() {
        let mut disk = sample(140.0, 0.0);
        annotate(&mut disk, probe(120.0, 115.0, 1.5));
        assert_eq!(disk.host_cache_suspected, Some(false));
        assert_eq!(disk.host_cache_signals, None);
    }

    #[test]
    fn direct_probe_slowdown_is_corroborated_by_large_sync_or_decay() {
        for (flush, decay) in [(Some(25.0), 0.0), (None, 30.0)] {
            let mut disk = sample(1900.0, decay);
            disk.large_write_fdatasync_ms = flush;
            annotate(&mut disk, probe(1500.0, 110.0, 40.0));
            assert_eq!(disk.host_cache_suspected, Some(true));
            let signals = disk.host_cache_signals.unwrap();
            assert!(signals
                .iter()
                .any(|s| s == "direct probe fdatasync 40.0 ms, write 1500 to 110.0 MB/s"));
            assert!(signals.iter().any(|s| s.contains(if flush.is_some() {
                "large write sync 25.0 ms"
            } else {
                "large write decay 30.0%"
            })));
        }
    }

    #[test]
    fn synced_rate_preserves_sizing_precision_until_display() {
        let mut disk = sample(400.0, 0.0);
        let estimate = probe(500.0, 348.251, 3.2);
        annotate(&mut disk, estimate);
        assert_eq!(disk.probe_sync_write_mbps, estimate.write_mbps);
    }

    #[test]
    fn fast_protected_writes_and_isolated_signals_do_not_trigger_cache_watch() {
        let fast = probe(4200.0, 3800.0, 0.1);
        let mut nvme = sample(4800.0, 0.0);
        annotate(&mut nvme, fast);
        assert_eq!(nvme.host_cache_suspected, Some(false));
        assert!(nvme.host_cache_signals.is_none());
        assert!(serde_json::to_value(nvme)
            .unwrap()
            .get("host_cache_signals")
            .is_none());
        for (mut disk, estimate) in [
            (sample(4800.0, 45.0), fast),
            (sample(1900.0, 0.0), probe(200.0, 169.0, 4.0)),
            (sample(100.0, 0.0), probe(169.0, 40.0, 80.0)),
        ] {
            annotate(&mut disk, estimate);
            assert_eq!(disk.host_cache_suspected, Some(false));
            assert_eq!(disk.host_cache_signals.unwrap().len(), 1);
        }
    }

    #[test]
    fn one_stalled_flush_cannot_count_as_two_signals() {
        let mut disk = sample(1900.0, 0.0);
        let delayed = probe(3500.0, 40.0, 100.0);
        annotate(&mut disk, delayed);
        assert_eq!(disk.host_cache_suspected, Some(false));
        disk.large_write_fdatasync_ms = Some(45.0);
        annotate(&mut disk, delayed);
        assert_eq!(disk.host_cache_suspected, Some(true));
    }

    #[test]
    fn delayed_barrier_requires_independent_rate_or_decay_evidence() {
        let delayed = probe(169.0, 40.0, 80.0);
        for mut disk in [sample(1900.0, 0.0), sample(100.0, 30.0)] {
            let raw = serde_json::to_value(&disk.blocks).unwrap();
            annotate(&mut disk, delayed);
            assert_eq!(disk.host_cache_suspected, Some(true));
            assert_eq!(disk.host_cache_signals.unwrap().len(), 2);
            assert_eq!(disk.probe_sync_write_mbps, Some(40.0));
            assert_eq!(serde_json::to_value(&disk.blocks).unwrap(), raw);
        }
        let mut buffered = sample(1900.0, 40.0);
        buffered.direct_io_effective = false;
        annotate(&mut buffered, delayed);
        assert!(buffered.host_cache_suspected.is_none() && buffered.host_cache_signals.is_none());
    }

    #[test]
    fn extreme_inversion_alone_needs_both_low_iops_and_a_slow_qd1_tail() {
        let mut disk = sample(1900.0, 0.0);
        let mut small = disk.blocks[0].clone();
        small.block_size = "4K".into();
        small.read_iops = 800.0;
        small.write_iops = 900.0;
        disk.blocks.push(small);
        let estimate = probe(200.0, 169.0, 4.0);
        annotate(&mut disk, estimate);
        assert_eq!(disk.host_cache_suspected, Some(false));
        disk.latency_4k.push(DiskLatencyProbe {
            iodepth: 1,
            operations: 1000,
            p50_ms: 0.1,
            p99_ms: 25.0,
        });
        annotate(&mut disk, estimate);
        assert_eq!(disk.host_cache_suspected, Some(true));
        assert_eq!(disk.latency_4k[0].p99_ms, 25.0);
    }
}
