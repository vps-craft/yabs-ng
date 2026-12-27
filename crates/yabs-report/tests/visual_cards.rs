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
