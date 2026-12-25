# 伏波（Vobo）

伏波是面向 macOS、Windows 与 Android 的极简智能代理客户端，自动优选订阅节点并支持同时运行多条独立家宽通道；家宽链路校验失败时拒绝转发，不回退到普通代理或直连。

## 下载与使用

从 [GitHub Releases](https://github.com/Hxgh/vobo/releases/latest) 下载对应安装包，按 `SHA256SUMS.txt` 核对文件：

- macOS 15+（Apple Silicon）：DMG，标有 `unsigned` 的版本未经 Apple 公证。
- Windows 10/11（x64）：NSIS 安装包（`-setup.exe`）。
- Android 13+（ARM64）：APK，标有 `debug` 的为调试版。

粘贴或扫码导入订阅地址，确认监听端口后接入。可按地区筛选节点、固定或自动切换优选节点、编辑自定义分流规则并按需更新内置分流底包，或为每条家宽设置独立端口和预期出口 IP。连接异常时打开「诊断」按需查看实时流量、连接与日志。

代理监听端口默认仅绑定 `127.0.0.1`。如需在局域网内共享，请在通道设置中开启认证或来源白名单。

## 开源协议

伏波采用 [MIT](LICENSE) 协议。原版 mihomo（GPL-3.0）在桌面端作为独立子进程运行，在 Android 端以 Go c-shared 方式集成。第三方组件及规则数据许可见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。

变更记录、贡献、发布与安全报告：[CHANGELOG.md](CHANGELOG.md) · [CONTRIBUTING.md](CONTRIBUTING.md) · [RELEASING.md](RELEASING.md) · [SECURITY.md](SECURITY.md)

## 从源码构建

需要 Rust 1.90+、Node.js 22+ 与 pnpm 11，详细约束见 [AGENTS.md](AGENTS.md)：

```sh
bash scripts/check-public.sh && bash -n scripts/*.sh
cargo test --locked --workspace
node --test packages/ui/ui.test.mjs
pnpm -C apps/desk install --frozen-lockfile && pnpm -C apps/desk build
```

每次 Release 会附带 `vobo-<tag>-source.tar.gz` 与 `SHA256SUMS.txt`；Android 版集成的 GPL-3.0 组件对应源码说明见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。
