# 发布指南

伏波的 B+C 混合流程由 `.github/workflows/release.yml` 调度。原生构建和 GPL 合规归档留在本仓；版本判定与最终发布复用 `Hxgh/tauri-kit`。升级基座时将两个复用工作流、Android 校验器和 CI 检出地址一起固定到同一完整提交 SHA，并同步两端 kit。CI 检查同步记录、Windows 图标、内嵌公钥和 `release.config.json`。

## 版本与演练

1. 在本地更新 `CHANGELOG.md` 及以下五处版本，提交后等 CI 通过。流水线不会改写版本文件：
   - `Cargo.toml` 的 `workspace.package`、`Cargo.lock` 的 `vobo-core` 和 `vobo-proto`。
   - `apps/desk/src-tauri/` 下的 `Cargo.toml`（package）、`Cargo.lock`（上述两包与 `vobo-desk`）和 `tauri.conf.json`。
2. 稳定版使用 `vX.Y.Z`；预发布如 `vX.Y.Z-rc.1` 也校验版本，允许文件一致使用对应核心版本。预发布不设为 latest。发版前比对上次发布的 APK，确保 Android `versionCode` 严格递增；同一核心版本的预发布与正式版要特别注意，校验器默认只检查版本码有效性。
3. 手动运行 Release，默认 `publish_release=false`，空 tag 生成 `vX.Y.Z-build.<run>`。检查各平台构建产物；无 Android 凭据时只验证 debug 构建，不上传 APK。演练不执行 finalize、不公开发布。
4. 在通过检查的提交创建并推送版本 tag 会触发发布。手动公开发布必须填写已存在且指向当前提交的 tag。并发发布不自动取消，禁止移动 tag、覆盖草稿或已发布版本。

## 三层信任与凭据

无需付费开发者账号。先在 GitHub 启用 Immutable Releases，保护 `release` Environment，限制可部署的 tag/分支并设置审批。私钥和口令只放在该环境的 Secrets，不入仓、不放在构建日志中。

1. **系统首次安装。** Windows 10/11 x64 默认为无 Authenticode 的 NSIS 安装包，可能出现 SmartScreen 提示。macOS 15+ Apple Silicon 默认从内到外 ad-hoc 签名并用 `codesign --verify --deep --strict` 检查，产物带 `-unsigned`；首次安装拖入「应用程序」，核验来源后可在「系统设置 → 隐私与安全性」选择「仍要打开」。更新签名不能替代系统签名。
   - 可选 Apple 签名：`APPLE_SIGN_ID`、`APPLE_CERT_P12_BASE64`、`APPLE_CERT_PASSWORD`；可选公证：`APPLE_ID`、`APPLE_APP_PASSWORD`、`APPLE_TEAM_ID`。每组均要求 0 或 3 项，公证必须先配置签名。
2. **应用更新。** 桌面强制 Minisign，公钥 `apps/desk/src-tauri/update.key.pub` 编译进客户端。仅 finalize 显式接收 `TAURI_SIGNING_PRIVATE_KEY`、`TAURI_SIGNING_PRIVATE_KEY_PASSWORD`。下载、缓存复用及安装前均核对文件、摘要、签名及版本绑定，失败不降级。迁移时先发布含旧平台键与签名的兼容版，再发布内置公钥强制验签版，实测旧版跨版本升级。换钥时保留旧钥升级路径或提供可信手动安装说明。
   - Android 13+ ARM64 使用独立、长期离线备份的 PKCS12 keystore，无需 Minisign。配置 `ANDROID_KEYSTORE_BASE64`、`ANDROID_KEYSTORE_PASS`、`ANDROID_KEY_ALIAS`、`ANDROID_KEY_PASS`（即使密码相同也要显式设置）。部分配置直接失败；任何公开发布（包括预发布）缺少任一项均失败。
   - 顺序为 `zipalign -P 16 -f 4` → `apksigner sign` → `release-android.mjs`。对最终 APK 核验签名、固定证书 SHA-256、包名 `io.vobo.client`、非 debuggable、版本码、ZIP 对齐及 64 位原生库 ELF LOAD 段 16 KB 对齐；生成独立的 `android-meta` artifact。Android 侧载还受系统开发者验证政策限制。
3. **完整性和溯源。** meta 后检查工作树和源码归档隐私，Windows、macOS、Android 并行构建。finalize 按配置选择一对同类型 macOS 产物，验证桌面签名，生成并复核摘要；公开仓通过 GitHub OIDC 生成构建证明。仅最终发布步骤可写仓库，串行核对远端 tag，上传草稿并逐项校验大小和摘要，公开前再次检查 tag，依据远端已发布稳定版确定 latest。

## 交付核对

正常公开发布共 12 个附件：Windows NSIS、macOS 应用归档与 DMG、Android APK，三份桌面 `.sig`，`vobo-<tag>-source.tar.gz`、`vobo-<tag>-gpl-sources.tar.gz`、`GPL-3.0.txt`，以及 `SHA256SUMS.txt` 与 `latest.json`。核对上游版本、源码与 `THIRD_PARTY_NOTICES.md`。更新说明来自提交记录。

`latest.json` 的 `platforms` 保留 `windows-x86_64`、`windows-x86_64-nsis` 和 `darwin-aarch64` / `darwin-aarch64-unsigned` 及对应 `-dmg` 键；Android 位于 `android.android-aarch64`。下载所有被列入摘要的文件后执行：

```sh
sha256sum -c SHA256SUMS.txt
gh attestation verify FILE --repo Hxgh/vobo --signer-workflow Hxgh/tauri-kit/.github/workflows/release-finalize.yml
gh release verify-asset vX.Y.Z FILE --repo Hxgh/vobo
```

本地 macOS 打包：

```sh
bash scripts/build-macos.sh --unsigned --skip-install --dmg --out-dir dist-release --repo Hxgh/vobo --version 0.1.1
```
