use yabs_core::bench_model::{CpuMethod, ReportV1};
use yabs_core::metric::Metric;
use yabs_report::cards::{render_bbcode_card, render_markdown_card};
use yabs_report::html_svg::render_html;

fn report() -> ReportV1 {
    serde_json::from_str(include_str!("../../../schema/fixtures/linux-kvm.json")).unwrap()
}

#[test]
fn raw_and_redacted_cards_never_forward_strings_or_identifiers() {
    let mut r = report();
    let secret = "private-host /Users/tenant/disk C:\\Users\\tenant [url]evil[/url] \
        550e8400-e29b-41d4-a716-446655440000 SN-PRIVATE delete_token=abcdefghijklmnopqrstuvwxyz0123456789ABCDEFG";
    r.system.host.hostname = "private-host".into();
    r.system.host.product_uuid = Some("550e8400-e29b-41d4-a716-446655440000".into());
    r.system.host.bios_serial = Some("SN-PRIVATE".into());
    r.system.cpu.model_name = format!("AMD EPYC {secret}");
    r.envelope.arch = secret.into();
    r.cpu.score_label = secret.into();
    r.network.nodes[0].region = secret.into();
    r.verdict.tier_name = secret.into();
    r.verdict.scorecard.disk.detail = secret.into();
    r.verdict.warnings = vec![format!("High TCP retransmissions on {secret}")];
    r.verdict.watches = vec![format!("Host writeback cache suspected {secret}")];
    for redacted in [true, false] {
        r.envelope.redacted = redacted;
        let html = render_html(&r);
        let md = render_markdown_card(&r);
        let bb = render_bbcode_card(&r);
        assert_eq!(md, render_markdown_card(&r));
        assert_eq!(bb, render_bbcode_card(&r));
        assert!(md.contains("| CPU |") && md.contains("| NET |"));
        assert!(bb.contains("[table]") && bb.matches("[tr]").count() == 4);
        for card in [md, bb] {
            assert!(html.contains(&card));
            for key in [
                "EPYC",
                "Alert",
                "TCP retransmissions",
                "Watch",
                "writeback cache",
                "SC 1850.4",
                "Copy",
                "IOPS",
                "Mbps",
            ] {
                assert!(card.contains(key), "{key}");
            }
            for key in secret
                .split_whitespace()
                .chain(["tenant", "delete_token", "abcdef", "evil"])
            {
                assert!(!card.contains(key), "{key}");
            }
        }
    }
}

#[test]
fn cpu_slices_fill_missing_telemetry_without_fabricating_host_samples() {
    let mut r = report();
    r.telemetry_series.clear();
    r.cpu.method = Some(CpuMethod {
        multi_slice_scores: vec![4200.0, 4800.0, 4950.0],
        multi_window_ms: 600,
        ..Default::default()
    });
    let html = render_html(&r);
    for key in ["Samples: 3", "0.60s", "P50 4810.2", "P95 floor", "%Steal N/A"] {
        assert!(html.contains(key), "{key}");
    }
    assert!(!html.contains("5% Steal Threshold"));
    r.telemetry_series.push(yabs_core::bench_model::TelemetryPoint {
        elapsed_ms: 400,
        steal_pct: Metric::Measured(6.5),
        ..Default::default()
    });
    let html = render_html(&r);
    assert!(html.contains("Samples: 3") && html.contains("peak 6.50%"));
}

#[test]
fn large_traces_are_bounded_and_skip_invalid_points() {
    let mut r = report();
    let mut point = r.telemetry_series[0].clone();
    r.telemetry_series = (1..=12_000)
        .map(|i| {
            point.elapsed_ms = i * 100;
            point.ops_score = Metric::Measured(if i == 500 { f64::NAN } else { 3000.0 });
            point.steal_pct = Metric::Measured(if i == 501 { 14.0 } else { 0.0 });
            point.clone()
        })
        .collect();
    let html = render_html(&r);
    assert!(html.contains("Samples: 12000") && html.contains("14.00%"));
    assert!(!html.contains("NaN") && html.len() < 60_000);
}

#[test]
fn nonfinite_and_negative_measurements_do_not_reach_charts_tables_or_cards() {
    let mut r = report();
    r.cpu.single_core_score = f64::NAN;
    r.cpu.multi_core_score = -999.0;
    r.cpu.sc_cv_pct = Some(f64::INFINITY);
    r.stability.avg_steal_pct = Metric::Measured(f64::NAN);
    r.telemetry_series[0].ops_score = Metric::Measured(-999.0);
    let m = r.memory.as_mut().unwrap();
    m.seq_read_gbps = f64::NAN;
    m.dram_lat_ns = Some(f64::INFINITY);
    let p = &mut m.method.as_mut().unwrap().latency[0];
    p.latency_ns = -999.0;
    p.min_latency_ns = f64::NAN;
    p.transition_ratio = Some(f64::INFINITY);
    r.disk.blocks[0].read_iops = f64::NAN;
    r.disk.blocks[0].write_bw_mbps = -999.0;
    r.disk.latency_4k[0].p99_ms = -999.0;
    r.disk.fdatasync_ms = Some(f64::INFINITY);
    r.network.nodes[0].send_mbps = Some(f64::NAN);
    r.network.nodes[0].rtt_ms = Some(-999.0);
    for output in [render_html(&r), render_markdown_card(&r), render_bbcode_card(&r)] {
        for invalid in ["NaN", "Infinity", "inf ms", "inf ns", "infx", "-999"] {
            assert!(!output.contains(invalid), "{invalid}");
        }
        assert!(output.contains("N/A"));
    }
}

