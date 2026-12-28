use crate::cmd::{is_aborted, run_with_timeout, worker_time_remaining};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::net::{SocketAddr, TcpStream};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use yabs_core::bench_model::{Iperf3FailureDetail, NetworkIpFamily};
use yabs_core::bench_model::{NetworkBenchResult, NetworkManifestSource, NetworkNodeProbe, NetworkTransferFailure, TcpRttStats, DOWNLOAD_ONLY_FALLBACK_NOTE, IPERF3_MISSING_NOTE};
use yabs_core::rating::{UNVERIFIED_NETWORK, UNVERIFIED_NETWORK_TRANSFER};

mod catalog;
mod connect;
mod http;
mod iperf;
mod region;
mod remote;
pub use remote::DEFAULT_REMOTE_MANIFEST_URL;
use connect::{Dialer, ProbeCancellation};
mod manifest;
pub use crate::net_mirrors::{default_regional_mirrors, RegionalMirror};
pub use catalog::builtin_net_manifest;
pub use manifest::{validate_manifest_source, ManifestSource};
use manifest::{Node, Protocol};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum IpFamily {
    Auto,
    Ipv4Only,
    Ipv6Only,
}

/// A direct HTTP agent with bounded DNS and connect time, dual-stack fallback,
/// TLS validation, and no automatic redirects.
pub fn bounded_http_agent(timeout: Duration, family: IpFamily) -> ureq::Agent {
    http::agent(timeout, &Dialer::default().with_family(family))
}

#[derive(Clone, Serialize, Deserialize)]
pub struct NetBenchConfig {
    pub offline: bool,
    /// Quick scheduling is independent of automatic catalog coverage.
    #[serde(default)]
    pub quick: bool,
    pub reduced: bool,
    pub rtt_only: bool,
    pub ip_family: IpFamily,
    #[serde(default)]
    pub dual_stack: bool,
    pub probe_timeout_ms: u64,
    pub iperf_secs: u64,
    pub iperf3_bin: Option<String>,
    pub manifest: Option<ManifestSource>,
    #[serde(default)]
    pub remote_manifest_url: Option<String>,
}

const NETWORK_CAP: Duration = Duration::from_secs(60);
const HTTP_CAP: Duration = Duration::from_secs(12);
const DUAL_STACK_PEER_GRACE: Duration = Duration::from_millis(750);
const REGION_CAP: Duration = Duration::from_secs(30);
// Includes TCP sampling and two short high-RTT transfers with cleanup.
const QUICK_REGION_TARGET: Duration = Duration::from_millis(10_250);
const LATER_REGION_RESERVE: Duration = Duration::from_secs(9);
const MIRROR_CAP: Duration = Duration::from_secs(16);
const HTTP_NODE_CAP: Duration = Duration::from_secs(12);
const REPLY_ALLOWANCE: Duration = Duration::from_millis(300);
const BUDGET_NOTE: &str = "Network probe budget exhausted; remaining attempts skipped";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NodeFailure {
    Busy,
    ConnectionRefused,
    NodeUnreachable,
    Timeout,
    Failed,
}

impl NodeFailure {
    fn label(self) -> &'static str {
        match self {
            Self::Busy => "Busy",
            Self::ConnectionRefused => "ConnectionRefused",
            Self::NodeUnreachable => "NodeUnreachable",
            Self::Timeout => "Timeout",
            Self::Failed => "failed",
        }
    }

    fn iperf_status(self) -> &'static str {
        match self {
            Self::Busy => "busy",
            Self::Timeout => "timeout",
            Self::ConnectionRefused | Self::NodeUnreachable => "unreachable",
            Self::Failed => "failed",
        }
    }

    fn transfer_failure(self) -> NetworkTransferFailure {
        match self {
            Self::Busy => NetworkTransferFailure::Busy,
            Self::Timeout => NetworkTransferFailure::Timeout,
            Self::Failed | Self::ConnectionRefused | Self::NodeUnreachable => NetworkTransferFailure::Failed,
        }
    }
}

pub fn run_network_benchmark(cfg: &NetBenchConfig) -> NetworkBenchResult {
    run_network_with_updates(cfg, |_| {})
}

pub fn run_network_with_updates(
    cfg: &NetBenchConfig,
    mut update: impl FnMut(NetworkBenchResult),
) -> NetworkBenchResult {
    if cfg.offline {
        return NetworkBenchResult {
            offline_skipped: true,
            ..Default::default()
        };
    }
    let budget = worker_time_remaining()
        .map_or(NETWORK_CAP, |left| left.saturating_sub(REPLY_ALLOWANCE).min(NETWORK_CAP));
    let deadline = Instant::now() + budget;
    let iperf = if cfg.rtt_only {
        None
    } else {
        cfg.iperf3_bin.as_deref()
    };
    run_online(cfg, iperf, deadline, &catalog::http_sources(), &mut update)
}

fn http_window(remaining: Duration, quick_regions: Option<u32>, remote: bool) -> Duration {
    let normal = (remaining / 3).min(HTTP_CAP);
    let Some(regions) = quick_regions else { return normal };
    let lookup = if remote { remote::TIMEOUT } else { Duration::ZERO };
    // Both address families and all HTTP backups share this one deadline.
    normal.min(remaining.saturating_sub(QUICK_REGION_TARGET * regions + lookup)
        .max(Duration::from_secs(2)))
}

fn region_window(remaining: Duration, later: u32, quick: bool) -> Duration {
    let fair = remaining / (later + 1);
    if quick {
        // Recompute after each region. With explicit large catalogs, give
        // one pair a viable slot instead of dividing into unusable fragments.
        return fair.max(QUICK_REGION_TARGET).min(remaining).min(REGION_CAP);
    }
    remaining.saturating_sub(LATER_REGION_RESERVE * later).max(fair).min(REGION_CAP)
}

