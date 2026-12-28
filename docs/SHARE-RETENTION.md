# 分享链接的留存、删除与离线归档

核查日期为 2026-12-28 UTC。线上分享服务（`https://yabs-ng.vps-craft.com`）已于
`2026-12-28T03:19:01.507Z` 完成永久留存切换并通过冒烟核验。

> [!NOTE]
> **默认永久保存，支持随时自助删除。** 公开状态接口
> [status](https://yabs-ng.vps-craft.com/api/v1/status) 当前返回
> `enabled: true`、`retention_mode: "permanent"`、`retention_days: 0` 与
> `permanent_cutover_at: "2026-12-28T03:19:01.507Z"`。R2 桶的
> `expire-reports-180d` 对象删除规则已移除，仅保留 7 天中止未完成分段上传规则
> （`Default Multipart Abort Rule`）。仍建议保留本地 JSON 作为离线归档。

## 数据路径

| 环节 | 线上实况 |
| --- | --- |
| 本地输出 | `crates/yabs-cli/src/output.rs` 先提交本地报告，再发起分享。上传失败不影响本地报告。原始模式 HTML 可含主机身份信息，只应分享卡片或已核查的脱敏副本。 |
| 传输与体积上限 | `share.rs` 对原始报告副本重新脱敏，屏蔽已知主机标识、目录、敏感 URL、自定义节点等。以 gzip JSON 向 `/api/v1/reports` 提交 `report` 与 88 列 `terminal_view`。CLI 与 Worker 均对齐为 **384 KiB 解压后 / 160 KiB gzip** 上限并保留流式解压防爆。本地 HTML、工具栏与卡片均不上传。 |
| 存储 | Worker 解压并保留报告原始 JSON 子串以避免 64 位大整数舍入，将 `{reportJson, terminal?}` 存入私有 R2 桶 `yabs-ng-share-reports`（键 `reports/<id>.json`），条件创建避免覆盖，元数据写入 `retention: "permanent"` 与 `deleteTokenHash`。 |
| 配置与防刷限流 | `SHARE_CONFIG_KV` 的 `yabs_share:config` 控制上传开关、留存策略与配额；应急时运维可将新上传临时切回有限天数，不影响既有永久对象。SQLite Durable Object `SHARE_RATE_LIMITER` 按 IP 摘要限流（IPv6 归一化至 `/64`、IPv4 映射地址还原为 IPv4）：单 IP `15/5min`、`20/hour`、`60/day`，全站日上限 `1000/day`，PNG 缓存日上限 `3000/day`。 |
| 历史截断与读取 | 新上传对象永久可读；切换时尚未过期的历史活跃链接（`expiresAt >= permanent_cutover_at`）自动平滑转为永久可读；切换前已自然过期的旧链接继续返回 `404` 不复活；同时缺失 `retention` 与 `expiresAt` 的异常元数据严格返回 `404`。`/s/<id>.json` 返回原报告文本，网页优先展示历史 ANSI，无快照回退已兼容 `model_name ?? model` 并去除版本号重复 `v` 前缀。 |
| 派生图片 | `png/cache.mjs` 将派生 PNG 缓存于 `reports/_png/v2/<id>/`，读取时核对源对象存活与 ETag；无历史终端快照时不提供 PNG。 |

## 删除边界

服务端返回一次性的 43 字符删除令牌，R2 自定义元数据仅保存 SHA-256 摘要。CLI 排他创建
权限为 `0600` 的 `.delete-token` 文件并打印路径，不把令牌写入报告。请妥善保存该文件，
勿公开分享终端中显示的本地路径。

`DELETE /api/v1/reports/<id>` 经恒定时间哈希校验通过后，长期支持自助删除（不随有效期
失效），会删除主对象并清理 v1/v2 PNG 缓存。删除无法召回已下载、截图或浏览器/共享缓存
中已留存的 PNG（PNG 响应声明浏览器缓存 3600 秒、共享缓存 86400 秒；HTML 与 JSON 使用
`no-store`）。

## 离线重绘与兼容性

本地渲染器与 Worker 无快照回退路径均已回放 25 份仓库历史报告与 v0.10.0–v0.17.0 共
11 个发布版本样本，保留原始 JSON（含 64 位整数）与各分区 ANSI。

运行 `python3 ops/test_visual_report.py` 可重放仓库样本并检查 HTML、SVG、CSP 哈希与
零外链约束。以下命令接受可信报告原文、解压后的上传包或本地 R2 对象副本：

```sh
cargo run --locked -q -p yabs-report --example render_html < report.json > report.html
```
