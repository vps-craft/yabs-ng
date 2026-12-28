use super::*;
use yabs_core::bench_model::{CpuBenchResult, MemoryBenchResult, MemoryRegion, NetworkBenchResult};

fn number(value: Option<f64>, decimals: usize) -> String {
    value.map_or_else(|| "N/A".into(), |v| decimal(v, decimals))
}

// Switch to a labelled log scale when linear bars would be sub-pixel.
// ln(1 + value/min) = ln(value) - ln(min) + ln(1 + min/value),
// evaluated without overflowing the ratio even for subnormal inputs.
struct Scale {
    min: f64,
    max: f64,
}

impl Scale {
    fn new(values: impl Iterator<Item = f64>) -> Option<Self> {
        let mut positive = values.filter(|v| v.is_finite() && *v > 0.0);
        let first = positive.next()?;
        Some(positive.fold(
            Self {
                min: first,
                max: first,
            },
            |s, v| Self {
                min: s.min.min(v),
                max: s.max.max(v),
            },
        ))
    }

    fn wide(&self) -> bool {
        self.max / 100.0 >= self.min
    }

    fn caption(&self) -> &'static str {
        if self.wide() {
            " · log(1 + value/min)"
        } else {
            ""
        }
    }

    fn width(&self, value: f64) -> f64 {
        if self.wide() {
            let log = |v: f64| v.ln() - self.min.ln() + (self.min / v).ln_1p();
            100.0 * (log(value) / log(self.max)).clamp(0.0, 1.0)
        } else {
            100.0 * (value / self.max)
        }
    }
}

// HTML labels stay selectable and reflow independently of SVG geometry.
struct Pair {
    label: String,
    a: f64,
    b: Option<f64>,
    detail: String,
}

