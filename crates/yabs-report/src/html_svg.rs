mod charts;
mod telemetry;

use crate::format::{
    cpu_score_text, cpu_topology, cpu_window_title, decimal, disk_fallback_prefix, disk_random_mix,
    escape_html, execution_phases, format_bw_mbps, format_bytes, format_duration_ms, format_iops,
    format_lat_ms, format_metric, format_threads, memory_bandwidth_scope, memory_latency,
    memory_latency_step, memory_region, memory_status, net_direction, net_note, net_region, net_status,
    network_mode, official_result_link, profile_badge, resolve_run_profile, show_network_throughput,
    thp_backing, valid_reading, virt_controls, virt_environment,
};
use std::fmt::Write;
use yabs_core::bench_model::{ReportV1, StageState, TelemetryPoint};
use yabs_core::envelope::IsolationMode;
use yabs_core::rating::{HealthStatus, SubScore};

const REPORT_TEMPLATE: &str = include_str!("templates/report.html");
const MAX_SVG_POINTS: usize = 120;

pub fn render_html(report: &ReportV1) -> String {
    let env = &report.envelope;
    let cpu = &report.cpu;
    let st = &report.stability;

    let privacy_badge = if env.redacted {
        "Privacy: Redacted"
    } else {
        "Privacy: Raw"
    };
    let iso_badge = match &env.isolation_mode {
        IsolationMode::StrictPinned { harness_cpu, .. } => format!("StrictPinned (CPU {harness_cpu})"),
        IsolationMode::LogicalSeparated { harness_cpu } => format!("LogicalSeparated (CPU {harness_cpu})"),
        IsolationMode::SharedCoreBestEffort { .. } => "Best effort".to_string(),
        IsolationMode::SharedLightweight { .. } => "SharedLightweight".to_string(),
    };

    let fmt_badge = |name: &str, sub: &SubScore| -> String {
        let class = match sub.health {
            HealthStatus::Pass => "status-pass",
            HealthStatus::Watch => "status-watch",
            HealthStatus::Warn => "status-warn",
            HealthStatus::Skip => "",
        };
        let label = if sub.health == HealthStatus::Skip {
            format!("{name}: SKIP")
        } else {
            format!("{name}: {} · {}", sub.grade.as_str(), sub.status_label())
        };
        format!(
            "<span class=\"score-badge {class}\">{}</span>",
            escape_html(&label)
        )
    };
    let sc = &report.verdict.scorecard;
    let mut warnings_html = format!(
        "<div class=\"scorecard\">{}{}{}{}</div>",
        fmt_badge("CPU", &sc.cpu),
        fmt_badge("MEM", &sc.memory),
        fmt_badge("DISK", &sc.disk),
        fmt_badge("NET", &sc.network),
    );
    if !report.verdict.warnings.is_empty()
        || !report.verdict.watches.is_empty()
        || !report.verdict.notes.is_empty()
    {
        warnings_html.push_str("<ul class=\"warn-list\">");
        for w in &report.verdict.warnings {
            let _ = write!(
                warnings_html,
                "<li class=\"status-warn\"><strong>[WARN]</strong> {}</li>",
                escape_html(w)
            );
        }
        for w in &report.verdict.watches {
            let _ = write!(
                warnings_html,
                "<li class=\"status-watch\"><strong>[WATCH]</strong> {}</li>",
                escape_html(w)
            );
        }
        for note in &report.verdict.notes {
            let _ = write!(
                warnings_html,
                "<li class=\"status-note\"><strong>[NOTE]</strong> {}</li>",
                escape_html(note)
            );
        }
        warnings_html.push_str("</ul>");
    }

    let svg_telemetry = telemetry::render(report);
    let svg_radar = render_radar_svg(report);
    let mem_section = render_memory_html(report);
    let disk_section = render_disk_html(report);
    let net_section = render_net_html(report);
    let env_rows = render_envelope_rows(report);
    let disk_skipped = report.disk.blocks.is_empty()
        && (report.preflight.skip_disk
            || report.disk.queue_depth == "skipped"
            || report.timings.stage_state("disk") == Some(StageState::Skipped)
            || report
                .disk
                .skipped_reason
                .as_deref()
                .is_some_and(|reason| reason.starts_with("skipped")));
    let profile_badge = profile_badge(report, &resolve_run_profile(report), true);
    let multi_capped = report.multi_core_capped();
    let single_capped = report.cpu_budget_capped() && cpu.single_core_score <= 0.0;
    let multi_label = if multi_capped {
        cpu.score_label.clone()
    } else {
        format!("{}T · {}", cpu.threads_used, cpu.score_label)
    };
    let single_kpi = render_kpi(
        &format!("Single-Core ({})", cpu.score_label),
        &[("", cpu_score_text(cpu.single_core_score, single_capped, 1))],
    );
    let multi_kpi = render_kpi(
        &format!("Multi-Core ({multi_label})"),
        &[("", cpu_score_text(cpu.multi_core_score, multi_capped, 1))],
    );
    let steal_kpi = render_kpi(
        "Avg / P95 CPU %Steal",
        &[("Avg", pct(st.avg_steal_pct)), ("P95", pct(st.p95_steal_pct))],
    );
    // A negative decay is a legitimate improvement.
    let decay = format_metric(cpu.burst_to_sustained_decay_pct, true, |v| {
        if v.is_finite() {
            format!("{v:.1}%")
        } else {
            "N/A".into()
        }
    });
    let decay_kpi = render_kpi("Burst → Sustained Decay", &[("", decay)]);
    let floor_kpi = render_kpi(
        "Throughput floor below P50",
        &[("", pct(st.sustained_p95_floor_drop_pct))],
    );
    let result_link = cpu.result_url.as_deref().map_or_else(String::new, |url| {
        format!(
            "<p data-ui>Official Geekbench result · {}</p>",
            official_result_link(url)
        )
    });
    let cpu_kernels = render_cpu_kernels(cpu);
    let mut preflight_notes = String::new();
    if !report.preflight.notes.is_empty() {
        preflight_notes.push_str("<section class=\"card\"><h2>Preflight notes</h2><ul>");
        for note in &report.preflight.notes {
            let _ = write!(preflight_notes, "<li>{}</li>", escape_html(note));
        }
        preflight_notes.push_str("</ul></section>");
    }

    let system = &report.system;
    let [ram, free, _] = crate::format::ram_capacity(system);
    let [disk, avail, _] = crate::format::workdir_capacity(system);
    let environment = virt_environment(&system.virt, false)
        .into_iter()
        .map(|(_, v)| v)
        .filter(|v| !v.is_empty() && v != "None detected" && v != "N/A")
        .collect::<Vec<_>>()
        .join(" · ");
    let mut facts = String::new();
    for (name, value) in [
        (
            "Processor",
            format!("{} · {}", system.cpu.model_name, cpu_topology(system)),
        ),
        (
            "Operating system",
            format!("{} · {} · {}", system.distro, env.kernel_release, env.arch),
        ),
        ("Virtualization", environment),
        ("Memory", format!("{ram} · {free} available")),
        (
            "Storage",
            if disk == "N/A" {
                format!("{avail} free")
            } else {
                format!("{disk} · {avail} free")
            },
        ),
    ] {
        if !value.is_empty() {
            let ui = if matches!(name, "Memory" | "Storage") {
                " data-ui"
            } else {
                ""
            };
            let _ = write!(
                facts,
                "<div><dt>{name}</dt><dd{ui}>{}</dd></div>",
                escape_html(&value)
            );
        }
    }
    let mut disk_html = String::new();
    if disk_skipped {
        let _ = write!(
            disk_html,
            "<details><summary>Disk I/O · SKIPPED</summary>{disk_section}</details>"
        );
    } else {
        let disk = &report.disk;
        let _ = write!(
            disk_html,
            r#"<section class="card"><h2>Disk I/O</h2><p data-ui>{} · {} · System I/O PSI {} (during disk test)"#,
            escape_html(disk.result_engine()),
            escape_html(&disk.queue_depth),
            escape_html(&pct(disk.psi_io_some_pct)),
        );
        if let Some(reason) = &disk.engine_fallback_reason {
            // Only direct text nodes of data-ui are localized. Keep OS diagnostics verbatim.
            let reason = escape_html(reason);
            if let Some(prefix) = disk_fallback_prefix(disk) {
                let _ = write!(disk_html, " · {prefix} (<span>{reason}</span>)");
            } else {
                let _ = write!(disk_html, " · <span>{reason}</span>");
            }
        }
        let _ = write!(disk_html, "</p>{disk_section}</section>");
    }
    let net_html = if report.network.offline_skipped {
        format!("<details><summary>Network · SKIPPED</summary>{net_section}</details>")
    } else if !net_section.is_empty() {
        format!(r#"<section class="card"><h2>Network</h2>{net_section}</section>"#)
    } else {
        String::new()
    };
    let mut plots = String::new();
    if !svg_telemetry.is_empty() {
        let _ = write!(plots, "<div>{svg_telemetry}</div>");
    }
    plots.push_str(&charts::kernels(cpu));
    let plot = charts::grid(plots);
    render_template(&[
        ("FACTS", &facts),
        (
            "MARKDOWN",
            &escape_html(&crate::cards::render_markdown_card(report)),
        ),
        ("BBCODE", &escape_html(&crate::cards::render_bbcode_card(report))),
        ("SCRIPT", include_str!("templates/report.js")),
        ("TITLE_SUFFIX", &escape_html(&env.timestamp_utc)),
        ("PROFILE_BADGE", &escape_html(&profile_badge)),
        ("TOOL_VERSION", &escape_html(&env.tool_version)),
        ("TIMESTAMP_UTC", &escape_html(&env.timestamp_utc)),
        ("MODE_BADGE", network_mode(report)),
        ("PRIVACY_BADGE", privacy_badge),
        ("ISOLATION_BADGE", &escape_html(&iso_badge)),
        (
            "VERDICT_CLASS",
            if report.verdict.downgraded {
                "downgraded"
            } else {
                ""
            },
        ),
        ("VERDICT_TITLE", &escape_html(&report.verdict.final_title)),
        ("TIER_NAME", &escape_html(&report.verdict.tier_name)),
        ("RECOMMENDED_USES", &escape_html(&report.verdict.recommended_uses)),
        ("WARNINGS_HTML", &warnings_html),
        ("PREFLIGHT_NOTES", &preflight_notes),
        ("CPU_WINDOW_TITLE", &escape_html(&cpu_window_title(report))),
        ("CPU_RESULT_LINK", &result_link),
        ("CPU_KERNELS", &cpu_kernels),
        ("SINGLE_KPI", &single_kpi),
        ("MULTI_KPI", &multi_kpi),
        ("STEAL_KPI", &steal_kpi),
        ("DECAY_KPI", &decay_kpi),
        ("FLOOR_KPI", &floor_kpi),
        ("SVG_TELEMETRY", &plot),
        ("SVG_RADAR", &svg_radar),
        ("MEMORY_SECTION", &mem_section),
        ("DISK_SECTION", &disk_html),
        ("NET_SECTION", &net_html),
        ("ENVELOPE_ROWS", &env_rows),
    ])
}

fn render_cpu_kernels(cpu: &yabs_core::bench_model::CpuBenchResult) -> String {
    let mut html = String::new();
    if let Some(scores) = &cpu.subscores {
        let _ = write!(
            html,
            "<p>{}</p>",
            escape_html(&crate::format::cpu_subscores(scores))
        );
    }
    if cpu.kernels.is_empty() {
        return html;
    }
    let multi_label = if cpu.threads_used == 1 { "1T" } else { "MC" };
    let _ = write!(
        html,
        r#"<details><summary>Kernel measurements</summary><div class="table-scroll"><table aria-label="CPU kernel details"><thead><tr><th>Kernel</th><th>Category</th><th class="num">SC score</th><th class="num">{multi_label} score</th><th class="num">Scaling</th><th class="num">SC ops/s</th><th class="num">{multi_label} ops/s</th></tr></thead><tbody>"#
    );
    for kernel in &cpu.kernels {
        let reading = |value: Option<f64>| value.map_or_else(|| "—".into(), |value| decimal(value, 1));
        let scaling = kernel
            .multi_score
            .filter(|_| cpu.threads_used > 1 && kernel.single_score > 0.0)
            .map(|v| v / kernel.single_score)
            .filter(valid_reading)
            .map_or_else(|| "--".into(), |value| format!("{value:.2}x"));
        let _ = write!(
            html,
            r#"<tr><td>{}</td><td>{}</td><td class="num">{}</td><td class="num">{}</td><td class="num">{scaling}</td><td class="num">{}</td><td class="num">{}</td></tr>"#,
            escape_html(&kernel.id),
            kernel.category.short_label(),
            reading(Some(kernel.single_score)),
            reading(kernel.multi_score),
            reading(Some(kernel.single_ops_per_sec)),
            reading(kernel.multi_ops_per_sec)
        );
    }
    html.push_str("</tbody></table></div></details>");
    html
}

fn render_template(values: &[(&str, &str)]) -> String {
    let mut html = String::with_capacity(REPORT_TEMPLATE.len());
    let mut template = REPORT_TEMPLATE;
    // Only interpret slots in the static template. Inserted text can contain
    // arbitrary braces, including the names of slots filled with HTML or SVG.
    while let Some((literal, slot)) = template.split_once("{{") {
        let Some((key, rest)) = slot.split_once("}}") else {
            break;
        };
        html.push_str(literal);
        if key == "ZH" {
            // The catalog follows the English page and both allowlisted cards.
            // Ship only relevant labels. Never derive translation keys from report data.
            let mut catalog = String::new();
            for entry in include_str!("templates/zh.txt").lines() {
                let (en, _) = entry.split_once('|').expect("English|Chinese label");
                if html.contains(&escape_html(en)) {
                    catalog.push_str(entry);
                    catalog.push('\n');
                }
            }
            html.push_str(&escape_html(&catalog));
        } else if let Some((_, value)) = values.iter().find(|(name, _)| *name == key) {
            html.push_str(value);
        }
        template = rest;
    }
    html.push_str(template);
    html
}

fn render_kpi(label: &str, readings: &[(&str, String)]) -> String {
    let mut values = Vec::with_capacity(readings.len());
    let mut reasons = Vec::new();
    for (name, reading) in readings {
        // Keep the formatter's reason vocabulary while separating it from the value.
        if let Some(reason) = reading
            .strip_prefix("N/A (")
            .and_then(|tail| tail.strip_suffix(')'))
        {
            values.push("N/A");
            reasons.push((*name, reason));
        } else {
            values.push(reading.as_str());
        }
    }
    let detail = match reasons.as_slice() {
        [] => String::new(),
        [(_, first), rest @ ..]
            if reasons.len() == readings.len() && rest.iter().all(|(_, reason)| reason == first) =>
        {
            escape_html(first)
        }
        reasons => reasons
            .iter()
            .map(|(name, reason)| escape_html(&format!("{name}: {reason}")))
            .collect::<Vec<_>>()
            .join(" · "),
    };
    let value_style = if values.contains(&"N/A") {
        " kpi-val--text"
    } else if readings.len() > 1 {
        " kpi-val--pair"
    } else {
        ""
    };
    let detail = if detail.is_empty() {
        String::new()
    } else {
        format!("<span class=\"kpi-detail\"> · {detail}</span>")
    };
    format!(
        "<div class=\"kpi-stat\"><div class=\"kpi-val{value_style}\">{}</div><div class=\"kpi-label\">{}{detail}</div></div>",
        escape_html(&values.join(" / ")),
        escape_html(label),
    )
}

fn pct(metric: yabs_core::metric::Metric<f64>) -> String {
    format_metric(metric, true, |v| {
        format_optional_number(Some(v), |v| format!("{v:.1}%"))
    })
}

fn format_optional_number(value: Option<f64>, format: impl FnOnce(f64) -> String) -> String {
    value.filter(valid_reading).map_or_else(|| "N/A".into(), format)
}

fn downsample_telemetry(series: &[TelemetryPoint]) -> Vec<(u64, Option<f64>, Option<f64>)> {
    let len = series.len();
    let points = len.min(MAX_SVG_POINTS);
    (0..points)
        .map(|i| {
            let window = &series[i * len / points..(i + 1) * len / points];
            let peak_steal = window
                .iter()
                .filter_map(|p| {
                    p.peak_steal_pct
                        .filter(valid_reading)
                        .or_else(|| p.steal_pct.value().filter(valid_reading))
                })
                .reduce(f64::max);
            let (mean, interval) = window
                .iter()
                .filter_map(|p| {
                    p.ops_score
                        .value()
                        .filter(valid_reading)
                        .map(|ops| (ops, p.interval_us.max(1) as f64))
                })
                // Updating the weighted mean avoids overflow in ops * us.
                .fold((0.0, 0.0), |(mean, interval), (ops, us)| {
                    (mean + (ops - mean) * (us / (interval + us)), interval + us)
                });
            (
                window.last().unwrap().elapsed_ms,
                peak_steal,
                (interval > 0.0).then_some(mean),
            )
        })
        .collect()
}

fn render_radar_svg(report: &ReportV1) -> String {
    let Some(scaling) = report
        .cpu
        .scaling()
        .filter(|v| !report.multi_core_capped() && v.is_finite() && *v > 0.0)
    else {
        return "<p>Capability profile requires a completed multi-worker CPU measurement.</p>".into();
    };
    let cx = 200.0f64;
    let cy = 112.0f64;
    let radius = 78.0f64;

    let sc_norm = (report.cpu.single_core_score / 2800.0).clamp(0.08, 1.0);
    let mc_eff = (scaling / report.cpu.threads_used as f64).clamp(0.1, 1.0);
    let cpu_health = report.verdict.scorecard.cpu.health;
    let stab_norm = match cpu_health {
        HealthStatus::Pass => 1.0,
        HealthStatus::Watch => 0.6,
        HealthStatus::Warn => 0.2,
        HealthStatus::Skip => 0.0,
    };
    let Some(disk_4k) = report
        .disk
        .blocks
        .iter()
        .find(|b| b.block_size == "4K")
        .filter(|b| {
            report.disk.direct_io_effective
                && valid_reading(&b.read_iops)
                && valid_reading(&b.write_iops)
                && (b.read_iops + b.write_iops).is_finite()
                && report.cpu.single_core_score > 0.0
                && report.cpu.threads_used > 1
                && report.cpu.single_core_score.is_finite()
        })
    else {
        return "<p>Capability profile requires a direct 4K disk result.</p>".to_string();
    };
    let disk_norm = ((disk_4k.read_iops + disk_4k.write_iops) / 40_000.0).clamp(0.0, 1.0);

    let p_top = (cx, cy - radius * sc_norm);
    let p_right = (cx + radius * stab_norm, cy);
    let p_bottom = (cx, cy + radius * disk_norm);
    let p_left = (cx - radius * mc_eff, cy);

    let poly = format!(
        "{:.1},{:.1} {:.1},{:.1} {:.1},{:.1} {:.1},{:.1}",
        p_top.0, p_top.1, p_right.0, p_right.1, p_bottom.0, p_bottom.1, p_left.0, p_left.1
    );

    let mut rings = String::new();
    for step in [0.33, 0.66, 1.0] {
        let r = radius * step;
        let _ = write!(
            rings,
            "<polygon points=\"{cx:.1},{t:.1} {ri:.1},{cy:.1} {cx:.1},{bo:.1} {le:.1},{cy:.1}\" fill=\"none\" stroke=\"var(--axis)\" stroke-width=\"1\"/>",
            t = cy - r,
            ri = cx + r,
            bo = cy + r,
            le = cx - r
        );
    }

    format!(
        "<svg viewBox=\"0 0 400 220\" role=\"img\" aria-label=\"Capability Radar\">\
         {rings}\
         <line x1=\"{cx}\" y1=\"{t}\" x2=\"{cx}\" y2=\"{bo}\" stroke=\"var(--axis)\" stroke-width=\"1\"/>\
         <line x1=\"{le}\" y1=\"{cy}\" x2=\"{ri}\" y2=\"{cy}\" stroke=\"var(--axis)\" stroke-width=\"1\"/>\
         <polygon points=\"{poly}\" fill=\"var(--b)\" fill-opacity=\"0.32\" stroke=\"var(--b)\" stroke-width=\"2.2\"/>\
         <text x=\"{cx}\" y=\"20\" text-anchor=\"middle\" fill=\"var(--muted)\" font-size=\"11\">Single-Core ({sc:.0}%)</text>\
         <text x=\"378\" y=\"64\" text-anchor=\"end\" fill=\"var(--muted)\" font-size=\"11\">CPU health ({health})</text>\
         <text x=\"{cx}\" y=\"212\" text-anchor=\"middle\" fill=\"var(--muted)\" font-size=\"11\">4K Disk I/O ({dk:.0}%)</text>\
         <text x=\"22\" y=\"64\" text-anchor=\"start\" fill=\"var(--muted)\" font-size=\"11\">MC Scaling ({mc:.0}%)</text>\
         </svg>",
        t = cy - radius,
        bo = cy + radius,
        le = cx - radius,
        ri = cx + radius,
        sc = sc_norm * 100.0,
        health = cpu_health.as_str(),
        dk = disk_norm * 100.0,
        mc = mc_eff * 100.0
    )
}

fn render_memory_html(report: &ReportV1) -> String {
    let Some(mem) = &report.memory else {
        return String::new();
    };
    let mut body = String::from("<section class=\"card\"><h2>Memory bandwidth and working-set latency</h2>");
    if let Some(reason) = memory_status(report) {
        let _ = write!(body, "<p class=\"mono\">{}</p>", escape_html(reason));
    } else {
        let _ = write!(
            body,
            "<p data-ui>{} · {} per array · {}</p>",
            format_threads(mem.threads_used),
            mem.method.as_ref().map_or_else(
                || format!("{} MiB", mem.buffer_mb),
                |method| format_bytes(method.bytes_per_bandwidth_array)
            ),
            memory_bandwidth_scope(mem.l3_bypassed),
        );
    }
    body.push_str(&charts::memory(mem, memory_status(report).is_none()));
    if let Some(method) = &mem.method {
        let _ = write!(
            body,
            "<p data-ui>Allocation budget {} · Array target {} · DRAM target {}</p>",
            format_bytes(method.allocation_budget_bytes),
            method
                .bandwidth_target_array_bytes
                .map_or_else(|| "N/A".into(), format_bytes),
            format_bytes(method.dram_target_bytes)
        );
        if !method.latency.is_empty() {
            body.push_str("<details><summary>Latency samples and huge pages</summary><table class=\"latency\"><thead><tr><th>Region</th><th>Working set</th><th>Median latency (range)</th><th>THP advice</th><th>PMD THP backing</th><th>Latency step</th></tr></thead><tbody>");
            for (index, sample) in method.latency.iter().enumerate() {
                let advice = format_metric(sample.thp_advice, true, |applied| {
                    if applied { "accepted" } else { "rejected" }.into()
                });
                let change = memory_latency_step(method, index).unwrap_or_else(|| "—".into());
                let _ = write!(
                    body,
                    "<tr><td>{}</td><td>{}</td><td>{} ns ({}–{})</td><td>{}</td><td>{}</td><td>{}</td></tr>",
                    memory_region(method.latency_region(sample)),
                    format_bytes(sample.working_set_bytes),
                    decimal(sample.latency_ns, 2),
                    decimal(sample.min_latency_ns, 2),
                    decimal(sample.max_latency_ns, 2),
                    advice,
                    thp_backing(sample),
                    change
                );
            }
            body.push_str("</tbody></table></details>");
        }
    }
    body.push_str("</section>");
    body
}

fn render_disk_html(report: &ReportV1) -> String {
    let mut s = String::new();
    let disk = &report.disk;
    if let Some(reason) = &disk.skipped_reason {
        let _ = write!(s, "<p>{}</p>", escape_html(reason));
    }
    if !disk.blocks.is_empty() || !disk.latency_4k.is_empty() {
        let direct = if disk.direct_io_effective { "ON" } else { "OFF" };
        let _ = write!(s, "<strong>Direct-IO {direct}</strong>");
    }
    if let Some(mix) = disk_random_mix(&report.disk) {
        let _ = write!(s, "<p data-ui>Profile · {mix}</p>");
    }
    let mut evidence = crate::format::disk_write_evidence(disk, None);
    if disk.host_cache_suspected.is_some() {
        evidence.retain(|item| !item.starts_with("Host cache "));
    }
    if !evidence.is_empty() {
        let _ = write!(
            s,
            "<p data-ui>Write evidence · {}</p>",
            escape_html(&evidence.join(" · "))
        );
    }
    if let Some(suspected) = disk.host_cache_suspected {
        let (status, label) = if suspected {
            ("watch", "Host cache suspected")
        } else if disk.host_cache_signals.as_ref().is_some_and(|v| !v.is_empty()) {
            ("note", "Host cache unconfirmed")
        } else {
            ("pass", "No host cache evidence")
        };
        let _ = write!(s, r#"<span class="score-badge status-{status}">{label}</span>"#);
    }
    if let Some(signals) = &disk.host_cache_signals {
        for signal in signals {
            let _ = write!(s, "<p>{}</p>", escape_html(signal));
        }
    }
    if let Some(idle) = report.disk.idle_io_psi_pct {
        let baseline = pct(idle);
        let during = pct(report.disk.psi_io_some_pct);
        let _ = write!(
            s,
            "<p data-ui>Idle I/O PSI {} · During disk test {}</p>",
            escape_html(&baseline),
            escape_html(&during)
        );
    }
    s.push_str(&charts::disk(report));
    if !disk.blocks.is_empty() {
        s.push_str("<details><summary>Block measurements</summary><table><thead><tr><th>Block/QD</th><th class=\"num\">Read BW (IOPS)</th><th class=\"num\">Write BW (IOPS)</th><th class=\"num\">Total (IOPS)</th><th class=\"num\">P50 Lat</th><th class=\"num\">P99 Lat</th></tr></thead><tbody>");
        let both = |a: f64, b: f64| (valid_reading(&a) && valid_reading(&b)).then_some(a + b);
        for b in &report.disk.blocks {
            let _ = write!(
            s,
            "<tr><td class=\"mono\">{}</td><td class=\"num\">{} ({})</td><td class=\"num\">{} ({})</td><td class=\"num\">{} ({})</td><td class=\"num\">{}</td><td class=\"num\">{}</td></tr>",
            escape_html(&crate::format::disk_workload(b)),
            format_optional_number(Some(b.read_bw_mbps), format_bw_mbps),
            format_optional_number(Some(b.read_iops), format_iops),
            format_optional_number(Some(b.write_bw_mbps), format_bw_mbps),
            format_optional_number(Some(b.write_iops), format_iops),
            format_optional_number(both(b.read_bw_mbps, b.write_bw_mbps), format_bw_mbps),
            format_optional_number(both(b.read_iops, b.write_iops), format_iops),
            format_optional_number(Some(b.latency_p50_ms), format_lat_ms),
            format_optional_number(Some(b.latency_p99_ms), format_lat_ms)
        );
        }
        s.push_str("</tbody></table></details>");
    }
    if !report.disk.latency_4k.is_empty() {
        if let Some(qd1) = report.disk.latency_4k.iter().find(|probe| probe.iodepth == 1) {
            let _ = write!(
                s,
                "<p>4K QD1 P99: {}</p>",
                format_optional_number(Some(qd1.p99_ms), format_lat_ms)
            );
        }
        s.push_str("<p data-ui>Direct 4K response (low queue depth)</p><table><thead><tr><th>QD</th><th>P50</th><th>P99</th><th>Operations</th></tr></thead><tbody>");
        for probe in &report.disk.latency_4k {
            let _ = write!(
                s,
                "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
                probe.iodepth,
                format_optional_number(Some(probe.p50_ms), format_lat_ms),
                format_optional_number(Some(probe.p99_ms), format_lat_ms),
                probe.operations
            );
        }
        s.push_str("</tbody></table>");
    }

    s
}

fn render_net_html(report: &ReportV1) -> String {
    if report.network.offline_skipped {
        return "<p data-ui class=\"mono\">Offline-first policy active: zero external network requests executed.</p>"
            .to_string();
    }
    let throughput = show_network_throughput(&report.network);
    let mut s = charts::network(&report.network);
    if !report.network.nodes.is_empty() {
        s.push_str("<details><summary>Node measurements</summary>");
        s.push_str(if throughput {
            "<table class=\"nodes\"><thead><tr><th>Region</th><th>Provider</th><th>IP</th><th class=\"num\">Send</th><th class=\"num\">Recv</th><th class=\"num\">Retr(S/R)</th><th class=\"num\">RTT</th><th>Status</th></tr></thead><tbody>"
    } else {
            "<table class=\"nodes\"><thead><tr><th>Region</th><th>Provider</th><th>Endpoint</th><th>IP</th><th class=\"num\">TCP RTT</th><th>Status</th></tr></thead><tbody>"
    });
        for n in &report.network.nodes {
            let rtt = n
                .rtt_ms
                .filter(valid_reading)
                .map(|v| format!("{v:.1} ms"))
                .unwrap_or_else(|| "--".to_string());
            if throughput {
                let retr = crate::format::net_retransmits(n);
                let _ = write!(
                s,
                "<tr><td>{}</td><td>{}</td><td>{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td>{}</td></tr>",
                escape_html(net_region(n)),
                escape_html(&n.provider),
                crate::format::net_ip_label(n),
                net_direction(n, n.send_mbps.filter(valid_reading), n.send_failure),
                net_direction(n, n.recv_mbps.filter(valid_reading), n.recv_failure),
                retr,
                rtt,
                escape_html(net_status(n))
            );
            } else {
                let _ = write!(
                s,
                "<tr><td>{}</td><td>{}</td><td class=\"mono\">{}</td><td>{}</td><td class=\"num\">{}</td><td>{}</td></tr>",
                escape_html(net_region(n)),
                escape_html(&n.provider),
                escape_html(&n.host),
                crate::format::net_ip_label(n),
                rtt,
                escape_html(net_status(n))
            );
            }
        }
        s.push_str("</tbody></table></details>");
    }
    if let Some(note) = net_note(&report.network) {
        let _ = write!(s, "<p>{}</p>", escape_html(note));
    }
    s
}

fn render_envelope_rows(report: &ReportV1) -> String {
    use crate::format::{cpu_reference_frequency, load_average, ram_capacity, uptime, workdir_capacity};
    let e = &report.envelope;
    let s = &report.system;
    let t = &report.timings;
    let timing_summary = if t.total_ms > 0 {
        let [pre, cpu, mem, disk, net] = execution_phases(report);
        format!(
            "Total {} (Preflight {pre}, CPU {cpu}, Mem {mem}, Disk {disk}, Net {net})",
            format_duration_ms(t.total_ms),
        )
    } else {
        "unavailable".to_string()
    };

    let [total_ram, available_ram, swap] = ram_capacity(s);
    let [disk_total, disk_free, filesystem] = workdir_capacity(s);
    let mut rows: Vec<(&str, String)> = vec![
        ("Binary SHA256", e.binary_sha256.clone()),
        ("PRNG Seed", format!("{:#010x}", e.prng_seed)),
        ("Kernel / Arch", format!("{} ({})", e.kernel_release, e.arch)),
        ("Distro", s.distro.clone()),
        (
            "Host / Primary IP",
            if e.redacted {
                "Redacted".into()
            } else {
                format!(
                    "{} / {}",
                    s.host.hostname,
                    s.host.primary_ip.as_deref().unwrap_or("none")
                )
            },
        ),
        (
            "Cgroup CPU Quota",
            match e.cgroup_cpu_quota {
                Some(q) => format_optional_number(Some(q), |q| format!("{q:.2} vCPU")),
                None if s.virt.cpu_quota_unlimited() => "unlimited".into(),
                None => "N/A".into(),
            },
        ),
        ("CPU model", s.cpu.model_name.clone()),
        ("CPU topology", cpu_topology(s)),
        (
            "Reference frequency",
            cpu_reference_frequency(&s.cpu).unwrap_or_else(|| "N/A".into()),
        ),
        (
            "Virtualization extensions",
            if s.cpu.virt_extensions {
                "reported"
            } else {
                "not reported"
            }
            .into(),
        ),
        (
            "CPU variance",
            format!(
                "Single CV {} · Multi CV {} · Confidence: {}",
                format_optional_number(report.cpu.sc_cv_pct, |v| format!("{v:.1}%")),
                format_optional_number(report.cpu.mc_cv_pct, |v| format!("{v:.1}%")),
                report
                    .cpu
                    .confidence
                    .map_or("N/A", yabs_core::bench_model::Confidence::as_str)
            ),
        ),
        (
            "Effective Avail RAM",
            crate::format::format_available_memory(s.memory.effective_available_bytes),
        ),
        ("Total RAM", total_ram),
        ("Avail RAM", available_ram),
        ("Swap", swap),
        (
            "Disk workdir",
            format!("Total {disk_total} · Avail {disk_free} · FS {filesystem}"),
        ),
        ("Uptime", uptime(s)),
        ("Load (1/5/15m)", load_average(s)),
        ("Effective CPUset", e.cpuset_effective.clone()),
        ("Scaling Governor", e.scaling_governor.clone()),
        ("Mitigations Summary", s.cpu.mitigations_summary.clone()),
        ("Mitigations Digest", e.cpu_mitigations_hash.clone()),
        (
            "Observer Overhead",
            format_metric(e.observer_cpu_overhead_pct, true, |v| {
                format_optional_number(Some(v), |v| format!("{v:.4}%"))
            }),
        ),
        (
            "Memory Bench",
            match (&report.memory, memory_status(report)) {
                (_, Some(reason)) => reason.into(),
                (Some(m), None) => format!(
                    "R {} / W {} / C {} GB/s | L1 {} / L2 {} / L3 {} / DRAM {}",
                    decimal(m.seq_read_gbps, 2),
                    decimal(m.seq_write_gbps, 2),
                    decimal(m.seq_copy_gbps, 2),
                    memory_latency(m.l1_lat_ns),
                    memory_latency(m.l2_lat_ns),
                    memory_latency(m.l3_lat_ns),
                    memory_latency(m.dram_lat_ns)
                ),
                _ => "skipped".to_string(),
            },
        ),
        ("Stage Timings", timing_summary),
        (
            "External Tools",
            if e.external_tools.is_empty() {
                "none (built-in only)".to_string()
            } else {
                e.external_tools
                    .iter()
                    .map(|t| format!("{} [{} sha256:{}]", t.name, t.source, t.sha256))
                    .collect::<Vec<_>>()
                    .join("; ")
            },
        ),
    ];
    if s.os.as_deref() == Some("linux") {
        rows.extend([
            ("System CPU PSI", pct(report.stability.psi_cpu_some_pct)),
            ("System Mem PSI", pct(report.stability.psi_mem_some_pct)),
            ("System I/O PSI", pct(report.stability.psi_io_some_pct)),
        ]);
        if !e.redacted {
            rows.push((
                "DMI identity",
                format!(
                    "UUID {} · Serial {}",
                    s.host.product_uuid.as_deref().unwrap_or("N/A"),
                    s.host.bios_serial.as_deref().unwrap_or("N/A")
                ),
            ));
        }
    }
    if let Some(busy) = report
        .stability
        .bench_other_cpu_busy_pct
        .filter(|v| v.is_finite() && *v >= 0.0)
    {
        rows.push(("Bench other CPU", format!("{busy:.1}%")));
    }
    if let Some(ratio) = report
        .cpu
        .scaling()
        .filter(|v| !report.multi_core_capped() && valid_reading(v))
    {
        rows.push(("CPU scaling", format!("{ratio:.2}x")));
    }
    rows.extend(
        t.stages
            .iter()
            .filter(|stage| stage.state == StageState::BudgetCapped)
            .map(|stage| {
                (
                    "Wall-clock cap",
                    format!(
                        "{} {} (capped)",
                        stage.stage,
                        format_duration_ms(stage.elapsed_ms)
                    ),
                )
            }),
    );
    rows.extend([
        ("Report Schema", report.schema_version.clone()),
        ("Suite Revision", report.suite_revision.to_string()),
        (
            "Clocksource",
            format_metric(s.clocksource.clone(), true, |value| value),
        ),
    ]);
    rows.extend(virt_environment(&s.virt, true));
    rows.extend(virt_controls(&s.virt));
    rows.extend(
        s.cpu
            .mitigations
            .iter()
            .map(|(name, status)| ("Kernel Mitigation", format!("{name} · {status}"))),
    );
    if let Some(method) = &report.cpu.method {
        rows.extend([
            (
                "CPU Single Warm-up / Measured",
                format!(
                    "{} / {}",
                    format_duration_ms(method.single_warmup_ms),
                    format_duration_ms(method.single_window_ms)
                ),
            ),
            (
                "CPU Multi Warm-up / Measured",
                format!(
                    "{} / {}",
                    format_duration_ms(method.multi_warmup_ms),
                    format_duration_ms(method.multi_window_ms)
                ),
            ),
        ]);
    }
    let mut html = String::new();
    for (k, v) in rows {
        // Keep free-form host fields out of the UI translation scope.
        let ui = match k {
            "Virtualization extensions"
            | "CPU variance"
            | "Stage Timings"
            | "Balloon driver"
            | "Balloon bytes"
            | "KSM scanning"
            | "KSM sharing pages"
            | "Cgroup periods"
            | "Cgroup CPU Quota"
            | "Observer Overhead"
            | "System CPU PSI"
            | "System Mem PSI"
            | "System I/O PSI" => " data-values",
            "Host / Primary IP" if e.redacted => " data-values",
            "External Tools" if e.external_tools.is_empty() => " data-values",
            _ => "",
        };
        let _ = write!(
            html,
            "<tr{ui}><th>{}</th><td class=\"mono\">{}</td></tr>",
            escape_html(k),
            escape_html(&v)
        );
    }
    html
}

#[cfg(test)]
mod tests {
    use super::*;
    use yabs_core::metric::Metric;

    #[test]
    fn telemetry_svg_contains_threshold_and_downsamples_long_runs() {
        let mut pts = Vec::new();
        for i in 0..1205 {
            pts.push(TelemetryPoint {
                elapsed_ms: (i + 1) * 1000,
                interval_us: 1_000_000,
                steal_pct: Metric::Measured(if i == 500 { 14.0 } else { 0.5 }),
                ops_score: Metric::Measured(1800.0),
                avg_freq_mhz: Metric::Measured(2800),
                cgroup_throttled_ms: Metric::Measured(0.0),
                ..Default::default()
            });
        }
        let svg = telemetry::plot(&downsample_telemetry(&pts), pts.len(), None);
        assert!(svg.contains("<svg"));
        assert!(svg.contains("5% Steal Threshold"));
        assert!(svg.contains("Samples: 1205"));
        assert_eq!(svg.matches("<rect ").count(), MAX_SVG_POINTS);
        assert!(!svg.contains("http://") && !svg.contains("https://"));
    }
}
