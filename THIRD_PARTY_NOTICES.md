# Third-Party Notices

Zelu is licensed under the MIT License (`LICENSE`). It integrates or bundles the following third-party components under their respective licenses:

## Tauri Kit
- Source: `https://github.com/Hxgh/tauri-kit`
- License: MIT (`apps/desk/src/kit/LICENSE`, `apps/desk/src-tauri/src/kit/LICENSE`)
- Scope: Shared desktop window geometry, lifecycle, platform adapters, global shortcut probing, and auto-updater modules synced via `tauri-kit`.

## mihomo (MetaCubeX)
- Source: `https://github.com/MetaCubeX/mihomo`
- License: GNU General Public License v3.0 (GPL-3.0)
- Scope: Unmodified upstream proxy core executed as an external sidecar process (desktop & server) or standalone native engine library (Android). Zelu does not modify upstream mihomo source code; build scripts fetch verified upstream releases by pinned version and SHA-256 checksum.

## Built-in Rule Data
- Upstream rule baselines (GeoIP / GeoSite / domain lists) follow their respective open-source licenses (such as CC-BY-SA-4.0 / GPL-3.0 / MIT depending on the packaged dataset) and are documented alongside each bundled ruleset manifest.