fn bars(title: &str, keys: (&str, &str), rows: Vec<Pair>, decimals: usize) -> String {
    let Some(scale) = Scale::new(rows.iter().flat_map(|r| [Some(r.a), r.b].into_iter().flatten())) else {
        return String::new();
    };
    let mut html = format!(
        r#"<figure><figcaption>{title}{}</figcaption><div class="legend"><b>{}</b>"#,
        scale.caption(),
        keys.0
    );
    if rows.iter().any(|r| r.b.is_some()) {
        let _ = write!(html, "<b>{}</b>", keys.1);
    }
    html.push_str(r#"</div><div class="bars">"#);
    for r in rows {
        if ![Some(r.a), r.b]
            .into_iter()
            .flatten()
            .any(|v| v.is_finite() && v > 0.0)
        {
            // Keep zero-only measurements in the detailed table.
            continue;
        }
        let _ = write!(
            html,
            r#"<div class="pair"><span>{}</span><svg aria-hidden="true" viewBox="0 0 100 16" preserveAspectRatio="none">"#,
            escape_html(&r.label)
        );
        for (v, y, class) in [(Some(r.a), 1, "a"), (r.b, 9, "b")] {
            if let Some(v) = v.filter(|v| v.is_finite() && *v > 0.0) {
                let width = scale.width(v);
                let _ = write!(
                    html,
                    r#"<rect class="{class}" y="{y}" width="{width:.2}" height="6"/>"#
                );
            }
        }
        let _ = write!(html, "</svg><span><b>{}</b>", number(Some(r.a), decimals));
        if r.b.is_some() {
            let _ = write!(html, " / {}", number(r.b, decimals));
        }
        let _ = write!(html, "</span><small>{}</small></div>", escape_html(&r.detail));
    }
    html.push_str("</div></figure>");
    html
}

pub(super) fn kernels(cpu: &CpuBenchResult) -> String {
    let rows = cpu
        .kernels
        .iter()
        .map(|k| {
            let name = k.id.split_once('_').map_or(k.id.as_str(), |(_, name)| name);
            let ratio = k
                .multi_score
                .filter(|_| cpu.threads_used > 1 && k.single_score > 0.0)
                .map(|multi| multi / k.single_score)
                .filter(valid_reading);
            Pair {
                label: format!("{} · {}", k.category.short_label(), name.replace('_', " ")),
                a: k.single_score,
                b: k.multi_score,
                detail: ratio.map_or_else(String::new, |v| format!("{v:.2}×")),
            }
        })
        .collect();
    bars("Kernel scores", ("Single-core", "Multi-core"), rows, 0)
}

pub(super) fn memory(mem: &MemoryBenchResult, bandwidth: bool) -> String {
    let mut html = String::new();
    let method = mem.method.as_ref();
    let values = [mem.seq_read_gbps, mem.seq_write_gbps, mem.seq_copy_gbps];
    if let Some(scale) = Scale::new(values.into_iter()).filter(|_| bandwidth) {
        let cv = method.and_then(|m| m.bandwidth_cv_pct);
        let mut panel = String::new();
        for (i, label) in ["Read", "Write", "Copy"].iter().enumerate() {
            let v = values[i];
            if !v.is_finite() || v <= 0.0 {
                continue;
            }
            let variation = cv
                .map(|a| a[i])
                .filter(valid_reading)
                .map_or_else(String::new, |p| format!(" · CV {}%", decimal(p, 1)));
            let _ = write!(
                panel,
                r#"<div class="band"><strong>{label}</strong><span>{} GB/s{variation}</span></div><svg class="lane" aria-hidden="true" viewBox="0 0 100 5" preserveAspectRatio="none"><rect class="a" width="{:.2}" height="5"/></svg>"#,
                decimal(v, 2),
                scale.width(v)
            );
        }
        if !panel.is_empty() {
            let _ = write!(
                html,
                "<figure><figcaption>Memory bandwidth{}</figcaption>{panel}</figure>",
                scale.caption()
            );
        }
    }
    let mut points = Vec::new();
    if let Some(m) = method {
        for p in m
            .latency
            .iter()
            .filter(|p| p.latency_ns.is_finite() && p.latency_ns > 0.0)
        {
            let region = m.latency_region(p);
            let label = format!(
                "{} · {}",
                memory_region(region),
                format_bytes(p.working_set_bytes)
            );
            let info = format!(
                "{}–{} ns · PMD THP {}",
                number(Some(p.min_latency_ns), 2),
                number(Some(p.max_latency_ns), 2),
                thp_backing(p)
            );
            points.push((region, label, p.latency_ns, info));
        }
    }
    // Old or partially sampled reports may contain any subset of the tiers.
    // Prefer the actual samples and fill only missing tiers with their medians.
    let detailed = points.len();
    for (tier, median) in [
        (MemoryRegion::L1, mem.l1_lat_ns),
        (MemoryRegion::L2, mem.l2_lat_ns),
        (MemoryRegion::Llc, mem.l3_lat_ns),
        (MemoryRegion::Dram, mem.dram_lat_ns),
    ] {
        if let Some(ns) = median.filter(|v| v.is_finite() && *v > 0.0) {
            if !points.iter().any(|p| p.0 == Some(tier)) {
                let label = if tier == MemoryRegion::Dram {
                    "DRAM"
                } else {
                    memory_region(Some(tier))
                };
                points.push((Some(tier), label.into(), ns, "Summary".into()));
            }
        }
    }
    if points.len() > detailed {
        points.sort_by_key(|p| match p.0 {
            Some(MemoryRegion::L1) => 0,
            Some(MemoryRegion::L2) => 1,
            Some(MemoryRegion::Llc) => 2,
            Some(MemoryRegion::Dram) => 3,
            None => 4,
        });
    }
    if !points.is_empty() {
        let max = points.iter().map(|p| p.2.ln_1p()).fold(0.0, f64::max);
        html.push_str(r#"<figure><figcaption>Pointer chase <small>log(1 + ns)</small></figcaption>"#);
        let mut prev = None;
        for (i, (_, key, ns, info)) in points.iter().enumerate() {
            let x = 4.0 + 92.0 * (ns.ln_1p() / max);
            let mut step = String::new();
            if let Some(old) = prev {
                let _ = write!(step, "M{old:.1} 0V20H{x:.1}");
            }
            if i + 1 < points.len() {
                let _ = write!(step, "M{x:.1} 20V40");
            }
            let _ = write!(
                html,
                r#"<div class="steps"><svg aria-hidden="true" viewBox="0 0 100 40" preserveAspectRatio="none">"#
            );
            if !step.is_empty() {
                let _ = write!(html, r#"<path class="trace" d="{step}"/>"#);
            }
            let _ = write!(
                html,
                r#"<circle class="a" cx="{x:.1}" cy="20" r="3"/></svg><div>{} <b>{} ns</b><small>{}</small></div></div>"#,
                escape_html(key),
                decimal(*ns, 2),
                escape_html(info)
            );
            prev = Some(x);
        }
        html.push_str("</figure>");
    }
    grid(html)
}

pub(super) fn disk(report: &ReportV1) -> String {
    let blocks = &report.disk.blocks;
    let rows = |latency: bool| {
        blocks
            .iter()
            .map(|b| {
                let (a, b2) = if latency {
                    (b.latency_p50_ms, b.latency_p99_ms)
                } else {
                    (b.read_bw_mbps, b.write_bw_mbps)
                };
                Pair {
                    label: b.block_size.clone(),
                    a,
                    b: Some(b2),
                    detail: b.effective_iodepth.map_or_else(String::new, |d| format!("QD{d}")),
                }
            })
            .collect()
    };
    grid(
        bars("Throughput · MB/s", ("Read", "Write"), rows(false), 1)
            + &bars("Completion latency · ms", ("P50", "P99"), rows(true), 3),
    )
}

pub(super) fn grid(body: String) -> String {
    if body.is_empty() {
        body
    } else {
        format!(r#"<div class="plots">{body}</div>"#)
    }
}

pub(super) fn network(net: &NetworkBenchResult) -> String {
    let Some(scale) = Scale::new(
        net.nodes
            .iter()
            .flat_map(|n| [n.send_mbps, n.recv_mbps].into_iter().flatten()),
    ) else {
        return String::new();
    };
    let mut html = format!(
        r#"<figure><figcaption>Regional throughput · Mbps{}</figcaption><div class="legend"><b>Send ←</b><b>→ Receive</b><span>RTT · Retr(S/R)</span></div>"#,
        scale.caption(),
    );
    for n in &net.nodes {
        if ![n.send_mbps, n.recv_mbps]
            .into_iter()
            .flatten()
            .any(|v| v.is_finite() && v > 0.0)
        {
            continue;
        }
        let width = |v: Option<f64>| {
            v.filter(|v| v.is_finite() && *v > 0.0)
                .map_or(0.0, |v| scale.width(v))
        };
        let left = width(n.send_mbps);
        let right = width(n.recv_mbps);
        let _ = write!(
            html,
            r#"<div class="route"><span>{} · {}</span><div class="mirror">{}<svg viewBox="0 0 202 10" preserveAspectRatio="none" aria-hidden="true"><rect class="a" x="{:.2}" width="{left:.2}" height="10"/><rect class="b" x="102" width="{right:.2}" height="10"/></svg>{}</div><small>{} · {}"#,
            escape_html(net_region(n)),
            escape_html(&n.provider),
            number(n.send_mbps, 1),
            100.0 - left,
            number(n.recv_mbps, 1),
            format_optional_number(n.rtt_ms, |r| format!("{} ms", decimal(r, 1))),
            crate::format::net_retransmits(n)
        );
        let directional = [n.send_retransmit_pct, n.recv_retransmit_pct]
            .into_iter()
            .flatten()
            .any(|v| valid_reading(&v));
        let rates = if directional {
            [("S", n.send_retransmit_pct), ("R", n.recv_retransmit_pct)]
        } else {
            [("Peak", n.retransmit_pct), ("", None)]
        };
        for (name, pct) in rates {
            if let Some(v) = pct.filter(valid_reading) {
                let _ = write!(html, " <strong>{name} {}%</strong>", decimal(v, 3));
            }
        }
        if n.retransmit_scope.as_deref() == Some("steady_state") {
            html.push_str(" · steady-state peak");
        }
        if n.omit_secs.is_some_and(|v| v > 0) || n.startup_send_retransmits.is_some() {
            html.push_str(" · Startup excluded");
            if let Some(secs) = n.omit_secs.filter(|v| *v > 0) {
                let _ = write!(html, " {secs}s");
            }
            if let Some(count) = n.startup_send_retransmits {
                let _ = write!(html, " (Send {count})");
            }
        }
        html.push_str("</small></div>");
    }
    html.push_str("</figure>");
    html
}
