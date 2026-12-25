# 功能清单

每一项都写明状态和覆盖它的自动测试。测试引用的格式是 `文件::测试名`，`npm test` 会检查每个引用确实存在。

- `tests/rust/*.rs`、`src/**`：`cargo test`。模型服务是本地假服务；`tests/rust/daemon*.rs`、`tests/rust/agent_powers.rs`、`tests/rust/session_messages.rs` 等经过真实的 `irisd`。
- `tests/unit/*.test.mjs`：`npm test`。
- `tests/ui/*.ui.mjs`：`npm run test:ui`，驱动打包后的应用，动画开启，不显示窗口。界面测试的假服务只实现 Anthropic 协议；四种协议由 Rust 测试覆盖。

**假服务通过不等于真实接口可用。** 没验证过的清单见 [README](../README.md#还没有在真实环境里系统验证的)。

## 流式阅读与资源占用

- 模型等待计时和切换会话：`tests/ui/activity.ui.mjs::model wait uses the last output, carries across Map, and clears on progress`。
- 合并增量、检测漏包：`tests/unit/transcript.test.mjs::batching preserves interleaved calls, chunk order, duplicate guards and gap detection`。
- 边输出边阅读和选择，滚到底部恢复跟随：`tests/ui/reading.ui.mjs::select and scroll up within a growing answer, scroll back to live output and send from history`。
- 流式代码高亮保留选区：`tests/ui/reading.ui.mjs::a backwards code selection survives streaming, highlighting and the final commit`。
- 视口高亮、切换缓存、未知语言：`tests/ui/syntax.ui.mjs::large code keeps one source, visible syntax pages and a warm cache on return`。
- 实时编辑、写入和失败清理：`tests/ui/live-changes.ui.mjs::open Changes mid-argument, follow edits and writes, and discard a failed preview`。
- 覆盖文件与批量替换：`tests/ui/originals.ui.mjs::Changes compares overwrites and repeated edits with their own rewind copies`。
- 列表扫描与子会话创建并发：`src/daemon/info.rs::delayed_scan_preserves_child_registration`。
- 图表、报告与下载：`tests/ui/deliverables.ui.mjs::deliver a report with a local visualization, inspect its source and save both originals`。
- 文件标签与行号：`tests/ui/activity.ui.mjs::a file tab keeps the reading position; a new line link takes precedence`。
- 空闲会话与终端：`src/daemon/hub.rs::idle_sweep_bounds_unwatched_cache_and_pins_clients_and_requests`、`src/daemon/terminal.rs::idle_sweep_keeps_terminal_until_panel_closes`。

## 阶段 1：连接和最小闭环

| 功能 | 状态 | 自动测试 |
|---|---|---|
| irisd 协议，带版本号 | 完成 | `tests/rust/daemon.rs::mistakes_are_reported` `tests/rust/daemon.rs::attach_starts_a_daemon_that_outlives_the_connection` |
| 发消息、流式显示（四种协议） | 完成 | `tests/rust/daemon.rs::a_conversation_streams_and_is_listed` `tests/ui/conversation.ui.mjs::a conversation streams, steers, queues, takes back and stops` |
| 工具过程 | 完成 | `tests/ui/conversation.ui.mjs::tools show as they run, and stopping leaves a command in the background` `tests/unit/transcript.test.mjs::a turn streams, runs a tool and finishes` |
| Enter 转向 | 完成 | `tests/rust/daemon.rs::steering_through_the_daemon` `tests/rust/interrupt.rs::anthropic` `tests/rust/interrupt.rs::openai_responses` `tests/rust/interrupt.rs::openai_chat` `tests/rust/interrupt.rs::gemini` `tests/rust/interrupt.rs::several_steers_go_out_once_each_in_order` |
| Tab 排队，可收回 | 完成 | `tests/rust/interrupt.rs::queued_messages_wait_for_the_turn_to_end` `tests/ui/conversation.ui.mjs::a conversation streams, steers, queues, takes back and stops` |
| Esc 停止；正在等的命令转到后台继续，之后不自动开轮 | 完成 | `tests/rust/background.rs::after_esc_nothing_starts_until_the_user_says_something` `tests/ui/tools.ui.mjs::Esc leaves the command running, and nothing starts until you say something` `tests/rust/interrupt.rs::a_steer_not_yet_delivered_at_stop_becomes_the_next_turn` `tests/rust/tools.rs::stopping_a_command_ends_what_it_started` `tests/ui/conversation.ui.mjs::tools show as they run, and stopping leaves a command in the background` |
| 界面断开重连后画面完整 | 完成 | `tests/rust/daemon.rs::reconnecting_in_the_middle_gives_a_complete_picture` `tests/ui/conversation.ui.mjs::the picture is complete after the interface reconnects` `tests/unit/transcript.test.mjs::a snapshot carries on where it left off` `tests/unit/shell.test.mjs::the daemon connection answers, reports errors and comes back after a drop` |

## 阶段 2：日常会话

| 功能 | 状态 | 自动测试 |
|---|---|---|
| 新建、列表 | 完成 | `tests/rust/daemon.rs::a_conversation_streams_and_is_listed` `tests/ui/sessions.ui.mjs::rename, fork, edit, archive and delete` |
| 改名、归档、删除 | 完成 | `tests/rust/daemon_sessions.rs::rename_archive_and_delete` `tests/ui/sessions.ui.mjs::rename, fork, edit, archive and delete` |
| 分叉（得到同级会话）、编辑重发 | 完成 | `tests/rust/daemon_sessions.rs::forking_and_editing_an_earlier_message` `tests/rust/daemon_sessions.rs::a_fork_stands_beside_the_session_it_was_made_from` `tests/ui/sessions.ui.mjs::rename, fork, edit, archive and delete` |
| No Folder | 完成 | `tests/rust/daemon_sessions.rs::no_folder_workspaces_keep_the_files_made_in_them` `tests/rust/cli.rs::no_folder_works_inside_the_data_directory` |
| 模型服务设置（同站点按模型选协议、拉取列表勾选、原样 URL 拼接），密钥存钥匙串 | 完成 | `tests/rust/daemon_sessions.rs::model_protocol_routes_the_request_and_the_reply_on_a_shared_url` `tests/rust/daemon_sessions.rs::model_services_are_edited_and_keys_kept_in_the_keychain` `tests/rust/daemon_sessions.rs::a_service_without_a_version_segment_is_found_and_used_there` `src/provider/tests.rs::url_of_appends_path_verbatim_without_injecting_version` `src/daemon/discover.rs::a_pasted_request_address_becomes_its_base` `src/daemon/discover.rs::list_urls_tries_exact_prefix_first_then_version_fallbacks` `tests/ui/sessions.ui.mjs::model services, the Keychain, switching models, context and compaction`（用临时钥匙串文件，走真实的钥匙串接口） |
| 换模型和 Effort（Low 到 Max，模型设置里可去掉档位） | 完成 | `tests/ui/sessions.ui.mjs::model services, the Keychain, switching models, context and compaction` `src/thinking.rs::each_model_has_its_own_levels` `tests/rust/daemon_sessions.rs::model_services_are_edited_and_keys_kept_in_the_keychain` `tests/rust/replay.rs::switching_protocols_keeps_the_conversation` |
| 上下文占用、压缩 | 完成 | `tests/rust/daemon_sessions.rs::compaction_context_and_retries_reach_the_interface` `tests/rust/replay.rs::manual_compaction_and_its_failures` `tests/rust/replay.rs::a_full_context_is_compacted_in_the_middle_of_a_task` |
| 重试提示 | 完成 | `tests/rust/daemon_sessions.rs::compaction_context_and_retries_reach_the_interface` `tests/ui/conversation.ui.mjs::tools show as they run, and stopping leaves a command in the background` `tests/unit/transcript.test.mjs::a retry drops what was streamed, history replaces everything` |
| 通知 | 完成 | `tests/ui/sessions.ui.mjs::notifications, and quitting with work under way`（测试里只记录，不弹系统通知） |
| ⌘Q 立即停掉一切，最多一个确认框 | 完成 | `tests/ui/sessions.ui.mjs::notifications, and quitting with work under way` `tests/rust/daemon.rs::shutting_down_ends_every_command` |

## 阶段 3：工作区

| 功能 | 状态 | 自动测试 |
|---|---|---|
| 文件面板（查看、下载） | 完成 | `tests/rust/daemon_workspace.rs::files_are_listed_read_and_found` `tests/ui/workspace.ui.mjs::the file pane, downloads and the terminal` |
| 贴图和附件 | 完成 | `tests/rust/daemon_workspace.rs::images_reach_every_protocol` `tests/ui/workspace.ui.mjs::attachments and plain text without command prefixes` |
| `/compact` 手动压缩，运行中或没有对话时说明原因并保留输入 | 完成 | `tests/ui/sessions.ui.mjs::model services, the Keychain, switching models, context and compaction` `tests/ui/delegation.ui.mjs::an interrupted task list stays behind, and an empty one is taken down` |
| 其他斜杠开头的消息按原文发送 | 完成 | `tests/rust/daemon_workspace.rs::slash_text_is_literal_even_when_a_matching_file_exists` |
| 内核支持显式运行命令，输入框不解析特殊前缀 | 完成 | `tests/rust/daemon_workspace.rs::a_command_of_your_own_runs_without_the_model_and_is_remembered` `tests/ui/workspace.ui.mjs::attachments and plain text without command prefixes` |
| 终端面板 | 完成 | `tests/rust/daemon_workspace.rs::the_terminal_runs_a_shell_and_survives_reconnecting` `tests/ui/workspace.ui.mjs::the file pane, downloads and the terminal` |

## 阶段 4：Agent 能力

| 功能 | 状态 | 自动测试 |
|---|---|---|
| 不询问权限：改文件、跑命令直接执行 | 完成 | `tests/ui/delegation.ui.mjs::a question and the task list, with nothing to allow first` |
| 提问等待时停止或插话 | 完成 | `tests/rust/agent_powers.rs::stopping_or_sending_a_message_ends_a_waiting_question` |
| 任务列表 | 完成 | `tests/rust/agent_powers.rs::the_agent_asks_and_keeps_a_task_list` `tests/ui/delegation.ui.mjs::a question and the task list, with nothing to allow first` |
| 打断后任务列表留在那一轮；打断和插话都提醒模型更新或清空列表 | 完成 | `tests/rust/interrupt.rs::a_task_list_left_behind_is_brought_up_to_date` `tests/unit/transcript.test.mjs::an interrupted plan stays in the stopped turn until the agent writes one again` `tests/ui/delegation.ui.mjs::an interrupted task list stays behind, and an empty one is taken down` |
| 向用户提问 | 完成 | `tests/rust/agent_powers.rs::the_agent_asks_and_keeps_a_task_list` `tests/ui/delegation.ui.mjs::a question and the task list, with nothing to allow first` |
| 回退对话和文件 | 完成 | `tests/rust/agent_powers.rs::going_back_restores_the_conversation_and_the_files` `tests/ui/delegation.ui.mjs::going back restores the conversation and the files` |
| 抓网页 | 完成 | `tests/rust/agent_powers.rs::pages_are_fetched_as_text` |
| 网络搜索（Anthropic、Responses、Gemini；Chat Completions 没有） | 完成 | `tests/rust/agent_powers.rs::searching_uses_the_model_services_own_search`（只测了 Anthropic 的请求和回复格式） |
| 前台命令不会卡住这一轮（输入端默认关闭；默认等 30 秒，Codex 为 10 秒，可指定 0 至 120 秒） | 完成 | `tests/rust/tools.rs::a_command_that_asks_for_input_does_not_hang` `tests/rust/tools.rs::long_commands_can_be_read_fed_and_stopped` |
| 后台任务结束、出现指定输出、太久没消息时唤醒模型 | 完成 | `tests/rust/background.rs::a_background_command_that_ends_starts_a_turn_by_itself` `tests/rust/background.rs::an_end_the_model_already_read_is_not_told_again` `tests/rust/background.rs::watched_output_wakes_and_a_server_is_left_alone` `tests/rust/background.rs::a_task_waited_on_too_long_wakes_the_model_to_look` `src/tasks.rs::waking_twice_for_nothing_makes_the_next_wait_longer` `src/control.rs::only_so_many_turns_start_without_the_user` |
| Background tasks 列表和顶栏的 running 按钮 | 完成 | `tests/ui/tools.ui.mjs::background commands are listed beside the conversation, and their news starts a turn` |
| Background Tasks：零等待、`kind`、`check_in_ms`、`wake_on`、`list_tasks` | 完成（实模测试只检查调用，不执行命令） | `tests/rust/background.rs::a_command_can_start_in_the_background_and_the_tasks_can_be_listed` `src/prompt.rs::the_model_is_told_what_background_tasks_are_and_how_to_use_them` `src/agent.rs::live_tool_choices` |
| 子 Session 是一等会话：自己的完整对话、Session Map 画布、对话里的时间线行、面包屑 | 完成 | `tests/rust/session_messages.rs::a_child_session_is_first_class_and_tells_its_parent_nothing_by_itself` `tests/ui/delegation.ui.mjs::a child session tree, Map view and quiet timeline` `tests/unit/session-tree.test.mjs::session tree index builds roots, paths, and aggregated subtree stats` |
| `spawn_session` 的 fork 继承上下文（从派出它的那次请求发出的历史开始）、多层嵌套（最多 5 层：深度 0..4，并发上限 32） | 完成（假服务；缓存命中没有用真实接口验证） | `tests/rust/session_messages.rs::a_fork_child_starts_from_what_its_parent_was_sent_and_can_have_children` |
| 跨 Provider / 跨模型派生与系统提示可用模型列表 | 完成 | `tests/rust/background.rs::cross_provider_spawn_and_model_list_in_prompt` |
| Gemini 流式工具参数（`streamFunctionCallArguments` + `partialArgs`） | 完成 | `src/provider/tests.rs::gemini_streams_partial_function_call_arguments` |
| MCP（stdio、HTTP；在 `config.toml` 里设置） | 完成 | `tests/rust/agent_powers.rs::mcp_tools_are_offered_and_called` |
| 技能 | 完成 | `tests/rust/agent_powers.rs::skills_are_named_in_the_prompt_and_loaded_on_demand` `tests/ui/delegation.ui.mjs::the agent can load a skill on demand` |
| OpenAI 模型用 apply_patch 和可续接命令 | 完成 | `tests/rust/agent_powers.rs::openai_models_get_apply_patch_and_resumable_commands` `src/tools/patch.rs::adds_updates_moves_and_deletes` `src/tools/patch.rs::matching_forgives_whitespace_and_typography` `src/tools/patch.rs::a_patch_that_does_not_fit_changes_nothing` |

## 阶段 5：成品

| 功能 | 状态 | 自动测试 |
|---|---|---|
| 用量页（总量、缓存命中、最近 30 天、一年、各模型） | 完成 | `tests/ui/settings.ui.mjs::usage adds up what the replies reported and survives deleting the conversation` `src/usage.rs::use_is_added_up_by_hour_and_model` `tests/unit/usage.test.mjs::hours add up into local days and models` `tests/unit/usage.test.mjs::a chart ends on a round number` |
| 深浅色 | 完成 | `tests/ui/settings.ui.mjs::the appearance is switched at the foot of the sidebar and kept`（界面测试的关键页面都截深浅两张，并检查控件重叠） |
| 错误和空状态 | 完成 | `tests/ui/settings.ui.mjs::a broken settings file, a missing folder and a refused key are explained in the app` `tests/ui/settings.ui.mjs::usage adds up what the replies reported and survives deleting the conversation` `tests/unit/shell.test.mjs::a missing irisd is reported` |
| arm64 的 .app 和 .dmg | 完成 | `tests/pack/dmg.check.mjs::the disk image holds a signed arm64 app that works from an empty data folder`（`npm run test:dmg`） |
| 隔离数据目录下首次使用：读代码、改文件、跑测试，重启后继续 | 完成 | `tests/ui/smoke.ui.mjs::from an empty data folder: read code, fix it, run the tests, restart and go on` |
| 从 GitHub Releases 更新：清单校验、下载核对、退出后替换 | 完成（菜单和真实 GitHub 下载没有在打包应用里走过） | `tests/unit/update.test.mjs::a newer release is downloaded, checked, and swapped in once Iris has gone` `tests/unit/update.test.mjs::the same version is current, and a download that does not match is refused` `tests/unit/update.test.mjs::versions compare by number, and only the zip for this Mac is taken` `tests/unit/update.test.mjs::the manifest the release writes is the one the app reads` |
| 发版：版本号与标签核对、发布说明来自 CHANGELOG | 完成（流水线没有在 GitHub 上跑过） | `tests/unit/update.test.mjs::a release carries the notes of its version, and there are notes for this one` |
| 用户文档（[GUIDE.md](GUIDE.md)） | 完成 | `tests/unit/docs.test.mjs::the guide covers every settings page` |

## 对话详情和工具过程

| 功能 | 状态 | 自动测试 |
|---|---|---|
| 展开工具过程时标题不动 | 完成 | `tests/ui/tools.ui.mjs::opening a group keeps its line where it is` |
| Fast / Ultrafast（按模型开启，对话里选） | 完成（字段没有用真实接口验证） | `src/thinking.rs::a_speed_is_asked_for_only_where_the_model_is_set_to_have_it` `tests/rust/daemon_sessions.rs::a_conversation_keeps_count_of_every_token_and_asks_for_its_speed` |
| TTFT、缓存命中、总 token（重开后仍在） | 完成 | `tests/rust/daemon_sessions.rs::a_conversation_keeps_count_of_every_token_and_asks_for_its_speed` `tests/ui/sessions.ui.mjs::model services, the Keychain, switching models, context and compaction` |
| 手动停掉的后台任务一律告诉模型 | 完成 | `tests/rust/background.rs::watched_output_wakes_and_a_server_is_left_alone` `tests/rust/background.rs::a_stop_is_told_even_when_the_model_was_reading_the_command` |
| 右侧栏：上下文占用（重开应用后仍在）和输出速度 | 完成 | `tests/ui/sessions.ui.mjs::model services, the Keychain, switching models, context and compaction` `tests/rust/daemon_sessions.rs::a_conversation_opened_again_still_says_how_full_it_is` |

## v2.0.0：只在这台 Mac 上、会话自己决定何时发消息、归档页、几十个会话同时工作

Web Share、SSH 主机、Side Chat、模型的 *Local only* 开关和命令行客户端里的进程内子 agent 都没有了；下面是换上来的和留下的。

| 功能 | 状态 | 自动测试 |
|---|---|---|
| 没有任何自动汇报：子会话做完、出错、被停止或删除、用户进去和它说话，派出它的会话都收不到东西，也不被唤醒 | 完成 | `tests/rust/session_messages.rs::a_child_session_is_first_class_and_tells_its_parent_nothing_by_itself` `tests/ui/delegation.ui.mjs::a child that says nothing leaves its parent at rest, and Map nodes are archived and removed` |
| `send_message`：会话自己决定何时给本机任意会话（或 `parent`）发消息；对方空闲就开一轮来读，在工作就下一步前读到；发给自己、已归档或不存在的会话被拒绝 | 完成（真实模型发得是否恰当没有验证） | `tests/rust/session_messages.rs::a_message_wakes_a_session_at_rest_and_reaches_one_at_work_before_its_next_step` `tests/rust/session_messages.rs::sessions_message_siblings_and_other_trees_and_some_recipients_are_refused` `src/prompt.rs::the_model_is_told_what_background_tasks_are_and_how_to_use_them` |
| 子会话与收发消息共用动态行，右侧栏读任务或消息全文、跳到对方；旧版本历史汇报仍能显示 | 完成 | `tests/unit/session-tree.test.mjs::a message from another session is a row that names who sent it` `tests/unit/session-tree.test.mjs::a message sent to another session is a row of its own, and so found by its text` `tests/unit/session-tree.test.mjs::parseNews parses structured session_event blocks with full message and user intervention` `tests/ui/delegation.ui.mjs::a child session tree, Map view and quiet timeline` |
| `view_chat` 只读查看本机任意会话的对话（最近若干条，可往前翻），`list_sessions` 加 `all` 列出全部会话 | 完成 | `tests/rust/session_messages.rs::view_chat_reads_any_session_and_list_sessions_can_list_them_all` `src/daemon/view.rs::the_latest_entries_are_shown_and_earlier_ones_are_a_call_away` `src/daemon/view.rs::long_entries_are_cut_and_say_so` |
| 归档连同下面的会话，先停掉其中在工作的并卸载；归档的会话不在侧栏和 Map 里，不收消息，定时任务不触发；Settings → *Archived chats* 里取消归档或删除 | 完成 | `tests/rust/session_messages.rs::archiving_a_session_takes_the_sessions_under_it_and_stops_them` `tests/rust/background.rs::archiving_ends_background_work_and_forgets_its_news` `tests/unit/session-tree.test.mjs::archived chats are listed once per archived tree, newest first` `tests/unit/session-tree.test.mjs::a day is said as a list says it` `tests/ui/sessions.ui.mjs::archiving a conversation that is working asks first, and the hidden sidebar keeps clear of the traffic lights` |
| 侧栏每行一个归档按钮，菜单里是 Rename、Fork、Remove；Map 节点上是 Rename、Archive、Remove；分叉得到同级会话 | 完成 | `tests/rust/daemon_sessions.rs::a_fork_stands_beside_the_session_it_was_made_from` `tests/ui/sessions.ui.mjs::rename, fork, edit, archive and delete` |
| 升级后的旧数据：启动时删掉 `hosts.json`、`share.json`、`team-chat.json` 和分享的证书文件，去掉 `config.toml` 里的 `local_only`（否则读不了设置） | 完成 | `tests/rust/daemon.rs::what_removed_features_left_behind_is_cleared_when_the_daemon_starts` `src/daemon/providers.rs::the_local_only_switch_is_taken_out_of_every_model` |
| 旧会话重开时去掉已删除的内置工具、补上新的，并收到一次 `<session_rules_updated>` 说明现在的规则（系统提示不改） | 完成 | `tests/rust/session_meta.rs::an_older_session_gets_the_tools_and_the_rules_of_this_version_when_reopened` `src/store.rs::sync_builtin_tools_appends_missing_tools_and_is_noop_when_current` |
| 几十个会话同时工作时少做的事：`usage.jsonl` 保持打开；后台命令的日志只打开一次，没有输出时放慢查看；会话列表的变化攒 40 毫秒发一次，界面收到没变的列表不重画；“工作中”圆点和 Map 连线不再让窗口每秒重画 60 次 | 完成（数字见 CHANGELOG；由 `tests/perf/many-sessions.mjs` 手动量，不在自动测试里） | `src/usage.rs::use_is_added_up_by_hour_and_model` `tests/rust/tools.rs::long_commands_can_be_read_fed_and_stopped` `tests/rust/background.rs::watched_output_wakes_and_a_server_is_left_alone` |

## v1.5.6：面板跟着会话走

| 功能 | 状态 | 自动测试 |
|---|---|---|
| 文件面板（含目录展开和最大化）、终端按会话记住；详情侧栏开关全局共享，文件或消息面板暂时覆盖详情；Map 和新对话页不显示会话面板 | 完成 | `tests/unit/panes.test.mjs::panels opened in one conversation stay closed in the others and come back with it` `tests/unit/panes.test.mjs::the views without a conversation have panels of their own` `tests/ui/panes.ui.mjs::panels are remembered per conversation` |

## v1.5.4：去掉 ChatGPT 订阅登录

1.5.2 和 1.5.3 加的 ChatGPT 订阅登录整体删除（订阅通道上最新的模型几乎不命中缓存，也读不到剩余额度），其余和 1.5.1 相同。

| 功能 | 状态 | 自动测试 |
|---|---|---|
| 启动时把旧版本写进 `config.toml` 的 ChatGPT 服务拿掉、删除 `~/.iris/chatgpt.json`，其余服务和注释不动 | 完成 | `src/daemon/providers.rs::what_signing_in_with_chatgpt_left_behind_is_taken_out` |

## v1.5.0：长思考与历史回传修复

| 功能 | 状态 | 自动测试 |
|---|---|---|
| 不回传思考文字的模型不再被按“会流式思考”掐断 | 完成（假服务） | `src/agent.rs::only_thinking_shown_in_words_counts_as_streamed` `src/config.rs::phased_timeouts_adapt_to_thinking_mode_and_retries` |
| 图片成批省略；省略或补工具后，签名失效的思考块不再回传 | 完成（假服务的历史检查；没有连真实接口） | `tests/rust/history.rs::piling_up_images_never_sends_back_thinking_whose_past_changed` `tests/rust/session_meta.rs::an_older_session_gets_the_tools_and_the_rules_of_this_version_when_reopened` `src/store.rs::new_tools_retire_the_thinking_signed_before_them` |
| 密钥经标准输入写入钥匙串，不出现在进程参数里（超过约 4000 字节的除外） | 完成（临时钥匙串文件） | `src/secrets.rs::a_key_goes_to_security_through_its_input_unchanged` |

## v1.4.8：Agent 读图能力（单图/多图）与前端缩略图灯箱展示

| 功能 | 状态 | 自动测试 |
|---|---|---|
| 新增通用 `view_image`（支持单图 `path` / 多图 `paths` 最多 8 张）并升级 `read_file` 自动识别 PNG/JPEG/GIF/WebP 与 MCP 图片透传；`Entry::ToolResult` 扩展 `images` 适配四大协议；前端折叠工作组与展开步骤展示单图/多图缩略图条与键盘可翻页灯箱 | 完成 | `src/provider/tests.rs::tool_result_images_serialize_across_all_four_protocols` `tests/rust/tools.rs::read_file_and_view_image_load_single_and_multiple_images` `tests/unit/transcript.test.mjs::toolStates preserves tool result images and toolSummary describes single and multi-image reads` |

## v1.4.7：Gemini `<ctrlN>` 泄漏熔断与历史清洗、纯空白超时加固与流式防闪字

| 功能 | 状态 | 自动测试 |
|---|---|---|
| `GeminiParser` 跨 chunk 剥离尾部泄漏 `<ctrlN>` 并在连续 3 次重复时优雅收尾、`model_parts` 清洗已污染历史；`stream_reply` 纯空白不再续命超时；前端 `fadeInTail` 跳过空白节点扣减字符数防旧字闪烁 | 完成 | `src/provider/tests.rs::gemini_strips_leaked_ctrl_tokens_and_breaks_repetition_loops` `tests/rust/replay.rs::gemini_ctrl_loop_ends_cleanly_and_whitespace_does_not_extend_idle` |

## v1.4.5–v1.4.6：Markdown 宽表格自适应、表格内长代码折行与居中修正

| 功能 | 状态 | 自动测试 |
|---|---|---|
| Markdown 宽表格自动识别 `.table-wrap.wide` 并按 `@container transcript` 对称放宽、单元格不劈词；解除表格内行内代码 `white-space: nowrap` 以防长命令挤裁尾列；`isWideTable` 覆盖高密度 3 列表与前 20 行；修正 `app.css` 宽度覆盖并限定顶层回复宽表对称居中、溢出时展示淡色横向滚动条 | 完成 | `tests/unit/transcript.test.mjs::isWideTable marks dense or wide multi-column tables while keeping compact tables narrow` |

## v1.4.4：全链路性能优化、流式滚动去抖与 Markdown `~` 反引号修复

| 功能 | 状态 | 自动测试 |
|---|---|---|
| 修复 Markdown 中 `~` 紧接反引号（如 `` ~`42 ms` ``）导致整段行内代码与粗体错位（静态与流式分块统一生效） | 完成 | `tests/unit/transcript.test.mjs::tilde before backtick does not invert subsequent inline codespans or bold` |
| `session.open` 剥离无用 `Block.raw`、8K 裁剪 `Live` 工具输出、`since_seq` 增量重连、`session.close` 退订 | 完成 | `tests/rust/daemon.rs::session_open_since_seq_and_close_and_raw_stripping` `src/daemon/live.rs::sanitize_strips_block_raw_and_clamps_long_tool_output` |
| `usage.jsonl` 增量尾读缓存（兼容外部追加与截断）、历史/流式块拆分 memo 与流式滚动保位 | 完成 | `src/usage.rs::incremental_cache_tracks_appends_and_resets_on_truncation` `tests/unit/transcript.test.mjs::committedBlocks preserves stable block identity while streaming deltas append` `tests/ui/tools.ui.mjs::opening a group keeps its line where it is` |

## v1.4.0–v1.4.2：后台任务跨更新保留、会话树重排与流式抗卡顿

| 功能 | 状态 | 自动测试 |
|---|---|---|
| 更新重启 `irisd` 保留非交互后台任务（`setsid` + 磁盘日志直写 + tail 监听 + PID/启动时间防复用认领 + 重启空窗期补报），普通 ⌘Q 仍杀本机命令 | 完成 | `tests/rust/update_resume.rs::background_task_survives_update_restart_and_wakes_session_on_wake_on_and_exit` `tests/rust/update_resume.rs::background_task_finishing_during_restart_window_reports_on_boot_while_normal_quit_kills` |
| 已有 Session 实时感知模型增删改（不改 System Prompt 100% 保 KV-Cache，一次性 `<available_models_updated>`）+ `spawn_session` 跨 Provider 大小写不敏感匹配与全量模型纠偏提示 | 完成 | `tests/rust/background.rs::existing_session_sees_added_models_without_mutating_system_prompt` `tests/rust/background.rs::spawn_session_matches_models_case_insensitively_across_providers_and_lists_all_on_mismatch` |
| 树深度上限（现为 5 层）、单树并发上限放宽至 32、根 Session 专属 `reparent_session` 无损重排树、生命周期清理引导与移除 Session `description` 展示/编辑 | 完成 | `tests/rust/session_meta.rs::root_can_reparent_running_worker_and_depth_limit_and_permissions_are_enforced` `tests/rust/session_meta.rs::agent_can_rename_itself_and_descendant_sessions` `src/prompt.rs::the_model_is_told_what_background_tasks_are_and_how_to_use_them` |
| 流式抗卡顿加固（分层自适应 `first_token_timeout_ms` / `stream_idle_timeout_ms`、SSE `: keepalive` / `event: ping` 免疫 deadline、TCP keepalive 与池清理、重试重建连接、过滤 0/0 中止用量） | 完成 | `src/config.rs::phased_timeouts_adapt_to_thinking_mode_and_retries` `src/transport.rs::sse_comments_never_extend_deadline` `tests/rust/replay.rs::ping_only_stream_times_out_and_retries_without_zero_usage` `tests/rust/replay.rs::mid_stream_ping_stall_times_out_at_stream_idle` |

## v1.3.0：Schedules V2-A 重构、实时 `+N -M` 行数统计与简介清空

| 功能 | 状态 | 自动测试 |
|---|---|---|
| 右侧边栏 Schedules V2-A 重构：三列紧凑行（下次运行时刻 + `GMT±H:MM` 时区、纯标题、图标暂停/恢复按钮）与内凹展开抽屉 | 完成 | `src/cron.rs::computes_next_every_four_hours_in_local_time` `tests/rust/cron.rs::an_agent_created_cron_wakes_the_session_and_rpc_manages_it` |
| `Wrote` / `Edited` / `Patched` 文件行与工作组头行实时流式与完成后精确 `+N -M` 增删行数 | 完成 | `tests/unit/transcript.test.mjs::streaming write, edit and patch line counts update dynamically` |
| 侧栏、Map 与 `update_session_meta` 精简为纯标题（底层保留旧 JSON 字段向后兼容） | 完成 | `tests/rust/session_meta.rs::agent_can_rename_itself_and_descendant_sessions` |

## v1.2.2：原样 URL、长程自动唤醒修复、Cron 健壮性与工具同步

| 功能 | 状态 | 自动测试 |
|---|---|---|
| 各协议 `base_url` 原样拼接路径（不再强插 `/v1`/`/v1beta`），保存不探测改写，`GET /models` 原样前缀优先并回落兼容 | 完成 | `src/provider/tests.rs::url_of_appends_path_verbatim_without_injecting_version` `src/daemon/discover.rs::list_urls_tries_exact_prefix_first_then_version_fallbacks` `tests/rust/daemon_sessions.rs::a_service_without_a_version_segment_is_found_and_used_there` |
| 自动唤醒改为 60 秒滑动窗口高频熔断（长程自治永不卡死、熔断瞬间即时提示不静默） | 完成 | `src/control.rs::only_so_many_turns_start_without_the_user` `src/control.rs::slow_autonomous_wakes_outside_window_never_exhaust` |
| Cron 修复：非 ASCII 间隔不再 UTF-8 panic、`cron_delete` 会话归属校验、定时触发排队不打断进行中工具 | 完成 | `src/cron.rs::parses_intervals_and_describes_them` `src/daemon/cron.rs::store_persists_lists_toggles_and_claims_due_jobs` `tests/rust/cron.rs::an_agent_created_cron_wakes_the_session_and_rpc_manages_it` |
| 老 Session 升级后自动同步当前版本的内置工具（同版本零改动保缓存）；`delete_session` 给 Agent 级联删除树内后代会话 | 完成 | `src/store.rs::sync_builtin_tools_appends_missing_tools_and_is_noop_when_current` `tests/rust/session_meta.rs::an_older_session_gets_the_tools_and_the_rules_of_this_version_when_reopened` `tests/rust/session_meta.rs::agent_can_delete_descendant_sessions_and_not_self_or_outsiders` |

## v1.2.1：Agent 定时唤醒（Cron）

| 功能 | 状态 | 自动测试 |
|---|---|---|
| Agent 用 `cron_create` 给自己的 Session 建定时任务：5 位本地 cron（`0 */4 * * *`）或间隔（`30m`/`4h`/`1d`），到点把任务提示作为新一轮注入同一 Session，可直接调用外部 CLI 或脚本等任意工具 | 完成 | `tests/rust/cron.rs::an_agent_created_cron_wakes_the_session_and_rpc_manages_it` `src/cron.rs::parses_standard_and_alias_cron_expressions` `src/cron.rs::computes_next_every_four_hours_in_local_time` `src/cron.rs::parses_intervals_and_describes_them` |
| 调度持久化在 `~/.iris/crons.json`，由本机 `irisd` 每秒检查；⌘Q 退出 Iris 后调度随守护进程停止 | 完成 | `src/daemon/cron.rs::store_persists_lists_toggles_and_claims_due_jobs` `tests/rust/cron.rs::cron_list_is_scoped_to_the_session` |
| `cron_list` / `cron_delete` 管理；右侧栏 *Schedules* 卡片可暂停/恢复、Run now、删除；对话里定时触发显示为无框折叠时间线 | 完成 | `tests/rust/cron.rs::an_agent_created_cron_wakes_the_session_and_rpc_manages_it` `src/daemon/cron.rs::fire_message_wraps_the_prompt_in_a_structured_block` `tests/unit/cron-transcript.test.mjs::parseCronEvent extracts attributes and the task body` |
| 版本更新重启后自动续跑：安装更新前标记正在运行的 Session，新 daemon 启动后注入 `<update_restart>` 提示让 Agent 从中断处继续；普通 ⌘Q 不写标记、不自动续跑 | 完成 | `tests/rust/update_resume.rs::update_marker_resumes_the_interrupted_session_after_daemon_restart` `src/daemon/update_resume.rs::marker_roundtrips_and_is_consumed_once` `src/daemon/update_resume.rs::resume_prompt_names_the_version_and_the_interruption` |
| Agent 可用 `update_session_meta` 改自己或树内后代 Session 的标题/简介（运行中也可改、不打断），越权改无关 Session 被拒绝 | 完成 | `tests/rust/session_meta.rs::agent_can_rename_itself_and_descendant_sessions` `src/prompt.rs::the_model_is_told_what_background_tasks_are_and_how_to_use_them` |

## v1.1.3：热修与 Gemini 协议修复

| 功能 | 状态 | 自动测试 |
|---|---|---|
| 钥匙串写/删统一走稳定 `/usr/bin/security` CLI + 进程内缓存，添加/改名/删除模型不再重复弹窗 | 完成 | `src/secrets.rs::keychain_file_roundtrips_and_deletes` `tests/rust/daemon_sessions.rs::model_services_are_edited_and_keys_kept_in_the_keychain` |
| 修复打字闪屏：草稿按 key 独立订阅、textarea 零塌缩自适应高度、Ultracode 彩虹文字独立合成层 | 完成 | `tests/ui/workspace.ui.mjs::attachments and plain text without command prefixes` `tests/ui/sessions.ui.mjs::model services, the Keychain, switching models, context and compaction` |
| 更新下载进度卡与输入框（`.composer-box`）底部平齐 | 完成 | `tests/ui/sessions.ui.mjs::model services, the Keychain, switching models, context and compaction` |
| Gemini 协议：拆分 `functionResponse` 与普通 `user` 文本避免 400、省略空 tools/system、缺省 args 补 `{}`、忽略 `FINISH_REASON_UNSPECIFIED`、保存已有服务保留 `exact_url` | 完成 | `src/provider/tests.rs::gemini_separates_function_responses_from_user_text_and_handles_edge_cases` |
| 清理 1.0 之前的开发版兼容字段（`default_mode`、`reasoning`） | 完成 | `src/thinking.rs::each_model_has_its_own_levels` |

## v1.1.1：使用反馈修复

| 功能 | 状态 | 自动测试 |
|---|---|---|
| 输入框编号/符号列表的自动缩进、Shift+Enter 续编号、Tab 嵌套（修复未定义的 `INDENT`） | 完成 | `tests/unit/composer-lists.test.mjs::Shift+Enter on a numbered item continues with the next number` `tests/unit/composer-lists.test.mjs::typing the space after "1." auto-indents the item` |
| Ultracode 选中态为彩虹动画、去掉闪电图标、模型按钮芯片不再重复 Ultracode | 完成 | `tests/ui/tools.ui.mjs::Esc leaves the command running, and nothing starts until you say something` `tests/ui/sessions.ui.mjs::model services, the Keychain, switching models, context and compaction` |
| 后台更新下载进度条（百分比） | 完成 | `tests/unit/update.test.mjs`（updater 进度协议）+ 构建 |
| 钥匙串项开放 ACL 并迁移旧项，更新后不再重复授权 | 完成（开放 ACL 的 CLI 分支在本机手工验证；临时钥匙串分支由集成测试覆盖） | `tests/rust/daemon_sessions.rs::model_services_are_edited_and_keys_kept_in_the_keychain` |

## v1.1：界面反馈与内核质量

| 功能 | 状态 | 自动测试 |
|---|---|---|
| Effort/Speed 选中一档后整个菜单自动关闭 | 完成 | `tests/ui/sessions.ui.mjs::model services, the Keychain, switching models, context and compaction` |
| Ultracode 从 Effort 二级菜单移到输入框工具条，成为模型按钮旁的独立开关 | 完成 | `tests/ui/tools.ui.mjs::Esc leaves the command running, and nothing starts until you say something` `tests/ui/sessions.ui.mjs::model services, the Keychain, switching models, context and compaction` |
| 旧目标记录可读，去除自动续跑指令和过期工具 | 完成 | `src/store.rs::old_objectives_reopen_without_loop_instructions_or_tools` |
| `grep_files` 使用随包 ripgrep，`glob_files` 使用 ignore 和 globset；遵循忽略规则，支持 Esc 和 30 秒超时 | 完成 | `src/tools/search/tests.rs::grep_finds_literal_and_regex_with_line_numbers` `src/tools/search/tests.rs::glob_matches_recursive_and_basename_patterns` `src/tools/search/tests.rs::grep_skips_hidden_and_dependency_dirs` `src/tools/search/tests.rs::timeout_or_stop_kills_the_running_search_process` |
| 系统提示加入工作纪律（不扩大任务、如实报告、并行调用、path:line），要求优先在项目内缩小搜索范围 | 完成 | `src/prompt.rs::the_prompt_names_dedicated_search_tools_and_work_discipline` |
| 每轮按消息相关性推送最多 3 个技能（英文词 + 中文二元组匹配） | 完成 | `src/skills.rs::english_keywords_rank_matching_skills` `src/skills.rs::cjk_bigrams_match_chinese_descriptions` |
| 自动压缩连续失败 3 次后熔断（内核手动压缩仍可用并复位）；压缩输入里旧工具结果分层更短 | 完成 | `src/compact.rs::old_tool_results_are_cut_harder_than_recent_ones` `tests/rust/replay.rs::manual_compaction_and_its_failures` |

## 贯穿各阶段

| 要求 | 状态 | 自动测试 |
|---|---|---|
| 清掉其他几个代理的内容 | 完成 | `tests/unit/docs.test.mjs::nothing of the other agents is left in the app` |
| 运行数据都在数据目录（Electron 数据在 `app/`） | 完成 | `tests/rust/cli.rs::read_edit_test_restart_and_continue` `tests/ui/smoke.ui.mjs::from an empty data folder: read code, fix it, run the tests, restart and go on` |
| 四种协议原有的内核测试继续通过 | 完成 | `tests/rust/replay.rs::text_reasoning_and_tool_calls_round_trip` `tests/rust/history.rs::sent_history_only_grows_except_at_compaction` `tests/rust/rules.rs::anthropic_pairing_and_prefix` `tests/rust/rules.rs::responses_pairing_and_reasoning` `tests/rust/rules.rs::chat_pairing` `tests/rust/rules.rs::gemini_order_and_signatures` |
| 界面上没有小于 14px 的文字 | 完成 | `tests/ui/settings.ui.mjs::usage adds up what the replies reported and survives deleting the conversation`（每次截图都由 `smallText` 检查） |
| 界面测试不弹窗口、不抢焦点 | 完成 | `tests/ui/hidden.ui.mjs::under test the app shows no window and no Dock icon, and still draws` |