#[test]
fn single_and_repeated_timestamps_keep_visible_samples() {
    let mut r = report();
    r.telemetry_series.truncate(1);
    let p = &mut r.telemetry_series[0];
    p.elapsed_ms = u64::MAX;
    p.ops_score = Metric::Measured(f64::MAX);
    p.interval_us = u64::MAX;
    let html = render_html(&r);
    assert!(html.contains("cx=\"240.0\"") && html.contains("1.80e308"));
    r.telemetry_series = vec![r.telemetry_series[0].clone(); 3];
    let html = render_html(&r);
    for x in [12, 240, 468] {
        assert!(html.contains(&format!("cx=\"{x}.0\"")));
    }
    assert!(!html.contains("NaN") && !html.contains("Infinity"));
}

#[test]
fn untrusted_text_is_not_a_card_or_script_template() {
    let mut r = report();
    let attack = "LAB-PRIVATE\n`|[url]evil[/url] **bold** </script><script>alert(1)</script> \"><svg onload=alert(1)> & '";
    r.envelope.redacted = false;
    r.system.host.hostname = attack.into();
    r.system.cpu.model_name = attack.into();
    r.system.cpu.mitigations.push((attack.into(), attack.into()));
    r.network.nodes[1].provider = attack.into();
    r.network.nodes[1].region = attack.into();
    r.verdict.notes.push(attack.into());
    r.verdict.watches.push(attack.into());
    r.verdict.warnings.push(attack.into());
    let html = render_html(&r);
    assert_eq!(html.matches("<script>").count(), 1);
    assert_eq!(html.matches("</script>").count(), 1);
    assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    assert!(!html.contains("<svg onload"));
    for card in [render_markdown_card(&r), render_bbcode_card(&r)] {
        for injected in [
            "LAB-PRIVATE",
            "[url]",
            "evil",
            "`",
            "**bold**",
            "alert(1)",
            "<",
            ">",
        ] {
            assert!(!card.contains(injected), "{injected}");
        }
    }
}

#[test]
fn fallback_scores_preserve_host_bucket_counts_and_valid_steal() {
    let mut r = report();
    r.cpu.method = Some(CpuMethod {
        multi_window_ms: 600,
        multi_slice_scores: vec![1000.0, 1100.0],
        ..Default::default()
    });
    r.telemetry_series.truncate(1);
    let p = &mut r.telemetry_series[0];
    p.sample_count = Some(147);
    p.ops_score = Metric::default();
    p.peak_steal_pct = Some(f64::NAN);
    p.steal_pct = Metric::Measured(8.0);
    let html = render_html(&r);
    assert_eq!(html.matches("Telemetry Chart").count(), 2);
    assert!(html.contains("Samples: 2</small>"));
    assert!(html.contains("Samples: 147</small>"));
    assert!(html.contains("peak 8.00%"));
}

#[test]
fn dense_ticks_are_separated_and_frequency_gaps_are_not_interpolated() {
    let mut r = report();
    r.telemetry_series.truncate(3);
    for (index, p) in r.telemetry_series.iter_mut().enumerate() {
        p.elapsed_ms = u64::MAX - 2 + index as u64;
        p.avg_freq_mhz = if index == 1 {
            Metric::default()
        } else {
            Metric::Measured(2000)
        };
    }
    let html = render_html(&r);
    assert!(html.contains("Sample order · Samples: 3"));
    for x in ["12.0", "240.0", "468.0"] {
        assert!(html.contains(&format!("cx=\"{x}\"")));
    }
    let freq = html
        .split_once("Frequency in MHz")
        .unwrap()
        .1
        .split_once("</svg>")
        .unwrap()
        .0;
    assert!(freq.contains("M12.0,13.0") && freq.contains("M468.0,13.0"));
    assert!(!freq.contains('L'));
}

#[test]
fn partial_cache_details_still_show_the_other_summary_tiers() {
    let mut r = report();
    let m = r.memory.as_mut().unwrap();
    let method = m.method.as_mut().unwrap();
    method.cache.l1d_bytes = Some(32 * 1024);
    let mut l1 = method.latency[0].clone();
    l1.working_set_bytes = 16 * 1024;
    l1.region = Some(yabs_core::bench_model::MemoryRegion::L1);
    l1.latency_ns = 1.2;
    l1.min_latency_ns = 1.1;
    l1.max_latency_ns = 1.3;
    method.latency.insert(0, l1);
    let html = render_html(&r);
    let ladder = html
        .split_once("Pointer chase")
        .unwrap()
        .1
        .split_once("</figure>")
        .unwrap()
        .0;
    assert_eq!(ladder.matches("class=\"steps\"").count(), 4);
    assert_eq!(ladder.matches("Summary").count(), 2);
    assert!(ladder.contains("L2 <b>5.10 ns</b>"));
    assert!(ladder.contains("LLC <b>"));
}

