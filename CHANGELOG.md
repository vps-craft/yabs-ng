# 更新日志

## v0.19.0

报告沿用 Schema 1.4.0，套件修订号保持为 11。不改动 CPU、内存、磁盘采集内核及既定评分阈值，重点重构 Quick `--net` 网络预算与区域探测策略，显著降低预算耗尽导致的单向 `partial` 率。

### Quick `--net` 聚焦双核心区域与双向预算守卫

- Quick `--net` 默认探测 `EU-West` 与 `US-East` 两个核心区域（各含 3 家独立运营商镜像），完整 4 区域留给 `--full`、`--soak` 或显式传入 `--all-regions`；自定义 `--net-manifest` 仍按清单全量探测，既有 `--reduce-net` 参数保持兼容。
- 动态公平分配 Quick 剩余网络预算，未用完的时间自动滚转给后续区域；将 Quick 区域连接探针封顶在 1.2 秒，限制故障或超时区域消耗。
- 启动 Send 前重新核算双向传输、控制与清理预算，预算紧张时优先压缩控制等待并保底每方向至少 2 秒稳态测量；明确区分单区域止损与全局预算耗尽。
- 在 Network Note、`README.md` 与 `docs/SPEC-METROLOGY.md` 同步披露 Quick 双区域默认策略。

### CI 优化

- 将 `macos-basics` 调整为 `workflow_dispatch` 按需触发（默认跳过，避免 macOS 托管队列阻塞日常 Linux 流水线），需要时可手动传 `run_macos=true` 执行。

## v0.18.0

报告沿用 Schema 1.4.0，套件修订号保持为 11。不改动采集内核、评分权重、既定阈值以及 88/50 列终端快照，重点升级离线 HTML/SVG 可视化审计报告、脱敏分享卡片与永久留存口径文档。

### 离线双语 HTML/SVG 审计报告

- 重构 `--html-out` 生成的单文件离线审计报告：内置中英文实时切换、深浅主题切换与可折叠审计抽屉（完整保留 `Bench other CPU` 等底层指标），无任何外部网络请求并保持严格内联 CSP SHA-256 校验。
- 新增 CPU、内存层次延迟、磁盘吞吐/延迟、网络与时序遥测内联 SVG 图表，优化密集刻度避让与缺失采样断点表达；磁盘动态 OS 错误独立转义隔离，语言切换后原文逐字不变。

### 隐私优先的论坛分享卡片

- 离线报告工具栏支持一键复制 Markdown 与 BBCode 评测卡片，仅使用固定标签、数值指标与告警摘要，不转发主机名、IP、自定义节点等原始字符串。

### 永久留存与文档同步

- 同步更新 `docs/SHARE-RETENTION.md` 与 `README.md`，对齐线上分享服务（`yabs-ng.vps-craft.com`）已生效的永久留存策略、历史截断边界、自助删除范围及 `384 KiB / 160 KiB` 体积上限。

## v0.17.1

报告沿用 Schema 1.4.0，套件修订号保持为 11。不改动采集内核、评分权重和既定阈值，仅修正本地背景负载归因。

### 本地背景负载归因修正

- 改用评测窗口内扣除本进程自身开销后的实时外部 CPU 占用（`bench_other_cpu_busy_pct`）进行归因，不再仅凭启动前残余的 1 分钟平均负载误判干净宿主机为 `Local background load`。
- 完整多核测量结束后，排除单核阶段空闲核上的外部活动对本地负载判定的干扰，将真实的调度队列争抢准确归类为 `Elevated CPU queue contention`。

## v0.17.0

报告沿用 Schema 1.4.0，套件修订号保持为 11。磁盘新增 6 个可选 JSON 字段，保留原始吞吐量、延迟和 `DISK` 评级公式。

### fio 与原生磁盘引擎测量口径对齐

- 两套引擎复用预先填充不可压缩数据的测试文件，按 50/50 混合读写进行有放回随机采样。稳态测量前预热 1 秒，测试窗口不足 2 秒或预算紧张时自动取消预热。
- 4K、64K、512K、1M 的异步队列深度上限依次为 QD 32/32/32/4，fio 单 job 对齐原生单环。同步回退时两者均采用 QD 8/8/8/4 上限。
- fio 通过 `--output-format=json+` 获取读写完成延迟直方图，按每个区间的操作数合并后计算 P50/P99。原生引擎的 `clat` 只计入从实际提交 I/O 到收到完成通知的时间，使用相同的分位数算法。

### 宿主机写回缓存识别

