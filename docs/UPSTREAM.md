# 上游跟踪与维护结构（v5 维护线）

自 `v5.0.0` 起，`kzj18/cc-switch-web` 以 `farion1231/cc-switch` 为唯一祖上游；
`dowdsa/cc-switch-web` 的 Web 适配层作为可整体替换的 vendor 基线；本仓库只维护一层薄的
Toolbox 契约 overlay。旧的 `v4.x` 维护线（基于 `Laliet/cc-switch-web v0.21.0`）保留在
`main` 及 `v4.x` tag，不再前进。

## 1. 三条线

| 引用 | 内容 | 规则 |
| --- | --- | --- |
| `upstream` remote → `farion1231/cc-switch` | 祖上游（**仅桌面版**，无 Web/headless） | 只 fetch；其 tag 是 `base/web` 的祖先 |
| `base/web` | `dowdsa/cc-switch-web` 的 `web-v*` tag 提交；tree 与 dowdsa `main` 的单提交快照一致，历史保留 farion 合并链 | **只允许 fast-forward** 到新的 vendor tag，禁止直接提交 |
| `v5/main` | `base/web` + overlay 提交 | 只允许改 `.github/overlay-allowlist.txt` 白名单内路径 |
| `v5.x.y` tag | 打在 `v5/main` 的稳定 tag | 从 `v5.0.0` 起；必须"时间最新 = 语义最高" |

起点（2026-12-31）：

- `base/web` = `web-v4.0.66` → `87d7a290a`（dowdsa `main` 的单提交快照是 `1a754834`，tree 相同；
  tag 继承的真实历史已包含 farion `v4.0.66` = `72f771a66`）
- farion 当日最新为 `v4.0.67`，dowdsa 尚无对应 `web-v4.0.67`；出现后按 §3 升级

### 为什么版本号是 v5

本仓继承 farion / Laliet 的历史 tag（`v3.x`、`v4.0.x`）。`tool-updater` 的
`tool_updater_select_tag`（`scripts/tool-updater/src/tool_updater/source_version.py`）会解析
仓内所有稳定 `vX.Y.Z` tag，并要求"按时间最新"与"语义版本最高"是同一个，否则拒绝无交互构建。
维护线 tag 必须始终高于同时期的 farion tag：`v5.0.0` 起步留足空间；旧的 `v4.1.0`–`v4.2.0`
永远低于 v5，无害。发版后记得 push tag 到 origin（selector 会 `git fetch --tags origin`）。

## 2. overlay 允许的范围

只放 Toolbox 契约层，**禁止**把 farion 已有的能力（JSONC 文档读写、OpenCode 原生 v2、
provider 格式元数据）重新搬进来；上游行为与验收不等价时，先用黑盒契约测试暴露差异，再最小修补。

- `src-tauri/src/web/toolbox_compat.rs`（及 `toolbox_compat/`）、`src-tauri/src/toolbox/`：
  - Basic Auth + `GET /api/system/csrf-token` 兼容中间件（建议 loopback service token）
  - `GET /api/capabilities`（`opencode.configVersions: [1, 2]`、`mcpAppOverrideVersion: 1`）
  - `GET /api/v1/mcp/app-overrides`、`PUT /api/v1/mcp/servers/<id>/app-overrides/<app>`（409 乐观锁）
  - `POST /api/v2/opencode/providers`、`PUT /api/v2/opencode/mcp/servers/<id>`、
    `POST /api/v2/opencode/mcp/servers/<id>/enabled`
  - `GET/POST /api/providers/<app>`、`GET /api/providers/<app>/{current,live-settings}`、
    `GET/PUT /api/providers/opencode/default-model`、`POST /api/providers/sync-current`
  - `GET /api/mcp/servers`（旧形状）、`POST /api/mcp/servers/<id>/apps/<app>`、`PUT /api/mcp/servers/<id>`
- 挂载点：`src-tauri/src/web/{server,mod,auth}.rs`
- MCP per-client override 钩子：`app_config.rs`、`database/dao/mcp.rs`、`mcp/{conversion,opencode,sync}.rs`、
  `opencode_config.rs`、`services/mcp.rs`
- 版本与依赖：`package.json`、`src-tauri/tauri.conf.json`、`src-tauri/Cargo.toml`、`src-tauri/Cargo.lock`
- 文档 / 脚本 / CI / 测试：`docs/*`、`scripts/*`、`.github/*`、`tests/*`、`src-tauri/tests/*`

以上即 `.github/overlay-allowlist.txt` 的内容。CI（`.github/workflows/`）：

- `overlay-guard.yml`：`scripts/overlay-guard.sh` 校验 `git diff --name-only base...HEAD` 的每个路径都命中白名单；
  新增白名单条目必须在同一提交里更新本文件并说明理由。
- `web-check.yml`：Linux（ubuntu-22.04）上跑 `pnpm build:web`、`pnpm typecheck`、`web-parity.mjs --strict`、
  `cargo check --locked --features web --tests`。

> 本地 Windows 上 `cargo check --features web` 会在上游 Windows 专用桌面代码（`src/lib.rs` 的 webview2
> 引用）报错，且本地 `rust-toolchain.toml` 锁定的 1.95 可能不可得；Rust 侧验证以 Linux CI 或 Linux 构建机为准，
> Windows 本地可验证 `pnpm build:web` / `typecheck` / `web-parity.mjs` / `overlay-guard.sh`。