fn run_online(
    cfg: &NetBenchConfig,
    iperf: Option<&str>,
    deadline: Instant,
    http_sources: &[Node],
    update: &mut impl FnMut(NetworkBenchResult),
) -> NetworkBenchResult {
    let uses_iperf = !cfg.rtt_only && iperf.is_some();
    let missing_iperf = !cfg.rtt_only && iperf.is_none();
    let mut result = NetworkBenchResult::default();
    let dialer = Dialer::default().with_family(cfg.ip_family);
    let (regional_nodes, regional_dialer) = match &cfg.manifest {
        Some(source) => match manifest::load(source, &dialer.with_family(cfg.ip_family), time_left(deadline)) {
            Ok(m) => {
                let has_iperf_nodes = m.nodes.iter().any(|node| node.protocol == Protocol::Iperf3);
                if missing_iperf && has_iperf_nodes {
                    result.note = Some(IPERF3_MISSING_NOTE.into());
                }
                if uses_iperf && has_iperf_nodes && iperf::has_attempt_budget(deadline, cfg.quick) && !is_aborted() {
                    result.manifest_source = Some(NetworkManifestSource::Custom);
                }
                (m.nodes.into_iter().filter(|node| {
                    !missing_iperf || node.protocol != Protocol::Iperf3 || node.url.is_some()
                }).collect(), dialer.clone())
            },
            Err(error) => {
                return NetworkBenchResult {
                    unverified: Some(true),
                    note: Some(format!("Network manifest unavailable: {error}")),
                    ..Default::default()
                }
            }
        },
        None => {
            if missing_iperf {
                result.note = Some(IPERF3_MISSING_NOTE.into());
            }
            if cfg.quick && cfg.reduced && !missing_iperf {
                let [first, second] = crate::net_mirrors::QUICK_REGIONS;
                result.note = Some(format!(
                    "Quick --net: 2 core regions ({first}, {second}). Use --full or --net --all-regions for all 4"
                ));
            }
            let http_deadline = if missing_iperf {
                deadline
            } else {
                let targets = (cfg.quick && uses_iperf).then(|| {
                    (if cfg.reduced { crate::net_mirrors::QUICK_REGIONS.len() } else { catalog::core_regions().count() }) as u32
                });
                let now = Instant::now();
                now + http_window(deadline.saturating_duration_since(now), targets, cfg.remote_manifest_url.is_some())
            };
            probe_http_sources(http_sources, cfg, &dialer, http_deadline, &mut result, update);
            if missing_iperf {
                (Vec::new(), dialer)
            } else if uses_iperf && iperf::has_attempt_budget(deadline, cfg.quick) && !is_aborted() {
                // Leave enough time for a transfer even if the manifest request times out.
                let remote_url = cfg.remote_manifest_url.as_deref()
                    .filter(|_| iperf::has_attempt_budget(deadline - remote::TIMEOUT, cfg.quick));
                let (regional, source) = remote::select(
                    remote_url, cfg.reduced, &dialer, deadline,
                );
                result.manifest_source = Some(source);
                let regional_dialer = if source == NetworkManifestSource::Remote {
                    dialer.public_only()
                } else {
                    dialer
                };
                (regional, regional_dialer)
            } else {
                (catalog::regional_sources(cfg.reduced), dialer)
            }
        }
    };

    let mut groups: Vec<Vec<Node>> = Vec::new();
    for node in regional_nodes {
        if let Some(group) = groups
            .iter_mut()
            .find(|group| group[0].region == node.region)
        {
            group.push(node);
        } else {
            groups.push(vec![node]);
        }
    }
    let regional_iperf = |group: &[Node]| {
        uses_iperf && group.iter().any(|node| node.protocol == Protocol::Iperf3)
    };
    let mut unfinished_due_to_budget = false;
    let mut regional_limit = false;
    for (index, group) in groups.iter().enumerate() {
        let remaining = time_left(deadline);
        if remaining.is_zero() || is_aborted() {
            unfinished_due_to_budget |= groups[index..].iter().any(|group| regional_iperf(group));
            break;
        }
        let later = (groups.len() - index - 1) as u32;
        let share = region_window(remaining, later, cfg.quick && uses_iperf);
        let region_deadline = deadline.min(Instant::now() + share);
        let (probe, region_capped) = region::measure(group, cfg, iperf, &regional_dialer, region_deadline);
        if region_capped && regional_iperf(group) && probe.as_ref().is_none_or(|node| node.status != "ok") {
            if cfg.quick && region_deadline < deadline {
                regional_limit = true;
            } else {
                unfinished_due_to_budget = true;
            }
        }
        if let Some(probe) = probe {
            publish_probe(&mut result, probe, update);
        }
    }
    let backup_pools = result.nodes.iter().filter(|node| node.mirrors_tried.is_some_and(|n| n > 1)).count();
    let busy_retries: u32 = result.nodes.iter().filter_map(|node| node.busy_retries).map(u32::from).sum();
    if backup_pools > 0 || busy_retries > 0 {
        let retry = if busy_retries == 1 { "retry" } else { "retries" };
        append_note(
            &mut result.note,
            &format!("iperf3 failover: {backup_pools} regional pool(s) probed backups; {busy_retries} busy port {retry}"),
        );
    }
    if unfinished_due_to_budget {
        append_note(&mut result.note, BUDGET_NOTE);
    } else if regional_limit {
        append_note(&mut result.note, "iperf3 regional time limit reached. Reserved time for later regions");
    }
    if result.nodes.is_empty() || network_unverified(&result.nodes) {
        result.unverified = Some(true);
        let note = if result.nodes.iter().any(NetworkNodeProbe::has_tcp_rtt) {
            UNVERIFIED_NETWORK_TRANSFER
        } else {
            UNVERIFIED_NETWORK
        };
        if !cfg.quick || !result.nodes.is_empty() || !unfinished_due_to_budget {
            append_note(&mut result.note, note);
        }
    }
    result
}

fn append_note(note: &mut Option<String>, entry: &str) {
    if let Some(note) = note {
        if !note.contains(entry) {
            if !note.ends_with('.') {
                note.push('.');
            }
            note.push(' ');
            note.push_str(entry);
        }
    } else {
        *note = Some(entry.into());
    }
}

