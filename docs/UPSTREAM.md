# 上游跟踪与维护结构（v5 维护线）

自 `v5.0.0` 起，`kzj18/cc-switch-web` 以 `farion1231/cc-switch` 为唯一祖上游；
`dowdsa/cc-switch-web` 的 Web 适配层作为可整体替换的 vendor 基线；本仓库只维护一层薄的
Toolbox 契约 overlay。旧的 `v4.x` 维护线（基于 `Laliet/cc-switch-web v0.21.0`）保留在
`main` 及 `v4.x` tag，不再前进。

## 1. 分支与引用

| 引用 | 内容 | 规则 |
| --- | --- | --- |
| `upstream` remote → `farion1231/cc-switch` | 祖上游（**仅桌面版**，无 Web/headless） | 只 fetch；其 tag 是 `base/web` 的祖先 |
| `base/web` | `dowdsa/cc-switch-web` 的 `web-v*` tag 提交；tree 与 dowdsa `main` 的单提交快照一致，历史保留 farion 合并链 | **只允许 fast-forward** 到新的 vendor tag，禁止直接提交；本地 `base/web` 必须与 `origin/base/web` 一致 |
| `v5/main` | `base/web` + overlay 提交 | 只允许改白名单内路径（见 §2） |
| `v5.x.y` tag | 打在 `v5/main` 的稳定 tag | 从 `v5.0.0` 起；必须"时间最新 = 语义最高" |
| `guard/main` | 受保护分支：只含权威白名单 `.github/overlay-allowlist.txt` 与可信守卫脚本 `scripts/overlay-guard.sh` | 独立提交、独立审查后更新；CI 只信任这里的副本 |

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
注意本地 `refs/tags/` 里拉入过 farion 的 `v4.0.66`/`v4.0.67`，**严禁 `git push --tags origin`**。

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
- 文档 / 脚本 / CI / 测试：`docs/`、`scripts/`、`.github/`、`tests/`、`src-tauri/tests/`

### 白名单与守卫（`guard/main` 为权威源）

- 白名单语法（收紧，**不支持通配符**，出现 `*` `?` `[` `]` 即拒绝执行）：以 `/` 结尾 = 目录前缀匹配；
  其他 = 精确文件路径。完整规则见 `.github/overlay-allowlist.txt`。
- 权威副本在受保护分支 `guard/main`；`v5/main` 里的同名文件只是工作树镜像。CI 强制用
  `--allowlist-ref origin/guard/main` 读取白名单，**overlay 提交里改白名单/守卫脚本/workflow 无法放宽检查**，
  只会触发 `HIGH-RISK` 提示；本地未 fetch `origin/guard/main` 时才退回工作树副本并打印 `WARNING`。
- 改白名单的流程：先改 `guard/main`（独立提交、独立审查并 push）→ 再把同内容同步进 `v5/main` 镜像。
- 守卫校验：`base` 必须是 `HEAD` 祖先；`git diff --no-renames -z base..HEAD`（`git mv` 会同时列出
  旧路径与新路径，移入白名单目录也会被旧路径 BLOCKED；`-z` 保证非 ASCII/含空格路径原样匹配）。
- `scripts/overlay-guard.sh --self-test` 自带正反用例（允许改动、核心文件改动、`git mv` 绕过、
  非 ASCII 路径、改白名单自修改、通配符规则、缺失 pinned 引用、base 非祖先）。

CI（`.github/workflows/`，所有 Action 固定到 commit SHA 并以注释标注版本）：

- `overlay-guard.yml`（唯一负责守卫）：fetch `origin/guard/main` 与 `origin/base/web` → 从 `guard/main` 取出
  守卫脚本 → `--self-test` → `--base origin/base/web --allowlist-ref origin/guard/main`。
- `web-check.yml`：
  - `linux-web-check`：`scripts/vendor-sync.sh --self-test`、`pnpm build:web`、`pnpm typecheck`、
    `web-parity.mjs --self-test`、`web-parity.mjs --strict`、`cargo check --locked --features web --tests`、
    `cargo test --locked --features web --test integration`、
    `cargo test --locked --features web --lib toolbox_compat`（黑盒 HTTP 契约测试）、
    `cargo test --locked --features web --lib stepcode_state_tests`；
  - `linux-release-build`（push `v5/main` / `workflow_dispatch`，PR 跳过）：`cargo build --locked --release --features web`，
    再在没有 `dist-web/` 的目录以 `CC_SWITCH_WEB_HOME=<tmp>` 启动 release 二进制做冒烟（`/api/health` 返回 ok、
    `/` 由 `rust-embed` 内嵌产物返回 `index.html`），最后输出二进制 SHA-256。

