# 叠号 · Diehao

**简体中文** | [English](README.en.md)

[⬇️ 下载](#下载与安装) · [☁️ 自建云同步](#云端同步) · [🚀 快速上手](#快速上手) · [🛠 开发构建](#开发与构建)

> **上游与改造说明**：本仓库是基于 [ldjx7/multi-agent-account-manager](https://github.com/ldjx7/multi-agent-account-manager) 的个人改造版，并非官方仓库。在原项目基础上按个人使用习惯做了精简与调整（仅构建 Windows / Android、真实额度与额外 tokens 展示、支持绿色便携模式等），并持续合并上游更新。

基于 Tauri 2 的跨平台 AI 助手多账号管理与多智能体协作工作台：多账号隔离、协议直连、多成员群聊、代理池、加密同步与本地/远程电脑操控。

---

## 下载与安装

前往 [GitHub Releases](https://github.com/nowaytower/multi-agent-account-manager/releases) 下载（仅构建 Windows / Android）：

| 平台 | 文件 | 说明 |
| --- | --- | --- |
| 🪟 Windows 安装版 | `account-manager-windows-x64-setup.exe` | 可直接覆盖 0.9.4 等旧版，数据保留 |
| 🟩 Windows 绿色便携版 | `account-manager-windows-x64-portable.zip` | 解压 `diehao-portable` 文件夹即用，配置在程序同目录 `DiehaoData\` |
| 🤖 Android | `account-manager-android-universal-release.apk` | Android 7.0+；0.9.5 需先卸载原版 0.9.4 |
| 🧩 浏览器扩展 | `account-manager-browser-extension.zip` | Chrome / Edge 开发者模式加载 |

- **Windows 数据目录**：安装版默认 `%APPDATA%\com.ldjx.accountmanager\`；绿色便携版默认用同目录 `DiehaoData\`。
- **Android 签名**：本改造版使用独立签名密钥，0.9.5 不能覆盖原版 0.9.4，请先卸载旧版；后续版本使用同一固定密钥可覆盖升级。
- **SmartScreen**：未使用付费签名证书，首次运行点「更多信息 → 仍要运行」。
- **便携/自定义数据目录**：exe 同目录放空 `portable.txt` → 使用 `DiehaoData\`；想沿用旧版数据，把 `portable.txt` 内容写成 `%APPDATA%\com.ldjx.accountmanager` 的完整路径即可直接读取旧数据（零拷贝），或关闭旧版后把旧目录内容手动复制到 `DiehaoData\`。也可建 `data-dir.txt` 或设 `DIEHAO_PORTABLE_DIR=<路径>`。删除标记恢复默认 `%APPDATA%`。 也可在「设置 › 常规 › 数据目录（配置目录）」里直接切换默认 / 便携 / 自定义目录并自动复制现有数据。

---

## 核心功能

- **多账号隔离**：Windows 独立 WebView2 `UserDataFolder`，Android 独立 WebView `MULTI_PROFILE`。
- **真实额度展示**：`已用 3% · 余 2.8B tokens · 额外 25% · 余 1.5B tokens`，含进度条与悬浮明细。
- **支持平台**：Muse、Hark、Cue、小豆、ChatGPT·Dot、Gemini、Grok、自定义站点 / OpenAI 兼容接口。
- **协议直连单聊**：Muse（Noise + Protobuf）、Hark、Cue、小豆、Dot，异常自动回退 WebView。
- **多智能体群聊**：并行讨论 / 评审流 / A2A 接力 / 指挥官派活，支持 `@成员(渠道)` 与富媒体预览。
- **内置大脑 & 电脑操控**：OpenAI / DeepSeek / Gemini / Ollama 等；截屏识图、键鼠、剪贴板、Shell、文件、浏览器工具，带审批与急停。
- **MCP 双向桥接**：本地 MCP Server + 外部 Stdio/HTTP MCP。
- **浏览器伴侣扩展 / 微信 iLink / QQ 机器人 / 全局笔记本 / 代理池 / 端到端加密同步**。

---

## 云端同步

支持三种同步方式：**官方 Pro**（额外支持跨设备远程操控电脑）、**自建同步服务**（Cloudflare Workers 或 Docker）、**WebDAV**（坚果云 / Nextcloud / AList / NAS）。同步内容均在客户端端到端加密，服务端只保存密文。

### Cloudflare Workers 部署（网页操作，不用命令行）

完整教程：[`docs/sync-server-cf-deploy.md`](docs/sync-server-cf-deploy.md)（含命令行 wrangler 方式）

<details>
<summary><b>👉 点开查看：纯 Cloudflare 网页部署步骤（推荐 Workers Builds 连接 GitHub）</b></summary>

1. 登录 [Cloudflare Dashboard](https://dash.cloudflare.com/) → **Workers & Pages** → **Create** → **Workers** → **Import a repository / Connect to Git**。
2. 授权 GitHub，选择仓库 `nowaytower/multi-agent-account-manager`、分支 `main`。
3. 构建设置：
   - **Root directory / 根目录**：`sync-server-cf`
   - **Build command**：留空
   - **Deploy command**：`npx wrangler deploy`
4. 点击 **Save and Deploy**。Cloudflare 会在云端按 `sync-server-cf/wrangler.toml` 自动创建 SQLite Durable Object（`SyncHubDO`）并应用迁移，完成后给出 `https://diehao-sync-server.<子域>.workers.dev`。
5. 浏览器访问 `https://你的地址/health`，返回 `{"ok":true,...}` 即成功。
6. 可选配置：
   - 注册模式/大小限制：修改 `sync-server-cf/wrangler.toml` 的 `[vars]`（`ALLOW_REGISTER` 默认 `first_only`：首个账号注册后自动关闭注册；`true` 开放注册；`false` 禁止注册）后 push，或在 Worker → **Settings → Variables and Secrets** 添加。
   - 邀请码（`ALLOW_REGISTER="true"` 时）：**Settings → Variables and Secrets → Add → Secret**，名称 `INVITE_CODE`。
   - 自定义域名（推荐，国内访问 `workers.dev` 可能不通）：**Settings → Domains & Routes → Add → Custom Domain**，如 `sync.example.com`。
7. 在叠号：**设置 → 多端加密同步 → 自建同步服务**，填 `https://你的地址`（必须 https，不要带 `/v1`），第一台设备点注册，其余设备用同一账号登录；勾选「开启 WebSocket 毫秒级实时推拉」并设置端到端加密口令（≥4 位）。
8. 以后推送代码到 `main` 会自动重新部署；也可在 Deployments 页手动 Retry。

> 直接网页编辑器粘贴 `sync-server-cf/src/index.js` 也可以，但若 Dashboard 无法为该类创建 `new_sqlite_classes` 迁移/Durable Object 绑定会报错；遇到时请用上面的 Workers Builds 方式。首次注册后 `first_only` 会锁定注册。

</details>

### 其他方式
- **Docker 自建**：`sync-server/` 提供同步服务端，可自行部署到 VPS/NAS。
- **WebDAV**：设置里直接填坚果云 / Nextcloud / AList / NAS 的 WebDAV 地址与加密口令。
- **说明**：自建同步与 WebDAV 仅同步账号、Cookie、代理池、笔记、聊天记录与加密附件；跨设备远程操控电脑仅官方 Pro 支持。

---

## 快速上手

1. 安装启动 → 「新增账号」登录或粘贴 Cookie 导入。
2. 「设置」里配置内置大脑模型（可选）与代理池。
3. 侧边栏选择账号进入单聊；群聊里添加多个成员开始协作。
4. 桌面端「设置 → 扩展与通道」一键准备浏览器扩展目录。

---

## 开发与构建

环境要求：Node.js 22+、Rust 1.85+；Android 构建需 Android SDK/NDK 与 Go 1.25+。

```bash
npm ci
npm run tauri -- dev
npm run tauri -- build
npm run tauri -- android build --apk --target aarch64 --ci
```

- 发布由 `.github/workflows/release.yml` 构建 Windows 安装版、Windows 便携版、Android APK；推 `v*` tag 或手动 `workflow_dispatch`（`android_variant=release`、`publish_release=true`）触发。
- 发布前在 `CHANGELOG.md` 写入当前版本中文更新日志，Release 说明会自动读取对应段落。
- 合并上游更新：`bash scripts/merge-upstream.sh`（`git fetch upstream --tags && git merge upstream/main`），本地提交会保留，仅在改过的同一段代码处需手动解决冲突。
- 自建 CF Worker 完整教程及环境变量列表（`ALLOW_REGISTER` / `MAX_SNAPSHOT_BYTES` / `MAX_BLOB_BYTES` / `INVITE_CODE` 等）：[`docs/sync-server-cf-deploy.md`](docs/sync-server-cf-deploy.md)

---

## 上游与致谢

- [ldjx7/multi-agent-account-manager](https://github.com/ldjx7/multi-agent-account-manager)：上游原项目，本仓库基于其代码维护。
- [qybaihe/botark](https://github.com/qybaihe/botark)、[Resinat/Resin](https://github.com/Resinat/Resin)：原生协议与代理池设计参考。

基于 [Apache-2.0](LICENSE) 协议开源。