fn network_unverified(nodes: &[NetworkNodeProbe]) -> bool {
    !nodes.iter().any(|node| node.reachable) && nodes.iter().any(|node| !node.is_busy_iperf3_pool())
}

fn publish_probe(
    result: &mut NetworkBenchResult,
    probe: NetworkNodeProbe,
    update: &mut impl FnMut(NetworkBenchResult),
) {
    // This report flag tracks measured throughput. The node keeps its protocol on failure.
    result.iperf3_used |= probe.engine.as_deref() == Some("iperf3")
        && (probe.send_mbps.is_some() || probe.recv_mbps.is_some());
    if probe.is_download_only_fallback() {
        append_note(&mut result.note, DOWNLOAD_ONLY_FALLBACK_NOTE);
    }
    result.nodes.push(probe);
    result.unverified = network_unverified(&result.nodes).then_some(true);
    update(result.clone());
}

fn probe_http_sources(
    sources: &[Node],
    cfg: &NetBenchConfig,
    dialer: &Dialer,
    deadline: Instant,
    result: &mut NetworkBenchResult,
    update: &mut impl FnMut(NetworkBenchResult),
) {
    for (index, node) in sources.iter().enumerate() {
        if is_aborted() || time_left(deadline).is_zero() {
            break;
        }
        if index == 0 && cfg.dual_stack && cfg.ip_family == IpFamily::Auto && !cfg.rtt_only {
            let probes = probe_http_dual_stack(node, cfg, dialer, deadline);
            let sufficient = probes.iter().any(|probe| probe.status == "ok");
            for probe in probes {
                publish_probe(result, probe, update);
            }
            if sufficient {
                break;
            }
            continue;
        }
        let mut probe = measure_node(node, cfg, None, dialer, deadline);
        probe.failover_used = index > 0;
        // Only the primary offers upload. A backup keeps its own throughput
        // and provider, even if the primary already measured one direction.
        let sufficient = if cfg.rtt_only {
            probe.reachable
        } else {
            probe.recv_mbps.is_some() && (probe.send_mbps.is_some() || node.upload_url.is_none())
        };
        publish_probe(result, probe, update);
        if sufficient {
            break;
        }
    }
}

fn probe_http_dual_stack(
    node: &Node,
    cfg: &NetBenchConfig,
    dialer: &Dialer,
    deadline: Instant,
) -> [NetworkNodeProbe; 2] {
    std::thread::scope(|scope| {
        let cancellation = [Arc::new(ProbeCancellation::default()), Arc::new(ProbeCancellation::default())];
        let (send, receive) = mpsc::channel();
        let workers = [
            (0, IpFamily::Ipv4Only, NetworkIpFamily::Ipv4),
            (1, IpFamily::Ipv6Only, NetworkIpFamily::Ipv6),
        ].map(|(index, ip_family, family)| {
            let dialer = dialer.cancellable(cancellation[index].clone());
            let cfg = NetBenchConfig { ip_family, ..cfg.clone() };
            let send = send.clone();
            scope.spawn(move || {
                let mut probe = measure_node(node, &cfg, None, &dialer, deadline);
                // On failure the table still identifies which stack was tried.
                probe.ip_family = Some(family);
                let _ = send.send((index, probe.reachable));
                probe
            })
        });
        drop(send);
        // A failed path leaves its peer the usual window. Once a path has
        // measured traffic, bound the extra time before moving on to iperf3.
        if let Ok((first, true)) = receive.recv() {
            if receive.recv_timeout(time_left(deadline).min(DUAL_STACK_PEER_GRACE)).is_err() {
                cancellation[1 - first].cancel();
            }
        }
        workers.map(|worker| worker.join().expect("HTTP stack probe panicked"))
    })
}

