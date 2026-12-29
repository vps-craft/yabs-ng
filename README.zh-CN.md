[English](./README.md) | **简体中文**

# yabs-ng

面向 Linux 服务器和 VPS 的离线优先性能测量与稳定性审计工具。报告将 CPU 吞吐、内存延迟、磁盘响应和可选的网络实测值与当时的运行环境一并记录，便于复核。

**v0.19.0** · 报告 Schema **1.4.0** · 套件修订号 **11** · MIT

项目处于 **0.x** 持续开发阶段。欢迎在 [Issues](https://github.com/vps-craft/yabs-ng/issues) 提交特殊机型、老内核和受限容器的实测样本。

## 快速开始

Linux 启动脚本会联网下载最新发布版并校验 SHA-256。若要求全程零外网请求，请提前传入已校验的二进制，在本机执行 `yabs-ng run`。

> **联网前请注意**　联网测试默认尝试分享脱敏报告，缺少 `iperf3` 时还可能调用包管理器安装。只想测速、保留本地结果且不安装软件包，请追加 `--no-upload --no-auto-install`。

**1. 默认离线快测。** CPU、内存和自适应磁盘测试可预留约 30 秒。测量本身不访问外网，默认不保存报告。

```sh
curl -fsSL https://raw.githubusercontent.com/vps-craft/yabs-ng/main/run.sh | sh
```

**2. 联网快测。** 增加 HTTP(S) 测速，有 `iperf3` 时探测 EU-West 和 US-East。

```sh
curl -fsSL https://raw.githubusercontent.com/vps-craft/yabs-ng/main/run.sh | sh -s -- --net
```

**3. 完整审计。** 延长 CPU 观测窗口，目标覆盖四个区域，自动保存内嵌 SVG 的 HTML、JSON 和 Markdown。追加 `--offline` 可关闭外网探测和分享，仍保留三份文件。

```sh
curl -fsSL https://raw.githubusercontent.com/vps-craft/yabs-ng/main/run.sh | sh -s -- --full
```

**4. 查看快测细节。** 在终端展开审计视图，离线打开 `report.html` 即可切换中英文。另存 JSON 供后续对比。

```sh
curl -fsSL https://raw.githubusercontent.com/vps-craft/yabs-ng/main/run.sh | sh -s -- --audit --html-out report.html --json-out before.json
```

**5. 对比两次测量。** 重复第 4 步，将 JSON 文件名改为 `after.json`，HTML 也另取文件名。基准报告放在前面。已安装时可直接运行 `yabs-ng diff before.json after.json`。

```sh
curl -fsSL https://raw.githubusercontent.com/vps-craft/yabs-ng/main/run.sh | sh -s -- diff before.json after.json
```

### Linux 安装包与校验

[发布流程](./.github/workflows/release.yml) 为 `x86_64`、`aarch64` 和 `riscv64` 构建静态 musl 二进制及 Debian `.deb`、RPM `.rpm`、Alpine `.apk` 和 Arch `.pkg.tar.zst` 包。从[发布页](https://github.com/vps-craft/yabs-ng/releases) 下载匹配的产物及同一版本的 `SHA256SUMS` 和 `SHA256SUMS.sigstore.json`。

先用 Sigstore Cosign 验证校验清单的签名，再核对文件。确认目标文件名对应的校验结果通过后，用发行版包管理器安装，或将可执行文件命名为 `yabs-ng` 放入 `PATH`。

```sh
cosign verify-blob \
  --bundle SHA256SUMS.sigstore.json \
  --certificate-identity-regexp '^https://github\.com/vps-craft/yabs-ng/\.github/workflows/release\.yml@refs/tags/v' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  SHA256SUMS &&
sha256sum -c SHA256SUMS --ignore-missing
```

## 为什么做 yabs-ng？

### 磁盘写速能维持多久？

宿主机写回缓存可能抬高直写结果。磁盘负载使用难以压缩的 ChaCha8 数据。Linux 写探针优先尝试 `O_DIRECT`，单独计时 `fdatasync`，再计算含刷盘时间的写速。读报告时可对照大块写速、前后半程衰减和 4 KiB QD1/QD4 尾延迟。回退到缓冲写后，客户机页缓存的拷贝速度不参与判断。只有弱信号时显示 `Host cache unconfirmed`。即使出现 `WATCH`，也无法据此判定数据是否已持久化到物理介质。

### 测试期间还有谁在占用 CPU？

Linux 下可结合 `%steal`、cgroup 限流和 CPU、内存、I/O 的压力停顿信息（PSI）判断。计算 `Bench other CPU` 时，从评测窗口内所观测 CPU 的忙碌时间中扣除评测进程自身的用量。即使一分钟平均负载还受上一轮影响，也有实时依据区分本机后台活动与调度争抢。该指标无法定位具体进程或邻居虚拟机。

### TCP 进入稳态后还在重传吗？

在预算和对端支持的情况下，`iperf3` 会剔除预热窗口，单列启动期发送重传。解读时要看发生重传的方向。持续重传但吞吐仍高，可能与流量监管限速或激进的拥塞控制有关。吞吐也偏低时，需排查路径拥塞或丢包。仅凭估算的重传占比无法得出丢包率。

### 小内存 VPS 能测哪些项目？

原生套件无需外部跑分工具。预检按可用资源缩减负载，各阶段受墙钟预算约束。以 Linux 实际可用内存 256 MiB 为例，默认 Full 降为单核 2 秒、多核 6 秒，磁盘文件目标不超过 256 MiB。内存带宽和延迟测试各自最多使用 32 MiB，不主动申请透明大页。剩余空间、权限或时间不足时，部分项目仍可能无法完成。

## 运行模式与报告

下表列出资源降档前的原生默认值。CPU 窗口不含预热，区域数指 `iperf3` 计划探测的范围。

| 模式 | 测试项 | CPU 单核 / 多核 | 区域数 | 总预算 | 自动分享 |
| --- | --- | ---: | ---: | ---: | --- |
| Quick（默认） | CPU、内存、磁盘 | 3 / 6 s | 0 | 60 s | 否 |
| Quick `--net` | 快测加网络 | 3 / 6 s | 2 | 60 s | 是 |
| Quick `--net --all-regions` | 快测加网络 | 3 / 6 s | 4 | 60 s | 是 |
| `--full` | 延长 CPU 测量、内存、自适应磁盘、网络 | 6 / 24 s | 4 | 240 s | 是 |
| `--soak` | 持续 CPU 负载、内存、条件允许时延长磁盘测试、网络 | 6 / 120 s | 4 | 360 s | 是 |

- **时间。** `--max-duration` 按秒覆盖总预算。网络阶段受剩余时间限制，最多 60 秒。磁盘阶段最多 25 秒，未降档的 Soak 可用 60 秒。Soak 用 `--cpu-secs` 调整多核窗口（限定在 2–600 秒），自动总预算取 360 秒和多核窗口加 180 秒两者中的较大值。
- **覆盖范围。** 四区比两区多 AP-East 和 US-West。Quick 在传输前检查剩余时间能否容纳每方向至少 2 秒的传输以及控制和清理开销。增加区域不延长预算。用 `--net-manifest` 指定清单时选择其中全部区域。用 `--no-remote-manifest` 可关闭自动拉取清单。缺少 `iperf3` 时仍可使用内置 HTTP(S) 测速。
- **输出。** `--simple` 和 `--audit` 控制终端详略，不改变测试档位。Full 和 Soak 自动保存三种格式的报告。单文件 HTML 提供 SVG 图表、可展开的测量依据、深浅主题和一键复制的 Markdown、BBCode 卡片。卡片仅使用固定标签、数值和告警摘要。

### 对比报告

`diff` 默认使用 `compare` 模式。先看环境差异，CPU 评分标尺或套件修订号不兼容时，不计算 CPU 变化百分比。CPU 噪声带取两份变异系数（CV）平方和的平方根再乘 2，任一缺失时使用 3%。回归模式仅对双方匹配且可达的网络节点比较中位数。

```sh
yabs-ng diff before.json after.json --markdown
yabs-ng diff before.json after.json --mode regression --fail-on-regression 10 --json
```

第二条命令在退化幅度达到 10% 且超出噪声带时返回退出码 2。

## 已知局限与非目标

- **评分标尺。** Native Index v3 包含八项内核，按整数 50%、浮点 30%、AI 20% 加权计算几何平均。横向比较 v3 分数时应保持修订号和标定口径一致。分数不能换算成 Geekbench 6 或 7。需要官方成绩时，在 `--net` 或 `--full` 下指定 `--gb 6` 或 `--gb 7`。Geekbench Tryout 还需单独通过 `--upload` 授权上传。Soak 不支持 Geekbench。
- **公共节点。** 第三方测速节点可能占线、限速，部分线路的 IPv6 也可能不可达。Quick 默认只测两区，为双向传输留出时间。缺测方向的速率未知，判断服务器端口能力前应复测相关线路。
- **平台。** 主要面向 Linux。macOS 有原生主机探针，FreeBSD 的验证范围包括平台抽象层编译检查。两者均无法使用 Linux 的 `io_uring`、PSI、cgroup 和 `%steal` 采集路径。老内核、容器或 seccomp 限制也可能影响 Linux 下的可观测性。解读零值前，先检查是否出现引擎回退、字段缺失或 `N/A`。
- **时段与样本。** 单次测量只覆盖当时的观测窗口。要排查晚高峰波动，需在高峰和低谷分别复测。CLI 目前没有多机 `matrix` 排名，也未提供大规模公开硬件分位基线。
- **授权使用边界。** 仅限用于测量自有或已获明确授权的主机与网络端点。请勿利用 `--net-manifest` 或自动化脚本对未授权第三方目标发起探测或负载测试。
- **兼容性。** Schema 1.4.0 保留对历史报告的向后读取兼容性。工具版本、报告格式和负载修订号分别演进。0.x 阶段的 CLI 交互、文档和可视化展示仍会调整。

## 隐私、留存与删除

默认 Quick 不发起外网请求，也不上传报告。Full 或 Soak 加上 `--offline` 可保持同样的离线边界。需要联网测速但不发布 yabs-ng 报告时，使用 `--no-upload`、`YABS_NO_UPLOAD=1` 或 `YABS_SHARE=0`。测速对端仍能看到连接。Geekbench 的 `--upload` 独立生效。

本地输出默认脱敏。即便使用 `--no-redact`，CLI 也会在分享前对副本重新脱敏，屏蔽主机名、私有 IP、UUID、序列号、本地路径、敏感网址和自定义节点标签。报告仅记录自定义清单的来源类型，不列出清单 URL。公开本地文件前请自行检查，硬件和性能特征仍可能有辨识度。

CLI 先写入指定的本地报告，再向[默认分享服务](https://yabs-ng.vps-craft.com)提交脱敏 JSON 和 88 列终端快照。持有链接的人均可查看报告和终端快照。交互式 HTML 和可复制的卡片保留在本地。服务默认永久保存报告，建议另存本地 JSON 归档。

请保管 CLI 打印路径所指的 `.delete-token` 文件（权限 `0600`），通常位于 JSON 同目录或当前目录。删除时向原分享服务发送 `DELETE /api/v1/reports/<id>`，请求头使用 `Authorization: Bearer <token>`。已下载或缓存的副本无法撤回。请勿在 Issue 中附上令牌。

## 参考资料与贡献

- [计量规范](./docs/SPEC-METROLOGY.md) · [工作区架构](./docs/ARCHITECTURE.md)
- [报告字段与单位](./schema/README.md) · [Schema 兼容规则](./docs/SCHEMA-COMPATIBILITY.md) · [网络节点清单](./schema/net-manifest-v1.schema.json)
- [分享留存与删除边界](./docs/SHARE-RETENTION.md) · [更新日志](./CHANGELOG.md) · [贡献指南](./CONTRIBUTING.md)

[提交问题](https://github.com/vps-craft/yabs-ng/issues)时，请说明版本、执行命令、内核、虚拟化环境或容器限制、预期行为和实际现象。方便时请附上已检查并脱敏的 JSON 或 `--audit` 输出，便于复现。

本项目基于 [MIT 协议](./LICENSE) 开源。文中及测试所涉第三方产品与公司名称（包括 Geekbench、Cloudflare、Leaseweb、Eranium、Apple、Linux 等）均为其各自所有者的商标；yabs-ng 为独立开源项目，与上述各方无隶属或背书关系。