> `scripts/web-parity.mjs` 只校验**命令名落点**：前端扫描 `src/**`（含 `src/web/**`）的真实 `invoke(...)`
> 调用（词法扫描，跳过注释/字符串/声明，支持嵌套泛型与多行），模板命令按同文件 `AppIdWith<"domain">`
> 与 `appSpecs.ts` 的 `<domain>: true` 展开；RPC 侧只解析 `rpc.rs` 的 `dispatch()` 顶层 match 分支
> （不混入嵌套 match 的字符串臂），再加上 `server.rs` 显式特殊处理（`rpc_handler` 的 `body.cmd == "..."`、
> `rpc_stream` 唯一接受的 `body.cmd != "..."`）。**它不校验入参/返回/流式/错误语义**，不能当作契约等价证明；
> 语义等价由 Stage 1 的黑盒 HTTP 契约测试保证。
> 该修正暴露并补齐了一个旧脚本漏掉的动态命令：前端 ``invoke(`get_${app}_current_state`)`` 在
> `piFamily`（pi / omp / stepcode）下会调用 `get_stepcode_current_state`，基线 `rpc.rs` 无对应分支，
> 现由 `server.rs` 的特殊处理实现（与桌面 `commands::stepcode::current_state` 同字段同次序）。

> 本地 Windows 上 `cargo check --features web` 会在上游 Windows 专用桌面代码
> （`src-tauri/src/lib.rs` 的 webview2 引用）报错，且本地 `rust-toolchain.toml` 锁定的 1.95 可能不可得；
> Rust 侧验证以 Linux CI 或 Linux 构建机为准，Windows 本地可验证 `pnpm build:web` / `typecheck` /
> `web-parity.mjs` / `overlay-guard.sh` / 两个 `--self-test`。

dowdsa 自带的 `scripts/sync-upstream.sh`、`scripts/publish-repos.sh` 属于 vendor 层，**本维护线不使用**。

## 3. 升级 base 的流程

前提：工作树干净、本地有 `vendor` remote（`dowdsa/cc-switch-web`）、`base/web` 与 `origin/base/web` 一致。

```bash
scripts/vendor-sync.sh                         # 取回 web-* tag；按 SemVer 选最高稳定 tag 并试算
scripts/vendor-sync.sh web-v4.0.67             # 指定 tag 试算
scripts/vendor-sync.sh web-v4.0.67 --apply     # 切到 v5/main → 快进 base/web → rebase v5/main
# 如冲突：解决 → git add → git rebase --continue
```

脚本内置的安全约束：

- 自动选 tag 只认严格 `web-vX.Y.Z` 稳定版并按 SemVer 排序（不看 creatordate，回溯补发、日期更晚的旧 tag 不会被误选）；
- fetch refspec 不带 `+`：已有 vendor tag 被改写（非快进）时 fetch 失败并中止，须人工核查，绝不静默覆盖；
- 本地 `base/web` 必须等于 `origin/base/web`（存在远端跟踪引用时），分叉即拒绝；
- `--apply` 先 `git switch v5/main` 再移动 `base/web`（当前就在 `base/web` 上也安全，切换失败不会只改一半）；
- rebase 冲突中止提示给出完整旧 base SHA 与原分支，便于 `git branch -f base/web <完整 SHA>` 回退。

之后必须通过：

```bash
git fetch --no-tags origin +refs/heads/guard/main:refs/remotes/origin/guard/main
bash scripts/overlay-guard.sh --base base/web --allowlist-ref origin/guard/main
bash scripts/vendor-sync.sh --self-test
node scripts/web-parity.mjs --strict            # 未覆盖: 0
pnpm install --frozen-lockfile && pnpm build:web && pnpm typecheck
# Rust 侧（Linux 构建机，或 web-check.yml CI）：
cargo check --locked --features web --tests --manifest-path src-tauri/Cargo.toml
```

