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
- Source: [MetaCubeX/meta-rules-dat](https://github.com/MetaCubeX/meta-rules-dat/tree/8b7549438a0fcd7d7c925b1d7fc0351402774eb6/geo), GPL-3.0 ([license](https://github.com/MetaCubeX/meta-rules-dat/blob/master/LICENSE)).
- Unmodified MRS data: geosite/private, geosite/cn, geosite/geolocation-!cn, geoip/private and geoip/cn. The fetch-rules scripts pin the baseline commit and SHA-256 digests. Runtime updates use the upstream meta branch.
