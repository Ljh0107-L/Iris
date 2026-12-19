# Iris

macOS 上的编码 agent：Rust 写的内核和后台进程 `irisd`，加一个很薄的 Electron 外壳。支持四种模型协议（Anthropic Messages、OpenAI Responses、OpenAI Chat Completions、Gemini `generateContent`），只在这台 Mac 上干活。

> **自动测试只跑在本机的假模型服务上。** 没有系统验证过的内容见[最后一节](#还没有在真实环境里系统验证的)。
>
> **没有沙箱，也从不询问权限。** 模型改文件、跑命令都直接执行，能做你能做的任何事。

## 安装

需要 Apple Silicon 的 Mac。从源码打包需要 Rust 1.100、Node 24。首次打包会下载并校验官方 ripgrep 16.0.0，之后使用本地缓存。安装应用后无需另外安装 `rg`。单独跑 Rust 测试时可先运行 `node build/ripgrep.mjs`，或在 PATH 中提供 `rg`。

```bash
npm install
```

```bash
npm run dist
```

得到 `release/Iris-<版本号>-arm64-mac.dmg`，打开后把 Iris 拖到“应用程序”。应用只做了临时（ad hoc）签名，没有公证；如果系统拦下它，在“系统设置 → 隐私与安全性”里点“仍要打开”。

装好以后它从 GitHub Releases 更新自己（Iris 菜单 → *Check for Updates…*，另外每 6 小时查一次），不用再下载安装包。

## 使用

见 [使用手册](docs/GUIDE.md)。

## 配置

模型服务能在应用里改；MCP 服务只能手写。它们都在 `~/.iris/config.toml`：

```toml
default = "claude"

[providers.claude]
protocol = "anthropic"            # anthropic、openai-responses、openai-chat、gemini
base_url = "https://api.anthropic.com"   # 带不带版本号都可以
# exact_url = true                # 接口就在 base_url 下，没有版本号
model = "<模型 ID>"               # 新对话用的模型；省略时用下面第一个
api_key_env = "ANTHROPIC_API_KEY" # 或 api_key = "..."；都不写就用应用里存进钥匙串的密钥
context_window = 200000           # 模型自己没写时用
max_output_tokens = 32000
# toolset = "codex"                          # 或 "standard"；默认按模型名判断
# headers = { "x-extra" = "1" }
# extra_body = { thinking = { type = "adaptive" } }

# [[providers.claude.models]]     # 一个服务可以有多个模型
# id = "<模型 ID>"
# name = "菜单里的名字"
# context_window = 1000000
# max_output_tokens = 64000
# images = false                  # 默认能接收图片
# fast = true                     # 服务对这个模型卖更快的处理；默认关
# ultrafast = true
# thinking = { low = "", high = "deep" }   # Effort 档位：空值表示去掉；其他值是发给接口的值

[mcp_servers.docs]
command = "npx"                   # 或 url = "https://…/mcp"
args = ["-y", "some-mcp-server"]
# env = { TOKEN = "…" }

[limits]                          # 都有默认值
# max_retries = 10
# retry_base_ms = 500
# retry_max_ms = 32000
# idle_timeout_ms = 300000
# first_token_timeout_ms = 0      # 0 = 自动分段首包超时（普通 45s / 流式深度思考 75s / 隐藏思考 300s）
# stream_idle_timeout_ms = 0      # 0 = 自动流内卡顿超时（普通 45s / 流式深度思考 90s / 隐藏思考 300s）
# tool_output_chars = 30000
```

`api_key_env` 从 `irisd` 的环境里读。**从 Dock 打开的应用拿不到你在 shell 配置里 `export` 的变量**（Iris 只从登录 shell 取 `PATH` 和 `LANG`），所以日常使用请在应用里填密钥（进钥匙串）；`api_key_env` 适合从终端启动的情况。

## 数据在哪

全部在 `~/.iris`（环境变量 `IRIS_HOME` 可以换地方）：

```
config.toml          设置
sessions/            会话记录（<id>.jsonl、<id>.info.json）
sessions/<id>/       命令输出、回退用的旧文件
workspaces/          No Folder 对话的目录
usage.jsonl          用量账本
crons.json           定时任务
skills/             你的技能
run/                 套接字、锁、irisd.log
app/                 Electron 自己的数据
```

除此之外：应用里填的密钥在钥匙串（服务名 `dev.iris.provider-key`）；macOS 自己会写一个 `~/Library/Preferences/dev.iris.app.plist`，里面只有系统标志位。

## 命令行客户端

`cargo build --release --bin iris` 得到 `iris`，不随应用打包。`iris --help` 看用法。

## 开发和测试

```bash
cargo test
```

```bash
cargo clippy --all-targets -- -D warnings
```

```bash
cargo fmt --check
```

```bash
npm test
```

```bash
npm run test:ui
```

```bash
npm run test:dmg
```

- 界面测试打包到 `target/ui-app/`，默认并行跑 3 个测试文件，各用临时的 `IRIS_HOME`、钥匙串和本地假模型服务。**不显示窗口、没有程序坞图标、不抢焦点**；想看着跑用 `IRIS_TEST_SHOW=1 IRIS_UI_JOBS=1 npm run test:ui`。截图在 `target/ui-screenshots/`。
- `npm run test:dmg` 只构建当前版本的 DMG 到 `target/dmg-test/`，挂载验签后从镜像里启动应用。两组测试都不会覆盖 `release/`。
- 性能复测先执行 `npm run pack:test`。`npm run test:perf` 测并发会话的 CPU 和内存；加 `-- --view map` 测 Map，加 `-- --code rust --delta 18` 测长代码流式渲染和鼠标响应。测试使用独立数据目录和本地模拟服务。
- `node tests/perf/hitches.mjs` 单独测 1,200 行代码输出结束、从 Map 返回和文件切换时的最大帧间隔与主线程长任务，测量持续到异步高亮完成。
- Rust 集成测试共用 `tests/rust/integration.rs`，新增测试文件要在这里注册。单跑一组用 `cargo test --test integration daemon::`。本地测试各用一份程序副本，避免 macOS 上另一个 `cargo` 正在替换它；只有独占构建目录的 CI 测试任务直接运行编译产物。

| 位置 | 内容 |
|---|---|
| `src/agent.rs`、`src/provider/`、`src/tools/` | 内核：主循环、四个协议、工具 |
| `src/ask.rs`、`src/journal.rs` | 提问、回退 |
| `src/daemon/` | `irisd`：会话、会话之间的消息、工作区、设置 |
| `app/main/` | Electron 外壳 |
| `app/renderer/src/` | `conversation/` 对话、`composer/` 输入、`sessions/` 侧栏与 Map、`files/` 文件、`panels/` 面板、`settings/` 设置、`styles/` 样式 |
| `tests/` | `rust/` 内核集成、`unit/` 前端与主进程单测、`ui/` 桌面交互、`perf/` 性能、`pack/` 安装包 |
| `docs/` | [功能清单](docs/FEATURES.md)、[界面协议](docs/ipc.md)、[内核数据定义](docs/protocol.md) |

## 发布

1. 在 `package.json`、`Cargo.toml`（和 `Cargo.lock`、`package-lock.json` 里的 iris）写上新版本号，在 `CHANGELOG.md` 加这一版的一节。
2. 提交并推送到 `main`。CI（`.github/workflows/ci.yml`）分三路同时跑：格式和 clippy、Rust 测试、前端测试和构建。`release.yml` 同时在一台 Mac 上并行编译 `irisd` 和安装 npm 依赖，再打一次包生成 DMG、ZIP 和更新清单。Rust 测试缓存只保留依赖，不上传测试程序和增量编译文件。
3. CI 通过后打标签 `v<版本号>` 并推送。`release.yml` 先确认这个提交的 CI 已通过（没通过就不发布），再核对版本号和 `CHANGELOG.md`，然后直接用推 `main` 时构建好的安装包建 GitHub release，不再重新构建。如果 CI 或那次构建还没跑完，会等它们跑完；那次构建只保留 7 天，更晚才打标签就重新构建一次。

已装的 Iris 读最新 release 里的 `latest-mac.yml`，下载 `Iris-<版本号>-arm64-mac.zip`，核对大小和 SHA-512，退出后替换自己再打开。仓库地址只写在 `app/main/update-manifest.mjs` 的 `REPOSITORY` 一处。仓库必须公开：应用不登录访问。

## 设计取舍

没有现成答案的细节，参照 Codex 和 Claude Code 的公开行为，或选最简单的做法。

**对话**
- 转向时保留已输出的正文；等命令时插话立即响应，命令留在后台继续跑。
- Esc 只停当前这一轮：正在等的命令转到后台继续，已经在后台的命令和子会话也保留。之后在你发下一条消息前，不自动开轮。
- Effort 只有 Low、Medium、High、Extra、Max，默认全有，在模型设置里点掉不要的。没选过就用 Medium（或离它最近的一档）。列在 `models` 里的模型每次请求都带 Effort 字段；全部点掉就不带。只写了 `model`、没有 `models` 列表的，选之前什么都不带。旧设置里的 `reasoning`、`off`、`minimal` 读到也忽略。
- 设置页只能开关档位；某一档要发别的值时写在 `config.toml` 的 `thinking` 里，保存设置不会丢。
- `Fast`、`Ultrafast` 打开后，模型菜单里出现 *Speed*。Anthropic 协议发 `speed`，两种 OpenAI 协议发 `service_tier`，值就是 `fast`、`ultrafast`；Gemini 没有这个字段，不提供。有些 Anthropic 预览模型还要 beta 请求头，需要自己写在 `headers` 里。
- 你在列表里停掉任何模型启动的后台任务，都会立刻告诉模型（包括长期运行的服务，也包括它正在读那条命令时）。例外：按过 Esc 之后，消息随你的下一条消息送到。
- 前台命令默认等 30 秒、最长 2 分钟；等任务消息的静默上限 10 分钟（`[limits] check_in_ms`），没进展时退避到 20、40 分钟；60 秒内最多自动开 20 轮。
- 停止后，没送达的插话排在排队消息前面，接着自动发出。退出时丢弃所有没送达的消息。
- 上下文：预留 2%（最多 2048 token）余量。优先用服务端上次报告的输入和输出，加上新增内容；首次请求和压缩后估算系统提示、工具定义和历史。每次输出上限不超过剩余空间。剩余不足配置的输出预算时自动压缩（触发阈值最多占扣除固定前缀后空间的一半）。
- 手动和自动压缩都不单独限制摘要长度，沿用模型配置的输出上限和可用上下文空间。原文放不下完整输出预算或服务端已拒绝原请求时，用不带工具定义的精简文本；仍超限就缩短文本和输出。摘要成功且能容纳后续回复才替换历史，按剩余空间附上近期用户原话（最多 2 万字节）。压缩失败保留原历史。

**权限**
- 没有权限模式和计划模式。1.0.0 之前的开发版写下的 `default_mode` 和对话里存的模式会被忽略。

**工具**
- OpenAI 协议且模型名像 `gpt-*`、`codex*`、`o<数字>*` 时给 Codex 式工具（`exec_command`、`write_stdin`、`apply_patch`）。`apply_patch` 做成带一个字符串参数的普通函数，没有用 Responses 的自定义语法工具。
- 工具表在会话创建时固定，中途换模型不换工具。
- 网络搜索是另发一个请求调用模型服务自带的搜索。
- 抓网页只跟随同一主机内的跳转。
- 委派出去的任务是普通会话，组成最多 5 层的树。
- 子会话向模型发送 512 KiB 及以上的请求时，同一进程最多同时上传两份。请求体交给 HTTP 层后就让出名额，不等模型回复。主会话和小请求不排队；排队可以取消，计入界面 TTFT，但不占用首包超时。

**会话之间**
- 会话之间只有一条路：`send_message`，由会话自己决定什么时候发，发给本机任意一个会话。没有任何自动汇报：子会话做完、出错、被停掉或被删除，父会话都不会知道，除非子会话自己发消息。
- 消息到达时对方空闲就开一轮来读，在工作就在下一步之前读到；被你按 Esc 停过的会话，等你下次让它工作时才读。被别的会话用 `stop_session` 停掉的会话，收到会话的消息就继续。
- 还没读到的消息存在 `sessions/<id>/inbox.jsonl` 里，退出 Iris 不会丢；重开后随下一轮读到，不自己开轮。
- `view_chat` 只读：任何会话都能看本机任意会话的对话，不打扰对方。
- 分叉得到的是同级会话，不是子会话。归档连同它下面的会话一起，归档时还在工作的先停掉。

## 已知限制

- 没有沙箱，也不询问权限；没有 hooks、插件、代码模式。没有跨对话搜索和 Git 审查界面。只有 arm64 的 macOS 应用，没有正式签名和公证；更新只在 Apple Silicon 上，替换应用时需要它所在的文件夹可写。
- 从 Dock 打开时，shell 配置里的环境变量（密钥、代理等）读不到。
- 模型能读到你能读的一切，包括密钥：写进 `config.toml` 的是明文；在应用里填的存在钥匙串，但为了更新后不反复弹授权框，设成了任何程序都能免弹窗读取，模型执行一条命令就能拿到。
- 回退只覆盖 Iris 的改文件工具；超过 50 MB 的文件不留旧版本；分叉出的对话不带分叉前的旧版本。
- Chat Completions 没有网络搜索。中转服务可能不支持服务端搜索。
- MCP 只用工具，不支持资源、提示词、采样和 OAuth 登录。
- 重启 Iris 后后台任务列表清空（子会话和对话都还在）。
- 命令行客户端 `iris` 只有一个会话，也没有定时任务：会话工具和 cron 工具不提供给模型。
- 子会话共用工作目录，没有 worktree。
- 什么时候开子会话、什么时候给别的会话发消息，只写在提示词和工具说明里；子会话做完忘了汇报时，父会话不会被叫醒，要用 `view_chat` 去看。fork 能否命中缓存没有测过。
- 终端不跨 `irisd` 重启保留；后台命令只在更新重启时保留。命令里的 `cd` 不带到下一条。非 UTF-8 文件不能读写。
- 图片每张最大约 5 MB，一次最多 20 张。文件面板不渲染 HTML。
- `iris`（命令行）被 `kill -9` 时来不及清理，命令会留下。

## 还没有在真实环境里系统验证的

自动测试只用本地的假模型服务。下面各项没有在真实服务上系统验证过，任何一项都可能推翻现在的做法。

**模型接口**
1. 四种协议各跑一次真实的多轮工具任务；转向和停止之后能否继续。
2. 掐断后保留半截正文、思考后接半截内容、历史里出现连续两条 user 消息，是否被接受。
3. 超限、限流、额度用尽的真实报错能否被正确分类。
4. Anthropic：版本头、顶层 `cache_control`、思考设置、缓存命中、带前缀检查的模型、`pause_turn`。
5. OpenAI Responses：`store: false` 下原样回传推理项；半截消息（带 `phase`）。
6. Chat Completions：`max_completion_tokens`、`stream_options`、`reasoning_content`。
7. Gemini：工具结果和插话同在一条内容里；`parametersJsonSchema`、签名回传、占位签名。
8. Effort 和 Fast、Ultrafast 在各协议上的字段，服务认不认。
9. 图片输入。
10. 网络搜索：Anthropic、Responses、Gemini 三种服务端搜索的请求和回复格式。假服务只模拟了 Anthropic 的。
11. 真实的 GPT 模型用 `apply_patch`、`write_stdin` 是否顺手。
12. 系统提示词和各工具说明的实际效果（子会话、会话之间发消息的时机、技能，以及命令说明 `description` 是否会填）。
13. 中转服务能否原样传递签名和加密推理。

**其他**

14. 真实的第三方 MCP 服务。
15. 登录钥匙串（测试用的是临时钥匙串文件）和首次访问时的系统授权弹窗。
16. 真实的系统通知（测试只记录不弹出）。
17. 从网上下载安装包后 Gatekeeper 的实际表现。
18. 窗口显示出来时的手感：测试全程隐藏窗口。深浅色和布局只通过截图和重叠检查确认过，没有人手动用过打包出来的应用。
