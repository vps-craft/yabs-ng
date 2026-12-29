**English** | [简体中文](./README.zh-CN.md)

# yabs-ng

An offline-first performance measurement and stability audit tool for Linux servers and VPSs. It records CPU throughput, memory latency, disk response and optional network measurements alongside the conditions under which they were collected.

**v0.19.0** · Report schema **1.4.0** · Suite revision **11** · MIT

Active **0.x** development. Reports from unusual hosts, older kernels and restricted containers are welcome in [Issues](https://github.com/vps-craft/yabs-ng/issues).

## Quick start

The Linux launcher downloads the latest release and checks its SHA-256 digest. For zero outbound requests from start to finish, transfer a verified binary first and run `yabs-ng run` locally.

> **Before going online** — Network runs attempt to share a redacted report by default and may install a missing `iperf3` via the package manager. Append `--no-upload --no-auto-install` to keep results local and skip package installation.

**1. Quick offline check.** Allow roughly 30 seconds for CPU, memory and adaptive disk tests. The benchmark itself makes no network requests and saves no reports by default.

```sh
curl -fsSL https://raw.githubusercontent.com/vps-craft/yabs-ng/main/run.sh | sh
```

**2. Quick with networking.** Adds HTTP(S) and, with `iperf3`, probes EU-West and US-East.

```sh
curl -fsSL https://raw.githubusercontent.com/vps-craft/yabs-ng/main/run.sh | sh -s -- --net
```

**3. Full audit.** Extends the CPU window, targets four regions and saves HTML with inline SVG, JSON and Markdown. Append `--offline` to omit external probes and sharing while keeping all three files.

```sh
curl -fsSL https://raw.githubusercontent.com/vps-craft/yabs-ng/main/run.sh | sh -s -- --full
```

**4. Inspect a Quick run.** Expand terminal details and open `report.html` offline in English or Chinese. Save the JSON for comparison.

```sh
curl -fsSL https://raw.githubusercontent.com/vps-craft/yabs-ng/main/run.sh | sh -s -- --audit --html-out report.html --json-out before.json
```

**5. Compare two runs.** Repeat step 4 with `after.json` and a different HTML filename. Put the baseline first. With an installed binary, use `yabs-ng diff before.json after.json`.

```sh
curl -fsSL https://raw.githubusercontent.com/vps-craft/yabs-ng/main/run.sh | sh -s -- diff before.json after.json
```

### Linux packages and verification

The [release workflow](./.github/workflows/release.yml) builds static musl binaries and Debian `.deb`, RPM `.rpm`, Alpine `.apk` and Arch `.pkg.tar.zst` packages for `x86_64`, `aarch64` and `riscv64`. Choose the matching [release asset](https://github.com/vps-craft/yabs-ng/releases), `SHA256SUMS` and `SHA256SUMS.sigstore.json` from the same release.

Verify the checksum list with Sigstore Cosign, then check the file against the list. Confirm that your exact filename passes before installing with the distribution package manager or placing the executable on `PATH` as `yabs-ng`.

```sh
cosign verify-blob \
  --bundle SHA256SUMS.sigstore.json \
  --certificate-identity-regexp '^https://github\.com/vps-craft/yabs-ng/\.github/workflows/release\.yml@refs/tags/v' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  SHA256SUMS &&
sha256sum -c SHA256SUMS --ignore-missing
```

## Why yabs-ng?

### Can the disk sustain its write rate?

A host writeback cache can inflate even direct I/O results. The disk workload uses incompressible ChaCha8 data. The Linux write probe tries `O_DIRECT`, times `fdatasync` and reports throughput including the flush. Compare it with large-block writes, their rate decay and 4 KiB QD1/QD4 tail latency. Buffered fallback excludes guest cache copy speed from the evidence. Weak signals alone yield `Host cache unconfirmed`. Even a `WATCH` cannot establish physical durability.

### What else was using the CPU?

On Linux, read `%steal` and cgroup throttling alongside CPU, memory and I/O pressure stall information (PSI). `Bench other CPU` subtracts the benchmark process's CPU time from activity on the observed CPUs during measurement. This helps separate local work from scheduling pressure when the one-minute load average still reflects a previous run. It cannot identify a particular process or neighboring VM.

### Did TCP settle after startup?

When time and peer support permit, `iperf3` omits warmup and reports startup send retransmissions separately. Check the affected direction's throughput. High throughput with persistent retransmissions can suggest policing or aggressive congestion control. Low throughput can suggest congestion or loss. The estimated retransmission percentage alone cannot measure packet loss.

### What fits on a small VPS?

The native suite runs without external benchmark tools. Preflight scales workloads to available resources and the supervisor limits elapsed time. With 256 MiB effectively available on Linux, default Full targets 2 s single-core, 6 s multi-core and a disk file of up to 256 MiB. Memory bandwidth and latency tests each use at most 32 MiB and skip huge-page requests. Space, permissions or deadlines may still prevent individual tests from finishing.

## Run profiles and reports

Default native targets before resource adjustments. CPU windows exclude warmup. Region counts apply to `iperf3` and indicate planned coverage.

| Profile | Workload | CPU single / multi | Regions | Total budget | Auto-share |
| --- | --- | ---: | ---: | ---: | --- |
| Quick (default) | CPU, memory, disk | 3 / 6 s | 0 | 60 s | No |
| Quick `--net` | Quick + network | 3 / 6 s | 2 | 60 s | Yes |
| Quick `--net --all-regions` | Quick + network | 3 / 6 s | 4 | 60 s | Yes |
| `--full` | Extended CPU, memory, adaptive disk, network | 6 / 24 s | 4 | 240 s | Yes |
| `--soak` | Sustained CPU, memory, longer disk tests when feasible, network | 6 / 120 s | 4 | 360 s | Yes |

- **Time.** `--max-duration` overrides the total budget in seconds. Networking gets at most 60 s within the remaining time. Disk gets up to 25 s, or 60 s on a non-degraded Soak. For Soak, `--cpu-secs` sets the multi-core window (clamped to 2–600 s). Its automatic total budget is the larger of 360 s and that window plus 180 s.
- **Coverage.** Four regions add AP-East and US-West. Quick checks that both directions can fit at least 2 s each plus control and cleanup before starting a transfer. Extra regions share the same budget. A custom `--net-manifest` selects all its regions. Use `--no-remote-manifest` to skip automatic catalog retrieval. Built-in HTTP(S) works without `iperf3`.
- **Output.** `--simple` and `--audit` select terminal detail independently of workload. Full and Soak automatically save all three report formats. The standalone HTML includes SVG charts, expandable evidence, light and dark themes and one-click Markdown and BBCode cards limited to fixed labels, numbers and warning summaries.

### Comparing reports

`diff` defaults to `compare`. Check environment differences first. Incompatible CPU scales or incompatible suite revisions block CPU percentage comparisons. The CPU noise band is twice the root sum of squares of both coefficients of variation (CV), with a 3% fallback if either is missing. Regression mode compares network medians over matched reachable endpoints.

```sh
yabs-ng diff before.json after.json --markdown
yabs-ng diff before.json after.json --mode regression --fail-on-regression 10 --json
```

The second command exits with code 2 when a regression reaches 10% and exceeds the noise band.

## Limitations and non-goals

- **Score scale.** Native Index v3 combines eight kernels with integer, floating-point and AI weights of 50%, 30% and 20% in a geometric mean. Compare v3 scores within the same revision and calibration. There is no conversion to Geekbench 6 or 7. Select `--gb 6` or `--gb 7` with `--net` or `--full`. Geekbench Tryout requires separate consent via `--upload`. Soak excludes Geekbench.
- **Public endpoints.** Third-party servers can be busy, rate-limited or unreachable over IPv6. Quick favors two regions to leave room for both directions. A missing direction is unknown. Retest the relevant route before drawing conclusions about the server port.
- **Platform.** Linux is the primary target. macOS has native host probes. FreeBSD coverage includes a compile check of the platform layer. Neither supplies the Linux `io_uring`, PSI, cgroup or `%steal` data paths. Old kernels, containers and seccomp restrictions can also limit visibility on Linux. Look for fallback engines, omitted fields or `N/A` before interpreting a zero.
- **Time and population.** A single run samples one interval. Repeat at peak and off-peak hours for time-of-day effects. The CLI has no multi-host `matrix` ranking or large public hardware percentile baseline.
- **Authorized use.** Intended solely for benchmarking hosts and network endpoints you own or are explicitly authorized to test. Do not use `--net-manifest` or automation scripts to probe or load-test unauthorized third-party targets.
- **Compatibility.** Schema 1.4.0 retains backward reading support for historical reports. Tool version, wire format and workload revision evolve independently. CLI behavior, documentation and visual presentation may change during 0.x.

## Privacy, retention and deletion

Default Quick makes no external requests or uploads. Use `--offline` with Full or Soak to enforce the same boundary. To test the network without publishing a yabs-ng report, use `--no-upload`, `YABS_NO_UPLOAD=1` or `YABS_SHARE=0`. Test endpoints still see the connection. Geekbench's `--upload` is independent.

Local output is redacted by default. Even with `--no-redact`, the CLI redacts a separate copy before sharing, masking hostnames, private IPs, UUIDs, serial numbers, local paths, sensitive URLs and custom node labels. The report records a custom manifest by source type, without its URL. Review local files before publication. Hardware and performance characteristics can still be distinctive.

The CLI writes requested local reports first. It sends redacted JSON and an 88-column terminal snapshot to [the default service](https://yabs-ng.vps-craft.com). Anyone with the share link can read the report and view the terminal snapshot. The interactive HTML and copyable cards stay local. The service defaults to permanent retention. Keep your own JSON archive.

Save the `.delete-token` file (mode `0600`) at the path printed by the CLI, normally beside the JSON or in the current directory. To delete a report, send `DELETE /api/v1/reports/<id>` to the same service with `Authorization: Bearer <token>`. Deletion cannot recall downloaded or cached copies. Never attach the token to an issue.

## Reference and contributions

- [Measurement specification](./docs/SPEC-METROLOGY.md) · [Workspace architecture](./docs/ARCHITECTURE.md)
- [Report fields and units](./schema/README.md) · [Schema compatibility](./docs/SCHEMA-COMPATIBILITY.md) · [Network manifest](./schema/net-manifest-v1.schema.json)
- [Sharing and deletion policy](./docs/SHARE-RETENTION.md) · [Changelog](./CHANGELOG.md) · [Contributing](./CONTRIBUTING.md)

For reproducible [bug reports](https://github.com/vps-craft/yabs-ng/issues), include the version, command, kernel, virtualization or container limits, expected behavior and what you observed. Attach reviewed, redacted JSON or `--audit` output when possible.

Released under the [MIT License](./LICENSE). Third-party product and company names (including Geekbench, Cloudflare, Leaseweb, Eranium, Apple, and Linux) are trademarks of their respective owners; yabs-ng is an independent project and is not affiliated with or endorsed by them.
