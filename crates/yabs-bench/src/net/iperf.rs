use super::{
    classify_iperf_error, combine_retransmits, probe_deadline, probe_rtt, run_iperf3_single,
    tcp_failure, time_left, Dialer, Iperf3FailureDetail, IperfFailure, NetBenchConfig,
    NetworkNodeProbe, NetworkTransferFailure, Node, NodeFailure,
};
use crate::cmd::is_aborted;
use std::hash::{BuildHasher, RandomState};
use std::time::{Duration, Instant};

const MAX_ATTEMPTS: u32 = 3;
const MIN_TRANSFER_SECS: u64 = 2;
const LOW_RTT_BUFFER: Duration = Duration::from_millis(3500);
const HIGH_RTT_BUFFER: Duration = Duration::from_millis(4500);
// Reserve the TERM/KILL grace periods and polling overhead in the node budget.
const CLEANUP_ALLOWANCE: Duration = Duration::from_millis(450);

#[derive(Clone, Copy)]
pub(super) struct Budget {
    pub(super) send: Instant,
    pub(super) end: Instant,
}

impl From<Instant> for Budget {
    fn from(end: Instant) -> Self {
        Self { send: end, end }
    }
}

impl Budget {
    pub(super) fn capped_at(self, deadline: Instant) -> Self {
        Self {
            send: self.send.min(deadline),
            end: self.end.min(deadline),
        }
    }
}

// The minimum measured window and process cleanup never shrink. In short
// Quick slots only, bound control latency more tightly than in Full.
const QUICK_LOW_BUFFER: Duration = Duration::from_millis(1500);
const QUICK_HIGH_BUFFER: Duration = Duration::from_secs(2);
const PAIR_MARGIN: Duration = Duration::from_millis(100);

fn floor(buffer: Duration) -> Duration {
    Duration::from_secs(MIN_TRANSFER_SECS) + buffer + CLEANUP_ALLOWANCE
}

pub(super) fn has_attempt_budget(deadline: Instant, quick: bool) -> bool {
    let minimum = if quick { floor(QUICK_LOW_BUFFER) * 2 + PAIR_MARGIN } else { floor(LOW_RTT_BUFFER) };
    time_left(deadline) >= minimum
}

#[derive(Debug, PartialEq, Eq)]
struct TransferPlan {
    omit_secs: u64,
    secs: u64,
    timeout: Duration,
}

fn control_buffer(rtt_ms: f64) -> Duration {
    if rtt_ms >= 100.0 {
        HIGH_RTT_BUFFER
    } else {
        LOW_RTT_BUFFER
    }
}

fn pair_budget(now: Instant, budget: Budget, rtt_ms: f64, quick: bool) -> Option<(Instant, Duration)> {
    let available = budget.end.saturating_duration_since(now);
    let normal = control_buffer(rtt_ms);
    if !quick {
        // Retain the extended profile's existing single-direction fallback.
        let send = if available < floor(normal) * 2 { budget.send } else { budget.send.min(budget.end - floor(normal)) };
        return Some((send, normal));
    }
    let buffer = if available >= floor(normal) * 2 + PAIR_MARGIN {
        normal
    } else if rtt_ms >= 100.0 {
        QUICK_HIGH_BUFFER
    } else {
        QUICK_LOW_BUFFER
    };
    let minimum = floor(buffer);
    if available < minimum * 2 + PAIR_MARGIN {
        return None;
    }
    let send = budget.send.min(budget.end - minimum - PAIR_MARGIN);
    (send.saturating_duration_since(now) >= minimum).then_some((send, buffer))
}

