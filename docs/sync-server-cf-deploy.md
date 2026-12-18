# 叠号自建同步服务：Cloudflare Workers 手动部署教程

> 不使用「Deploy to Cloudflare」一键部署按钮，全部用 `wrangler` 命令行手动部署，便于自定义 Worker 名称、自定义域名、注册模式和后续升级。同步内容在客户端完成端到端加密，Worker 只保存密文。

## 0. 准备

- 一个 Cloudflare 账号（Workers 免费计划即可；如果控制台提示 Durable Objects 需要付费计划，请按提示升级或改用 Docker 同步服务）
- Node.js 20+（推荐 22）与 npm
- 本仓库源码（`sync-server-cf/` 目录）
- 一个终端（Windows 可用 PowerShell 或 Git Bash）

## 1. 登录 Cloudflare

```bash
cd sync-server-cf
npx wrangler login
```

浏览器弹出 Cloudflare 授权页，点击允许。完成后确认：

```bash
npx wrangler whoami
```

无浏览器/服务器环境可用 API Token：

```bash
export CLOUDFLARE_API_TOKEN="你的 API Token"
export CLOUDFLARE_ACCOUNT_ID="你的 Account ID"
```

Token 至少需要 `Workers Scripts:Edit` 与 `Workers KV/DO` 相关权限（模板 `Edit Cloudflare Workers` 即可）。

## 2. 检查 / 修改配置（wrangler.toml）

默认配置：

```toml
name = "diehao-sync-server"
main = "src/index.js"
compatibility_date = "2026-01-01"

[vars]
ALLOW_REGISTER = "first_only"
MAX_SNAPSHOT_BYTES = "16777216"
MAX_BLOB_BYTES = "20971520"

[[durable_objects.bindings]]
name = "SYNC_HUB"
class_name = "SyncHubDO"

[[migrations]]
tag = "v1"
new_sqlite_classes = ["SyncHubDO"]
```

- `name`：Worker 名称，决定默认地址 `https://<name>.<你的子域>.workers.dev`，可按需修改。
- `ALLOW_REGISTER`：
  - `first_only`（默认，推荐）：第一个账号注册后自动关闭公开注册，适合单人自用；
  - `true`：继续开放注册，建议同时设置 `INVITE_CODE`；
  - `false`：完全禁止注册（已有账号仍可登录）。
- `MAX_SNAPSHOT_BYTES` / `MAX_BLOB_BYTES`：单次快照/附件大小上限（字节）。
- `SYNC_HUB` / `SyncHubDO` / `migrations tag = "v1"` 不要改：改名会新建 Durable Object 命名空间，旧数据将不可见。

### 自定义域名（推荐，尤其国内网络）

`*.workers.dev` 在部分网络可能无法访问，建议绑定自己的域名（域名 DNS 需托管在同一 Cloudflare 账号）：

```toml
routes = [
  { pattern = "sync.example.com", custom_domain = true }
]
```

取消注释并改成你的域名，部署时 Wrangler 会自动创建 DNS 记录与证书。之后服务地址就是 `https://sync.example.com`。

## 3. 可选：设置注册邀请码

如果 `ALLOW_REGISTER = "true"`，建议设置邀请码（secret 不会写入仓库）：

```bash
npx wrangler secret put INVITE_CODE
# 按提示粘贴邀请码并回车
```

使用 `first_only` 时可跳过此步。

## 4. 部署

```bash
npx wrangler deploy
```

首次部署会自动创建 `SyncHubDO` 这个 SQLite Durable Object。成功后终端会输出访问地址，例如：

```
https://diehao-sync-server.your-subdomain.workers.dev
```

如果使用了自定义域名，输出里会显示 `https://sync.example.com`。

> 升级代码：`git pull` 后再次执行 `cd sync-server-cf && npx wrangler deploy` 即可，Durable Object 中的数据会保留。

## 5. 验证部署

```bash
curl https://diehao-sync-server.your-subdomain.workers.dev/health
```

正常返回示例：

```json
{"ok":true,"version":"0.6.1-cf","allowRegister":"first_only","registrationOpen":true,"hasUsers":false,"requiresInviteCode":false}
```

字段含义：
- `registrationOpen`：当前是否允许注册（`first_only` 在首个账号注册后会变成 `false`）
- `hasUsers`：是否已有账号
- `requiresInviteCode`：是否启用了 `INVITE_CODE`

查看实时日志（排障用）：

```bash
npx wrangler tail
```

可选本地开发/测试：

```bash
npx wrangler dev      # 本地模拟 Worker + Durable Object
npm test              # 运行 sync-hub 单元测试
```

## 6. 在叠号客户端里连接