发版提交：同步 bump `package.json`、`src-tauri/Cargo.toml`、`src-tauri/Cargo.lock`、
`src-tauri/tauri.conf.json` 四处版本号；在验证通过的 `v5/main` 提交上打 `v5.x.y` tag 并 push
`base/web`、`v5/main`、tag（`guard/main` 仅在白名单/守卫脚本变更时单独推送）。

## 4. 构建与运行时契约（Stage 1 待改，未改前不要发 v5 tag 上线）

dowdsa 基线的构建/运行与旧 v4.x 不同，Toolbox 侧需同步改造：

| 项 | 旧 v4.x | 新 v5 基线（dowdsa `web-v4.0.66`） |
| --- | --- | --- |
| 前端产物 | `pnpm build:web` | `pnpm build:web`（`vite.config.web.ts` → `dist-web/`）；`src-tauri/src/web/embedded.rs` 用 `rust-embed` 编译期嵌入 `../dist-web`，**必须先 `pnpm build:web` 再 `cargo build`**，缺目录直接编译失败 |
| Rust 构建 | `cargo build --release --no-default-features --features web-server --example server` | `cargo build --release --features web`；`rust-toolchain.toml` 锁定 **1.95**（`rustup` 自动安装）。Toolbox 旧的 `cargo +stable` / `rustc +stable` 会绕开它，须改为跟 `rust-toolchain.toml`，或核实构建机 `stable ≥ 1.95` 后显式记录 |
| 产物 | `src-tauri/target/release/examples/server` | `src-tauri/target/release/cc-switch`（单文件，前端内嵌；`--dist <dir>` 仍可在运行时覆盖） |
| 启动参数 | 无参数 | `--web`（另有 `--web-reset-password`、`--host <h>`、`--port <p>`、`--dist <dir>`、`--allowed-origin <o>`、`--cookie-secure <auto\|true\|false>`） |
| 监听地址 | 读 `HOST` / `PORT` | 读 **`CC_SWITCH_WEB_HOST`**（默认 `127.0.0.1`）/ **`CC_SWITCH_WEB_PORT`**（默认 `8787`）；另有 `CC_SWITCH_WEB_ALLOWED_ORIGINS`（逗号分隔）、`CC_SWITCH_WEB_COOKIE_SECURE`、`CC_SWITCH_WEB_DIST`、`CC_SWITCH_WEB_HOME`（设置后改写进程 `HOME`，隔离测试必须显式指向隔离目录）。**监听非回环地址时必须同时设置 `CC_SWITCH_WEB_ALLOWED_ORIGINS`，否则启动直接报错退出** |
| 首次初始化 | 首次启动写 `web_username` / `web_password`（Basic Auth） | 无账号时生成一次性 setup token：取 `CC_SWITCH_WEB_SETUP_TOKEN` 或 `~/.cc-switch/web/setup-token`，首次启动打印到 stdout；打开页面用 token 调 `/auth/setup` 创建管理员（argon2 哈希存入 `~/.cc-switch/web/auth.db`），完成后 token 失效；`--web-reset-password` 重置 |
| 认证/会话 | Basic Auth + `GET /api/system/csrf-token` → `X-CSRF-Token` | 登录后 `ccsw_session` cookie；受保护路由 `require_auth` 校验 cookie，写请求另需 **`X-CC-Switch-Web: 1` 头 + Origin 同源/白名单**（非 Basic Auth）；`/api/health`、`/api/meta`、`/api/update/check`、`/api/auth/{status,setup,login}` 为公开端点 |
| 数据 | SQLite `user_version = 7` | `SCHEMA_VERSION = 32`（启动逐级迁移，迁移前自动备份） |

需要改的 Toolbox 文件（Stage 1/3）：

1. `scripts/tool-updater/steps/build-cc-switch-web/run.sh`：`build_contract`、构建命令与工具链策略
   （`+stable` vs `rust-toolchain.toml` 1.95）、产物路径、`server.sha256` 校验路径。
2. `scripts/tool-updater/catalog.toml`：
   - `install-cc-switch-build-dependencies` 现只装 `build-essential pkg-config libssl-dev`，需补
     Tauri/WebKit2GTK Linux 依赖：`libwebkit2gtk-4.1-dev`、`libgtk-3-dev`、`libayatana-appindicator3-dev`、
     `librsvg2-dev`、`patchelf`、`libxdo-dev`、`libsoup-3.0-dev`；
   - `restart-cc-switch-web`：artifact 路径切到 `src-tauri/target/release/cc-switch`，启动参数加 `--web`，
     环境变量对齐 `CC_SWITCH_WEB_HOST` / `CC_SWITCH_WEB_PORT`（以及非回环时必需的 `CC_SWITCH_WEB_ALLOWED_ORIGINS`）。
