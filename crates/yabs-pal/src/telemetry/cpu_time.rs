use super::cpu_counters;
use std::collections::HashSet;

#[derive(Default)]
struct Ticks {
    total: u64,
    active: u64,
}

/// One endpoint of a native CPU phase. Both proc files count USER_HZ ticks.
pub struct CpuTimeSnapshot {
    system: Ticks,
    allowed: Option<Ticks>,
    process: u64,
}

impl CpuTimeSnapshot {
    pub fn read(available_cpus: &[usize]) -> Option<Self> {
        if !cfg!(target_os = "linux") {
            return None;
        }
        // The CPU list can extend beyond the sampler's 4 KiB hot buffer.
        let stat = std::fs::read_to_string("/proc/stat").ok()?;
        let process = std::fs::read("/proc/self/stat").ok()?;
        Self::parse(&stat, &process, available_cpus)
    }

    fn parse(stat: &str, process: &[u8], available_cpus: &[usize]) -> Option<Self> {
        let mut lines = stat.lines();
        let mut aggregate = lines.next()?.split_ascii_whitespace();
        if aggregate.next()? != "cpu" {
            return None;
        }
        let (total, _, active) = cpu_counters(aggregate)?;
        let mut missing: HashSet<_> = available_cpus.iter().copied().collect();
        let mut allowed = Ticks::default();
        for line in lines {
            if missing.is_empty() || !line.starts_with("cpu") {
                break;
            }
            let mut fields = line.split_ascii_whitespace();
            let cpu = fields.next()?.strip_prefix("cpu")?.parse::<usize>().ok()?;
            if missing.remove(&cpu) {
                let (total, _, active) = cpu_counters(fields)?;
                allowed.total = allowed.total.checked_add(total)?;
                allowed.active = allowed.active.checked_add(active)?;
            }
        }
        Some(Self {
            system: Ticks { total, active },
            allowed: (!available_cpus.is_empty() && missing.is_empty()).then_some(allowed),
            process: process_ticks(process)?,
        })
    }

    pub fn other_busy_pct(self, end: Self) -> Option<f64> {
        // Use the same scope at both ends, even if a CPU went offline.
        let (start_cpu, end_cpu) = self
            .allowed
            .zip(end.allowed)
            .unwrap_or((self.system, end.system));
        let total = end_cpu.total.checked_sub(start_cpu.total)?;
        let active = end_cpu.active.checked_sub(start_cpu.active)?;
        let own = end.process.checked_sub(self.process)?;
        (total > 0).then(|| (100.0 * active.saturating_sub(own) as f64 / total as f64).min(100.0))
    }
}

fn process_ticks(stat: &[u8]) -> Option<u64> {
    // comm may contain spaces, parentheses and non-UTF-8 bytes. Field 3
    // follows its final ')'. Fields 14 and 15 include all process threads.
    let end = stat.iter().rposition(|&b| b == b')')?;
    let mut fields = std::str::from_utf8(&stat[end + 1..])
        .ok()?
        .split_ascii_whitespace();
    let user = fields.nth(11)?.parse::<u64>().ok()?;
    user.checked_add(fields.next()?.parse().ok()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: &[u8] = b"42 (a tricky ) comm (name)) R 4 5 6 7 8 9 10 11 12 13 9 1 200 300";
    const END: &[u8] = b"42 (renamed \xff) S 4 5 6 7 8 9 10 11 12 13 35 5 800 900";

    #[test]
    fn process_time_uses_utime_and_stime_after_final_parenthesis() {
        assert_eq!(process_ticks(START), Some(10));
        assert_eq!(process_ticks(END), Some(40));
        assert_eq!(process_ticks(b"42 (broken"), None);
        assert_eq!(process_ticks(b"42 (short) R 4"), None);
    }

    #[test]
    fn cpuset_covers_worker_and_observer_without_guest_or_steal_double_counting() {
        // Non-contiguous IDs 2 and 7 include the pinned observer. CPU 3
        // is fully busy but outside our allowed set.
        let before = "cpu 100 0 0 200 0 0 0 0\ncpu2 10 0 0 20 0 0 0 0\ncpu7 5 0 0 0 0 0 0 0";
        let after = "cpu 400 0 0 200 0 0 0 0\ncpu2 30 2 3 70 10 2 3 10 18 2\ncpu3 100 0 0 0 0 0 0 0\ncpu7 15 0 10 80 0 0 0 0 5 0";
        let start = CpuTimeSnapshot::parse(before, START, &[2, 7]).unwrap();
        let end = CpuTimeSnapshot::parse(after, END, &[2, 7]).unwrap();
        // (30 + 20 active - 30 own) / (100 + 100 total).
        assert_eq!(start.other_busy_pct(end), Some(10.0));
    }

    #[test]
    fn missing_cpu_uses_aggregate_at_both_endpoints() {
        let before = "cpu 100 0 0 200 0 0 0 0\ncpu1 10 0 0 2 0 0 0 0\ncpu2 1 0 0 2 0 0 0 0";
        let after = "cpu 150 0 0 250 0 0 0 0\ncpu1 20 0 0 30 0 0 0 0";
        for cpus in [&[1, 2][..], &[]] {
            let start = CpuTimeSnapshot::parse(before, START, cpus).unwrap();
            let end = CpuTimeSnapshot::parse(after, END, cpus).unwrap();
            assert_eq!(start.other_busy_pct(end), Some(20.0));
        }
    }

    #[test]
    fn quantization_saturates_but_counter_resets_and_empty_windows_are_missing() {
        let sample =
            |stat: &str, process: &[u8]| CpuTimeSnapshot::parse(stat, process, &[]).unwrap();
        let a = "cpu 10 0 0 10 0 0 0 0";
        let b = "cpu 30 0 0 50 0 0 0 0";
        assert_eq!(sample(a, START).other_busy_pct(sample(b, END)), Some(0.0));
        assert_eq!(sample(a, START).other_busy_pct(sample(a, START)), None);
        assert_eq!(sample(b, START).other_busy_pct(sample(a, END)), None);
        assert_eq!(sample(a, END).other_busy_pct(sample(b, START)), None);
        assert_eq!(
            sample(a, START).other_busy_pct(sample("cpu 30 0 0 0 0 0 0 0", START)),
            Some(100.0)
        );
        assert!(CpuTimeSnapshot::parse("cpu 1 2 3", START, &[]).is_none());
    }
}