1. 打开叠号 → 设置 → **多端加密同步** → 切到 **「自建同步服务」**。
2. 填入服务地址：`https://你的-address`（必须 `https://`，不要填 `/v1` 等路径；程序会自动拼接 `/v1/auth/*`、`/v1/snapshot`、`/v1/events`、`/v1/ws`）。
3. 填写用户名（3~64 位小写字母/数字/`. _ @ -`）和密码（6~256 位）：
   - 第一台设备点 **注册**（若设置了邀请码需填 `INVITE_CODE`）；
   - 其余设备用同一用户名密码 **登录**。
4. 勾选 **「开启 WebSocket 毫秒级实时推拉」**，并设置 **端到端加密口令**（至少 4 位，仅保存在本机，服务端拿不到）。
5. 保存后可在 **「已登录设备」** 查看设备列表，并可远程下线其他设备（`DELETE /v1/auth/devices/<id>`）。
6. 之后在 Android / Windows 端登录同一自建账号、输入相同的端到端加密口令即可同步账号、Cookie、代理池、笔记、聊天记录与加密附件。

## 7. 常见问题

- **`wrangler deploy` 报 Durable Objects 订阅限制**：确认 `migrations` 中使用的是 `new_sqlite_classes`（默认配置已是），免费计划不支持时需在 Cloudflare 控制台升级 Workers Paid，或改用 `sync-server/` 的 Docker 部署方案。
- **国内无法访问 `*.workers.dev`**：按上面配置自定义域名（Cloudflare 托管域名），不要直接用 workers.dev 地址。
- **注册提示 `register_locked`**：`first_only` 模式下已有首个账号；改用已有账号登录，或把 `ALLOW_REGISTER` 改为 `"true"` 并配置 `INVITE_CODE` 后重新部署。
- **忘记密码**：当前没有密码找回接口；可删除 Worker/Durable Object 数据重新开始（会清空同步数据）。
- **重置全部数据**：`npx wrangler delete` 会删除 Worker 与 Durable Object 数据，操作前请确认其他设备仍有本地数据。
- **自建同步的限制**：仅官方 Pro 同步服务支持「跨设备远程操控电脑」；自建同步支持账号、Cookie、代理池、笔记、聊天记录与加密媒体文件同步。

## 8. 纯 Cloudflare 网页操作部署（不用本地 wrangler）

推荐用 **Workers Builds 连接 GitHub 仓库**，让 Cloudflare 在云端执行 `wrangler deploy`（会正确应用 `new_sqlite_classes` Durable Object 迁移）：

1. 把本仓库的 `sync-server-cf/` 推到你的 GitHub 仓库（本仓库已包含）。
2. 登录 Cloudflare Dashboard → **Workers & Pages** → **Create** → **Workers** → **Import a repository / Connect to Git**。
3. 授权 GitHub 并选择仓库（如 `nowaytower/multi-agent-account-manager`）、分支 `main`。
4. 构建设置：
   - Root directory / 根目录：`sync-server-cf`
   - Build command（构建命令）：留空（或 `npm ci` 若有依赖；本项目无依赖）
   - Deploy command（部署命令）：`npx wrangler deploy`
5. 点击 **Save and Deploy**，等待构建日志出现部署成功与 `workers.dev` 地址。
6. 可选配置：
   - 变量（`ALLOW_REGISTER` 等）在 `sync-server-cf/wrangler.toml` 中修改后推送，或到 Worker → **Settings → Variables and Secrets** 添加（字符串用 Plaintext，邀请码用 Secret 类型，名称 `INVITE_CODE`）。
   - 自定义域名：Worker → **Settings → Domains & Routes** → **Add → Custom Domain**，填 `sync.example.com`（需域名在同账号）。
7. 之后每次 `git push` 到 `main` 会自动重新部署；也可在 Workers Builds 的 Deployments 里点 **Retry deployment**。

### 直接网页编辑器粘贴代码（不推荐）

Workers & Pages → Create Worker → Edit code 粘贴 `sync-server-cf/src/index.js` 全文 → Deploy，然后到 Settings → Bindings 添加 Durable Object（变量名 `SYNC_HUB`，类名 `SyncHubDO`）。
注意：该 Worker 强依赖 Durable Object；如果 Dashboard 当前界面无法为这个类创建 `new_sqlite_classes` 迁移/Durable Object 命名空间，会报 `must create a namespace using a new_sqlite_classes migration` 或绑定列表为空——此时请使用上面的 **Workers Builds 仓库导入** 方式（或让有环境的人执行一次 `npx wrangler deploy`），纯网页编辑器无法替代迁移配置。

## 9. Cloudflare 环境变量完整列表

