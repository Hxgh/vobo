# 择流（Zelu）

择流为个人设备和自托管网关自动优选订阅节点，支持同时运行多条独立家宽通道；家宽链路校验失败时拒绝转发，不回退到普通代理或直连。

## 服务端部署

支持 Linux Docker（amd64 / arm64）。在仓库根目录准备配置：

```sh
cp .env.example .env
chmod 600 .env
# 编辑 .env，设置至少 12 位的 ZELU_ADMIN_PASSWORD
docker compose -f deploy/compose.yaml pull
docker compose -f deploy/compose.yaml up -d
```

打开 [管理台](http://127.0.0.1:8080/admin/)，用 `admin` 和初始密码登录。初始化后移除环境密码并重新执行 `up -d`。备份 `zelu-state` 卷及主密钥，存活探针为 `/healthz`。默认镜像为 `ghcr.io/hxgh/zelu-server:latest`，可通过 `ZELU_IMAGE` 指定版本。

远程访问请用 HTTPS。使用 Caddy 时，在 [环境配置](.env.example) 中设置 `ZELU_DOMAIN`，将域名指向服务器并开放 80、443 端口：

```sh
docker compose --env-file .env -f deploy/compose.yaml -f deploy/compose.caddy.yaml up -d
```

代理端口默认仅监听容器回环地址。供其他容器使用时，在通道设置中开启局域网监听并配置认证或来源白名单。

## 客户端下载与使用

从 [GitHub Releases](https://github.com/Hxgh/zelu/releases/latest) 下载对应安装包，按 `SHA256SUMS.txt` 核对文件：

- macOS 15+（Apple Silicon）：DMG，标有 `unsigned` 的版本未经 Apple 公证。
- Windows 10/11（x64）：NSIS 安装包（`-setup.exe`）。
- Android 13+（ARM64）：APK，标有 `debug` 的为调试版。

粘贴订阅地址，确认监听端口后接入。可按地区筛选节点、编辑分流规则，或为每条家宽设置独立端口和预期出口 IP。连接异常时打开「诊断」查看流量、连接与日志。

## 开源协议

择流采用 [MIT](LICENSE) 协议。原版 mihomo（GPL-3.0）在桌面端和服务端作为独立进程运行。第三方组件及规则数据许可见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。
