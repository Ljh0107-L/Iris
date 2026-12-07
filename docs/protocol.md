# 内核的数据定义

实现以本页为准。

## 历史条目

发给模型的历史是一个条目列表。只有三种：

| 条目 | 字段 |
|---|---|
| `user` | `text`、`kind`、`batch`、`images`、`sender`（网页访客的名字） |
| `assistant` | `protocol`、`model`、`blocks`、`stop`、`interrupted` |
| `tool_result` | `call_id`、`name`、`output`、`is_error`、`batch`、`images` |

- `user.kind`：`input`（开启一轮）、`steer`（插话）、`interrupted`（停止后的说明）、`notice`（内核追加的说明）、`summary`（压缩结果）、`shell`（你用 `!` 跑的命令）、`goal`（为目标自动续跑）、`task`（后台任务和子会话的消息）。
- `blocks` 按到达顺序排列：`text`、`thinking`、`tool_call { id, name, arguments }`。每块可带 `raw`：协议原样数据。
- `batch`：条目进入历史时已经发出过的请求次数。适配器合并相邻的工具结果，以及 `batch` 相同的相邻 user 侧条目，所以已经发过的消息以后不会被改动。

## 回传规则

- 同一协议：有 `raw` 就原样发 `raw`。Chat Completions 的 `reasoning_content` 只发回同一个模型。
- 跨协议：丢掉思考和 `raw`，用通用字段重新组装；工具调用 ID 里的特殊字符换成 `_`。
- 别家历史发给 Gemini：每个模型回复里的第一个工具调用带占位签名。
- 工具结果里的图片超过 12 张（或 12 MB）时，最早的图一次 6 张地换成一行说明。哪些图被省掉只由历史决定。
- Anthropic 的思考块签名绑定它之前的全部内容：之前省掉的图和现在不一样的回复、以及工具表追加之前的回复，思考块不再回传（文字仍留给界面）。
- 模型不接收图片时，所有图片都换成说明。

## 打断后保留什么

| 情况 | 处理 |
|---|---|
| 收完的内容块 | 保留 |
| 没收完的正文 | 转向和停止时保留；出错时丢掉 |
| 没收完的思考、工具参数 | 丢掉 |
| 末尾只剩思考 | 把末尾的思考去掉；整条回复为空就不记 |
| 已收完的工具调用 | 一定有对应的 `tool_result` |

## 事件

内核发给界面的事件，不落盘：

`turn_start` · `user_delivered` · `request` · `text_delta` · `thinking_delta` · `tool_args_delta` · `tool_start` · `command_output` · `tool_end` · `usage` · `retry` · `compact_start` · `compact_end` · `notice` · `error` · `interrupted` · `turn_end` · `idle`

## 控制

| 操作 | 运行中 | 空闲时 |
|---|---|---|
| 转向（Enter） | 掐掉当前回复；等待类工具提前返回 | 开启一轮 |
| 排队（Tab） | 本轮结束后发出 | 开启一轮 |
| 停止（Esc） | 结束本轮；还没送达的插话改为下一轮发出 | 无 |
| 收回 | 取回最后一条还没送达的消息 | 无 |

## 数据目录

`IRIS_HOME`，未设置时是 `~/.iris`：

```
config.toml
sessions/<id>.jsonl          会话记录
sessions/<id>/outputs/       命令和工具的完整输出
workspaces/<日期>-<id>/      No Folder 对话
run/<id>.lock                正在使用中的会话
```

## 会话记录

每行一个 JSON 对象，只追加。`type` 是下列之一：

| type | 内容 |
|---|---|
| `meta` | 第一行：`version`、`id`、`created`、`cwd`、`no_folder`、`system`、`tools`、`instructions` |
| `entry` | 一个历史条目 |
| `compaction` | `history`：压缩后的完整新历史。读到它就用它替换之前的历史，旧行保留在文件里 |
| `rewind` | `before`：去掉这个条目和它之后的全部历史 |
| `instructions` | 项目指令文件变化后的新内容（用于判断以后有没有再变） |
| `tools` | 新版本给旧会话补上内置工具后的完整工具表。读到它时，之前 Anthropic 回复的思考块不再回传 |
| `models` | 这个会话最近一次被告知的可用模型列表 |
| `usage` | 一次请求的用量和模型；`context` 表示它能否代表当前上下文占用（压缩请求不能） |

恢复时按顺序重放。末尾写了一半的行忽略。缺结果的工具调用补一条“Iris 退出时没有完成”。

`system` 和 `tools` 在创建时生成，之后每次请求原样发送，压缩后也不变；唯一的例外是升级时向 `tools` 追加内置工具。