fn transfer_plan(requested: u64, rtt_ms: f64, available: Duration, allow_omit: bool, buffer: Duration) -> Option<TransferPlan> {
    let cap = if rtt_ms >= 100.0 { 3 } else { 4 };
    let room = available
        .saturating_sub(CLEANUP_ALLOWANCE + buffer)
        .as_secs();
    if room < MIN_TRANSFER_SECS {
        return None;
    }
    let omit_secs = if !allow_omit || room == MIN_TRANSFER_SECS {
        0
    } else if rtt_ms >= 100.0 && room >= 5 && requested >= 3 {
        2
    } else {
        1
    };
    let secs = requested.clamp(MIN_TRANSFER_SECS, cap).min(room - omit_secs);
    Some(TransferPlan {
        omit_secs,
        secs,
        timeout: Duration::from_secs(omit_secs + secs) + buffer,
    })
}

pub(super) fn measure(
    node: &Node,
    cfg: &NetBenchConfig,
    program: Option<&str>,
    dialer: &Dialer,
    budget: Budget,
    result: &mut NetworkNodeProbe,
) -> Result<(), NodeFailure> {
    let first = result.port;
    let last = program.and(node.port_max).unwrap_or(first).max(first);
    let count = u32::from(last) - u32::from(first) + 1;
    // Spread independent benchmark processes across a public server's pool.
    let start = if cfg.manifest.is_some() {
        0
    } else {
        RandomState::new().hash_one((&result.host, first)) % u64::from(count)
    };
    let mut failure = NodeFailure::Timeout;
    let mut partial: Option<NetworkNodeProbe> = None;
    let mut busy_retries = 0;
    for index in 0..count.min(MAX_ATTEMPTS) {
        if is_aborted() || (program.is_some() && !has_attempt_budget(budget.send, cfg.quick)) {
            failure = NodeFailure::Timeout;
            result.iperf3_diagnostics.get_or_insert_default().connect =
                Some(Iperf3FailureDetail::Budget);
            if let Some(best) = &mut partial {
                best.iperf3_diagnostics.get_or_insert_default().connect =
                    Some(Iperf3FailureDetail::Budget);
            }
            break;
        }
        if index > 0 {
            busy_retries += 1;
        }
        let port = first + ((start as u32 + index) % count) as u16;
        let mut attempt = NetworkNodeProbe {
            port,
            host: result.host.clone(),
            region: result.region.clone(),
            provider: result.provider.clone(),
            engine: result.engine.clone(),
            mirrors_tried: program.map(|_| 1),
            busy_retries: program.map(|_| busy_retries),
            ..Default::default()
        };
        let outcome = measure_port(cfg, program, dialer, budget, &mut attempt);
        if outcome.is_ok() && attempt.send_mbps.is_some() && attempt.recv_mbps.is_some() {
            *result = attempt;
            return Ok(());
        }
        if partial.is_none() && (attempt.send_mbps.is_some() || attempt.recv_mbps.is_some()) {
            partial = Some(attempt.clone());
        }
        *result = attempt;
        match outcome {
            Err(NodeFailure::Busy) => failure = NodeFailure::Busy,
            Err(error) => {
                failure = error;
                break;
            }
            Ok(()) => break,
        }
    }
    let outcome = if let Some(measured) = partial {
        *result = measured;
        Ok(())
    } else {
        Err(failure)
    };
    result.busy_retries = program.map(|_| busy_retries);
    outcome
}