fn measure_node(
    node: &Node,
    cfg: &NetBenchConfig,
    iperf: Option<&str>,
    dialer: &Dialer,
    budget: impl Into<iperf::Budget>,
) -> NetworkNodeProbe {
    let budget = budget.into();
    // Keep the selected protocol even when no TCP connection or transfer succeeds.
    let engine = match (cfg.rtt_only, node.protocol) {
        (true, _) | (_, Protocol::TcpRtt) => "tcp_rtt",
        (false, Protocol::Http) => "http",
        (false, Protocol::Https) => "https",
        (false, Protocol::Iperf3) => "iperf3",
    };
    let mut result = NetworkNodeProbe {
        region: node.region.clone(),
        provider: node.provider.clone(),
        engine: Some(engine.into()),
        ..Default::default()
    };
    let inner = || -> Result<(String, u16, IpFamily), NodeFailure> {
        let (host, port) = node.endpoint().map_err(|_| NodeFailure::NodeUnreachable)?;
        let family = match (cfg.ip_family, node.ipv4, node.ipv6) {
            (IpFamily::Ipv4Only, Some(false), _) | (IpFamily::Ipv6Only, _, Some(false)) => {
                return Err(NodeFailure::NodeUnreachable)
            }
            (IpFamily::Auto, Some(false), _) => IpFamily::Ipv6Only,
            (IpFamily::Auto, _, Some(false)) => IpFamily::Ipv4Only,
            (selected, _, _) => selected,
        };
        Ok((host, port, family))
    };
    let measured = inner().and_then(|(host, port, family)| {
        result.host = host;
        result.port = port;
        let dialer = dialer.with_family(family);
        if node.protocol == Protocol::Iperf3 && !cfg.rtt_only {
            return iperf::measure(
                node, cfg, iperf, &dialer, budget.capped_at(Instant::now() + MIRROR_CAP), &mut result,
            );
        }
        let node_deadline = budget.end.min(Instant::now() + HTTP_NODE_CAP);
        let (rtt, peer) = probe_rtt(&result.host, port, &dialer, probe_deadline(cfg, node_deadline))
            .map_err(|error| tcp_failure(&error))?;
        result.rtt_ms = Some(rtt.p50_ms);
        result.rtt = Some(rtt);
        if engine == "tcp_rtt" {
            result.ip_family = Some(peer.ip().into());
            return Ok(());
        }
        match node.protocol {
            Protocol::Http | Protocol::Https => {
                let cap = || time_left(node_deadline).min(Duration::from_secs(5));
                // A long download must not consume the upload slot on a
                // shortened automatic Quick probe. Keep HTTP-only runs intact.
                let down = if cfg.quick && cfg.manifest.is_none() && cfg.iperf3_bin.is_some() && node.upload_url.is_some() {
                    cap().min(time_left(node_deadline) / 2)
                } else {
                    cap()
                };
                let download = http::download(
                    node.url.as_deref().ok_or(NodeFailure::NodeUnreachable)?,
                    down,
                    &dialer,
                );
                if let Ok((value, family)) = download {
                    result.recv_mbps = Some(value);
                    result.ip_family = family;
                } else if let Err(error) = download {
                    let error = if dialer.cancelled() { NodeFailure::Timeout } else { error };
                    result.recv_failure = Some(error.transfer_failure());
                }
                if let Some(url) = &node.upload_url {
                    match http::upload(url, cap(), &dialer) {
                        Ok((value, family)) => {
                            result.send_mbps = Some(value);
                            // A node that used both families has no single family label.
                            result.ip_family = match (result.ip_family, family) {
                                (Some(receive), Some(send)) if receive != send => None,
                                (receive, send) => receive.or(send),
                            };
                        }
                        Err(error) => {
                            let error = if dialer.cancelled() { NodeFailure::Timeout } else { error };
                            result.send_failure = Some(error.transfer_failure());
                        }
                    }
                } else {
                    result.send_failure = Some(NetworkTransferFailure::NotConfigured);
                }
                if result.send_mbps.is_none() && result.recv_mbps.is_none() {
                    return Err(if dialer.cancelled() { NodeFailure::Timeout } else {
                        download.err().unwrap_or(NodeFailure::NodeUnreachable)
                    });
                }
                Ok(())
            }
            Protocol::Iperf3 | Protocol::TcpRtt => Ok(()),
        }
    });
    if engine == "iperf3" && (result.send_mbps.is_some() || result.recv_mbps.is_some()) {
        result.port_used = Some(result.port);
    }
    result.reachable = measured.is_ok();
    result.status = match measured {
        Err(failure) if engine == "iperf3" => failure.iperf_status().into(),
        Err(failure) => failure.label().into(),
        Ok(()) if engine == "tcp_rtt" => "rtt".into(),
        Ok(())
            if matches!(node.protocol, Protocol::Http | Protocol::Https)
                && node.upload_url.is_none() =>
        {
            "ok (download-only)".into()
        }
        Ok(()) if result.send_mbps.is_none() || result.recv_mbps.is_none() => "partial".into(),
        Ok(()) => "ok".into(),
    };
    result
}

fn time_left(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}

fn probe_deadline(cfg: &NetBenchConfig, deadline: Instant) -> Instant {
    deadline.min(Instant::now() + Duration::from_millis(cfg.probe_timeout_ms.clamp(1, 3000)))
}

fn probe_rtt(
    host: &str,
    port: u16,
    dialer: &Dialer,
    deadline: Instant,
) -> std::io::Result<(TcpRttStats, SocketAddr)> {
    let (stream, first_rtt) = dialer.dial(host, port, deadline)?;
    let address = stream.peer_addr()?;
    drop(stream);
    // Report only time spent on the winning TCP handshake, excluding DNS and
    // the address-family fallback delay.
    let mut samples = vec![first_rtt.as_secs_f64() * 1000.0];
    let mut attempts = 1;
    // The initial handshake is enough for cancellable dual-stack probes.
    while attempts < 5 && !dialer.has_probe_cancellation() && !is_aborted() {
        let timeout = time_left(deadline).min(Duration::from_millis(550));
        if timeout.is_zero() {
            break;
        }
        attempts += 1;
        let began = Instant::now();
        if TcpStream::connect_timeout(&address, timeout).is_ok() {
            samples.push(began.elapsed().as_secs_f64() * 1000.0);
        }
    }
    // An empty floating-point sum can be -0.0. Seed the sum with positive zero.
    let jitter_ms = samples
        .windows(2)
        .fold(0.0, |sum, pair| sum + (pair[1] - pair[0]).abs())
        / samples.len().saturating_sub(1).max(1) as f64;
    samples.sort_by(f64::total_cmp);
    Ok((
        TcpRttStats {
            min_ms: samples[0],
            p50_ms: samples[(samples.len() - 1) / 2],
            p95_ms: samples[samples.len() - 1],
            jitter_ms,
            attempts,
            failures: attempts - samples.len() as u8,
        },
        address,
    ))
}

fn tcp_failure(error: &std::io::Error) -> NodeFailure {
    match error.kind() {
        std::io::ErrorKind::TimedOut => NodeFailure::Timeout,
        std::io::ErrorKind::ConnectionRefused => NodeFailure::ConnectionRefused,
        _ => NodeFailure::NodeUnreachable,
    }
}

pub fn combine_retransmits(send: Option<u64>, recv: Option<u64>) -> Option<u64> {
    match (send, recv) {
        (Some(a), Some(b)) => Some(a.saturating_add(b)),
        (Some(a), None) | (None, Some(a)) => Some(a),
        (None, None) => None,
    }
}

pub fn should_retry_iperf3_port(error: &str) -> bool {
    let error = error.to_ascii_lowercase();
    error.contains("server is busy") || error.contains("server busy")
}

pub fn build_iperf3_args<'a>(
    host: &'a str,
    port_s: &'a str,
    secs_s: &'a str,
    reverse: bool,
    use_ipv6: bool,
) -> Vec<&'a str> {
    let family_flag = if use_ipv6 { "-6" } else { "-4" };
    let mut args = vec![
        family_flag,
        "-c",
        host,
        "-p",
        port_s,
        "-P",
        "8",
        "-t",
        secs_s,
        "--connect-timeout",
        "2500",
        "-J",
    ];
    if reverse {
        args.push("-R");
    }
    args
}

