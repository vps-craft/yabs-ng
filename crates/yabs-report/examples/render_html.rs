//! Replay an archived report locally, with no benchmarking or upload.
//! cargo run --locked -q -p yabs-report --example render_html < report.json > report.html
use std::io::{self, Write};
use yabs_core::bench_model::ReportV1;

// Render the structured data only. Never interpret terminal escape sequences
// or forward storage metadata into a local report.
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum Archive {
    Upload {
        report: Box<ReportV1>,
    },
    Stored {
        #[serde(rename = "reportJson")]
        report_json: String,
    },
    Plain(Box<ReportV1>),
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let report = match serde_json::from_reader(io::stdin().lock())? {
        Archive::Plain(report) | Archive::Upload { report } => report,
        Archive::Stored { report_json } => serde_json::from_str(&report_json)?,
    };
    let html = yabs_report::html_svg::render_html(&report);
    io::stdout().lock().write_all(html.as_bytes())?;
    Ok(())
}
