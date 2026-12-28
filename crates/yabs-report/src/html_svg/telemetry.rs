use super::*;
use yabs_core::metric::Metric;

pub(super) fn render(report: &ReportV1) -> String {
    let cpu = &report.cpu;
    let series = &report.telemetry_series;
    let plotted = downsample_telemetry(series);
    let freq = frequency(series, &Axis::new(&plotted));
    let count = series
        .iter()
        .fold(0usize, |n, p| n.saturating_add(p.sample_count.unwrap_or(1)));
    if !plotted.iter().any(|p| p.2.is_some()) {
        if let Some(m) = cpu.method.as_ref().filter(|m| !m.multi_slice_scores.is_empty()) {
            let n = m.multi_slice_scores.len();
            let samples: Vec<_> = m
                .multi_slice_scores
                .iter()
                .enumerate()
                .map(|(i, &score)| TelemetryPoint {
                    elapsed_ms: (m.multi_window_ms as u128 * (i + 1) as u128 / n as u128) as u64,
                    ops_score: Metric::Measured(score),
                    ..Default::default()
                })
                .collect();
            let fallback = downsample_telemetry(&samples);
            // The slice scores and aggregated host buckets have separate clocks
            // and sample counts. Keep the frequency trace with the host clock.
            return plot(&fallback, n, Some(cpu)) + &plot(&plotted, count, None) + &freq;
        }
    }
    plot(&plotted, count, Some(cpu)) + &freq
}

type Sample = (u64, Option<f64>, Option<f64>);

struct Axis {
    count: usize,
    elapsed: u64,
    timed: bool,
    bar: f64,
}

impl Axis {
    fn new(points: &[Sample]) -> Self {
        let count = points.len();
        let elapsed = points.last().map_or(0, |p| p.0);
        let bar = (300.0 / count.max(1) as f64).min(18.0);
        // Strictly increasing clocks can still render to the same pixel.
        // Leave space for each bar and, on short traces, each 6-unit marker.
        let timed = elapsed > 0
            && points.windows(2).all(|w| {
                let gap = w[1].0.saturating_sub(w[0].0);
                456.0 * gap as f64 >= (bar + 1.0) * elapsed as f64
            });
        Self {
            count,
            elapsed,
            timed,
            bar,
        }
    }

    fn x(&self, i: usize, t: u64) -> f64 {
        let fraction = if self.count <= 1 {
            0.5
        } else if self.timed {
            t as f64 / self.elapsed as f64
        } else {
            i as f64 / (self.count - 1) as f64
        };
        12.0 + fraction * 456.0
    }
}

fn frequency(series: &[TelemetryPoint], axis: &Axis) -> String {
    let n = axis.count;
    let points: Vec<_> = (0..n)
        .filter_map(|i| {
            let part = &series[i * series.len() / n..(i + 1) * series.len() / n];
            let mhz = part
                .iter()
                .filter_map(|p| p.avg_freq_mhz.value())
                .rfind(|v| *v > 0)?;
            Some((i, mhz, part.last()?.elapsed_ms))
        })
        .collect();
    let Some(hi) = points.iter().map(|p| p.1).max() else {
        return String::new();
    };
    let lo = points.iter().map(|p| p.1).min().unwrap();
    if points.len() == 1 {
        return format!("<p>Frequency · {hi} MHz</p>");
    }
    let mut line = String::new();
    let mut previous = None;
    for (i, v, elapsed) in points {
        let x = axis.x(i, elapsed);
        let y = if lo == hi {
            13.0
        } else {
            20.0 - 16.0 * f64::from(v - lo) / f64::from(hi - lo)
        };
        // A missing bucket breaks the line. Round caps make singletons visible.
        if previous == i.checked_sub(1) && i > 0 {
            let _ = write!(line, "L{x:.1},{y:.1}");
        } else {
            let _ = write!(line, "M{x:.1},{y:.1}h0.1");
        }
        previous = Some(i);
    }
    format!(
        r#"<figure class="freq"><figcaption>Frequency <small>{lo}–{hi} MHz</small></figcaption><svg viewBox="0 0 480 26" role="img" aria-label="Frequency in MHz"><path class="trace" d="{line}"/></svg></figure>"#
    )
}

