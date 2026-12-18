# Diehao

[简体中文](README.md) | **English**

[⬇️ Download](#download) · [☁️ Self-hosted Sync](#cloud-sync) · [🚀 Quick Start](#quick-start) · [🛠 Development](#development)

> **Upstream & modifications**: This repository is a personal derivative based on [ldjx7/multi-agent-account-manager](https://github.com/ldjx7/multi-agent-account-manager), not the official repository. It adapts upstream to personal usage (Windows/Android-only builds, real quota/extra token numbers, portable mode, etc.) while continuing to merge upstream updates.

A Tauri 2 workbench for multi-account AI assistants and multi-agent group chats: account isolation, native protocol chat, proxy pools, encrypted sync and computer use.

---

## Download

From [GitHub Releases](https://github.com/nowaytower/multi-agent-account-manager/releases) (Windows / Android only):

| Platform | File | Notes |
| --- | --- | --- |
| 🪟 Windows installer | `account-manager-windows-x64-setup.exe` | Upgrades 0.9.4 in place, keeps data |
| 🟩 Windows portable | `account-manager-windows-x64-portable.zip` | Extract `diehao-portable` and run; data defaults to `DiehaoData\` beside the exe |
| 🤖 Android | `account-manager-android-universal-release.apk` | Android 7.0+; uninstall upstream 0.9.4 first |
| 🧩 Browser extension | `account-manager-browser-extension.zip` | Chrome / Edge unpacked |

- **Windows data dir**: installer defaults to `%APPDATA%\com.ldjx.accountmanager\`; the portable build defaults to `DiehaoData\` beside the exe.
- **Android signing**: this fork uses its own signing key, so 0.9.5 cannot overwrite upstream 0.9.4; later builds share a stable key.
- **Portable/custom data dir**: create `portable.txt` beside the exe (`DiehaoData\`). To reuse old data, write the full path of `%APPDATA%\com.ldjx.accountmanager` into `portable.txt` (no copy needed), or close the old app and copy that folder into `DiehaoData\`. `data-dir.txt` and `DIEHAO_PORTABLE_DIR=<path>` also work. Remove the marker to return to `%APPDATA%`.

---

## Highlights

- **Multi-account isolation**: WebView2 `UserDataFolder` (Windows), WebView `MULTI_PROFILE` (Android).
- **Real quota display**: `Used 3% · 2.8B tokens left · Extra 25% · 1.5B tokens left` with progress bar and hover details.
- **Providers**: Muse, Hark, Cue, Xiaodou, ChatGPT Dot, Gemini, Grok, custom sites / OpenAI-compatible APIs.
- **Native protocol chat**: Muse (Noise + Protobuf), Hark, Cue, Xiaodou, Dot with WebView fallback.
- **Multi-agent group chats**: Parallel / Review / A2A Relay / Commander Dispatch, rich media previews.
- **Built-in Brain & Computer Use**: OpenAI/DeepSeek/Gemini/Ollama etc., desktop screenshot/input/clipboard/Shell/file/browser tools with approvals and emergency stop.
- **MCP bridge, browser extension, WeChat iLink / QQ bot, global notebook, proxy pool, E2E encrypted sync.**

---

## Cloud Sync

Three options: **official Pro** (also remote computer control), **self-hosted sync** (Cloudflare Workers or Docker), and **WebDAV** (Nextcloud / AList / NAS). Everything is end-to-end encrypted on-device; the server only stores ciphertext.

### Cloudflare Workers (dashboard-only, no CLI)

Full guide: [`docs/sync-server-cf-deploy.md`](docs/sync-server-cf-deploy.md)

<details>
<summary><b>👉 Click to expand: deploy entirely in the Cloudflare dashboard (Workers Builds + GitHub)</b></summary>

1. Open [Cloudflare Dashboard](https://dash.cloudflare.com/) → **Workers & Pages** → **Create** → **Workers** → **Import a repository / Connect to Git**.
2. Authorize GitHub, pick repo `nowaytower/multi-agent-account-manager`, branch `main`.
3. Build settings: **Root directory** `sync-server-cf`; **Build command** empty; **Deploy command** `npx wrangler deploy`.
4. Click **Save and Deploy**. Cloudflare runs `wrangler deploy` in the cloud using `sync-server-cf/wrangler.toml`, creating the SQLite Durable Object (`SyncHubDO`) and migrations automatically; you get `https://diehao-sync-server.<subdomain>.workers.dev`.
5. Visit `https://YOUR-URL/health`, expect `{"ok":true,...}`.
6. Optional: edit `[vars]` in `wrangler.toml` (`ALLOW_REGISTER` defaults to `first_only`; `true` = open, `false` = closed) or add variables under Worker → **Settings → Variables and Secrets**. For invite code, add a **Secret** named `INVITE_CODE`. For a custom domain (recommended if `workers.dev` is blocked), **Settings → Domains & Routes → Add → Custom Domain**.
7. In Diehao: **Settings → Multi-device Encrypted Sync → Self-hosted Sync**, enter `https://YOUR-URL` (https, no `/v1`), register on the first device, log in on others, enable WebSocket realtime sync and set an E2E passphrase (4+ chars).
8. Pushes to `main` redeploy automatically (or Retry in Deployments).

> Pasting `sync-server-cf/src/index.js` into the dashboard editor can fail when the dashboard cannot create the `new_sqlite_classes` migration / Durable Object binding; use Workers Builds above in that case.

</details>

- **Docker / WebDAV** are also supported. Self-hosted sync and WebDAV sync accounts, cookies, proxy pools, notes, chat history and encrypted attachments; remote computer control requires official Pro.

---

## Quick Start

1. Install and launch; add an account via login or Cookie import.
2. Optionally set the Built-in Brain model and proxy pools in Settings.
3. Pick an account in the sidebar to chat, or add members to a group chat.
4. Desktop: prepare the browser extension from Settings → Integrations.

---

## Development

Requirements: Node.js 22+, Rust 1.85+; Android needs Android SDK/NDK and Go 1.25+.

```bash
npm ci
npm run tauri -- dev
npm run tauri -- build
npm run tauri -- android build --apk --target aarch64 --ci
```

- Releases: `.github/workflows/release.yml` builds Windows installer, Windows portable zip and Android APK on `v*` tags or manual workflow dispatch (`android_variant=release`, `publish_release=true`).
- Before releasing, add a Chinese changelog entry for the version in `CHANGELOG.md`; GitHub Release notes are generated from it automatically.
- Merge upstream: `bash scripts/merge-upstream.sh` (`git fetch upstream --tags && git merge upstream/main`); local commits are preserved.
- CF Workers full guide: [`docs/sync-server-cf-deploy.md`](docs/sync-server-cf-deploy.md)

---

## Credits & License

- [ldjx7/multi-agent-account-manager](https://github.com/ldjx7/multi-agent-account-manager): upstream project.
- [qybaihe/botark](https://github.com/qybaihe/botark), [Resinat/Resin](https://github.com/Resinat/Resin): protocol and proxy-pool references.

Licensed under [Apache-2.0](LICENSE).
