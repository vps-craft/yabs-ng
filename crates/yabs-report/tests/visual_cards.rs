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