dowdsa 自带的 `scripts/sync-upstream.sh`、`scripts/publish-repos.sh` 属于 vendor 层，**本维护线不使用**。

## 3. 升级 base 的流程

前提：工作树干净、当前分支 `v5/main`、本地有 `vendor` remote（`dowdsa/cc-switch-web`）。

```bash
scripts/vendor-sync.sh                         # 取回 web-* tag，显示最新 tag（dry run）
scripts/vendor-sync.sh web-v4.0.67             # 试算 base/web 快进 + 需要 rebase 的范围
scripts/vendor-sync.sh web-v4.0.67 --apply     # 真正 fast-forward base/web 并 rebase v5/main
# 如冲突：解决 → git add → git rebase --continue
```

之后必须通过：

```bash
bash scripts/overlay-guard.sh base/web          # overlay 只改了白名单
node scripts/web-parity.mjs --strict            # 未覆盖: 0
pnpm install --frozen-lockfile && pnpm build:web
# Rust 侧（Linux 构建机，或 web-check.yml CI）：
cargo check --locked --features web --tests --manifest-path src-tauri/Cargo.toml
```

> `rust-toolchain.toml` 锁定 1.95；Linux 上 `rustup` 会按该文件安装。Windows 本地 `cargo check` 会先卡在
> 上游 Windows 专用桌面代码（`src/lib.rs` 的 webview2），Rust 验证以 Linux 为准；本地可验证
> `pnpm build:web`、`pnpm typecheck`、`web-parity.mjs --strict`、`overlay-guard.sh`。

发版提交：同步 bump `package.json`、`src-tauri/Cargo.toml`、`src-tauri/Cargo.lock`、
`src-tauri/tauri.conf.json` 四处版本号；在验证通过的 `v5/main` 提交上打 `v5.x.y` tag 并 push
`base/web`、`v5/main`、tag。

## 4. 构建与运行时契约（Stage 1 待改，未改前不要发 v5 tag 上线）

dowdsa 基线的构建/运行与旧 v4.x 不同，Toolbox 侧需同步改造：

| 项 | 旧 v4.x | 新 v5 基线 |
| --- | --- | --- |
| 前端 | `pnpm build:web`（同一命令） | `pnpm build:web`（`vite.config.web.ts`） |
| Rust | `cargo build --release --no-default-features --features web-server --example server` | `cargo build --release --features web` |
| 产物 | `src-tauri/target/release/examples/server` | `src-tauri/target/release/cc-switch` |
| 启动 | PM2 `ensure-artifact-port` 直接跑二进制，读 `PORT`/`HOST` | 二进制加 `--web` 参数，读 `HOST`/`PORT`（默认 `127.0.0.1:8787`） |
| 认证存储 | `~/.cc-switch/web_username` + `web_password` | `~/.cc-switch/web/auth.db`（argon2），`--web-reset-password` |
| 初始化 | 首次启动生成 Basic Auth 凭据 | 首次访问 `/auth/setup` 设置管理员密码 |
| 数据 | SQLite `user_version = 7` | `SCHEMA_VERSION = 32`（启动自动逐级迁移，迁移前自动备份） |

需要改的文件：

- `scripts/tool-updater/steps/build-cc-switch-web/run.sh`：`build_contract`、构建命令、产物路径
- `scripts/tool-updater/catalog.toml`：`restart-cc-switch-web` 的 artifact 参数，以及 PM2 启动参数的 `--web`
- `submodules/tools/cc-switch-web` gitlink 与 `.gitmodules` 不变（仓库 URL 不变，仍为 `kzj18/cc-switch-web`）

## 5. 数据迁移与回滚

- `SCHEMA_VERSION` 7 → 32 是单向的：`src-tauri/src/database/schema.rs` 的 `while version < SCHEMA_VERSION`
  逐级迁移 0→32；`database/mod.rs` 在 `db_exists && version < SCHEMA_VERSION` 时先调用
  `backup_database_file()`（失败会中止启动，除非显式允许），再建表/迁移。
- 测试只用脱敏 `~/.cc-switch` 副本 + 独立 `HOME`/`CC_SWITCH_ACCOUNT_HOME`，禁止碰真实目录。
- 上线前整目录备份 `~/.cc-switch/`（含迁移后会出现的 `~/.cc-switch/web/auth.db`）、旧二进制、
  `build-state` 与 `server.sha256`；回滚必须旧二进制（v4.2.0 或 v4.x 线）与迁移前 v7 库**一起**退回，
  v4.2.0 无法读取 v32 库。

## 6. 退出线

- dowdsa 连续 3 个 farion release 或 14 天没有新 `web-v*` tag：把 dowdsa 快照里的
  `src-tauri/src/web/*`、`src/web/*`、`vite.config.web.ts`、`public-web/`、`scripts/web-parity.mjs`
  接管进 `base/web`（自养 base 后 `v5/main` 的 overlay 不变，只需换 base 来源）。
- 对 farion 的直连（不经过 dowdsa）：同样可行，代价是 farion 每新增一个前端 `invoke` 命令都要在
  `src-tauri/src/web/rpc.rs` 或 `src/web/shims/overrides.ts` 补实现，用 `web-parity.mjs --strict` 兜底。
