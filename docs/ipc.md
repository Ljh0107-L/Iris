# 界面与 irisd 的协议（版本 1）

界面只和这台 Mac 上的 `irisd` 说话。内核自己的数据定义见 [protocol.md](protocol.md)。

## 传输

- `irisd serve`：守护进程，监听 `$IRIS_HOME/run/irisd.sock`（路径太长时放到 `/tmp`），文件权限 0600。每个数据目录只有一个实例。
- `irisd attach`：把标准输入输出接到守护进程上，没有就先启动一个（`setsid`，启动它的进程退出后它继续运行）。Electron 外壳用它。
- 一行一个 JSON。

```
→ {"id": 1, "method": "hello", "params": {"protocol": 1}}
← {"id": 1, "result": {"protocol": 1, "version": "2.0.0", "home": "…", "user_home": "…", "platform": "macos"}}
← {"id": 2, "error": {"message": "…"}}
← {"event": "session", "session": "<id>", "seq": 7, "data": {"type": "text_delta", "text": "…"}}
```

第一条请求是 `hello`。版本对不上返回错误。同一客户端的请求按顺序处理；只读的查询（列表、文件、用量等）并行处理，慢的不挡住别的。

## 方法

### 会话

| 方法 | 参数 | 结果和说明 |
|---|---|---|
| `sessions.list` | | 会话信息数组（含已归档的），带 `parent_id`、`archived`、`running`、`waiting`、`failed` |
| `sessions.create` | `cwd`（`null` 为 No Folder）、`provider`、`model`、`thinking`、`speed` | 会话信息和 `warnings`（连不上的 MCP 服务） |
| `session.open` | `id`、`since_seq` | `{info, seq, live}`；之后收到这个会话 `seq` 更大的事件。`since_seq` 等于当前 `seq` 时只回 `{unchanged, info, seq}` |
| `session.close` | `id` | 不再订阅 |
| `session.send` | `id`、`text`、`images`、`mode`（`send` 转向或开始 / `queue` 排队）、`shell` | |
| `session.stop` | `id` | Esc |
| `session.takeBack` | `id` | 收回最后一条没送达的消息 |
| `session.compact` | `id` | |
| `session.rename` | `id`、`title` | |
| `session.archive` | `id`、`archived` | 作用于这个会话和它下面的全部会话。归档时先停掉其中在工作的，并从内存卸载 |
| `session.delete` | `id` | 连同它下面的全部会话 |
| `session.update` | `id`、`provider`、`model`、`thinking`、`speed`（空为标准） | 下一次请求起生效 |
| `session.edit` | `id`、`entry`、`text` | 回到那条消息之前并重发 |
| `session.fork` | `id`、`before` | 新会话的信息。它和原会话同级：`parent_id` 相同 |
| `session.rewindPreview` | `id`、`entry` | `{files: [{path, action, changed_since}]}` |
| `session.changeOriginals` | `id`、`calls`（1–16 个 `assistant_entry_id:call_id`） | 以调用键为索引的改前文本，仅从未撤销的历史副本读取。单文件 128 KiB，合计 512 KiB；缺失或超限的键省略。 |
| `session.rewind` | `id`、`entry`、`conversation`、`files` | |
| `session.reply` | `id`、`ask`、`reply` | 回答一个提问 |
| `session.task` | `id`、`task` | 一个后台命令的详情：列表里的字段，加上 `command`、`output`（末尾约 4 KB）、`log` |
| `session.stopTask` | `id`、`task` | 停掉那个命令和它启动的进程 |

子会话没有对应的方法：它们由模型用 `spawn_session` 派出，界面只能改名、归档、删除和直接对话。

### 定时任务和更新

| 方法 | 说明 |
|---|---|
| `cron.list` / `toggle` / `delete` / `run` | `list` 带 `id`（会话），其余带 `cron_id` |
| `update.prepareRestart` / `resumeStatus` | 更新重启前记下正在跑的会话（`version`）；重启后查询 `{version, from_version, sessions}` |

### 工作区

| 方法 | 说明 |
|---|---|
| `files.list` / `read` / `bytes` / `search` | 会话目录里的文件；`search` 没有会话时用 `cwd` |
| `git.branch` | 会话目录所在的分支 |
| `terminal.list` / `open` / `write` / `resize` / `close` | 终端在 irisd 里，界面重开后接回 |

### 设置和用量

| 方法 | 说明 |
|---|---|
| `settings.get` | 模型服务（每个模型和可选的思考级别，不含密钥）、默认服务 |
| `providers.discover` | `protocol`、`base_url`、`api_key`、`name`：向服务要模型列表，不保存 |
| `providers.save` | `name`、`previous_name`、`protocol`、`base_url`、`models`、`api_key`：判断地址后保存，密钥进钥匙串。`models[].protocol` 可覆盖服务默认协议，缺省或 `null` 时继承；地址和密钥共用 |
| `providers.delete` / `default` | `default` 可带 `model`：新对话用哪个 |
| `usage.get` | `{hours: [{at, protocol, model, input, cached, output, requests}]}` |

### 守护进程

