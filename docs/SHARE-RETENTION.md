# 分享链接的留存、删除与离线归档

核查日期为 2026-12-27 UTC。CLI 基线为 `e2d8dca`。Worker 位于独立的
`vps-craft/workers/yabs-share`，该目录最近的本地提交为 `c7267c5c`。
本次只读核对了公开状态接口和 R2 生命周期列表。没有读取线上用户报告，
也未核对线上部署包与本地源码的逐字节一致性。

> [!CAUTION]
> 🔴 **链接会过期，不能作为永久归档。** 本次查询
> [公开状态](https://yabs-ng.vps-craft.com/api/v1/status) 得到
> `retention_days=30`。线上 R2 规则 `expire-reports-180d` 对
> `reports/` 下的对象设置了 **180 天**清理期。Worker README 中的
> 30 天桶规则只是配置示例。链接失效后，对象可能继续保留，公开读取与
> 普通令牌删除均返回 404。另一个 7 天规则只中止未完成的分段上传。

## 数据路径

| 环节 | 核查结果 |
| --- | --- |
| 本地输出 | `crates/yabs-cli/src/output.rs` 先提交本地报告，再发起分享。上传失败不影响本地报告。原始模式 HTML 可含主机身份信息，只应分享卡片或已核查的脱敏副本。 |
| 传输 | `share.rs` 对原始报告的副本重新脱敏，屏蔽已知主机标识、目录、敏感 URL、自定义节点等。以 gzip JSON 向 `/api/v1/reports` 提交 `report` 和 88 列 `terminal_view`。本地 HTML、工具栏和两种卡片均不上传。 |
| 存储 | Worker `validate.mjs` 解压，保留报告原始 JSON 子串以避免大整数舍入。由 `index.mjs` 将 `{reportJson, terminal?}` 序列化为 JSON 存入私有 R2 桶 `yabs-ng-share-reports`，绑定 `REPORTS_BUCKET`，键为 `reports/<id>.json`。条件创建避免覆盖。存储内容不含预渲染 HTML。 |
| 配置与限流 | `SHARE_CONFIG_KV` 的 `yabs_share:config` 控制上传和新链接的 1–90 天有效期，默认 30 天。报告不依赖 KV 的 `expirationTtl`。SQLite Durable Object `SHARE_RATE_LIMITER` 按 IP 摘要限流，未用 D1 存报告。 |
| 读取 | 每条对象单独写入 `expiresAt`。由 `storage.mjs` 比较到期时间，缺失或无效也视为不可用。停用上传或改默认天数不会续期旧链接。`/s/<id>.json` 返回原报告文本，网页优先展示历史 ANSI，缺快照时回退到 JSON 摘要。 |
| 图片 | `png/cache.mjs` 将派生 PNG 放在 `reports/_png/v2/<id>/`，读取时核对源对象存活、ETag 与到期时间。没有历史终端快照时不提供 PNG。 |

## 删除边界

服务端返回一次性的 43 字符令牌，R2 自定义元数据只保存 `deleteTokenHash`
与 `expiresAt`。CLI 校验返回链接和令牌，排他创建权限为 `0600` 的文件，
显示路径，不把令牌写入报告。文件写入失败或响应丢失时，客户端可能拿不到
可用的删除凭据。妥善保存文件，勿公开分享终端中显示的本地路径。

有效期内，`DELETE /api/v1/reports/<id>` 验证该对象的 Bearer 令牌摘要后，
删除主对象并清理 v1/v2 图片。管理员接口另行鉴权，可以清理仍在桶中的
过期对象。删除无法召回已下载、截图或浏览器已有的 PNG 缓存。PNG 响应
声明浏览器缓存 3600 秒，共享缓存 86400 秒。HTML 和 JSON 使用 `no-store`。

## 保留现有数据的处置建议

1. 将本地 JSON 作为归档，在有效期内下载需要保留的历史报告。分享页明确
   显示上传响应的 `expires_at`。当前 CLI 不持久化此字段。
2. 在单独的 Worker 变更中先核对现有对象的到期分布和留存承诺，再决定
   清理策略。不要直接将 180 天缩为 30 天，也不要批量重写或重新公开过期
   对象。缺失元数据要先核实来源。续期须取得授权，并提前核对桶生命周期。
3. 如需过期后自助清理，可单独允许持有正确令牌的用户删除仍存的对象，
   保持读取门禁和密钥校验。为到期、缺失元数据、令牌错误及 PNG 失效加回归测试。
4. CLI 压缩前/后上限为 384/160 KiB，Worker 为 160/96 KiB。大报告可能
   在新上传时被拒绝。应协调两端限额并保留解压上限，不截断原始报告。
   该差异不影响已存报告的读取。

## 兼容性范围

本地渲染器与 Worker 的无快照回退路径已回放 25 份仓库报告和 11 个发布
tag（v0.10.0 至 v0.17.0，含补丁版）生成的离线 CPU 报告。仓库样本配当前
88 列 Audit 快照，各发布版本配相应版本生成的快照。每份用 gzip 回放
单页、标签页和省略布局提示、配色与完整转录的三种载荷，共 108 次。
本地 Worker 的 `readUpload` 与 `renderReport` 均通过，逐字核对了
报告 JSON（含 64 位整数）及各分区 ANSI，未上传到线上。
旧链接读取无需通过新版上传校验。独立 Worker 的回退摘要读取
`system.cpu.model`，仅有 `model_name` 时可能显示 N/A。建议在该仓库使用
`model_name ?? model`，保留快照优先和 JSON 原文下载。此处未修改 Worker。

运行 `python3 ops/test_visual_report.py` 可重放仓库样本并检查 HTML、SVG、
脚本哈希和资源引用。以下命令接受可信的报告原文、解压后的上传包或本地 R2 对象副本。
重绘只读取结构化报告，不执行 ANSI，也不把包元数据写入页面。它不能
恢复已过期的远端数据。请保留原件以查阅原始终端排版及未知扩展字段。

```sh
cargo run --locked -q -p yabs-report --example render_html < report.json > report.html
```
