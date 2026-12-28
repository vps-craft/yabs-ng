//! Public cards are a projection, never a redaction of a rendered report.
//! Only numeric observations, enum labels and fixed vocabulary may leave here.
use crate::format::{decimal, format_bytes, format_threads, memory_status, valid_reading};
use std::fmt::Write;
use yabs_core::bench_model::ReportV1;
use yabs_core::rating::{HealthStatus, SubScore, Tier};

pub fn render_markdown_card(report: &ReportV1) -> String {
    card(report, false)
}

pub fn render_bbcode_card(report: &ReportV1) -> String {
    card(report, true)
}

fn reading(value: Option<f64>, unit: &str) -> String {
    value
        .filter(valid_reading)
        .map_or_else(|| "N/A".into(), |n| format!("{}{unit}", decimal(n, 1)))
}

fn measurements(report: &ReportV1) -> [String; 4] {
    let c = &report.cpu;
    let scale = c
        .effective_score_scale()
        .geekbench_label()
        .unwrap_or("Native Index");
    let single = reading((c.single_core_score > 0.0).then_some(c.single_core_score), "");
    let multi = reading(
        (!report.multi_core_capped() && c.multi_core_score > 0.0).then_some(c.multi_core_score),
        "",
    );
    let cpu = format!("{scale} SC {single} / MC {multi}");
    let mut mem = Vec::new();
    if let Some(m) = &report.memory {
        if memory_status(report).is_none() && valid_reading(&m.seq_copy_gbps) && m.seq_copy_gbps > 0.0 {
            mem.push(format!("Copy {}", reading(Some(m.seq_copy_gbps), " GB/s")));
        }
        if let Some(ns) = m.dram_lat_ns.filter(|v| valid_reading(v) && *v > 0.0) {
            mem.push(format!("DRAM {}", reading(Some(ns), " ns")));
        }
    }
    let mut disk = Vec::new();
    if let Some(b) = report.disk.blocks.iter().find(|b| b.block_size == "4K") {
        disk.push(format!(
            "4K {}",
            reading(
                (b.read_iops >= 0.0 && b.write_iops >= 0.0).then_some((b.read_iops + b.write_iops) / 1000.0),
                "k IOPS"
            )
        ));
    }
    if let Some(p) = report
        .disk
        .latency_4k
        .iter()
        .find(|p| p.iodepth == 1 && valid_reading(&p.p99_ms))
    {
        disk.push(format!("QD1 P99 {} ms", decimal(p.p99_ms, 2)));
    }
    if report.disk.host_cache_suspected == Some(true) {
        disk.push("Possible writeback cache".into());
    }
    let nodes = &report.network.nodes;
    let send = nodes
        .iter()
        .filter_map(|n| n.send_mbps)
        .filter(valid_reading)
        .reduce(f64::max);
    let recv = nodes
        .iter()
        .filter_map(|n| n.recv_mbps)
        .filter(valid_reading)
        .reduce(f64::max);
    let mut net = Vec::new();
    if send.is_some() || recv.is_some() {
        net.push(format!(
            "Peak S/R {} / {} Mbps",
            reading(send, ""),
            reading(recv, "")
        ));
    }
    if let Some(rtt) = nodes
        .iter()
        .filter_map(|n| n.rtt_ms)
        .filter(valid_reading)
        .reduce(f64::min)
    {
        net.push(format!("Min RTT {} ms", decimal(rtt, 1)));
    }
    if let Some(pct) = nodes
        .iter()
        .filter_map(|n| n.peak_retransmit_pct())
        .filter(valid_reading)
        .reduce(f64::max)
    {
        net.push(format!("Peak retr {}%", decimal(pct, 2)));
    }
    [cpu, mem.join(", "), disk.join(", "), net.join(", ")]
}

// Diagnostic text can include custom nodes, paths or secrets even after redaction.
// Select a fixed description; never copy a substring of the original text.
fn finding(text: &str) -> &'static str {
    let lower = text.to_ascii_lowercase();
    for (needle, label) in [
        ("writeback", "Possible host writeback cache"),
        ("retransmi", "TCP retransmissions"),
        ("congestion", "Network congestion"),
        ("direct-io", "Direct I/O unavailable"),
        ("i/o", "Storage pressure"),
        ("disk", "Disk performance"),
        ("latency", "Elevated latency"),
        ("memory", "Memory variability or limited coverage"),
        ("steal", "Host CPU steal"),
        ("throttl", "CPU throttling or contention"),
        ("jitter", "CPU jitter"),
        ("variance", "CPU variance"),
        ("cpu", "CPU stability"),
        ("network", "Network coverage"),
    ] {
        if lower.contains(needle) {
            return label;
        }
    }
    "Review benchmark diagnostics"
}

fn card(report: &ReportV1, bb: bool) -> String {
    let system = &report.system;
    let verdict = &report.verdict;
    let tier = match verdict.tier {
        Tier::LowEnd => "Low-End",
        Tier::MidRange => "Mid-Range",
        Tier::HighEnd => "High-End",
        Tier::Flagship => "Flagship",
        Tier::Apex => "Apex",
    };
    let model = system.cpu.model_name.to_ascii_lowercase();
    let family = [
        "EPYC", "Ryzen", "Xeon", "Neoverse", "Apple", "Intel", "AMD", "ARM",
    ]
    .into_iter()
    .find(|key| model.contains(&key.to_ascii_lowercase()))
    .unwrap_or("CPU");
    let cpus = system.cpu.available_cpus.len();
    let count = if cpus == 0 {
        format_threads(report.cpu.threads_used)
    } else {
        format!("{cpus} vCPU")
    };
    let title = format!(
        "YABS-NG · {tier} · {family} · {count} · {} RAM",
        format_bytes(system.memory.total_bytes)
    );
    let mut out = if bb {
        format!("[b]{title}[/b]\n[table]\n")
    } else {
        format!("**{title}**\n\n| Test | Grade | Health | Results |\n|---|---|---|---|\n")
    };
    let sc = &verdict.scorecard;
    let rows: [(&str, &SubScore); 4] = [
        ("CPU", &sc.cpu),
        ("MEM", &sc.memory),
        ("DISK", &sc.disk),
        ("NET", &sc.network),
    ];
    for ((name, score), value) in rows.into_iter().zip(measurements(report)) {
        let health = score.health.as_str();
        let grade = if score.health == HealthStatus::Skip {
            "-"
        } else {
            score.grade.as_str()
        };
        let result = if value.is_empty() { "N/A" } else { &value };
        if bb {
            let _ = writeln!(
                out,
                "[tr][td][b]{name}[/b][/td][td]{grade}[/td][td]{health}[/td][td]{result}[/td][/tr]"
            );
        } else {
            let _ = writeln!(out, "| {name} | {grade} | {health} | {result} |");
        }
    }
    if bb {
        out.push_str("[/table]\n");
    }
    for (name, messages) in [("Alert", &verdict.warnings), ("Watch", &verdict.watches)] {
        let mut labels = Vec::new();
        for label in messages.iter().map(|s| finding(s)) {
            if !labels.contains(&label) {
                labels.push(label);
            }
        }
        if !labels.is_empty() {
            let _ = writeln!(out, "\n{name} · {}", labels.join(", "));
        }
    }
    out
}
