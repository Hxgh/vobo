# 发布说明

发布由 `.github/workflows/release.yml` 驱动，覆盖 macOS 15+（Apple Silicon）、Windows 10/11（x64）与 Android 13+（ARM64）。

## 版本规范

- 稳定版 tag：`vMAJOR.MINOR.PATCH`（如 `v0.1.0`）。
- 预发布 tag：`vMAJOR.MINOR.PATCH-<prerelease>`（如 `v0.1.0-alpha.1`），不会标记为 `latest`。
- 手动 `workflow_dispatch` 未填 tag 时自动生成 `v<Cargo version>-build.<run>` 预发布；若手动填写的 tag 已存在，流水线会校验其解引用后的 commit 必须与本次构建 `github.sha` 一致，否则拒绝构建。
- 发布流水线通过 `.github/sync-version.cjs` 在临时检出目录同步 `Cargo.toml`、`Cargo.lock`、`apps/desk/src-tauri/Cargo.toml`、`apps/desk/src-tauri/Cargo.lock` 和 `apps/desk/src-tauri/tauri.conf.json`（`apps/desk/src-tauri/mobile/Cargo.toml` 为内部路径依赖插件，独立维护版本）。
- 预发布版本会剥离后缀写入内嵌版本号，而更新器仅推送严格更高版本，因此从预发布升级到同号正式版需手动下载安装。

## 签名 Secrets（可选 / 稳定发布 Android 必填）

- macOS 签名与公证：`APPLE_TEAM_ID`、`APPLE_SIGN_ID`、`APPLE_CERT_P12_BASE64`、`APPLE_CERT_PASSWORD`、`APPLE_ID`、`APPLE_APP_PASSWORD`（缺失时回退为 `unsigned` 未公证包）。
- Android 正式签名：`ANDROID_KEYSTORE_BASE64`、`ANDROID_KEYSTORE_PASS`、`ANDROID_KEY_ALIAS`、`ANDROID_KEY_PASS`（仅预发布或 `publish_release=false` 的手动 dry-run 允许回退 `debug` 包；稳定版正式发布缺失签名会直接失败，且发布阶段再次拒绝 debug APK）。

## 发布步骤

1. 更新 `CHANGELOG.md`，将 `[Unreleased]` 条目整理到对应 `## [MAJOR.MINOR.PATCH]` 版本段（Release 说明优先提取该段落）。
2. 确保 `main` 上 CI 全绿，并本地确认 `bash scripts/check-public.sh` 通过（工作树与 `git archive HEAD` 均零敏感信息）。
3. 核对 `scripts/fetch-mihomo.{sh,ps1}`、`scripts/fetch-rules.{sh,ps1}`、`LICENSES/GPL-3.0.txt` 与 `THIRD_PARTY_NOTICES.md` 的锁定版本及许可说明一致。
4. 推送对应 SemVer tag（或手动触发 `Release` 工作流）。
5. 确认 Release 同时附带 `SHA256SUMS.txt`、`latest.json`、`GPL-3.0.txt`、`vobo-<tag>-source.tar.gz` 与 `vobo-<tag>-gpl-sources.tar.gz`（含锁定 `mihomo` 上游源码、`meta-rules-dat` 上游源码及 `apps/android-core` 依赖源码），下载核对哈希与签名/安装状态。