#[test]
fn very_small_measurements_survive_in_cards_and_legacy_peak_labels() {
    let mut r = report();
    r.disk.latency_4k[0].p99_ms = 0.001;
    r.network.nodes.truncate(1);
    let node = &mut r.network.nodes[0];
    node.rtt_ms = Some(0.001);
    node.send_retransmit_pct = Some(-1.0);
    node.retransmit_pct = Some(0.0001);
    for card in [render_markdown_card(&r), render_bbcode_card(&r)] {
        assert!(card.contains("Min RTT 1.00e-3 ms"));
        assert!(card.contains("QD1 P99 1.00e-3 ms"));
        assert!(card.contains("Peak retr 1.00e-4%"));
    }
    assert!(render_html(&r).contains("Peak 1.00e-4%"));
}

#[test]
fn disk_os_reason_is_escaped_outside_translatable_text() {
    use yabs_core::bench_model::DiskEngineTier;

    let mut r = report();
    let reason = "Read-only file system: No space left, failed ok";
    r.disk.engine_fallback_reason = Some(reason.into());
    for block in &mut r.disk.blocks {
        block.engine_tier = Some(DiskEngineTier::NativeMt);
    }
    for (direct, target) in [(true, "native-direct-mt"), (false, "native-buffered-mt")] {
        r.disk.direct_io_effective = direct;
        let html = render_html(&r);
        assert!(html.contains(&format!(
            "Fallback: {target} from native-io_uring (<span>{reason}</span>)</p>"
        )));
    }
    for block in &mut r.disk.blocks {
        block.engine_tier = Some(DiskEngineTier::FioAsync);
    }
    r.disk.engine_fallback_reason = Some("failed </span><script>Read</script>".into());
    let html = render_html(&r);
    assert!(html.contains(" · <span>failed &lt;/span&gt;&lt;script&gt;Read&lt;/script&gt;</span></p>"));
}

#[test]
fn embedded_catalog_matches_real_metric_and_score_labels() {
    use yabs_core::bench_model::{Confidence, StageExecution, StageState};
    use yabs_core::metric::UnavailReason;
    use yabs_core::rating::{Grade, HealthStatus, SubScore, UNVERIFIED_NETWORK};

    let mut r = report();
    r.cpu.confidence = Some(Confidence::Noisy);
    r.verdict.scorecard.network = SubScore {
        grade: Grade::Na,
        health: HealthStatus::Watch,
        detail: UNVERIFIED_NETWORK.into(),
    };
    for (stage, state) in [
        ("preflight", StageState::Skipped),
        ("network", StageState::BudgetCapped),
    ] {
        r.timings.stages.push(StageExecution {
            stage: stage.into(),
            state,
            elapsed_ms: 0,
        });
    }
    let html = render_html(&r);
    for entry in [
        "Noisy|波动较大",
        "UNVERIFIED|未验证",
        "skip|跳过",
        "(capped)|（已达时限）",
    ] {
        assert!(html.contains(entry), "{entry}");
    }
    for reason in [
        UnavailReason::KernelUnexposed,
        UnavailReason::UnsupportedPlatform,
        UnavailReason::ReadFailed,
        UnavailReason::InvalidData,
        UnavailReason::CounterReset,
        UnavailReason::InsufficientSamples,
        UnavailReason::NoCpuQuota,
        UnavailReason::InsufficientMemory,
        UnavailReason::InsufficientDiskSpace,
        UnavailReason::BudgetExceeded,
        UnavailReason::NotApplicable,
    ] {
        r.stability.psi_cpu_some_pct = Metric::Unavailable(reason);
        let html = render_html(&r);
        let label = html
            .split_once("<th>System CPU PSI</th><td class=\"mono\">N/A (")
            .unwrap()
            .1
            .split_once(")</td>")
            .unwrap()
            .0;
        assert!(html.contains(&format!("{label}|")), "{reason:?}: {label}");
    }
}

#[test]
fn cards_use_singular_thread_and_omit_only_invalid_memory_readings() {
    let mut r = report();
    r.system.cpu.available_cpus.clear();
    r.cpu.threads_used = 1;
    for (copy, dram) in [
        (f64::INFINITY, 70.0),
        (42.0, f64::INFINITY),
        (f64::INFINITY, f64::INFINITY),
    ] {
        let m = r.memory.as_mut().unwrap();
        m.seq_copy_gbps = copy;
        m.dram_lat_ns = Some(dram);
        for card in [render_markdown_card(&r), render_bbcode_card(&r)] {
            assert!(card.contains(" · 1 thread · "));
            assert!(!card.contains("1 threads") && !card.contains("Copy N/A") && !card.contains("DRAM N/A"));
            assert_eq!(card.contains("Copy 42.0 GB/s"), copy.is_finite());
            assert_eq!(card.contains("DRAM 70.0 ns"), dram.is_finite());
        }
    }
}