- `Probe write` 优先使用 Linux `O_DIRECT` 或 macOS `F_NOCACHE`。文件系统拒绝直写时，在原预算内回退到缓冲写，排除客户机 Page Cache 拷贝速度对判定的干扰。
- 分别记录探针刷盘耗时 `fdatasync_ms`、含刷盘写速 `probe_sync_write_mbps`、大块写后刷盘耗时 `large_write_fdatasync_ms` 和大块写前后半段的速率衰减 `write_burst_decay_pct`。
- `host_cache_suspected` 与 `host_cache_signals` 披露判断及依据。直写探针显示刷盘显著拖慢写入，且有独立的写速倒挂或衰减证据时，Verdict 提示 `WATCH`。大块写速极端倒挂且同时出现低 4K IOPS 和高 QD1 P99 时也会提示 `WATCH`。单一弱信号仅作 `NOTE`，避免仅凭高写速误判带掉电保护的 NVMe。

## v0.16.0

报告沿用 Schema 1.4.0，套件修订号保持为 11。网络节点新增 5 个可选 JSON 字段，保留原有的 `retransmits` 和 `retransmit_pct`。

### 网络稳态测量

- 将 `iperf3 -O` 预热计入原有网络时间预算。RTT 低于 100 ms 时优先预热 1 秒，RTT 达到 100 ms 且能保留至少 3 秒稳态测量时预热 2 秒。时间紧张时逐级缩短或取消预热。旧镜像明确拒绝 `-O` 时，若剩余时间充足，自动取消预热重试一次。`omit_secs` 和 `retransmit_scope` 记录峰值方向的预热时长和测量窗口。
- Send 和 Recv 吞吐均优先采用接收端实收速率 `end.sum_received.bits_per_second`，避免短测量窗内缓冲区和在途数据抬高结果。Send 从 `intervals[]` 的非预热区间累计发送字节和重传次数，将预热期重传单列为 `startup_send_retransmits`，避免旧版 iperf3 将其误计入稳态汇总。

### 双向重传与告警

- `send_retransmit_pct` 和 `recv_retransmit_pct` 分别报告两个方向的重传率。按总发送段数估算重传占比 `retransmits / (ceil(bytes / MSS) + retransmits)`，结果低于 100%。缺少实测 MSS 时，IPv4 按 1448 字节、IPv6 按 1428 字节估算。
- Simple、Audit、Markdown 和 HTML 通过 `Retr(S/R)` 并列显示发送和接收重传次数。Verdict 按触发方向的吞吐量判断可能原因，高吞吐时提示限速或激进拥塞控制，低吞吐时提示拥塞或丢包。仅预热期出现重传突刺不触发告警，也不降低 NET 评级。分享报告和终端视图时同步脱敏自定义节点的区域与提供商名称。

## v0.15.1

- 修复抢占型 KVM 上 `prefault_dram` 误撤回透明大页（THP）请求的问题。Linux 改用线程 CPU 时间（`CLOCK_THREAD_CPUTIME_ID`）判断单页首触卡顿，并按工作集大小设置独立的累计墙钟预算，避免宿主机短暂抢占导致后续映射从 2 MiB 大页退化为 4 KiB 小页、DRAM 延迟虚高。
- 当 Read、Write、Copy 实测的 `bandwidth_cv_pct` 最大值达到 20% 或以上时，Simple 和 Audit 视图的 Verdict 备注会显示该值，并提示测试期间可能存在宿主机资源争抢。此提示不影响 MEM 评级和健康状态。

## v0.15.0

报告沿用 Schema 1.4.0，套件修订号保持为 11。Native Index v3 的内核、权重和 `REF_OPS_V3` 标定值保持不变。

### 内存带宽与指针追逐

- Read、Write、Copy 交替运行 7 轮，每项每轮 95 ms。报告各项完整轮次的中位数，并在 `memory.method.bandwidth_cv_pct` 中披露变异系数（CV）。
- 指针追逐连续采样 7 个窗口。采用 4 轮可逆 Feistel 置换顺序建环，保留跨页随机访问，省去大工作集上数千万次随机交换和逐节点整数除法。
- 优先测量可行的 DRAM 目标。目标达到 512 MiB 时按工作集大小和剩余时间追加预算，避免超大 LLC 主机漏测主存。Linux 仅在单次触页长时间停顿或连续多次触页缓慢时撤回透明大页（THP）请求。可用内存为 128–384 MiB 时，工作集仍以 32 MiB 为上限，且不请求 THP。

### CPU 算力分与稳定性遥测

- 对每个内核的切片子窗口做对称截尾，按单核、多核两个阶段分别判断是否存在孤立毛刺。仅当该阶段的原始 IQR ≤ 5%，且截尾后吞吐提升超过 2% 的内核轮次占比 ≤ 25% 时，才对算力分去噪。持续限流或超售导致的普遍降速按实测吞吐计分，不补分。
- CV、IQR、P95 floor 和 Steal 均保留原始波动。`Confidence` 分档综合考虑 CV、IQR 和持续吞吐下限的跌幅，区分孤立的单核毛刺与持续抖动。

### 空闲基线与本机负载归因

- Idle PSI 改取 3 个连续 200 ms 窗口的中位数，同步从 `/proc/stat` 采集客户机自身的 CPU 忙碌率（`stability.idle_cpu_busy_pct`）。结合负载、Steal 和 cgroup 限流交叉判断，避免仅凭空闲时的高 PSI 误报 `Local background load`。

