# 伏波（Vobo）工程规则

面向个人的三端智能代理与多独立家宽分发客户端。支持 **macOS 15+ (Apple Silicon)**、**Windows 10/11 (x64)**、**Android 13+ (ARM64)**。产品与架构真源见 `docs/PRODUCT.md`。

## 目录职责（禁止跨层堆砌）

- `apps/core`：共享 Rust 编排与自愈核心（订阅双轨自举、动态地区词典与同梯度稳态选优、节点列表与固定节点、完整链路克隆编译、隔离预检、LKG 回滚、多实例内核监管、双通道端到端探测、系统代理守卫、有序根因诊断与按需流量采集）。
- `apps/android-core`：Android 端薄 Go c-shared 封装（链接原版 `mihomo`，向 Rust core 暴露 `start/stop/reload/validate` 与 socket protect 回调）。
- `apps/desk`：Tauri 2 三端客户端（`src/{app,model,ui,dialogs,views,styles}` 单向分层，`src/kit/` 与 `src-tauri/src/kit/` 由 `tauri-kit` 同步维护，严禁手动魔改 `kit/` 内文件；`src-tauri/src/qr.rs` 提供跨平台本地离线二维码解码；Android 在 `:core` 进程托管 Rust core + `VpnService`）。
- `packages/proto`：全端共用的 Core API 类型、状态模型、通道定义、节点视图与诊断结构。
- `packages/ui`：全端唯一设计系统与样式真源（无彩色三层令牌 + 零依赖 ESM 组件 + A1 分流岔口 `createBrandMark`），桌面与 Android 客户端直接共用。
- `scripts/`：内核与规则拉取校验脚本、三端构建脚本与防泄露门禁脚本。

## 核心铁律

1. **单脑决策**：所有选路、防抖、熔断与闭锁均由 Rust `apps/core` 唯一决策；`mihomo` 只作为执行引擎运行 `select` 组，禁用内核自发 `url-test`/`fallback`/`health-check` 与 `profile.store-selected`，避免双脑竞争与重启自动解封。
2. **结构化 Fail-Closed（家宽严禁泄漏）**：
   - 家宽通道配置中绝不出现默认代理池或非授权 `DIRECT`，数据组首位锁定 `REJECT`（冷启动默认闭锁），校验通过后由 Rust 提升至健康完整链路；
   - 探测路径与数据路径分离（独立回环认证 `probe` listener + `probe` 组），支持闭锁态下持续验证候选链与预期出口 IP（双 HTTPS 源一致）；闭锁时数据端口保持监听并返回拒绝；
   - 区分“端口/通道内 0 非家宽泄漏（硬保证）”与“出口 IP 一致性（按探测周期与事件触发的有界核验）”，不夸大边界。
3. **两段式完整链路与通道隔离**：前置单跳测速共享执行，每条家宽仅对 Top-K（默认 3–5）前置生成完整链路克隆探测，避免组合爆炸；桌面端按通道（默认通道 / 各家宽通道）隔离独立 `mihomo` 子进程，改动或启停一条不中断其他通道在途连接；Android 采用单实例多 listener（`listeners[].proxy:`）。
4. **规则通用、端口可配、安全默认**：
   - 所有端口（默认代理如 `7890`、独立家宽从 `7898` 顺延）均内置默认值且全局唯一可配置；不绑定特定家宽商家或私有规则；
   - 默认代理通道使用三层规则（自定义规则 → 内置通用开源分流底包 → `MATCH` 兜底）加顶层模式开关（智能 / 全局 / 直连）；
   - 所有代理监听默认仅绑 `127.0.0.1`，对外暴露必须启用认证或白名单；`external-controller` 使用 Unix Socket / Named Pipe + secret，不开 TCP。
5. **系统代理与权限边界**：桌面端默认系统代理 + 多本地端口（不劫持系统 DNS、不启 `fake-ip`），开启前持久化原配置快照，退出/更新/启动自愈必还原；敏感凭据不入日志，脱敏后落本机滚动日志（上限 10 MiB / 7 天）；实时流量 `/traffic` 仅在打开诊断页按需采样，后台空闲零轮询。
6. **品牌、样式与合规**：
   - 中文「伏波」/ 英文「Vobo」，单一语言即时切换不混排；纯 **A1 分流岔口**（`viewBox="0 0 64 64"`、`fill="currentColor"` 两段闭合填充多边形：`M8 27.5H20.136L36.136 11.5H56V20.5H39.864L23.864 36.5H8Z` 与 `M33.182 36.818L39.864 43.5H56V52.5H36.136L26.818 43.182Z`），严禁渐变、阴影、外框、玻璃模糊；
   - 严禁在 `packages/ui/styles/tokens.css` 之外硬编码色值或魔改 `kit/` 同步文件；
   - 上游 `mihomo` 原样使用不改源码、二进制不入 Git（由脚本按锁定版本与 SHA-256 拉取）；测试与示例仅用 RFC 5737 网段（`192.0.2.0/24`、`198.51.100.0/24`、`203.0.113.0/24`）及 `example.com`。提交前必须通过 `bash scripts/check-public.sh`。
7. **诚实验收**：严格区分编译、单测、模拟探活与实机系统代理/真实 `mihomo`/端到端验证结果。

## 构建与验收基线

共用工具链：Rust 1.90+、Node.js 22+、pnpm 11。

```sh
bash scripts/check-public.sh && bash -n scripts/*.sh
cargo test --locked --workspace && cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked --manifest-path apps/desk/src-tauri/Cargo.toml --lib -- -D warnings
cargo test --locked --manifest-path apps/desk/src-tauri/Cargo.toml --lib
pnpm -C apps/desk install --frozen-lockfile && pnpm -C apps/desk build
```
