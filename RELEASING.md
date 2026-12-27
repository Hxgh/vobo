# 发布指南

发布由 `.github/workflows/release.yml` 驱动，覆盖 macOS 15+（Apple Silicon）、Windows 10/11（x64）与 Android 13+（ARM64）。工作流启用 `concurrency`（不取消进行中的发版）、最小权限、`persist-credentials: false` 与超时限制。

## 版本与校验规范

- 稳定版 tag：`vMAJOR.MINOR.PATCH`（如 `v0.1.1`）。
- 预发布 tag：`vMAJOR.MINOR.PATCH-<prerelease>`（如 `v0.1.1-alpha.1`），标记 `prerelease: true` 且 `make_latest: false`，不会进入客户端稳定更新。
- 正式发版前必须在本地同步修改以下 **5 个文件**的版本号，并提交到仓库（CI 严格校验一致，不再在流水线内改写版本文件，保持 `--locked` 可复现构建）：
  - `Cargo.toml`（`[workspace.package].version`）
  - `Cargo.lock`（`vobo-core`、`vobo-proto`）
  - `apps/desk/src-tauri/Cargo.toml`（`[package].version`）
  - `apps/desk/src-tauri/Cargo.lock`（`vobo-core`、`vobo-proto`、`vobo-desk`）
  - `apps/desk/src-tauri/tauri.conf.json`（`version`）
  - （`apps/desk/src-tauri/mobile/Cargo.toml` 为内部路径依赖插件，独立维护版本。）
- 预发布版本不会触发上述版本一致性阻塞，但仍按内嵌版本号打包；由于更新器仅推送严格更高版本（`!prerelease && latest > current`），从预发布升级到同号正式版需手动下载安装。

## 签名 Secrets（无需付费开发者账号，严格全有或全无）

参考 `fesen` / `jance` / `insen` 等开源客户端惯例，正式发版**不要求**付费 Apple / Google / Windows 开发者账号：

- **Android 签名（离线自签 keystore）**：`ANDROID_KEYSTORE_BASE64`、`ANDROID_KEYSTORE_PASS`、`ANDROID_KEY_ALIAS`（可选 `ANDROID_KEY_PASS`，缺省同 keystore 密码）。使用 JDK `keytool` 本地生成长期 PKCS12 证书并妥善离线备份（切勿入仓），即可稳定签名正式版 APK（`vobo_X.Y.Z_android-arm64.apk`），无需 Google Play 账号。仅配置部分直接失败；三项全无时仅允许预发布或 `publish_release=false` 的手动演练回退 `-debug` 包，稳定版正式发布缺失签名直接失败。
- **macOS 签名（可选）**：`APPLE_SIGN_ID`、`APPLE_CERT_P12_BASE64`、`APPLE_CERT_PASSWORD`。三项全无时自动构建 `-unsigned` ad-hoc 包（正式发版同样允许，用户首次打开在「系统设置 → 隐私与安全性」中放行）；仅配置部分时工作流直接失败。
- **macOS 公证（可选，依赖签名）**：`APPLE_ID`、`APPLE_APP_PASSWORD`、`APPLE_TEAM_ID`。与签名分离校验，仅配置部分或在未签名时配置公证凭据均直接失败。临时钥匙串通过 `if: always()` 清理。
- **Windows**：未配置代码签名证书时发布未签名 NSIS 安装包，统一通过 `SHA256SUMS.txt` 校验完整性。

## 发布步骤

1. 更新上述 5 个版本文件与 `CHANGELOG.md`（将 `[Unreleased]` 整理到 `## [MAJOR.MINOR.PATCH]` 版本段）。发布说明按以下优先级提取：`CHANGELOG.md` 对应版本段 → annotated tag 说明 → 上一 tag 以来的提交标题。
2. 确保本地与仓库安全门禁、测试全绿，并推送 `main` 等待 CI 全绿：
   ```sh
   bash scripts/check-public.sh && bash -n scripts/*.sh
   cargo test --locked --workspace && cargo clippy --locked --workspace --all-targets -- -D warnings
   cargo test --locked --manifest-path apps/desk/src-tauri/Cargo.toml --lib
   node --test packages/ui/ui.test.mjs && pnpm -C apps/desk build
   ```
3. 核对 `scripts/fetch-mihomo.{sh,ps1}`、`scripts/fetch-rules.{sh,ps1}`、`LICENSES/GPL-3.0.txt` 与 `THIRD_PARTY_NOTICES.md` 的锁定版本及许可说明一致。
4. **演练（推荐）**：手动触发 `Release` 工作流（`publish_release` 默认 `false`；留空 `tag` 自动生成 `v<Cargo version>-build.<run>`），完成后下载 `release-bundle` artifact 核对产物与校验文件。
5. **正式发版**：为已通过 CI 的提交创建 annotated tag 并单独推送：
   ```sh
   git tag -a vX.Y.Z -m "伏波 vX.Y.Z"
   git push origin refs/tags/vX.Y.Z
   ```
   手动触发且勾选 `publish_release=true` 时，流水线要求 `tag` 已存在且解引用后与 `HEAD` 一致。
6. `package` job 会严格校验恰好 7 个文件（Windows NSIS 安装包、macOS 成对的签名或 `-unsigned` 包、Android 正式或预发布 debug 包、以及 `vobo-<tag>-source.tar.gz` / `vobo-<tag>-gpl-sources.tar.gz` / `GPL-3.0.txt`），生成 `SHA256SUMS.txt` 与 `latest.json`，并执行 `sha256sum -c SHA256SUMS.txt` 自校验。
7. `publish` job 会通过 `gh release view` 拒绝覆盖已有 Release，且仅在当前稳定 tag 大于所有现有稳定 tag 时设置 `make_latest: true`。已公开版本发现问题时应升补丁号发新版，不移动 tag 或覆盖资产。

## 产物与更新器契约

`latest.json` 平台键：`windows-x86_64`、`darwin-aarch64` / `darwin-aarch64-unsigned`、`darwin-aarch64-dmg` / `darwin-aarch64-unsigned-dmg`、`android-aarch64` / `android-aarch64-debug`。

本地 macOS 打包命令：

```sh
bash scripts/build-macos.sh --unsigned --skip-install --dmg --out-dir dist-release --repo Hxgh/vobo --version 0.1.0
```