#[derive(Debug, Clone, Copy)]
struct IperfFailure {
    detail: Iperf3FailureDetail,
    kind: NodeFailure,
    omit_rejected: bool,
}

impl IperfFailure {
    fn new(detail: Iperf3FailureDetail) -> Self {
        use Iperf3FailureDetail::{Budget, Busy, Client, Connect, Control, Dns, NoRoute, Refused, Reset, Timeout};
        let kind = match detail {
            Busy => NodeFailure::Busy,
            Budget | Timeout => NodeFailure::Timeout,
            Refused => NodeFailure::ConnectionRefused,
            Dns | NoRoute | Connect => NodeFailure::NodeUnreachable,
            Reset | Control | Client => NodeFailure::Failed,
        };
        Self { detail, kind, omit_rejected: false }
    }
}

fn rejects_omit(message: &str) -> bool {
    message.lines().any(|line| {
        let lower = line.to_ascii_lowercase();
        (line.contains("-O") || line.contains("'O'") || line.ends_with("-- O") || lower.contains("omit"))
            && ["unrecognized", "unknown", "invalid", "illegal", "unsupported",
                "not supported", "does not support", "not recognized", "reject"]
                .iter().any(|word| lower.contains(word))
    })
}

fn run_iperf3_single(
    iperf3_cmd: &str,
    peer: SocketAddr,
    secs: u64,
    omit_secs: u64,
    reverse: bool,
    timeout: Duration,
) -> Result<IperfTransfer, IperfFailure> {
    // Use the exact peer of the successful RTT handshake, not the manifest
    // hostname. -4/-6 also pins the data connections to that address family.
    let host = match peer {
        SocketAddr::V6(addr) if addr.scope_id() != 0 => format!("{}%{}", addr.ip(), addr.scope_id()),
        _ => peer.ip().to_string(),
    };
    let port_s = peer.port().to_string();
    let secs_s = secs.to_string();
    let mut args = build_iperf3_args(&host, &port_s, &secs_s, reverse, peer.is_ipv6());
    let omit = omit_secs.to_string();
    if omit_secs > 0 {
        args.extend(["-O", &omit]);
    }

    let out = run_with_timeout(iperf3_cmd, &args, timeout)
        .map_err(|_| IperfFailure::new(Iperf3FailureDetail::Client))?;
    if out.timed_out {
        return Err(IperfFailure::new(Iperf3FailureDetail::Timeout));
    }
    match parse_transfer(&out.stdout, secs, omit_secs, reverse, peer.is_ipv6()) {
        Ok(result) if out.success => Ok(result),
        result => {
            // Prefer a JSON error. A specific stderr cause can refine a
            // generic error such as "unable to receive control message".
            let error = result.err();
            let json_detail = error.as_deref().and_then(classify_iperf_error);
            let detail = json_detail.filter(|&detail| detail != Iperf3FailureDetail::Control)
                .or_else(|| classify_iperf_error(&out.stderr))
                .or(json_detail)
                .or_else(|| {
                    if out.stdout.contains('{') { None } else { classify_iperf_error(&out.stdout) }
                })
                .unwrap_or(Iperf3FailureDetail::Client);
            let mut failure = IperfFailure::new(detail);
            failure.omit_rejected = omit_secs > 0 && (rejects_omit(&out.stderr)
                || error.as_deref().is_some_and(rejects_omit)
                || (!out.stdout.contains('{') && rejects_omit(&out.stdout)));
            Err(failure)
        }
    }
}

fn classify_iperf_error(message: &str) -> Option<Iperf3FailureDetail> {
    use Iperf3FailureDetail::{Busy, Control, Dns, NoRoute, Refused, Reset, Timeout};
    let message = message.to_ascii_lowercase();
    if should_retry_iperf3_port(&message) {
        Some(Busy)
    } else if message.contains("connection reset") {
        Some(Reset)
    } else if message.contains("connection refused") {
        Some(Refused)
    } else if message.contains("timed out") || message.contains("timeout") {
        Some(Timeout)
    } else if ["no route to host", "unreachable", "host is down"]
        .iter().any(|reason| message.contains(reason))
    {
        Some(NoRoute)
    } else if [
        "name or service not known", "nodename nor servname", "name resolution", "lookup address",
        "could not resolve", "cannot resolve", "can't resolve", "name does not resolve",
    ].iter().any(|reason| message.contains(reason)) {
        Some(Dns)
    } else if message.contains("control message") || message.contains("broken pipe") {
        Some(Control)
    } else {
        None
    }
}

/// 纯函数解析 `iperf3 -J` JSON 输出，返回 (Mbps, retransmits)
pub fn parse_iperf3_json(raw_json: &str) -> Result<(f64, Option<u64>), String> {
    parse_transfer(raw_json, 0, 0, false, false).map(|t| (t.mbps, t.retransmits))
}

#[derive(Clone, Copy, Debug)]
struct IperfTransfer {
    mbps: f64,
    retransmits: Option<u64>,
    retransmit_pct: Option<f64>,
    startup_send_retransmits: Option<u64>,
    omit_secs: u64,
}

struct SenderWindow {
    bytes: f64,
    seconds: f64,
    retransmits: Option<u64>,
    startup: Option<u64>,
}

fn sender_window(intervals: &Value) -> Option<SenderWindow> {
    let mut window = SenderWindow { bytes: 0.0, seconds: 0.0, retransmits: Some(0), startup: None };
    let mut startup = Some(0_u64);
    for interval in intervals.as_array()? {
        let sum = &interval["sum"];
        let count = sum["retransmits"].as_u64();
        if sum["omitted"] == true {
            startup = startup.zip(count).map(|(a, b)| a.saturating_add(b));
            window.startup = startup;
        } else {
            window.bytes += sum["bytes"].as_f64()?;
            window.seconds += sum["seconds"].as_f64()?;
            // Missing counters must not turn into a reported zero or a partial sum.
            window.retransmits = window.retransmits.zip(count).map(|(a, b)| a.saturating_add(b));
        }
    }
    (window.seconds > 0.0).then_some(window)
}