pub(super) fn plot(
    points: &[Sample],
    count: usize,
    cpu: Option<&yabs_core::bench_model::CpuBenchResult>,
) -> String {
    let ops = points.iter().filter_map(|p| p.2).reduce(f64::max);
    let steal = points.iter().filter_map(|p| p.1).reduce(f64::max);
    if ops.is_none() && steal.is_none() {
        return String::new();
    }
    let p50 = cpu
        .and_then(|c| c.sustained_p50_score.value())
        .filter(valid_reading);
    let floor = cpu
        .and_then(|c| c.sustained_p95_floor_score.value())
        .filter(valid_reading);
    let top = [ops, p50, floor].into_iter().flatten().fold(1.0, f64::max);
    let low = points
        .iter()
        .filter_map(|p| p.2)
        .chain(p50)
        .chain(floor)
        .fold(top, f64::min);
    let base = (low - 0.03 * top).max(0.0);
    let axis = Axis::new(points);
    let y = |v: f64| 165.0 - 145.0 * ((v - base) / (top - base)).clamp(0.0, 1.0);
    let sy = |v: f64| 165.0 - 145.0 * (v / steal.unwrap_or_default().max(20.0)).clamp(0.0, 1.0);
    let mut html = String::from(
        r#"<figure class="telemetry"><figcaption>Stability telemetry</figcaption><div class="legend">"#,
    );
    if ops.is_some() {
        let _ = write!(
            html,
            "<b>Throughput · axis {}–{}</b>",
            decimal(base, 1),
            decimal(top, 1)
        );
    }
    let _ = write!(
        html,
        r#"<b class="steal">{}</b></div><svg viewBox="0 0 480 177" role="img" aria-label="Telemetry Chart"><path class="grid" d="M12 20H468M12 56H468M12 92H468M12 128H468M12 165H468"/>"#,
        steal.map_or_else(
            || "%Steal N/A".into(),
            |v| format!("%Steal · peak {}%", decimal(v, 2))
        )
    );
    let mut path = String::new();
    let mut area = String::new();
    let mut active = false;
    let mut end = 0.0;
    let bar = axis.bar;
    for (i, &(t, s, v)) in points.iter().enumerate() {
        let x = axis.x(i, t);
        if let Some(s) = s {
            let h = 165.0 - sy(s);
            let _ = write!(
                html,
                r#"<rect class="b" x="{:.1}" y="{:.1}" width="{bar:.1}" height="{h:.1}"/>"#,
                x - bar / 2.0,
                165.0 - h
            );
        }
        if let Some(v) = v {
            let isolated = !active && points.get(i + 1).is_none_or(|p| p.2.is_none());
            if !active {
                active = true;
                let _ = write!(path, "M{x:.1},{:.1}h0.1", y(v));
                let _ = write!(area, "M{x:.1},165");
            } else {
                let _ = write!(path, "L{x:.1},{:.1}", y(v));
            }
            let _ = write!(area, "L{x:.1},{:.1}", y(v));
            if points.len() <= 24 || isolated {
                let _ = write!(
                    html,
                    r#"<circle class="a" cx="{x:.1}" cy="{:.1}" r="3"><title>{t} ms · {}</title></circle>"#,
                    y(v),
                    decimal(v, 1)
                );
            }
            end = x;
        }
        if points.get(i + 1).is_none_or(|p| p.2.is_none()) && active {
            active = false;
            let _ = write!(area, "L{end:.1},165Z");
        }
    }
    if ops.is_some() {
        let _ = write!(
            html,
            r#"<path class="a" opacity=".12" d="{area}"/><path class="trace" d="{path}"/>"#
        );
    }
    let mut labels = String::new();
    for (key, v, class) in [("P50", p50, "median"), ("P95 floor", floor, "floor")] {
        if let Some(v) = v.filter(|_| ops.is_some()) {
            let _ = write!(
                html,
                r#"<path class="{class}" stroke-dasharray="6 4" d="M12 {:.1}H468"/>"#,
                y(v)
            );
            let _ = write!(labels, r#"<span class="{class}">{key} {}</span>"#, decimal(v, 1));
        }
    }
    if steal.is_some() {
        let _ = write!(
            html,
            r#"<path class="limit" stroke-dasharray="4 3" d="M12 {:.1}H468"/>"#,
            sy(5.0)
        );
        labels.push_str(r#"<span class="limit">5% Steal Threshold</span>"#);
    }
    let caption = if !axis.timed {
        format!("Sample order · Samples: {count}")
    } else {
        format!("{:.2}s · Samples: {count}", axis.elapsed as f64 / 1000.0)
    };
    let _ = write!(
        html,
        r#"</svg><small>{caption}</small><div class="legend">{labels}</div></figure>"#
    );
    html
}
