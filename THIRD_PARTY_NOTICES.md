# Third-Party Notices

Vobo is licensed under the MIT License (`LICENSE`). It integrates or bundles the following third-party components under their respective licenses:

## Tauri Kit
- Source: `https://github.com/Hxgh/tauri-kit`
- License: MIT (`apps/desk/src/kit/LICENSE`, `apps/desk/src-tauri/src/kit/LICENSE`)
- Scope: Shared desktop window geometry, lifecycle, platform adapters, and auto-updater modules synced via `tauri-kit`.

## rqrr
- Source: `https://github.com/WanzenBug/rqrr`
- License: MIT OR Apache-2.0
- Scope: Offline local QR code decoding for desktop and Android subscription import (`apps/desk/src-tauri/src/qr.rs`).

## mihomo (MetaCubeX)
- Source: `https://github.com/MetaCubeX/mihomo`
- License: GNU General Public License v3.0 (GPL-3.0, full text in [`LICENSES/GPL-3.0.txt`](LICENSES/GPL-3.0.txt))
- Desktop runs a separate unmodified sidecar verified by pinned version (`v1.19.35`) and SHA-256.
- Android links mihomo `v1.19.35` in-process via the Go c-shared wrapper in `apps/android-core`. No upstream source changes. The distributed combined Android work is subject to GPL-3.0; the MIT terms for Vobo's own source remain available separately.
- Releases attach `GPL-3.0.txt`, `vobo-<tag>-source.tar.gz` (this repository's source, wrapper, client, and build scripts), and `vobo-<tag>-gpl-sources.tar.gz` (pinned upstream `mihomo` source archive, pinned `meta-rules-dat` source archive, and the exact `apps/android-core` Go module cache from `go.sum`). Distributors must preserve these notices and license text and supply the corresponding source for the shipped version, plus installation information where GPLv3 requires it.

## Built-in Rule Data
- Source: [MetaCubeX/meta-rules-dat](https://github.com/MetaCubeX/meta-rules-dat/tree/8b7549438a0fcd7d7c925b1d7fc0351402774eb6/geo), GPL-3.0 ([`LICENSES/GPL-3.0.txt`](LICENSES/GPL-3.0.txt)).
- Unmodified MRS data: `geosite/private`, `geosite/cn`, `geosite/geolocation-!cn`, `geoip/private`, and `geoip/cn`. The `fetch-rules` scripts pin the baseline commit and SHA-256 digests, and `vobo-<tag>-gpl-sources.tar.gz` includes the pinned upstream archive. Runtime updates fetch from the upstream `meta` branch.