| 方法 | 说明 |
|---|---|
| `daemon.status` | `{working: [会话], commands: 数量}`，退出确认框用 |
| `shutdown` | 结束守护进程和它启动的一切；`preserve_tasks` 为真时留下能脱离的后台命令（更新重启用） |

## 事件

| `event` | 内容 |
|---|---|
| `session` | `session`、`seq`、`data`（内核事件，见下）。只发给打开了这个会话的客户端 |
| `sessions` | 会话列表变了，`data` 是完整的列表。变化先攒 40 毫秒再发：很多会话同时开始、结束一轮时只发一次 |
| `settings` | 设置变了 |
| `finished` | 一个会话做完了（通知用） |
| `attention` | 一个会话在等回答，或自动唤醒被熔断（通知用） |
| `terminal` / `terminal_exit` | `session`、`term`、`data`（base64） |
| `crons` | 一个会话的定时任务列表变了 |

`session` 事件的 `data.type`：[protocol.md](protocol.md) 里的内核事件，加上 `queue` 和 `asks`。两者携带完整的当前值。

`live.turn_started_at` 是整轮开始时间。`live.model_activity_at` 是当前请求发起或最近一次非空正文、思考、工具参数增量的 Unix 毫秒时间，未等模型时为 `null`。后台任务和队列更新不重置它。

`session.close` 取消当前订阅。内核定期回收无订阅、无任务、可以从磁盘完整恢复的空闲会话，保留近期使用的会话以便快速切换。重新加载后使用新的 `seq`，旧的 `since_seq` 会得到完整快照。

`tasks` 事件（快照里是 `live.tasks`）也携带完整的当前值：`{tasks, finished, failed}`，包括已经不在列表里的；做完的最多保留 32 个。每个任务：`id`（数字）、`kind`（`command`）、`title`、`state`（`running`、`done`、`failed`、`stopped`）、`status`、`waited`、`started_at`、`ended_at`。列表变化时推送，不需要轮询；运行时间由界面自己计。

`spent` 事件是一次请求用掉的 token：`{input, cached, output}`。快照里的 `live.spent` 是整个对话的累计，包括压缩和搜索；重开应用时从会话记录里加回来。`settings.get` 里每个模型带 `levels`、`speeds`、`images`、`fast`、`ultrafast`。

**重连不丢不重：** `session.open` 的快照和订阅在同一把锁下取得，之后的事件 `seq` 连续。界面发现 `seq` 跳号就重新 `open`。`app/renderer/src/conversation/live.js` 与 `src/daemon/live.rs` 是同一套状态规则。

## 不是用户说的消息

用户消息的 `kind` 为 `task` 的条目不是用户说的，是 Iris 交给模型的。一条里可以有几段：

```
<task id="…" kind="command" state="…" status="…" title="…">…</task>
<session_message from="<发送方会话 id>" title="<发送方标题>">
正文
</session_message>
```

- `<task>`：后台命令的消息（结束、出现要等的输出、太久没消息、被用户停掉）。
- `<session_message>`：别的会话用 `send_message` 发来的。正文里的 `</session_message>` 写成 `< /session_message>`，所以它关不掉这一段。

## 会话之间

没有任何自动通知：一个会话做完、出错、被停止、被删除，别的会话都不会收到东西。模型能用的只有这些工具（都经 `src/tools/sessions.rs` 的 `SessionTree` 落到 `Hub`）：

| 工具 | 说明 |
|---|---|
| `spawn_session` | `title`、`prompt`、`fork`、`provider`、`model`、`effort`：派出子会话。结果以 `Started child session <id>` 开头 |
| `send_message` | `to`（本机任意会话的 id，或 `parent`）、`message`。结果以 `Sent to <id>` 开头。对方空闲就开一轮来读，在工作就下一步前读到，被 Esc 停过的等用户下次让它工作。发给自己、已归档或不存在的会话是错误 |
| `view_chat` | `id`、`limit`（默认 30，最多 200）、`before`（条目号）：本机任意会话的对话，只读，最旧的在前 |
| `list_sessions` | 自己这棵树；`all` 为真时是本机全部会话，带状态和归档标记 |
| `stop_session` / `update_session_meta` / `delete_session` | 只对自己派出的会话和它们的后代（改名也可以改自己） |
| `reparent_session` | 只有根会话能用：`id`、`new_parent_id`，不打断被挪动的会话，也不通知任何人 |

## 提问

```
{"id", "call_id", "type": "question", "questions": [{"question", "header", "options", "multi_select"}]}
```

回答：`{"type": "answers", "answers": [["…"]]}` 或 `{"type": "skip"}`。

提问等待时按 Esc 或发新消息，这个问题撤销。

历史里的模型回复带可选的 `metrics`：`input`、`cached`、`output`、`reasoning`、`wait_ms`、`total_ms`、`thought`，右侧栏用它算速度。它不会发给模型。

## Electron 外壳

界面通过 `window.iris.invoke(method, params)` 调用。`shell.` 开头的由外壳自己做：`pickFolder`、`pickFiles`、`openExternal`、`showInFolder`、`saveFile`、`installUpdate`、`appearance`、`info`。其余原样转给 irisd。
