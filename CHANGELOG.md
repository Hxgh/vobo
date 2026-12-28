# 更新日志

本文件记录伏波（Vobo）的显著变更，格式遵循 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)，版本号遵循语义化版本（SemVer）。

## [Unreleased]

## [0.1.2] - 2026-12-28

### 变更
- 同步 `tauri-kit` 桌面基座，统一应用内更新检查与弹窗交互，强制 Minisign 公钥验签并补齐 Android 发布门禁与图标资源。
- 整理设置弹窗常规与窗口分组、关闭下拉菜单及说明文案，对齐顶栏更新指示环与遮罩点击关闭体验。

### 修复
- 将 `mihomo` 子进程环境从 `CLASH_*` 黑名单收紧为 `env_clear()` 默认拒绝 + 平台最小白名单，显式编码并仅在启用规则提供器时注入 `SAFE_PATHS`，固定绝对工作目录，阻断宿主/Agent 会话标记、敏感凭据及代理环境变量向内核子进程透传。
- 收紧 macOS 系统代理子进程（`networksetup` / `route`）环境，清空继承变量并固定 `LANG=C`、`LC_ALL=C` 与根目录工作目录，补充跨平台真实子进程回归测试。

## [0.1.1] - 2026-12-27

### 新增
- 共享 Rust 核心（`vobo-core` / `vobo-proto`）：订阅双轨自举、动态地区筛选与同梯度稳态选优、节点固定、规则底包热更新、两段式完整链路编译、结构化 Fail-Closed 闭锁、双源 IP 核验、有序根因诊断、系统代理守卫、按需流量采集与 LKG 回滚。
- 跨平台客户端（macOS 15+ Apple Silicon / Windows 10–11 x64 / Android 13+ ARM64）：共享 `packages/ui` 设计系统、离线本地二维码解码、原生托盘四态图标与 Android `VpnService`（Always-On + 快捷磁贴）。
- 开源与发布工程：三端 CI / Release 流水线、版本与 SHA-256 校验拉取脚本、`SHA256SUMS.txt` / `latest.json` 生成及公开发布隐私门禁（`scripts/check-public.sh`）。

### 变更
- 品牌与标志迁移至 **伏波（Vobo）** 及 A1 分流岔口（四态闭合矢量图形），全仓标识符与包名统一至 `vobo` / `io.vobo.client`。
- 移除自托管服务端（`apps/server/`）与部署配置（`deploy/`），聚焦个人三端客户端。
- 顶栏品牌标志接入 `degraded` 态并与系统托盘状态语义对齐。

### 修复
- Windows 端启动 `mihomo.exe` 增加 `CREATE_NO_WINDOW`，消除空终端弹窗与关闭后自动重弹；剥离继承的 `CLASH_*` 覆盖环境变量并保留退出码与重启错误诊断。
- Windows 端引入匿名 Job Object（`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`）纳管 `mihomo` 子进程，防止主进程崩溃或强杀后残留孤儿进程；修正 `stop()` / `terminate()` 失败时的句柄丢失与错误吞没。
- Windows 命名管道打开遇到 `ERROR_PIPE_BUSY` 时增加有界退避重试，避免并发测速被误判为节点失败。
- 桌面端规则热更新仅替换 `default` 单元，避免因测速排序变化重启健康家宽通道；停止态禁止触发规则热更新启动内核。
- 修复系统代理部分写入失败时回滚被跳过的问题；Windows CI 接入真实 `mihomo.exe` 集成测试。
- 修复 Release 流水线中无签名稳定版演练（`publish_release=false`）在 `package` 阶段被误拒的矛盾，同时保持正式稳定版严禁 debug APK。
- 启动、切换与停止时清理过期 `external-controller` Unix Socket 文件。
- 修复 `scripts/check-public.sh` 中的 RFC 1918 私网段校验正则并补充常见令牌前缀检测。
- 清理已移除服务端遗留的未使用界面词条。
