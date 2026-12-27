//! Replay an archived report locally, with no benchmarking or upload.
//! cargo run --locked -q -p yabs-report --example render_html < report.json > report.html
use std::io::{self, Write};
use yabs_core::bench_model::ReportV1;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let report: ReportV1 = serde_json::from_reader(io::stdin().lock())?;
    let html = yabs_report::html_svg::render_html(&report);
    io::stdout().lock().write_all(html.as_bytes())?;
    Ok(())
}