fn measure_port(
    cfg: &NetBenchConfig,
    program: Option<&str>,
    dialer: &Dialer,
    budget: Budget,
    result: &mut NetworkNodeProbe,
) -> Result<(), NodeFailure> {
    let mut connect_end = probe_deadline(cfg, budget.send);
    if cfg.quick && program.is_some() {
        connect_end = connect_end.min(Instant::now() + Duration::from_millis(1200));
    }
    let (rtt, peer) = probe_rtt(&result.host, result.port, dialer, connect_end)
    .map_err(|error| {
        use Iperf3FailureDetail::{Connect, Refused, Timeout};
        let detail = match error.kind() {
            std::io::ErrorKind::TimedOut => Timeout,
            std::io::ErrorKind::ConnectionRefused => Refused,
            _ => classify_iperf_error(&error.to_string()).unwrap_or(Connect),
        };
        result.iperf3_diagnostics.get_or_insert_default().connect = Some(detail);
        tcp_failure(&error)
    })?;
    let rtt_ms = rtt.p50_ms;
    result.rtt_ms = Some(rtt_ms);
    result.rtt = Some(rtt);
    result.ip_family = Some(peer.ip().into());
    let Some(program) = program else {
        result.send_failure = Some(NetworkTransferFailure::Unavailable);
        result.recv_failure = Some(NetworkTransferFailure::Unavailable);
        return Err(NodeFailure::NodeUnreachable);
    };
    // Recheck after DNS and RTT, including on every busy port retry.
    let now = Instant::now();
    let Some((send_end, buffer)) = pair_budget(now, budget, rtt_ms, cfg.quick) else {
        result.iperf3_diagnostics.get_or_insert_default().send = Some(Iperf3FailureDetail::Budget);
        return Err(NodeFailure::Timeout);
    };
    let short_pair = budget.end.saturating_duration_since(now) < floor(buffer) * 2;
    let mut omit_supported = true;
    let mut transfer = |reverse: bool| {
        let deadline = if reverse { budget.end } else { send_end };
        let minimum_only = !reverse && short_pair;
        let requested = if minimum_only { MIN_TRANSFER_SECS } else { cfg.iperf_secs };
        let plan = |allow_omit| {
            transfer_plan(requested, rtt_ms, time_left(deadline), allow_omit, buffer)
                .filter(|_| !is_aborted())
        };
        let run = |p: TransferPlan| {
            run_iperf3_single(program, peer, p.secs, p.omit_secs, reverse, p.timeout)
        };
        let first = plan(omit_supported && !minimum_only)
            .ok_or_else(|| IperfFailure::new(Iperf3FailureDetail::Budget))?;
        match run(first) {
            Err(error) if error.omit_rejected => {
                // Re-plan against the same absolute deadline, never a fresh budget.
                omit_supported = false;
                plan(false).map_or(Err(error), run)
            }
            result => result,
        }
    };
    let sent = transfer(false);
    match sent {
        Ok(t) => {
            result.send_mbps = Some(t.mbps);
            result.send_retransmits = t.retransmits;
            result.send_retransmit_pct = t.retransmit_pct;
            result.startup_send_retransmits = t.startup_send_retransmits;
        }
        Err(failure) => {
            result.send_failure = Some(failure.kind.transfer_failure());
            result.iperf3_diagnostics.get_or_insert_default().send = Some(failure.detail);
            if failure.kind != NodeFailure::Failed {
                return Err(failure.kind);
            }
        }
    }
    let received = transfer(true);
    match received {
        Ok(t) => {
            result.recv_mbps = Some(t.mbps);
            result.recv_retransmits = t.retransmits;
            result.recv_retransmit_pct = t.retransmit_pct;
        }
        Err(failure) => {
            result.recv_failure = Some(failure.kind.transfer_failure());
            result.iperf3_diagnostics.get_or_insert_default().recv = Some(failure.detail);
        }
    }
    result.retransmits = combine_retransmits(result.send_retransmits, result.recv_retransmits);
    result.retransmit_pct = result.peak_retransmit_pct();
    // Scope describes the peak (send wins a tie). A tight reverse window
    // or a legacy peer can make the two directions use different plans.
    let source = if result.retransmit_direction() == Some("recv") {
        received.ok()
    } else {
        sent.ok().or(received.ok())
    };
    if let Some(t) = source {
        result.omit_secs = Some(t.omit_secs);
        result.retransmit_scope = Some(if t.omit_secs > 0 { "steady_state" } else { "full_window" }.into());
    }
    match (sent, received) {
        // A failed forward attempt must never turn a reverse busy into a port retry.
        (Err(failure), Err(_)) => Err(failure.kind),
        (Ok(_), Err(failure)) if failure.kind == NodeFailure::Busy => Err(failure.kind),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_requires_a_complete_pair_after_rtt_and_keeps_reverse_headroom() {
        let now = Instant::now();
        for (rtt, minimum_ms) in [(35.0, 8000), (200.0, 9000)] {
            for ms in (7000..=16000).step_by(25) {
                let end = now + Duration::from_millis(ms);
                let Some((send, buffer)) = pair_budget(now, end.into(), rtt, true) else {
                    assert!(ms < minimum_ms);
                    continue;
                };
                assert!(ms >= minimum_ms);
                for omit in [false, true] {
                    let forward = transfer_plan(3, rtt, send - now, omit, buffer).unwrap();
                    let left = end - now - forward.timeout - CLEANUP_ALLOWANCE - PAIR_MARGIN;
                    let reverse = transfer_plan(3, rtt, left, omit, buffer).unwrap();
                    assert!(forward.secs >= 2 && reverse.secs >= 2);
                    assert!(reverse.timeout + CLEANUP_ALLOWANCE <= left);
                    if !omit {
                        assert_eq!(forward.omit_secs + reverse.omit_secs, 0);
                    }
                }
            }
        }
    }

    #[test]
    fn every_plan_respects_the_deadline_including_legacy_retries() {
        for rtt in [25.0, 100.0, 250.0] {
            for ms in (0..=16000).step_by(25) {
                let available = Duration::from_millis(ms);
                for allow_omit in [false, true] {
                    let Some(plan) = transfer_plan(5, rtt, available, allow_omit, control_buffer(rtt)) else {
                        assert!(available < control_buffer(rtt) + CLEANUP_ALLOWANCE
                            + Duration::from_secs(MIN_TRANSFER_SECS));
                        continue;
                    };
                    assert!(plan.secs >= MIN_TRANSFER_SECS);
                    assert!(allow_omit || plan.omit_secs == 0);
                    assert!(plan.omit_secs < 2 || (rtt >= 100.0 && plan.secs >= 3));
                    assert_eq!(plan.timeout, Duration::from_secs(plan.omit_secs + plan.secs) + control_buffer(rtt));
                    assert!(plan.timeout + CLEANUP_ALLOWANCE <= available);
                }
            }
        }
    }

    #[test]
    fn high_rtt_transfers_leave_control_and_teardown_headroom() {
        for (rtt, available_ms, requested, omit_secs, expected_secs, expected_timeout_ms) in [
            (35.0, 8950, 5, 1, 4, 8500),
            (35.0, 8000, 5, 1, 3, 7500),
            (99.9, 6950, 4, 1, 2, 6500),
            (100.0, 9950, 5, 2, 3, 9500),
            (100.0, 9949, 5, 1, 3, 8500),
            (100.0, 8000, 5, 1, 2, 7500),
            (200.0, 7200, 3, 0, 2, 6500),
            (230.0, 6950, 1, 0, 2, 6500),
        ] {
            let available = Duration::from_millis(available_ms);
            let plan = transfer_plan(requested, rtt, available, true, control_buffer(rtt)).unwrap();
            assert_eq!(
                plan,
                TransferPlan {
                    omit_secs,
                    secs: expected_secs,
                    timeout: Duration::from_millis(expected_timeout_ms)
                }
            );
            assert_eq!(
                plan.timeout - Duration::from_secs(plan.omit_secs + plan.secs),
                control_buffer(rtt)
            );
            assert!(plan.timeout + CLEANUP_ALLOWANCE <= available);
        }
        assert!(transfer_plan(3, 200.0, Duration::from_millis(6949), true, HIGH_RTT_BUFFER).is_none());
        assert!(transfer_plan(3, 35.0, Duration::from_millis(5949), true, LOW_RTT_BUFFER).is_none());
    }
}
