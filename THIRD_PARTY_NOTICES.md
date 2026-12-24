# Third-Party Notices

Zelu is licensed under the MIT License (`LICENSE`). It integrates or bundles the following third-party components under their respective licenses:

## Tauri Kit
- Source: `https://github.com/Hxgh/tauri-kit`
- License: MIT (`apps/desk/src/kit/LICENSE`, `apps/desk/src-tauri/src/kit/LICENSE`)
- Scope: Shared desktop window geometry, lifecycle, platform adapters, global shortcut probing, and auto-updater modules synced via `tauri-kit`.

## mihomo (MetaCubeX)
- Source: `https://github.com/MetaCubeX/mihomo`
- License: GNU General Public License v3.0 (GPL-3.0)
- Desktop and server run a separate unmodified sidecar verified by version and SHA-256.
- Android links mihomo v1.19.35 in-process via the Go c-shared wrapper in `apps/android-core`. No upstream source changes. The distributed combined Android work is subject to GPL-3.0; the MIT terms for Zelu's own source remain available separately.
- Android distributors must include the [GPLv3 text](https://www.gnu.org/licenses/gpl-3.0.txt), preserve notices, and provide recipients with the complete corresponding source for the shipped version, including the pinned upstream and dependency sources, wrapper, client, and build/install scripts (see `scripts/build-android.sh`), plus installation information where GPLv3 requires it.

## Built-in Rule Data
- Source: [MetaCubeX/meta-rules-dat](https://github.com/MetaCubeX/meta-rules-dat/tree/8b7549438a0fcd7d7c925b1d7fc0351402774eb6/geo), GPL-3.0 ([license](https://github.com/MetaCubeX/meta-rules-dat/blob/master/LICENSE)).
- Unmodified MRS data: geosite/private, geosite/cn, geosite/geolocation-!cn, geoip/private and geoip/cn. The fetch-rules scripts pin the baseline commit and SHA-256 digests. Runtime updates use the upstream meta branch.