3. `scripts/tool-updater/steps/ensure-pm2-service/run.sh`：`ensure_pm2_artifact_port_process_locked`
   硬编码注入 `HOST=0.0.0.0`、`ALLOW_HTTP_BASIC_OVER_HTTP=1`、`ALLOW_LAN_CORS=1` 与 `PORT`；不改的话新二进制
   会忽略这些变量回退 `127.0.0.1:8787`，或映射到非回环时因缺 `CC_SWITCH_WEB_ALLOWED_ORIGINS` 拒启。
   需为 cc-switch-web 增加兼容 `CC_SWITCH_WEB_*` 的独立启动模式/参数，不影响其他 PM2 服务。
4. `submodules/tools/cc-switch-web` gitlink 与 `.gitmodules`：URL 不变（仍为 `kzj18/cc-switch-web`），只更新 gitlink。

Stage 1 兼容层（`src-tauri/src/web/toolbox_compat/`，2027-01-01 已实现并挂载到 `server.rs` 的 `/api`）：

- 结构：`mod.rs`（路由）、`auth.rs`（鉴权中间件）、`handlers.rs`（REST 处理器）、`tests.rs`
  （黑盒 HTTP 契约测试，随 `--lib toolbox_compat` 运行）。`server.rs` 抽出 `build_app` 供生产与测试共用。
- 鉴权：所有兼容层路由（含 GET）需 `Authorization: Basic`，密码为 service token
  （`CC_SWITCH_WEB_SERVICE_TOKEN` 优先，否则 `<config_dir>/web/service-token`；都缺失时 401 失败关闭）；
  写请求另需 `X-CSRF-Token`（`GET /api/system/csrf-token` 返回，SHA-256 由 token 派生，轮换 token 即轮换 CSRF）。
  仅接受回环 peer，非回环默认 403（除非 `CC_SWITCH_WEB_COMPAT_ALLOW_REMOTE=1` 且仍要求 token+CSRF）。
  `security_headers` 外层中间件继续覆盖兼容层响应。
- 路由：`GET /capabilities`（`appFeatures.opencode.configVersions=[1,2]`、`mcpAppOverrideVersion=1`）、
  `GET /system/csrf-token`、`GET /providers/:app`、`POST /providers/:app`（按 ID upsert 单行，
  不切当前/不写 live/不触发 `sync_all_enabled`，直接落库保证读回与请求一致）、
  `GET /providers/:app/{current,live-settings}`、`GET/PUT /providers/opencode/default-model`、
  `POST /providers/sync-current`（`ProviderService::sync_current_to_live`：providers + 统一 MCP 重投影 + skills）、
  `POST /v2/opencode/providers`、`GET /mcp/servers`（旧形状，读可读行）、`PUT /mcp/servers/:id`、
  `POST /mcp/servers/:id/apps/:app`、`PUT /v2/opencode/mcp/servers/:id`、
  `POST /v2/opencode/mcp/servers/:id/enabled`、`GET /v1/mcp/app-overrides`、
  `PUT /v1/mcp/servers/:id/app-overrides/:app`（`expected_server`/`expected_enabled`/`expected_override`/`patch`，
  乐观锁冲突 409）。错误形状 `{"error":{"code","message"}}`；Conflict→409、校验/输入→400、其余→500（隐藏内部细节）。
- MCP per-client override：存储在 settings 表 `mcp_app_overrides_v1`（JSON），删服务器时同事务清理；
  在 `McpService` 的 upsert / toggle / sync_all_enabled / sync_enabled_for_app（`project_servers_to_app`）路径统一叠加补丁；
  OpenCode 走 `opencode_config::sync_mcp_server_to_opencode_with_fields`（v2 原生 `disabled` 语义、保留主机 OAuth/timeout/cwd，
  移除 override 时清理旧补丁字段）；`mcp/opencode.rs` 的转换委托到 `opencode_config::convert_unified_mcp_to_opencode`，
  透传 `oauth/timeout/cwd/codemode/protocol`。