## v0.14.1

- 分别追踪可达 iperf3 节点的最高 TCP 重传率与严重拥塞节点。Verdict 的 WARN、WATCH 和 NOTE 标明来源区域与提供商（如 `on EU-West (Leaseweb)`）。分享上传时，报告和终端视图中的自定义节点标签一并脱敏。
- 修复内存测试预算不超过 32 MiB 时指针追逐档位显示重复的问题。将 2 MiB 及以上的中间 LLC 档位按整 MiB 对齐并去重。
- 修复单次 RTT 采样时的浮点负零问题，JSON 中的 `jitter_ms` 现在输出 `0.0`。

## v0.14.0

- 新增 `ops/manifest_health.py` 和 `manifest-health.yml`，每 6 小时通过 ESnet iperf3 控制协议握手巡检已发布的镜像。分别记录 IPv4、IPv6 可达性和端口忙率，连续两次不可用时告警。
- Linux 自动安装 iperf3 前先检查 root 或免密 sudo 权限。Debian 和 Ubuntu 需要安装带守护进程的包时，先确认能完成非交互预配置，避免在无法安装时仍耗费数十秒更新 APT 索引。
- 可用内存为 128–384 MiB 时，内存测试工作集上限为 32 MiB，不主动请求透明大页。双向均达到 50 Mbps 的健康小带宽链路在 50–100 Mbps 区间评为 C 级。本机后台负载已触发 Warning 时，不再重复显示同义 Watch。
- 强化 `aarch64-linux-smoke`，校验 Native v3 的 NEON / NEON+DotProd 派发、8 个内核和 6 项子分。补充 cgroup v1 严格 CPU 配额、`noexec` 临时目录回退和 256 MiB 受限容器的回归检查。

## v0.13.1

- 磁盘测试因慢盘、空间不足或低内存缩容至 256 MiB 及以下时，报告注明实际大小、缩容原因及宿主缓存对大块吞吐的潜在影响。
- 区分本机后台负载与宿主机 CPU 争抢。空闲 PSI 可测时，结合实时压力判断一分钟平均负载，避免连续测试时因上轮负载残留而误报。
- 结合 TCP 估算重传率、双向吞吐和传输完成情况，区分可能的出口限速与严重拥塞或丢包。
- Ubuntu CI 在更新 APT 索引前清理微软第三方源，避免该源偶发的 HTTP 403 中断测试。

## v0.13.0

- Native Index v3 使用 8 个内核，新增 INT8 矩阵乘加与图像卷积。整数、浮点和 AI 子分按 50/30/20 加权几何平均，采用四台跨架构真机联合标定。报告保留 Schema 1.4.0，CPU 测试套件修订号为 11。
- Linux ARM64 新增 Neoverse V3、N3 型号识别。
- Geekbench 6.7.2 直接从 CLI 标准输出读取单核、多核分数和公开结果链接。CLI 与 CI 共用官方包的 SHA-256 清单。
- 慢盘优先等待 `io_uring` 请求排空，排空失败时回退到 `native-direct-mt`。
- 双栈主机分别通过 IPv4 和 IPv6 测试 Cloudflare，区域测速仅覆盖单栈时在报告中注明。
- HTML 报告将四张 CPU 指标卡置于内核明细表之前，88 列终端优化磁盘表格的数字精度与留白。
- CI 覆盖 22 个发行版镜像，其中 CentOS 7、Ubuntu 20.04 和 Debian 10 离线验证本地包安装、启动脚本和磁盘兜底。

## v0.9.0

- Linux CI 覆盖 Ubuntu、Alpine 全模块和 1 核、256 MiB 受限容器，增加原生 ARM64 Linux 运行检查。
- 内置 HTTPS 测速支持欧洲和北美备源，按来源保留单向结果。每周巡检公共 HTTP(S) 和 iperf3 节点。
- 终端、HTML/SVG 和 Markdown 对齐截断状态、耗时和缺测说明。磁盘直接 I/O 被拒绝时安全切换到缓冲模式，缓冲结果仅供诊断。

## v0.8.3

- Audit 视图与 Full 工作负载分离。收紧短窗口降频、持续吞吐中位数和突发抖动的判定。
- 修复窄终端 Verdict 边框与遥测排版，并改进 cgroup CPU 控制器和默认出口网卡探测。

## v0.8.2

- 提供 `yabs-ng diff`，支持终端、Markdown 和 JSON、评分口径兼容检查及回归门禁。
- 引入实测锚点和历史报告夹具，加固原生安装包、签名和跨发行版 CI。

## v0.8.0 工程里程碑

- 收紧 CPU、内存和磁盘计量口径，完善 macOS 和 ARM64 探测及遥测。
- 固化 Simple 与 Audit 双视图，采用有状态的缺测值报告可用性和采样置信度。
