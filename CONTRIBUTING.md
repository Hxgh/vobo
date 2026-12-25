# 贡献指南

请先阅读 `AGENTS.md`，保持 Rust 核心与客户端边界清晰。提交前运行：

```sh
bash scripts/check-public.sh && bash -n scripts/*.sh
cargo test --locked --workspace
cargo clippy --locked --workspace --all-targets -- -D warnings
```

示例地址仅使用 RFC 5737 文档网段和 `example.com`。不要提交密钥、订阅内容、运行时数据或 mihomo 二进制；日志和截图必须脱敏。功能改动应附针对性测试，并在 PR 中说明未能验证的实机或网络场景。