以下变量即上游 `sync-server-cf` 与一键部署页面里会出现的全部运行时配置（`wrangler.toml` 中已有默认值，不改也能部署）：

- **`ALLOW_REGISTER`**（普通变量 Plaintext）
  - 默认值：`first_only`
  - 可选值：`first_only`（首个账号注册后自动关闭注册，推荐）；`true`（也接受 `1`/`yes`/`open`，持续开放注册）；`false`（也接受 `0`/`no`/`closed`，完全禁止注册）；其他未知值按 `first_only` 处理
  - 说明：注册模式开关。`first_only` 首个账号注册后再注册返回 `register_locked`；`false` 返回 `register_disabled`；已有账号登录不受影响

- **`MAX_SNAPSHOT_BYTES`**（普通变量 Plaintext）
  - 默认值：`16777216`（16 MiB）
  - 合法值：纯数字字节数，最低 `65536`（64 KiB）；非法或过小自动回退默认值
  - 说明：单个账号加密快照（`/v1/snapshot`）最大字节数

- **`MAX_BLOB_BYTES`**（普通变量 Plaintext）
  - 默认值：`20971520`（20 MiB）
  - 合法值：纯数字字节数，最低 `65536`；非法或过小自动回退默认值
  - 说明：单个加密媒体/附件 blob 分块的最大字节数

- **`INVITE_CODE`**（Secret，勿用 Plaintext）
  - 默认值：空（未设置 = 不需要邀请码）
  - 说明：设置后任何模式注册都必须带正确邀请码，否则返回 `invalid_invite_code`。在 Worker → Settings → Variables and Secrets → Add → Secret 添加

### 绑定与部署配置（不是普通环境变量）
- **`SYNC_HUB`**：Durable Object 绑定名，绑定类 **`SyncHubDO`**
- **`migrations`**：`tag = "v1"`，`new_sqlite_classes = ["SyncHubDO"]`（必须保留）
- **`name`**：`diehao-sync-server`；**`main`**：`src/index.js`；**`compatibility_date`**：`2026-01-01`
- **可选 `routes`**：自定义域名，如 `pattern = "sync.example.com"`、`custom_domain = true`

组合示例：
- 自用推荐：`ALLOW_REGISTER=first_only`、`INVITE_CODE` 留空（或强随机邀请码）
- 多人共用：`ALLOW_REGISTER=true` + `INVITE_CODE` 设随机长字符串
- 验证生效：访问 `https://你的地址/health` 查看 `allowRegister`、`registrationOpen`、`hasUsers`、`requiresInviteCode`

## 10. 一键部署（Deploy to Cloudflare）报错排查

上游源码仓库的一键部署按钮本质上也是创建 Cloudflare Workers 项目并执行 `npx wrangler deploy`，常见报错及解决办法：

- **报错 `Could not find a wrangler.toml file` / 构建日志找不到配置**：一键部署的仓库路径必须是 `sync-server-cf` 子目录（上游链接是 `.../tree/main/sync-server-cf`）；请确认打开的是 `sync-server-cf` 目录的部署按钮，或改用 Workers Builds 手动连接 GitHub 并把 Root directory 设为 `sync-server-cf`。
- **报错包含 `Durable Objects` / `new_sqlite_classes` / `migrations` / 需要付费计划**：本 Worker 依赖 SQLite 版 Durable Object。若当前账号免费计划不允许创建 Durable Object，需要在 Cloudflare 控制台升级 Workers Paid，或改用 Docker 版 `sync-server/` 部署到 VPS/NAS。
- **报错 `A Worker with the name "diehao-sync-server" already exists`**：账号里已有同名 Worker。到 Workers & Pages 删除旧 Worker（注意删除会清除其 Durable Object 数据），或把 `wrangler.toml` 的 `name` 改成唯一名称后重新部署。
- **报错 `migration tag ... already exists` / DO 类冲突**：之前部署过同名 Worker 且迁移记录不同。不要修改 `SyncHubDO` 类名和 `migrations tag = "v1"`；如需全新部署请换新的 Worker 名称。
- **一键部署卡在 GitHub 授权 / 无法读取仓库**：确认 GitHub 账号有该仓库读取权限；如使用私有 fork，需要在 Cloudflare 授权页授予对应仓库权限。
- **部署成功但访问 502 / 变量不生效**：到 Worker → Settings → Variables and Secrets 确认 `ALLOW_REGISTER` 等变量存在（`wrangler.toml` 默认值会被一键部署带入），修改后需重新部署；查看 `/health` 输出确认。
- **一键部署失败但看不到具体原因**：在 Workers & Pages → 对应 Worker → Deployments → 点开失败记录 → Build logs 查看红色错误行；把该错误文本发出来即可精确定位。

