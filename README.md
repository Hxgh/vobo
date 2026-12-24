# 择流（Zelu）

一套底层同构的智能代理与多独立家宽分发体系。支持 **macOS 15+ (Apple Silicon)**、**Windows 10/11 (x64)**、**Android 13+ (ARM64)** 客户端，以及 **Linux Docker (`amd64` / `arm64`)** 服务端。

- **无脑自动通道**：贴入订阅即用，内置通用分流规则与自定义规则能力；按订阅实际节点动态生成地区筛选菜单，采用「同梯度保持不动，跨梯度或失效速率优先」的稳态选优策略。
- **多独立家宽并发分发**：按需同时开启 0~N 条独立家宽通道，端口均可自由配置（内置默认端口可改）；支持直连或两段式完整链路前置跳板，结构化 `fail-closed` 隔离与预期出口 IP 核验，绝不串流普通代理或直连。
- **端云同构**：桌面、移动端与 Linux Docker 服务端共用同一 Rust 编排自愈核心与极简黑白灰设计系统（`packages/ui`）；服务端内置 Web `/admin/`，可直接承接内网默认代理池与多条家宽专线分发。

详细产品与架构设计见 [`docs/PRODUCT.md`](docs/PRODUCT.md)，工程约定见 [`AGENTS.md`](AGENTS.md)。

开源协议与第三方许可声明见 [`LICENSE`](LICENSE) 与 [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md)。
