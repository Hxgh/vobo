# 更新日志

本文件记录伏波（Vobo）的显著变更，格式遵循 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)，版本号遵循语义化版本（SemVer）。

## [Unreleased]

### 新增
- 共享 Rust 核心（`vobo-core` / `vobo-proto`）：订阅双轨自举、动态地区筛选与同梯度稳态选优、节点固定、规则底包热更新、两段式完整链路编译、结构化 Fail-Closed 闭锁、双源 IP 核验、有序根因诊断、系统代理守卫、按需流量采集与 LKG 回滚。
- 跨平台客户端（macOS 15+ Apple Silicon / Windows 10–11 x64 / Android 13+ ARM64）：共享 `packages/ui` 设计系统、离线本地二维码解码、原生托盘四态图标与 Android `VpnService`（Always-On + 快捷磁贴）。
- 开源与发布工程：三端 CI / Release 流水线、版本与 SHA-256 校验拉取脚本、`SHA256SUMS.txt` / `latest.json` 生成及公开发布隐私门禁（`scripts/check-public.sh`）。

### 变更
- 品牌与标志迁移至 **伏波（Vobo）** 及 A1 分流岔口（四态闭合矢量图形），全仓标识符与包名统一至 `vobo` / `io.vobo.client`。
- 移除自托管服务端（`apps/server/`）与部署配置（`deploy/`），聚焦个人三端客户端。
- 顶栏品牌标志接入 `degraded` 态并与系统托盘状态语义对齐。

### 修复
- 启动、切换与停止时清理过期 `external-controller` Unix Socket 文件。
- 修复 `scripts/check-public.sh` 中的 RFC 1918 私网段校验正则并补充常见令牌前缀检测。
- 清理已移除服务端遗留的未使用界面词条。