- 上游两处既有行为边界（未改动，保持记录）：`server.rs` 的 `client_ip()` 直接信任 `x-forwarded-for` 首项做
  登录限流（非受信反代直连可伪造绕过）；`/api/update/check` 未鉴权且会外联 `dowdsa/cc-switch-web`（GitHub）
  与 `lian-haoxiong/cc-switch-web`（Gitee）。
- 反向代理部署提醒：本机 nginx/caddy/1Panel 转发时，axum 看到的 peer（`ConnectInfo`）是反代自身的
  回环地址 `127.0.0.1`，兼容层（toolbox_compat）的 loopback 校验会把反代流量当作可信内网放行。
  因此反代层必须默认拒绝外部访问 compat 段 `/api/capabilities`、`/api/system/csrf-token`、
  `/api/providers/*`、`/api/mcp/*`、`/api/v1/mcp/*`、`/api/v2/opencode/*`（只放行受信内网或完全不暴露），
  否则相当于把无界面的管理 API 直接暴露出去。
- `get_stepcode_current_state` 在 `server.rs` 以特殊处理实现：`stepcode_current_state_payload()` 与桌面
  `StepCodeCurrentState` 对齐（`defaultModel` 仅 `Some` 时出现、`defaultProviderId` 始终出现；`config.toml`
  损坏时降级），同步文件 I/O 放进 `spawn_blocking`，单测 `stepcode_state_tests` 覆盖缺失/存在/损坏三种情况。

## 5. 数据迁移与回滚

- `SCHEMA_VERSION` 7 → 32 是单向的：`src-tauri/src/database/schema.rs` 的 `while version < SCHEMA_VERSION`
  逐级迁移 0→32；`database/mod.rs` 在 `db_exists && version < SCHEMA_VERSION` 时先调用
  `backup_database_file()`（失败会中止启动，除非显式允许），再建表/迁移。
- **v7 起点实测补丁（2027-01-01，用户拍板 A 修正版）**：上游 `create_tables_on_conn_unbatched`
  的 proxy_config 五行 seed 只守卫 `app_type` 列，v7 库缺 `circuit_success_threshold` /
  `circuit_timeout_seconds` 时启动必炸（迁移事务回滚、user_version 保持 7，迁移前备份已先落盘）。
  v5/main overlay 已把 seed 抽成 `seed_proxy_config_rows`（守卫补齐两列）并在迁移 RELEASE 前幂等补种；
  `schema.rs` 已加入白名单（guard/main 先行）。base/web 保持 ff-only，此补丁应回报上游
  farion/dowdsa。迁移 savepoint 全覆盖：create_tables 在 `SAVEPOINT create_tables`、迁移循环在
  `SAVEPOINT schema_migration` 内，无 SAVEPOINT 之外的 ALTER。
- 测试只用脱敏 `~/.cc-switch` 副本 + 独立 `HOME`/`CC_SWITCH_ACCOUNT_HOME`/`CC_SWITCH_WEB_HOME`，禁止碰真实目录。
- 上线前整目录备份 `~/.cc-switch/`（**迁移前已有**：`cc-switch.db`、`settings.json`、`skills/`、`logs/`、
  `backups/` 等）、旧二进制、`build-state` 与 `server.sha256`。迁移/首次启动后会**新生成**
  `~/.cc-switch/web/auth.db`、`web/setup-token` 等文件（迁移前不存在；回滚时旧线不会读取，可留在备份中或移除）。
  回滚必须旧二进制（v4.x 线）与迁移前 v7 库**一起**退回，v4.2.0 无法读取 v32 库。

## 6. 退出线

- dowdsa 连续 3 个 farion release 或 14 天没有新 `web-v*` tag：把 dowdsa 快照里的
  `src-tauri/src/web/*`、`src/web/*`、`vite.config.web.ts`、`public-web/`、`scripts/web-parity.mjs`
  接管进 `base/web`（自养 base 后 `v5/main` 的 overlay 不变，只需换 base 来源）。
- 对 farion 的直连（不经过 dowdsa）：同样可行，代价是 farion 每新增一个前端 `invoke` 命令都要在
  `src-tauri/src/web/rpc.rs` 或 `src/web/shims/overrides.ts` 补实现，用 `web-parity.mjs --strict` 兜底。
