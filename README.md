# Iris

macOS 上的编码 agent：Rust 写的内核和后台进程 `irisd`，加一个很薄的 Electron 外壳。支持四种模型协议（Anthropic Messages、OpenAI Responses、OpenAI Chat Completions、Gemini `generateContent`），可以在本机和 SSH 主机上干活。

> **还没有接过任何真实的模型接口，也没有连过任何真实的 SSH 主机。** 全部测试跑在本机的假模型服务和临时测试主机上。要验证的内容见[最后一节](#还没有用真实接口或真实主机验证的清单)。
>
> **没有沙箱，也从不询问权限。** 模型改文件、跑命令都直接执行，能做你能做的任何事。

## 安装

需要 Apple Silicon 的 Mac。从源码打包需要 Rust 1.100、Node 24。

```bash
npm install
```

```bash
npm run dist
```

得到 `release/Iris-1.0.0-arm64-mac.dmg`，打开后把 Iris 拖到“应用程序”。应用只做了临时（ad hoc）签名，没有公证；如果系统拦下它，在“系统设置 → 隐私与安全性”里点“仍要打开”。

装好以后它从 GitHub Releases 更新自己（Iris 菜单 → *Check for Updates…*，另外每 6 小时查一次），不用再下载安装包。

### 让应用能装到 Linux 主机上

打包时带上 Linux 版 `irisd` 需要一套交叉编译工具，装在项目的 `target/tools` 里，不改系统环境。没有这些工具也能打包，只是只能部署到 macOS 主机。

```bash
rustup target add x86_64-unknown-linux-musl aarch64-unknown-linux-musl
```

```bash
python3 -m pip install --target target/tools/zig ziglang
```

```bash
cargo install cargo-zigbuild --locked --root target/tools
```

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
# stream_idle_timeout_ms = 0      # 0 = 自动流内卡顿超时（普通 45s / 深度思考 90s）
# tool_output_chars = 30000
```

`api_key_env` 从 `irisd` 的环境里读。**从 Dock 打开的应用拿不到你在 shell 配置里 `export` 的变量**（Iris 只从登录 shell 取 `PATH` 和 `LANG`），所以日常使用请在应用里填密钥（进钥匙串）；`api_key_env` 适合从终端启动的情况。

## 数据在哪

全部在 `~/.iris`（环境变量 `IRIS_HOME` 可以换地方）：

```
config.toml          设置
sessions/            会话记录（<id>.jsonl、<id>.info.json）
sessions/<id>/       命令输出、回退用的旧文件、子 agent 记录、传来的附件
workspaces/          No Folder 对话的目录
usage.jsonl          用量账本
hosts.json           SSH 主机
commands/、skills/   你的自定义命令和技能
run/                 套接字、锁、irisd.log
app/                 Electron 自己的数据
bin/irisd            只在 SSH 主机上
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

- 界面测试把应用打包到 `target/ui-app/`（不会覆盖 `release/` 里可能正在用的那份），驱动它接本地假模型服务，用临时的 `IRIS_HOME` 和临时钥匙串文件。**不显示窗口、没有程序坞图标、不抢焦点**；想看着跑就加 `IRIS_TEST_SHOW=1`。截图在 `test/screenshots/`。
- SSH 测试用当前用户启动一个临时 `sshd`（密钥、配置、`known_hosts` 都在临时目录），通过 `IRIS_SSH_CONFIG` 指给应用。不读写 `~/.ssh`。
- Rust 测试运行各自复制的一份程序：macOS 上启动一个正被 `cargo` 替换的程序可能永久卡住。

| 位置 | 内容 |
|---|---|
| `src/agent.rs`、`src/provider/`、`src/tools/` | 内核：主循环、四个协议、工具 |
| `src/ask.rs`、`src/journal.rs`、`src/goal.rs` | 提问、回退、目标 |
| `src/daemon/` | `irisd`：会话、工作区、设置、SSH |
| `app/main/` | Electron 外壳 |
| `app/renderer/` | 界面 |
| `docs/` | [功能清单](docs/FEATURES.md)、[界面协议](docs/ipc.md)、[内核数据定义](docs/protocol.md) |

## 发布

1. 在 `package.json`、`Cargo.toml`（和 `Cargo.lock`、`package-lock.json` 里的 iris）写上新版本号，在 `CHANGELOG.md` 加这一版的一节。
2. 提交并推送到 `main`。CI（`.github/workflows/ci.yml`）分三路同时跑：格式和 clippy、Rust 测试、前端测试和构建。同时 `release.yml` 并行编译 Mac 版和两个 Linux 版 `irisd`，再打包应用，提前发现打包问题，也让编译缓存保持预热。
3. CI 通过后打标签 `v<版本号>` 并推送。`release.yml` 先确认这个提交的 CI 已通过（没通过就不发布），再核对版本号和 `CHANGELOG.md`，然后直接用推 `main` 时构建好的安装包建 GitHub release，不再重新构建。如果 CI 或那次构建还没跑完，会等它们跑完；那次构建只保留 7 天，更晚才打标签就重新构建一次。

已装的 Iris 读最新 release 里的 `latest-mac.yml`，下载 `Iris-<版本号>-arm64-mac.zip`，核对大小和 SHA-512，退出后替换自己再打开。仓库地址只写在 `app/main/update-manifest.mjs` 的 `REPOSITORY` 一处。仓库必须公开：应用不登录访问。

## 设计取舍

没有现成答案的细节，参照 Codex 和 Claude Code 的公开行为，或选最简单的做法。

**对话**
- 转向时保留已输出的正文；等命令时插话立即响应，命令留在后台继续跑。
- Esc 只停当前这一轮：正在等的命令转到后台继续，已经在后台的命令和子 agent 也保留。之后在你发下一条消息前，不自动开轮。
- Effort 只有 Low、Medium、High、Extra、Max，默认全有，在模型设置里点掉不要的。没选过就用 Medium（或离它最近的一档）。列在 `models` 里的模型每次请求都带 Effort 字段；全部点掉就不带。只写了 `model`、没有 `models` 列表的，选之前什么都不带。旧设置里的 `reasoning`、`off`、`minimal` 读到也忽略。
- 设置页只能开关档位；某一档要发别的值时写在 `config.toml` 的 `thinking` 里，保存设置不会丢。
- `Fast`、`Ultrafast` 打开后，模型菜单里出现 *Speed*。Anthropic 协议发 `speed`，两种 OpenAI 协议发 `service_tier`，值就是 `fast`、`ultrafast`；Gemini 没有这个字段，不提供。有些 Anthropic 预览模型还要 beta 请求头，需要自己写在 `headers` 里。
- 你在列表里停掉任何模型启动的后台任务，都会立刻告诉模型（包括长期运行的服务，也包括它正在读那条命令时）。例外：按过 Esc 之后，消息随你的下一条消息送到。
- 前台命令默认等 30 秒、最长 2 分钟；等任务消息的静默上限 10 分钟（`[limits] check_in_ms`），没进展时退避到 20、40 分钟；最多连续自动开 20 轮。
- 子 agent 的回复次数上限：`general`、`fork` 100 次，`explore` 50 次，自定义类型按 `maxTurns`。
- 停止后，没送达的插话排在排队消息前面，接着自动发出。退出时丢弃所有没送达的消息。
- 压缩时：下一次请求估计超过“窗口减去（输出上限与四分之一窗口中较小者）”就自动压缩；压缩后保留最近约 2 万字符的用户原话。
- 超限报错提到 `max_tokens` 时先把输出上限减半（不低于 1024）。靠报错文字区分超限、额度用尽和可重试错误。

**权限**
- 没有权限模式和计划模式。1.0.0 之前的开发版写下的 `default_mode` 和对话里存的模式会被忽略。

**工具**
- OpenAI 协议且模型名像 `gpt-*`、`codex*`、`o<数字>*` 时给 Codex 式工具（`exec_command`、`write_stdin`、`apply_patch`）。`apply_patch` 做成带一个字符串参数的普通函数，没有用 Responses 的自定义语法工具。
- 工具表在会话创建时固定，中途换模型不换工具。
- 网络搜索是另发一个请求调用模型服务自带的搜索。
- 抓网页只跟随同一主机内的跳转。
- 子 agent 只有一层，没有动态工作流，子 agent 之间不能互发消息。

**SSH**
- SSH 全由本机 `irisd` 处理，用系统的 `ssh`，非交互（`BatchMode`）。
- 用 `cksum` 比较决定要不要更新主机上的 `irisd`；旧守护进程忙着时先不换。
- 回环地址的模型服务一律经本机转发。

## 已知限制

- 没有沙箱，也不询问权限；没有 hooks、插件、代码模式。没有跨对话搜索和 Git 审查界面。只有 arm64 的 macOS 应用，没有正式签名和公证；更新只在 Apple Silicon 上，替换应用时需要它所在的文件夹可写。
- 从 Dock 打开时，shell 配置里的环境变量（密钥、代理等）读不到。
- 模型能读到你能读的文件，包括你写进 `config.toml` 的明文密钥（在应用里填的密钥在钥匙串）。
- 回退只覆盖 Iris 的改文件工具；超过 50 MB 的文件不留旧版本；分叉出的对话不带分叉前的旧版本。
- Chat Completions 没有网络搜索。中转服务可能不支持服务端搜索。
- MCP 只用工具，不支持资源、提示词、采样和 OAuth 登录。
- 重启 Iris 后任务列表和子 agent 标签页清空，旧的子 agent 不能再看过程或续发任务（记录文件还在）。子 agent 页面里不能直接给它发消息。
- 子 agent 共用工作目录，没有 worktree；`explore` 的“只读”靠去掉改文件工具和提示词，命令仍能改东西。
- 什么时候开子 agent、开得是否太多太少，只写在工具说明里，**没有用真实模型验证过**。fork 能否命中缓存也没有验证。
- 后台命令和终端不跨 `irisd` 重启保留。命令里的 `cd` 不带到下一条。非 UTF-8 文件不能读写。
- 图片每张最大约 5 MB，一次最多 20 张。文件面板不渲染 HTML。
- SSH：不支持密码登录；主机上的 `irisd` 空闲后不会自己退出；主机重启过 `irisd` 后，要等 Iris 重新连上才有模型密钥；重连后终端只补回最近约 200 KB 输出。
- `iris`（命令行）被 `kill -9` 时来不及清理，命令会留下。

## 还没有在真实环境里系统验证的

自动测试只用本地的假模型服务和临时 SSH 主机。下面各项没有在真实服务和真实主机上系统验证过，任何一项都可能推翻现在的做法。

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
12. 系统提示词和各工具说明的实际效果（目标、子 agent、技能，以及命令说明 `description` 是否会填）。
13. 中转服务能否原样传递签名和加密推理。

**SSH**

14. 任何一台别的机器。尤其是 **Linux：`irisd` 的两个 Linux 版本编译出来后从没运行过。**
15. 跳板机（`ProxyJump`）、ssh-agent、证书登录、非 zsh/bash 的登录 shell、禁止端口转发的主机。
16. 高延迟和不稳定的网络。

**其他**

17. 真实的第三方 MCP 服务。
18. 登录钥匙串（测试用的是临时钥匙串文件）和首次访问时的系统授权弹窗。
19. 真实的系统通知（测试只记录不弹出）。
20. 从网上下载安装包后 Gatekeeper 的实际表现。
21. 窗口显示出来时的手感：测试全程隐藏窗口。深浅色和布局只通过截图和重叠检查确认过，没有人手动用过打包出来的应用。
