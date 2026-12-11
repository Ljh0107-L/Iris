# 界面与 irisd 的协议（版本 1）

界面只和**本机**的 `irisd` 说话。本机和 SSH 主机用同一个 `irisd`、同一套协议。内核自己的数据定义见 [protocol.md](protocol.md)。

## 传输

- `irisd serve`：守护进程，监听 `$IRIS_HOME/run/irisd.sock`（路径太长时放到 `/tmp`），文件权限 0600。每个数据目录只有一个实例。
- `irisd attach`：把标准输入输出接到守护进程上，没有就先启动一个（`setsid`，父进程或 SSH 连接断开后它继续运行）。Electron 外壳和 SSH 都用它。
- 一行一个 JSON。

```
→ {"id": 1, "method": "hello", "params": {"protocol": 1}}
← {"id": 1, "result": {"protocol": 1, "version": "1.0.0", "build": "<cksum>", "home": "…", "user_home": "…", "platform": "macos"}}
← {"id": 2, "error": {"message": "…"}}
← {"event": "session", "session": "<id>", "seq": 7, "data": {"type": "text_delta", "text": "…"}}
```

第一条请求是 `hello`。版本对不上返回错误。同一客户端的请求按顺序处理。

## 方法

### 会话

| 方法 | 参数 | 结果和说明 |
|---|---|---|
| `sessions.list` | | 会话信息数组，带 `running`、`waiting`，远程的带 `host`、离线时带 `offline` |
| `sessions.create` | `cwd`（`null` 为 No Folder）、`provider`、`model`、`thinking`、`speed`、`ultra`、`host` | 会话信息和 `warnings`（连不上的 MCP 服务） |
| `session.open` | `id` | `{info, seq, live}`；之后收到这个会话 `seq` 更大的事件 |
| `session.close` | `id` | 不再订阅 |
| `session.send` | `id`、`text`、`images`、`mode`（`send` 转向或开始 / `queue` 排队）、`shell` | |
| `session.stop` | `id` | Esc |
| `session.takeBack` | `id` | 收回最后一条没送达的消息 |
| `session.compact` | `id` | |
| `session.rename` / `archive` / `delete` | `id`，`title` 或 `archived` | |
| `session.update` | `id`、`provider`、`model`、`thinking`、`speed`（空为标准）、`ultra` | 下一次请求起生效 |
| `session.edit` | `id`、`entry`、`text` | 回到那条消息之前并重发 |
| `session.fork` | `id`、`before` | 新会话 |
| `session.rewindPreview` | `id`、`entry` | `{files: [{path, action, changed_since}]}` |
| `session.rewind` | `id`、`entry`、`conversation`、`files` | |
| `session.reply` | `id`、`ask`、`reply` | 回答一个提问 |
| `session.goal` | `id`、`action`（`set`、`pause`、`resume`、`clear`）、`text` | |
| `session.task` | `id`、`task` | 一个后台任务的详情：列表里的字段，加上命令的 `command`、`output`（末尾约 4 KB）、`log`，或子 agent 的 `prompt`、`steps`、`report` |
| `session.stopTask` | `id`、`task` | 停掉那个任务和它启动的进程 |

| `sessions.spawn` | `parent_id`、`title`、`prompt`、`fork`、`provider`、`model`、`effort`：派生子会话 |
| `session.updateMeta` | `id`、`title` |
| `side.ask` | `id`、`question`、`quote`、`history`、`ask_id`：只读旁问，回复走 `side_ask` 事件 |

### 定时任务、协作和分享

| 方法 | 说明 |
|---|---|
| `cron.list` / `toggle` / `delete` / `run` | `list` 带 `id`（会话），其余带 `cron_id` |
| `team.list` / `send` | 整台机器的人类聊天 |
| `presence.get` / `update` | 谁在线、在看哪个会话 |
| `share.status` / `start` / `stop` / `config` / `lock` / `rotate` / `revoke` | Web Share；网页访客不能调用 |
| `update.prepareRestart` / `resumeStatus` | 更新重启前记下正在跑的会话；重启后查询 |

### 工作区

| 方法 | 说明 |
|---|---|
| `files.list` / `read` / `bytes` / `search` | 会话目录里的文件；`search` 也接受 `cwd`（和 `host`） |
| `files.upload` | `id`、`path`（本机文件）。远程会话：读出后传到主机，返回主机上的路径 |
| `commands.list` | 自定义 `/` 命令和技能 |
| `git.branch` | 会话目录所在的分支 |
| `terminal.list` / `open` / `write` / `resize` / `close` | 终端在 irisd 里，界面重开后接回 |
| `fs.dirs` | `path`、`host`：列出目录，用来在主机上选文件夹 |

### 设置和用量

| 方法 | 说明 |
|---|---|
| `settings.get` | 模型服务（每个模型和可选的思考级别，不含密钥；订阅的服务带 `auth: "chatgpt"`）、默认服务、`chatgpt`（`signed_in`、`email`、`signing_in`、`error`、`service`、`usage_page`） |
| `providers.discover` | `protocol`、`base_url`、`api_key`、`name`：向服务要模型列表，不保存 |
| `providers.save` | `name`、`previous_name`、`protocol`、`base_url`、`models`、`api_key`：判断地址后保存，密钥进钥匙串 |
| `providers.delete` / `default` | `default` 可带 `model`：新对话用哪个 |
| `chatgpt.signIn` | 开始用 ChatGPT 订阅登录：`{url}` 是要在浏览器里打开的页面，回答回到本机 `127.0.0.1` 的端口；已经登录、只缺服务时 `url` 为空 |
| `chatgpt.cancel` | 不再等浏览器 |
| `chatgpt.signOut` | 退出并删掉订阅的服务；`{revoked}` 为假表示没能通知 OpenAI |
| `usage.get` | `{hours: [{at, protocol, model, input, cached, output, requests, host?}], missing_hosts}` |