fn parse_transfer(
    raw_json: &str, planned_secs: u64, omit_secs: u64, reverse: bool, ipv6: bool,
) -> Result<IperfTransfer, String> {
    let start = raw_json
        .find('{')
        .ok_or_else(|| "no JSON payload".to_string())?;
    let val: Value = serde_json::from_str(&raw_json[start..]).map_err(|e| e.to_string())?;
    if let Some(err) = val.get("error").and_then(|v| v.as_str()) {
        return Err(err.to_string());
    }
    let positive = |v: &Value| v.as_f64().filter(|n| *n > 0.0);
    // Old clients can include omitted retransmits in the final sum. Reverse
    // intervals describe the local receiver, so only trust the remote sender.
    let window = if reverse { None } else { sender_window(&val["intervals"]) };
    // Only the receiver confirms delivery. A short send window can still
    // have bytes queued in the local socket or in flight at the cutoff.
    let sent = &val["end"]["sum_sent"];
    let received = &val["end"]["sum_received"];
    let sender = positive(&sent["bits_per_second"]);
    let bps = positive(&received["bits_per_second"])
        .or_else(|| {
            window.as_ref()
                .map(|w| w.bytes * 8.0 / w.seconds)
                .filter(|rate| rate.is_finite() && *rate > 0.0)
        })
        .or(sender)
        .ok_or_else(|| "missing bits_per_second".to_string())?;

    // Keep the segment estimate in the same sender window as its counters.
    let (bytes, retr, startup) = if let Some(w) = window {
        (w.bytes, w.retransmits, w.startup)
    } else {
        let bytes = positive(&sent["bytes"]).unwrap_or_else(|| {
            let seconds = positive(&sent["seconds"]).or_else(|| positive(&received["seconds"]))
                .unwrap_or(planned_secs as f64);
            sender.unwrap_or(bps) * seconds / 8.0
        });
        (bytes, sent["retransmits"].as_u64(), None)
    };
    let mss = positive(&val["start"]["tcp_mss_default"]).unwrap_or(if ipv6 { 1428.0 } else { 1448.0 });
    let retransmit_pct = retr.filter(|_| bytes.is_finite() && bytes > 0.0).map(|count| {
        let goodput = (bytes / mss).ceil().max(1.0);
        // Even a u64-sized counter must round to a value below 100%.
        (100.0 * count as f64 / (goodput + count as f64)).min(100.0_f64.next_down())
    });
    Ok(IperfTransfer {
        mbps: bps / 1_000_000.0, retransmits: retr, retransmit_pct,
        startup_send_retransmits: startup, omit_secs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_http_and_region_deadlines_leave_two_viable_pairs() {
        for seconds in 24..=27 {
            for remote in [false, true] {
                let total = Duration::from_secs(seconds);
                let http = http_window(total, Some(2), remote);
                let lookup = if remote { remote::TIMEOUT } else { Duration::ZERO };
                let remaining = total - http - lookup;
                let first = region_window(remaining, 1, true);
                let second = region_window(remaining - first, 0, true);
                assert!(http >= Duration::from_secs(2));
                assert!(first <= total / 2);
                assert!(first >= QUICK_REGION_TARGET && second >= QUICK_REGION_TARGET);
                assert_eq!(first + second + http + lookup, total);
            }
        }
        assert_eq!(http_window(NETWORK_CAP, None, true), HTTP_CAP);
        assert_eq!(region_window(NETWORK_CAP - HTTP_CAP, 3, false), Duration::from_secs(21));
    }

    #[test]
    fn built_in_catalog_has_independent_http_sources_and_regional_iperf() {
        let built_in = catalog::http_sources();
        assert_eq!(built_in.len(), 4);
        assert_eq!(built_in[0].region, "Global");
        assert_eq!(built_in[0].provider, "Cloudflare (anycast)");
        assert_eq!(built_in[0].protocol, Protocol::Https);
        assert!(built_in[0].upload_url.is_some());
        assert!(built_in[1..].iter().all(|node| node.upload_url.is_none()));
        let hosts: std::collections::BTreeSet<_> =
            built_in.iter().map(|node| node.endpoint().unwrap().0).collect();
        assert_eq!(hosts.len(), built_in.len());
        for (reduced, expected_regions) in [(true, 2), (false, 4)] {
            let routes = catalog::regional_sources(reduced);
            assert_eq!(
                routes.iter().filter(|node| node.protocol == Protocol::Iperf3)
                    .map(|node| &node.region).collect::<std::collections::BTreeSet<_>>().len(),
                expected_regions
            );
        }
        let reduced = default_regional_mirrors(true);
        assert_eq!(reduced.iter().map(|pool| pool[0].region).collect::<Vec<_>>(), ["EU-West", "US-East"]);
        let catalog = builtin_net_manifest();
        for (region, backup, ports) in [
            ("US-East", "spd-uswb.hostkey.com", (Some(5202), Some(5209))),
            ("US-West", "lg.lax.netops.me", (Some(5201), Some(5201))),
        ] {
            let nodes: Vec<_> = catalog.nodes.iter()
                .filter(|node| node.region == region && node.protocol == Protocol::Iperf3)
                .collect();
            assert_eq!(nodes.len(), region::MAX_MIRRORS);
            assert_eq!(nodes[0].provider, "Leaseweb");
            assert_eq!((nodes[0].port, nodes[0].port_max), (Some(5201), Some(5210)));
            assert_eq!(nodes[1].host.as_deref(), Some(backup));
            assert_eq!((nodes[1].port, nodes[1].port_max), ports);
            assert_eq!((nodes[1].ipv4, nodes[1].ipv6), (Some(true), Some(false)));
            assert_eq!(nodes[2].provider, "Clouvider");
        }
        let pools: Vec<_> = default_regional_mirrors(false).iter()
            .map(|pool| pool.iter().map(|mirror| mirror.host).collect::<Vec<_>>()).collect();
        assert_eq!(pools, [
            vec!["iperf-ams-nl.eranium.net", "speedtest.ams1.nl.leaseweb.net", "lon.speedtest.clouvider.net"],
            vec!["speedtest.nyc1.us.leaseweb.net", "spd-uswb.hostkey.com", "nyc.speedtest.clouvider.net"],
            vec!["speedtest.tyo11.jp.leaseweb.net", "speedtest.sin1.sg.leaseweb.net", "speedtest.hkg12.hk.leaseweb.net"],
            vec!["speedtest.lax12.us.leaseweb.net", "lg.lax.netops.me", "la.speedtest.clouvider.net"],
        ]);
        assert!(!catalog.nodes.iter().any(|node| node.protocol == Protocol::Iperf3 && node.region == "SA-BR"));
    }

    #[test]
    fn offline_mode_never_probes_network() {
        let server = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        server.set_nonblocking(true).unwrap();
        let res = run_network_benchmark(&NetBenchConfig {
            offline: true,
            quick: false,
            reduced: true,
            rtt_only: false,
            ip_family: IpFamily::Auto,
            dual_stack: false,
            probe_timeout_ms: 500,
            iperf_secs: 3,
            iperf3_bin: None,
            remote_manifest_url: Some(format!("http://{}/auto", server.local_addr().unwrap())),
            manifest: Some(ManifestSource::Https(format!("https://{}/manifest", server.local_addr().unwrap()))),
        });
        assert!(res.offline_skipped);
        assert!(res.nodes.is_empty());
        assert_eq!(server.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    }

    #[test]
    fn failed_probes_keep_their_selected_protocols_without_claiming_throughput() {
        let mut cfg = NetBenchConfig {
            offline: false,
            quick: false,
            reduced: true,
            rtt_only: false,
            ip_family: IpFamily::Ipv4Only,
            dual_stack: false,
            probe_timeout_ms: 300,
            iperf_secs: 1,
            iperf3_bin: None,
            remote_manifest_url: None,
            manifest: None,
        };
        let mut https = catalog::http_sources().remove(0);
        let mut iperf = catalog::regional_sources(true).remove(0);
        https.ipv4 = Some(false);
        iperf.ipv4 = Some(false);
        let mut report = NetworkBenchResult::default();
        for (node, engine) in [(&https, "https"), (&iperf, "iperf3")] {
            // The requested IP family is disabled, so neither probe can dial.
            let probe = measure_node(node, &cfg, None, &Dialer::default(), Instant::now());
            let status = if engine == "iperf3" { "unreachable" } else { "NodeUnreachable" };
            assert_eq!(probe.status, status);
            assert_eq!(probe.engine.as_deref(), Some(engine));
            assert!(!probe.reachable);
            publish_probe(&mut report, probe, &mut |_| {});
        }
        assert!(report.used_http() && report.used_iperf3());
        assert!(!report.iperf3_used && !report.has_throughput());
        assert_eq!(report.unverified, Some(true));

        cfg.rtt_only = true;
        let probe = measure_node(&iperf, &cfg, None, &Dialer::default(), Instant::now());
        assert_eq!(probe.engine.as_deref(), Some("tcp_rtt"));
    }

    #[test]
    fn ap_region_mirrors_stay_geographically_local() {
        let groups = default_regional_mirrors(false);
        let ap = groups.iter().find(|g| g[0].region == "AP-East").unwrap();
        assert!(ap.len() >= 2);
        assert!(ap.iter().all(|m| !m.host.contains("uztelecom")));
    }

    #[test]
    fn builds_dual_stack_iperf3_args_and_combines_retransmits() {
        let v6_args = build_iperf3_args("example.com", "5201", "3", true, true);
        assert_eq!(v6_args[0], "-6");
        assert!(v6_args.contains(&"-R"));

        let v4_args = build_iperf3_args("example.com", "5201", "3", false, false);
        assert_eq!(v4_args[0], "-4");
        assert!(!v4_args.contains(&"-R"));

        assert_eq!(combine_retransmits(Some(120), Some(80)), Some(200));
        assert_eq!(combine_retransmits(None, Some(50)), Some(50));
    }

    #[test]
    fn classifies_iperf3_port_retry_errors() {
        assert!(should_retry_iperf3_port(
            "the server is busy running a test"
        ));
        assert!(!should_retry_iperf3_port(
            "unable to connect to server: Connection refused"
        ));
        assert!(!should_retry_iperf3_port("timeout"));
        assert!(!should_retry_iperf3_port("Connection timed out"));
    }

    #[test]
    fn estimates_retransmission_rate_from_sender_bytes_or_transfer_window() {
        let measured = r#"{"start":{"tcp_mss_default":1400},"end":{"sum_sent":{
            "bytes":140000000,"bits_per_second":800000000,"seconds":4,"retransmits":10000},
            "sum_received":{"bits_per_second":377000000}}}"#;
        let t = parse_transfer(measured, 3, 1, true, false).unwrap();
        assert_eq!(t.mbps, 377.0);
        assert_eq!(t.retransmit_pct, Some(1_000_000.0 / 110_000.0));
        let legacy = r#"{"end":{"sum_sent":{"bits_per_second":584000000,"retransmits":10000}}}"#;
        assert_eq!(parse_transfer(legacy, 2, 0, false, false).unwrap().retransmit_pct, Some(1_000_000.0 / 110_829.0));
        let timed = legacy.replace("584000000", "584000000,\"seconds\":4");
        assert_eq!(parse_transfer(&timed, 2, 0, false, false).unwrap().retransmit_pct, Some(1_000_000.0 / 211_658.0));
        assert_eq!(parse_transfer(legacy, 0, 0, false, false).unwrap().retransmit_pct, None);
        let missing = r#"{"end":{"sum_received":{"bits_per_second":584000000}}}"#;
        assert_eq!(parse_transfer(missing, 2, 0, true, false).unwrap().retransmit_pct, None);
    }

    #[test]
    fn only_explicit_omit_rejections_allow_legacy_retry() {
        for error in ["unknown option -O", "illegal option -- O", "invalid option -- 'O'",
                      "server does not support --omit"] {
            assert!(rejects_omit(error));
        }
        for error in ["server busy", "timeout", "invalid option -R", "unknown error"] {
            assert!(!rejects_omit(error));
        }
    }

    #[test]
    fn steady_sender_ignores_startup_even_when_the_summary_includes_it() {
        let mut data = serde_json::json!({
            "intervals": [
                {"sum":{"omitted":true,"bytes":900000000,"seconds":1,"retransmits":70000}},
                {"sum":{"omitted":true,"bytes":800000000,"seconds":1,"retransmits":23456}},
                {"sum":{"omitted":false,"bytes":100000000,"seconds":1,"retransmits":0}},
                {"sum":{"bytes":50000000,"seconds":0.5,"retransmits":0}}
            ],
            "end":{"sum_sent":{"bits_per_second":200000000,"bytes":1200000000,"retransmits":93456},
                   "sum_received":{"bits_per_second":190000000}}
        });
        let parse = |data: &Value| parse_transfer(&data.to_string(), 2, 2, false, false).unwrap();
        let t = parse(&data);
        assert_eq!(t.mbps, 190.0);
        assert_eq!(t.startup_send_retransmits, Some(93456));
        assert_eq!((t.retransmits, t.retransmit_pct), (Some(0), Some(0.0)));
        data["intervals"][2]["sum"]["retransmits"] = 40000.into();
        data["intervals"][3]["sum"]["retransmits"] = 10.into();
        let t = parse(&data);
        assert_eq!(t.retransmits, Some(40010));
        assert!(t.retransmit_pct.unwrap() > 20.0);
        let segments = (150_000_000.0_f64 / 1448.0).ceil();
        assert_eq!(t.retransmit_pct, Some(100.0 * 40010.0 / (segments + 40010.0)));
        let mut fallback = data.clone();
        fallback["end"].as_object_mut().unwrap().remove("sum_received");
        for receiver in [None, Some(0), Some(-1)] {
            if let Some(bps) = receiver {
                fallback["end"]["sum_received"] = serde_json::json!({"bits_per_second": bps});
            }
            let steady = parse(&fallback);
            assert_eq!(steady.mbps, 800.0);
            assert_eq!(steady.retransmit_pct, t.retransmit_pct);
            assert_eq!(steady.startup_send_retransmits, Some(93456));
            let reverse = parse_transfer(&fallback.to_string(), 2, 2, true, false).unwrap();
            assert_eq!(reverse.mbps, 200.0);
        }
        data["intervals"][2]["sum"]["retransmits"] = Value::Null;
        assert_eq!(parse(&data).retransmits, None);
        data["end"]["sum_sent"]["retransmits"] = Value::Null;
        let reverse = parse_transfer(&data.to_string(), 2, 2, true, false).unwrap();
        assert_eq!(reverse.mbps, 190.0);
        assert_eq!((reverse.retransmits, reverse.retransmit_pct, reverse.startup_send_retransmits),
                   (None, None, None));
    }

    #[test]
    fn unusable_sender_windows_fall_back_to_end_summaries() {
        for intervals in [
            serde_json::json!([{"sum":{"omitted":true,"seconds":1,"bytes":9000000,"retransmits":90}}]),
            serde_json::json!([{"sum":{"seconds":0,"bytes":5000000,"retransmits":50}}]),
        ] {
            assert!(sender_window(&intervals).is_none());
            let mut data = serde_json::json!({
                "intervals": intervals,
                "end":{"sum_sent":{"bits_per_second":9000000,"bytes":144800,"retransmits":25}}
            });
            let parse = |v: &Value| parse_transfer(&v.to_string(), 3, 1, false, false).unwrap();
            let sender = parse(&data);
            assert_eq!(sender.mbps, 9.0);
            assert_eq!((sender.retransmits, sender.retransmit_pct), (Some(25), Some(20.0)));
            data["end"]["sum_received"] = serde_json::json!({"bits_per_second":7000000});
            let receiver = parse(&data);
            assert_eq!(receiver.mbps, 7.0);
            assert_eq!(receiver.retransmit_pct, sender.retransmit_pct);
        }
    }

    #[test]
    fn sender_segment_share_uses_family_mss_and_stays_below_one_hundred() {
        let raw = r#"{"intervals":[],"end":{"sum_sent":{"bytes":1448,"bits_per_second":8000,"retransmits":2}}}"#;
        let rate = |v: &str, v6| parse_transfer(v, 2, 0, false, v6).unwrap().retransmit_pct.unwrap();
        assert_eq!(rate(raw, false), 200.0 / 3.0);
        assert_eq!(rate(raw, true), 50.0);
        assert_eq!(rate(&raw.replace("1448", "1428"), true), 200.0 / 3.0);
        assert_eq!(rate(&raw.replace("1448", "1429"), true), 50.0);
        assert_eq!(rate(&raw.replace("1448", "1449"), false), 50.0);
        let extreme = raw.replace(":2}", &format!(":{}}}", u64::MAX));
        assert!((99.0..100.0).contains(&rate(&extreme, true)));
    }

    #[test]
    fn parses_iperf3_json_throughput_and_busy_error() {
        let ok_json = r#"{
          "end": {
            "sum_sent": { "bits_per_second": 945000000.0, "retransmits": 12 },
            "sum_received": { "bits_per_second": 932500000.0 }
          }
        }"#;
        let (mbps, retr) = parse_iperf3_json(ok_json).unwrap();
        assert!((mbps - 932.5).abs() < 0.01);
        assert_eq!(retr, Some(12));

        let busy_json = r#"{"error": "the server is busy running a test"}"#;
        assert!(parse_iperf3_json(busy_json).is_err());
    }
}

#[cfg(test)]
mod tests_runtime;