### 主机和守护进程

| 方法 | 说明 |
|---|---|
| `hosts.list` | `{available: [{name, detail}], hosts: [{name, address, port, identity_file, enabled, status, message, forwarded, …}]}` |
| `hosts.add` / `remove` / `connect` / `disconnect` | `add`：`name`、`address`、`port`、`identity_file`、`route`（`auto`、`direct`、`forward`）、`directory`；界面只用前四个 |
| `daemon.status` | `{working: [会话], commands: 数量}`，只算本机，退出确认框用。有子 agent 在跑的会话算 `working` |
| `shutdown` | 结束守护进程和它启动的一切 |

只在本机和主机之间用：`remote.configure`（`providers`、`default`、`local_only`：模型服务和密钥，只进内存；`local_only` 是按服务列出、主机不能调用的模型）、`files.receive`、`net.reachable`。同一台主机的 `remote.configure` 一个接一个发。

## 事件

| `event` | 内容 |
|---|---|
| `session` | `session`、`seq`、`data`（内核事件，见下）。只发给打开了这个会话的客户端 |
| `sessions` | 会话列表变了 |
| `settings` | 设置变了 |
| `hosts` | 主机状态变了 |
| `finished` | 一个会话做完了（通知用） |
| `attention` | 一个会话在等回答（通知用） |
| `terminal` / `terminal_exit` | `session`、`term`、`data`（base64） |
| `crons` | 一个会话的定时任务列表变了 |
| `share` / `presence` / `team_chat` | 分享状态、在线名单、团队消息 |
| `side_ask` / `side_ask_done` | 旁问的回复 |
| `update-resume` | 更新后续跑了哪些会话 |

`session` 事件的 `data.type`：[protocol.md](protocol.md) 里的内核事件，加上 `queue`、`asks`、`goal`。后两个携带完整的当前值。

`tasks` 事件（快照里是 `live.tasks`）也携带完整的当前值：`{tasks, finished, failed}`。`finished`、`failed` 只数命令，包括已经不在列表里的；做完的最多保留 32 个。每个任务：`id`（命令是数字，子 agent 是 `a1`…）、`kind`（`command`、`agent`）、`title`、`state`（`running`、`done`、`failed`、`stopped`）、`status`、`waited`、`started_at`、`ended_at`、`agent_type`、`step`。列表变化时推送，不需要轮询；运行时间由界面自己计。

`spent` 事件是一次请求用掉的 token：`{input, cached, output}`。快照里的 `live.spent` 是整个对话的累计，包括子 agent、压缩和搜索；重开应用时从会话记录里加回来。`settings.get` 里每个模型带 `levels`、`speeds`、`images`、`fast`、`ultrafast`。

`agent` 事件是子 agent 自己对话里发生的事：`{id, event}`，`event` 是同样格式的内核事件。快照里是 `live.agents[id]`，结构和会话的 `live` 相同，界面用同一套规则更新、用同一个组件画。不在任务列表里的子 agent，它的对话也一起丢掉。

用户消息的 `kind` 为 `task` 的条目是后台任务的消息，不是用户说的。每个任务是一段 `<task id="…" kind="command|subagent" state="…" status="…" title="…">…</task>`。

**重连不丢不重：** `session.open` 的快照和订阅在同一把锁下取得，之后的事件 `seq` 连续。界面发现 `seq` 跳号就重新 `open`。`app/renderer/src/live.js` 与 `src/daemon/live.rs` 是同一套状态规则。

## 提问

```
{"id", "call_id", "from"?, "type": "question", "questions": [{"question", "header", "options", "multi_select"}]}
```

回答：`{"type": "answers", "answers": [["…"]]}` 或 `{"type": "skip"}`。

提问等待时按 Esc 或发新消息，这个问题撤销。

历史里的模型回复带可选的 `metrics`：`input`、`cached`、`output`、`reasoning`、`wait_ms`、`total_ms`、`thought`，右侧栏用它算速度。它不会发给模型。

## 远程

主机上的会话在本机叫 `主机名~会话ID`，终端叫 `主机名~编号`。本机 `irisd` 按前缀把请求转给主机上的 `irisd attach`，回来的结果和事件改回带前缀的名字。没带会话的请求用 `host` 参数指定主机。

连接步骤：`uname -sm` 和 `cksum` 查看 → 需要时上传 `irisd`（写到旁边再改名）→ `irisd attach`（带反向端口转发）→ `hello`（`build` 不符且对方空闲就换掉旧守护进程）→ `remote.configure` → `sessions.list`。断线后按 1、2、4… 30 秒重连；第一次就连不上则只报告原因。

## Electron 外壳

界面通过 `window.iris.invoke(method, params)` 调用。`shell.` 开头的由外壳自己做：`pickFolder`、`pickFiles`、`openExternal`、`showInFolder`、`saveFile`、`appearance`、`info`。其余原样转给 irisd。
