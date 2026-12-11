# 功能清单

每一项都写明状态和覆盖它的自动测试。测试引用的格式是 `文件::测试名`，`npm test` 会检查每个引用确实存在。

- `tests/*.rs`、`src/**`：`cargo test`。模型服务是本地假服务；`tests/daemon*.rs`、`tests/agent_powers.rs`、`tests/ssh.rs` 经过真实的 `irisd`。
- `test/*.test.mjs`：`npm test`。
- `test/ui/*.ui.mjs`：`npm run test:ui`，驱动打包后的应用，动画开启，不显示窗口。界面测试的假服务只实现 Anthropic 协议；四种协议由 Rust 测试覆盖。

**假服务通过不等于真实接口或真实主机可用。** 没验证过的清单见 [README](../README.md#还没有在真实环境里系统验证的)。

## 阶段 1：连接和最小闭环

| 功能 | 状态 | 自动测试 |
|---|---|---|
| irisd 协议，带版本号 | 完成 | `tests/daemon.rs::mistakes_are_reported` `tests/daemon.rs::attach_starts_a_daemon_that_outlives_the_connection` |
| 发消息、流式显示（四种协议） | 完成 | `tests/daemon.rs::a_conversation_streams_and_is_listed` `test/ui/stage1.ui.mjs::a conversation streams, steers, queues, takes back and stops` |
| 工具过程 | 完成 | `test/ui/stage1.ui.mjs::tools show as they run, and stopping leaves a command in the background` `test/transcript.test.mjs::a turn streams, runs a tool and finishes` |
| Enter 转向 | 完成 | `tests/daemon.rs::steering_through_the_daemon` `tests/interrupt.rs::anthropic` `tests/interrupt.rs::openai_responses` `tests/interrupt.rs::openai_chat` `tests/interrupt.rs::gemini` `tests/interrupt.rs::several_steers_go_out_once_each_in_order` |
| Tab 排队，可收回 | 完成 | `tests/interrupt.rs::queued_messages_wait_for_the_turn_to_end` `test/ui/stage1.ui.mjs::a conversation streams, steers, queues, takes back and stops` |
| Esc 停止；正在等的命令转到后台继续，之后不自动开轮 | 完成 | `tests/background.rs::after_esc_nothing_starts_until_the_user_says_something` `test/ui/tools.ui.mjs::Esc leaves the command running, and nothing starts until you say something` `tests/interrupt.rs::a_steer_not_yet_delivered_at_stop_becomes_the_next_turn` `tests/tools.rs::stopping_a_command_ends_what_it_started` `test/ui/stage1.ui.mjs::tools show as they run, and stopping leaves a command in the background` |
| 界面断开重连后画面完整 | 完成 | `tests/daemon.rs::reconnecting_in_the_middle_gives_a_complete_picture` `test/ui/stage1.ui.mjs::the picture is complete after the interface reconnects` `test/transcript.test.mjs::a snapshot carries on where it left off` `test/shell.test.mjs::the daemon connection answers, reports errors and comes back after a drop` |

## 阶段 2：日常会话

| 功能 | 状态 | 自动测试 |
|---|---|---|
| 新建、列表 | 完成 | `tests/daemon.rs::a_conversation_streams_and_is_listed` `test/ui/stage2.ui.mjs::rename, fork, edit, archive and delete` |
| 改名、归档（侧栏末尾的 Archived 分组）、删除 | 完成 | `tests/daemon_sessions.rs::rename_archive_and_delete` `test/ui/stage2.ui.mjs::rename, fork, edit, archive and delete` |
| 分叉、编辑重发 | 完成 | `tests/daemon_sessions.rs::forking_and_editing_an_earlier_message` `test/ui/stage2.ui.mjs::rename, fork, edit, archive and delete` |
| No Folder | 完成 | `tests/daemon_sessions.rs::no_folder_workspaces_keep_the_files_made_in_them` `tests/cli.rs::no_folder_works_inside_the_data_directory` |
| 模型服务设置（一个服务多个模型、拉取列表勾选、原样 URL 拼接），密钥存钥匙串 | 完成 | `tests/daemon_sessions.rs::model_services_are_edited_and_keys_kept_in_the_keychain` `tests/daemon_sessions.rs::a_service_without_a_version_segment_is_found_and_used_there` `src/provider/tests.rs::url_of_appends_path_verbatim_without_injecting_version` `src/daemon/discover.rs::a_pasted_request_address_becomes_its_base` `src/daemon/discover.rs::list_urls_tries_exact_prefix_first_then_version_fallbacks` `test/ui/stage2.ui.mjs::model services, the Keychain, switching models, context and compaction`（用临时钥匙串文件，走真实的钥匙串接口） |
| 换模型和 Effort（Low 到 Max，模型设置里可去掉档位） | 完成 | `test/ui/stage2.ui.mjs::model services, the Keychain, switching models, context and compaction` `src/thinking.rs::each_model_has_its_own_levels` `tests/daemon_sessions.rs::model_services_are_edited_and_keys_kept_in_the_keychain` `tests/replay.rs::switching_protocols_keeps_the_conversation` |
| 上下文占用、压缩 | 完成 | `tests/daemon_sessions.rs::compaction_context_and_retries_reach_the_interface` `tests/replay.rs::manual_compaction_and_its_failures` `tests/replay.rs::a_full_context_is_compacted_in_the_middle_of_a_task` |
| 重试提示 | 完成 | `tests/daemon_sessions.rs::compaction_context_and_retries_reach_the_interface` `test/ui/stage1.ui.mjs::tools show as they run, and stopping leaves a command in the background` `test/transcript.test.mjs::a retry drops what was streamed, history replaces everything` |
| 通知 | 完成 | `test/ui/stage2.ui.mjs::notifications, and quitting with work under way`（测试里只记录，不弹系统通知） |
| ⌘Q 立即停掉本机的一切，最多一个确认框 | 完成 | `test/ui/stage2.ui.mjs::notifications, and quitting with work under way` `tests/daemon.rs::shutting_down_ends_every_command` |

## 阶段 3：工作区

| 功能 | 状态 | 自动测试 |
|---|---|---|
| 文件面板（查看、下载） | 完成 | `tests/daemon_workspace.rs::files_are_listed_read_and_found` `test/ui/stage3.ui.mjs::the file pane, downloads and the terminal` |
| @ 引用 | 完成 | `test/ui/stage3.ui.mjs::mentions, attachments, commands of yours and slash commands` |
| 贴图和附件 | 完成 | `tests/daemon_workspace.rs::images_reach_every_protocol` `test/ui/stage3.ui.mjs::mentions, attachments, commands of yours and slash commands` |
| / 命令（内置和自定义） | 完成 | `tests/daemon_workspace.rs::custom_slash_commands_are_expanded` `test/ui/stage3.ui.mjs::mentions, attachments, commands of yours and slash commands` |
| ! 命令 | 完成 | `tests/daemon_workspace.rs::a_command_of_your_own_runs_without_the_model_and_is_remembered` `test/ui/stage3.ui.mjs::mentions, attachments, commands of yours and slash commands` |
| 终端面板 | 完成 | `tests/daemon_workspace.rs::the_terminal_runs_a_shell_and_survives_reconnecting` `test/ui/stage3.ui.mjs::the file pane, downloads and the terminal` |

## 阶段 4：Agent 能力

| 功能 | 状态 | 自动测试 |
|---|---|---|
| 不询问权限：改文件、跑命令直接执行 | 完成 | `test/ui/stage4.ui.mjs::a question and the task list, with nothing to allow first` |
| 提问等待时停止或插话 | 完成 | `tests/agent_powers.rs::stopping_or_sending_a_message_ends_a_waiting_question` |
| 任务列表 | 完成 | `tests/agent_powers.rs::the_agent_asks_and_keeps_a_task_list` `test/ui/stage4.ui.mjs::a question and the task list, with nothing to allow first` |
| 向用户提问 | 完成 | `tests/agent_powers.rs::the_agent_asks_and_keeps_a_task_list` `test/ui/stage4.ui.mjs::a question and the task list, with nothing to allow first` |
| 回退对话和文件 | 完成 | `tests/agent_powers.rs::going_back_restores_the_conversation_and_the_files` `test/ui/stage4.ui.mjs::going back restores the conversation and the files` |
| 抓网页 | 完成 | `tests/agent_powers.rs::pages_are_fetched_as_text` |
| 网络搜索（Anthropic、Responses、Gemini；Chat Completions 没有） | 完成 | `tests/agent_powers.rs::searching_uses_the_model_services_own_search`（只测了 Anthropic 的请求和回复格式） |
| 前台命令不会卡住这一轮（输入端默认关闭；30 秒、最长 2 分钟后转后台） | 完成 | `tests/tools.rs::a_command_that_asks_for_input_does_not_hang` `tests/tools.rs::long_commands_can_be_read_fed_and_stopped` |
| 后台任务结束、出现指定输出、太久没消息时唤醒模型 | 完成 | `tests/background.rs::a_background_command_that_ends_starts_a_turn_by_itself` `tests/background.rs::an_end_the_model_already_read_is_not_told_again` `tests/background.rs::watched_output_wakes_and_a_server_is_left_alone` `tests/background.rs::a_task_waited_on_too_long_wakes_the_model_to_look` `src/tasks.rs::waking_twice_for_nothing_makes_the_next_wait_longer` `src/control.rs::only_so_many_turns_start_without_the_user` |
| Background tasks 列表和顶栏的 running 按钮 | 完成 | `test/ui/tools.ui.mjs::background commands are listed beside the conversation, and their news starts a turn` |
| 模型知道什么是 Background Tasks：提示词单独一节、`background` 参数、`list_tasks` | 完成（真实模型照不照做没有验证） | `tests/background.rs::a_command_can_start_in_the_background_and_the_tasks_can_be_listed` `src/prompt.rs::the_model_is_told_what_background_tasks_are_and_how_to_use_them` |
| 一等子 Session 树、Session Map 画布、静默时间线、面包屑与元数据编辑 | 完成 | `test/ui/stage4.ui.mjs::a child session tree, Map view, quiet timeline, and a goal that carries on until it is reached` `tests/background.rs::a_child_session_is_first_class_and_reports_back` `test/session-tree.test.mjs::session tree index builds roots, paths, and aggregated subtree stats` |
| 子 Session 后台运行、停止通知父系、报告唤醒、防标签逃逸 | 完成 | `tests/background.rs::a_child_session_is_first_class_and_reports_back` `tests/background.rs::stopping_parent_leaves_child_running_and_stopping_child_notifies_parent` `test/ui/stage4.ui.mjs::a running child session is stopped from the Map and notifies its parent` `src/tasks.rs::quoted_text_cannot_close_its_block` |
| Fork 继承上下文、多层嵌套（最多 5 层：深度 0..4，并发上限 32）与 `send_session` 追问 | 完成（假服务；缓存命中没有用真实接口验证） | `tests/background.rs::a_fork_child_keeps_parent_context_and_supports_send_session_and_nesting` |
| 跨 Provider / 跨模型派生与系统提示可用模型列表 | 完成 | `tests/background.rs::cross_provider_spawn_and_model_list_in_prompt` |
| 两阶段父系通知（人工介入子 Session、Map 手动 Spawn/Stop/Remove、级联删子树） | 完成 | `tests/background.rs::human_intervention_and_manual_map_operations_notify_parent` `test/session-tree.test.mjs::parseNews parses structured session_event blocks with full message and user intervention` |
| Gemini 流式工具参数（`streamFunctionCallArguments` + `partialArgs`） | 完成 | `src/provider/tests.rs::gemini_streams_partial_function_call_arguments` |
| MCP（stdio、HTTP；在 `config.toml` 里设置） | 完成 | `tests/agent_powers.rs::mcp_tools_are_offered_and_called` |
| 技能 | 完成 | `tests/agent_powers.rs::skills_are_named_in_the_prompt_and_loaded_on_demand` `test/ui/stage4.ui.mjs::a skill is offered after a slash, and the agent can load one itself` |
| /goal 自动续跑 | 完成 | `tests/agent_powers.rs::a_goal_is_worked_on_until_the_model_says_it_is_reached` `tests/agent_powers.rs::a_goal_pauses_on_no_progress_stop_and_restart` `tests/background.rs::a_goal_waits_for_background_work_instead_of_going_round` `test/ui/stage4.ui.mjs::a child session tree, Map view, quiet timeline, and a goal that carries on until it is reached` |
| OpenAI 模型用 apply_patch 和可续接命令 | 完成 | `tests/agent_powers.rs::openai_models_get_apply_patch_and_resumable_commands` `src/tools/patch.rs::adds_updates_moves_and_deletes` `src/tools/patch.rs::matching_forgives_whitespace_and_typography` `src/tools/patch.rs::a_patch_that_does_not_fit_changes_nothing` |

## 阶段 5：SSH 远程

测试主机是本机上临时启动的 `sshd`，密钥、配置和 `known_hosts` 都在临时目录。**没有连过任何别的机器。**

| 功能 | 状态 | 自动测试 |
|---|---|---|
| 读 `~/.ssh/config`（含 Include）；添加、手动添加、开关、删除主机 | 完成 | `src/daemon/ssh.rs::hosts_come_from_the_configuration_and_its_includes` `src/daemon/ssh.rs::a_target_cannot_be_an_option_or_two_words` `tests/ssh.rs::a_host_added_by_hand_is_reached_with_its_port_and_key` `test/ui/stage5.ui.mjs::connections are added from the SSH configuration or by hand, switched off and removed` |
| 部署和升级 irisd | 完成 | `tests/ssh.rs::installs_irisd_and_works_through_this_computer` `tests/ssh.rs::an_older_irisd_is_replaced_and_a_bad_host_is_reported` `src/daemon/remote.rs::a_linux_host_gets_the_linux_build` |
| 在主机上工作（文件、终端、附件） | 完成 | `tests/ssh.rs::installs_irisd_and_works_through_this_computer` `test/ui/stage5.ui.mjs::a conversation on a host: connect, pick a folder, work, attach a file and lose the line` |
| 断线重连 | 完成 | `tests/ssh.rs::a_dropped_line_is_made_again` `test/ui/stage5.ui.mjs::a conversation on a host: connect, pick a folder, work, attach a file and lose the line` |
| 关掉应用后远程任务继续 | 完成 | `tests/ssh.rs::work_on_a_host_goes_on_after_the_app_is_gone` `test/ui/stage5.ui.mjs::work on a host goes on after the app quits, and is there on return` |
| 密钥只放远程内存 | 完成 | `tests/ssh.rs::installs_irisd_and_works_through_this_computer` `tests/ssh.rs::a_dropped_line_is_made_again` `tests/ssh.rs::work_on_a_host_goes_on_after_the_app_is_gone`（搜主机数据目录里有没有密钥） |
| 主机连不上模型时经本机转发 | 完成 | `tests/ssh.rs::installs_irisd_and_works_through_this_computer` `tests/ssh.rs::a_dropped_line_is_made_again` `src/daemon/forward.rs::names_survive_the_address` |

## 阶段 6：成品

| 功能 | 状态 | 自动测试 |
|---|---|---|
| 用量页（总量、缓存命中、最近 30 天、一年、各模型） | 完成 | `test/ui/stage6.ui.mjs::usage adds up what the replies reported and survives deleting the conversation` `src/usage.rs::use_is_added_up_by_hour_and_model` `test/usage.test.mjs::hours add up into local days and models, hosts included` `test/usage.test.mjs::a chart ends on a round number` |
| 深浅色 | 完成 | `test/ui/stage6.ui.mjs::the appearance is switched at the foot of the sidebar and kept`（界面测试的关键页面都截深浅两张，并检查控件重叠） |
| 错误和空状态 | 完成 | `test/ui/stage6.ui.mjs::a broken settings file, a missing folder and a refused key are explained in the app` `test/ui/stage6.ui.mjs::usage adds up what the replies reported and survives deleting the conversation` `test/shell.test.mjs::a missing irisd is reported` |
| arm64 的 .app 和 .dmg | 完成 | `test/dmg.check.mjs::the disk image holds a signed arm64 app that works from an empty data folder`（`npm run test:dmg`） |
| 隔离数据目录下首次使用：读代码、改文件、跑测试，重启后继续 | 完成 | `test/ui/final.ui.mjs::from an empty data folder: read code, fix it, run the tests, restart and go on` |
| 从 GitHub Releases 更新：清单校验、下载核对、退出后替换 | 完成（菜单和真实 GitHub 下载没有在打包应用里走过） | `test/update.test.mjs::a newer release is downloaded, checked, and swapped in once Iris has gone` `test/update.test.mjs::the same version is current, and a download that does not match is refused` `test/update.test.mjs::versions compare by number, and only the zip for this Mac is taken` `test/update.test.mjs::the manifest the release writes is the one the app reads` |
| 发版：版本号与标签核对、发布说明来自 CHANGELOG | 完成（流水线没有在 GitHub 上跑过） | `test/update.test.mjs::a release carries the notes of its version, and there are notes for this one` |
| 用户文档（[GUIDE.md](GUIDE.md)） | 完成 | `test/docs.test.mjs::the guide covers every settings page and built-in command` |

## 对话详情和工具过程

| 功能 | 状态 | 自动测试 |
|---|---|---|
| 展开工具过程时标题不动 | 完成 | `test/ui/tools.ui.mjs::opening a group keeps its line where it is` |
| Fast / Ultrafast（按模型开启，对话里选） | 完成（字段没有用真实接口验证） | `src/thinking.rs::a_speed_is_asked_for_only_where_the_model_is_set_to_have_it` `tests/daemon_sessions.rs::a_conversation_keeps_count_of_every_token_and_asks_for_its_speed` |
| TTFT、缓存命中、总 token（含子 agent，重开后仍在） | 完成 | `tests/daemon_sessions.rs::a_conversation_keeps_count_of_every_token_and_asks_for_its_speed` `test/ui/stage2.ui.mjs::model services, the Keychain, switching models, context and compaction` |
| 手动停掉的后台任务一律告诉模型 | 完成 | `tests/background.rs::watched_output_wakes_and_a_server_is_left_alone` `tests/background.rs::a_stop_is_told_even_when_the_model_was_reading_the_command` |
| 右侧栏：上下文占用（重开应用后仍在）和输出速度 | 完成 | `test/ui/stage2.ui.mjs::model services, the Keychain, switching models, context and compaction` `tests/daemon_sessions.rs::a_conversation_opened_again_still_says_how_full_it_is` |

## v1.5.3：ChatGPT 登录能走完

| 功能 | 状态 | 自动测试 |
|---|---|---|
| 首次登录时 OpenAI 注册了应用却拒绝随注册发回的 code（`invalid_grant`）：先存下签发的 client ID，把浏览器直接送回去用它再授权一次；之后的登录不再重复注册 | 完成（假服务照真实服务的表现拒绝第一个 code；修复后还没有真实登录过） | `tests/chatgpt.rs::signing_in_adds_the_plan_and_its_requests_carry_the_renewed_sign_in` `test/ui/chatgpt.ui.mjs::the ChatGPT plan: sign in, a conversation, its limit, sign out` |
| 碰到登录端口的无关请求不会结束这次登录；第二次仍被拒绝时结束并保留 client ID | 完成（假服务） | `tests/chatgpt.rs::a_refused_or_forged_answer_signs_nobody_in` `src/chatgpt.rs::an_answer_for_another_attempt_or_a_refusal_saves_nothing` |

## v1.5.2：用 ChatGPT 订阅

按 OpenAI 的 [Sign in with ChatGPT 文档](https://developers.openai.com/siwc/token-sharing-open-source)实现。测试里的登录服务和浏览器都是假的，**没有连过真实的 OpenAI**。

| 功能 | 状态 | 自动测试 |
|---|---|---|
| Settings → Models 里 *Continue with ChatGPT*：浏览器登录后订阅的模型进模型菜单，请求带登录令牌、不带 `max_output_tokens`；令牌快到期时先续期 | 完成（假服务） | `tests/chatgpt.rs::signing_in_adds_the_plan_and_its_requests_carry_the_renewed_sign_in` `src/chatgpt.rs::the_first_sign_in_registers_and_later_ones_name_the_issued_client` `test/ui/chatgpt.ui.mjs::the ChatGPT plan: sign in, a conversation, its limit, sign out` |
| 登录只在本机：存在只有用户能读的文件里，订阅的模型固定本机专用，SSH 主机拿不到、也不经本机转发 | 完成 | `src/config.rs::models_of_the_chatgpt_plan_stay_on_this_computer` `src/daemon/remote.rs::a_host_gets_nothing_of_the_chatgpt_plan` `src/chatgpt.rs::the_file_is_for_the_user_alone` `test/model-settings.test.mjs::the models of the ChatGPT plan are not offered on a host` |
| 被拒绝的、不属于这次登录的、ID 令牌验不过的回答都不会登录 | 完成（假服务） | `tests/chatgpt.rs::a_refused_or_forged_answer_signs_nobody_in` `src/chatgpt.rs::an_answer_for_another_attempt_or_a_refusal_saves_nothing` |
| 登录失效时说明并不再发请求；订阅额度用完只报一次，给出 *Manage usage* | 完成（假服务） | `tests/chatgpt.rs::a_sign_in_that_is_over_says_so_and_asks_nothing` `src/retry.rs::classification` `test/transcript.test.mjs::helpers` |

## v1.5.1：修复 Web Share 僵尸 Owner 竞态与 Web `client_id` 精度碰撞

| 功能 | 状态 | 自动测试 |
|---|---|---|
| `presence.update` 改为内联顺序执行并校验连接态与角色，杜绝断连访客误写僵尸 Owner；Web 访客 `client_id` 起点改为 `1 << 32` 落入 JS 安全整数范围 | 完成 | `src/daemon/share.rs::disconnected_visitor_presence_update_never_creates_zombie_owner` `tests/web_share.rs::web_share_auth_isolation_presence_and_revocation` |

## v1.5.0：本机专用模型、长思考与历史回传修复

| 功能 | 状态 | 自动测试 |
|---|---|---|
| 模型可设为 *Local only*：SSH 主机拿不到、不能用，正在用它的主机对话下一次请求报错 | 完成 | `tests/ssh.rs::a_model_kept_for_this_computer_is_not_used_on_a_host` `src/daemon/remote.rs::a_host_gets_no_model_kept_for_this_computer` `test/model-settings.test.mjs::a host is offered no model kept for this Mac` |
| 连续保存模型设置时，主机按顺序收到，慢的旧设置不会盖掉新的 | 完成 | `tests/ssh.rs::a_model_kept_for_this_computer_is_not_used_on_a_host` |
| 不回传思考文字的模型不再被按“会流式思考”掐断 | 完成（假服务） | `src/agent.rs::only_thinking_shown_in_words_counts_as_streamed` `src/config.rs::phased_timeouts_adapt_to_thinking_mode_and_retries` |
| 图片成批省略；省略或补工具后，签名失效的思考块不再回传 | 完成（假服务的历史检查；没有连真实接口） | `tests/history.rs::piling_up_images_never_sends_back_thinking_whose_past_changed` `tests/session_meta.rs::older_session_receives_newly_added_builtin_tools_after_reopen` `src/store.rs::new_tools_retire_the_thinking_signed_before_them` |
| 密钥经标准输入写入钥匙串，不出现在进程参数里（超过约 4000 字节的除外） | 完成（临时钥匙串文件） | `src/secrets.rs::a_key_goes_to_security_through_its_input_unchanged` |

## v1.4.8：Agent 读图能力（单图/多图与 SSH 远端）与前端缩略图灯箱展示

| 功能 | 状态 | 自动测试 |
|---|---|---|
| 新增通用 `view_image`（支持单图 `path` / 多图 `paths` 最多 8 张）并升级 `read_file` 自动识别 PNG/JPEG/GIF/WebP 与 MCP 图片透传；`Entry::ToolResult` 扩展 `images` 适配四大协议；前端折叠工作组与展开步骤展示单图/多图缩略图条与键盘可翻页灯箱 | 完成 | `src/provider/tests.rs::tool_result_images_serialize_across_all_four_protocols` `tests/tools.rs::read_file_and_view_image_load_single_and_multiple_images` `test/transcript.test.mjs::toolStates preserves tool result images and toolSummary describes single and multi-image reads` |

## v1.4.7：Gemini `<ctrlN>` 泄漏熔断与历史清洗、纯空白超时加固与流式防闪字

| 功能 | 状态 | 自动测试 |
|---|---|---|
| `GeminiParser` 跨 chunk 剥离尾部泄漏 `<ctrlN>` 并在连续 3 次重复时优雅收尾、`model_parts` 清洗已污染历史；`stream_reply` 纯空白不再续命超时；前端 `fadeInTail` 跳过空白节点扣减字符数防旧字闪烁 | 完成 | `src/provider/tests.rs::gemini_strips_leaked_ctrl_tokens_and_breaks_repetition_loops` `tests/replay.rs::gemini_ctrl_loop_ends_cleanly_and_whitespace_does_not_extend_idle` |

## v1.4.6：Markdown 表格内长代码折行、高密度 3 列表宽表自适应与居中修正

| 功能 | 状态 | 自动测试 |
|---|---|---|
| 解除表格内行内代码 `white-space: nowrap` 以防长命令挤裁尾列；`isWideTable` 覆盖高密度 3 列表与前 20 行；修正 `app.css` 宽度覆盖并限定顶层回复宽表对称居中、溢出时展示淡色横向滚动条 | 完成 | `test/transcript.test.mjs::isWideTable marks dense or wide multi-column tables while keeping compact tables narrow` |

## v1.4.5：Web Share 黑屏热修与 Markdown 宽表格自适应放宽

| 功能 | 状态 | 自动测试 |
|---|---|---|
| 修复 `Sidebar.jsx` 缺失 `webVisitor` 声明导致的 Web Share 浏览器端黑屏崩溃；Markdown 宽表格自动识别 `.table-wrap.wide` 并按 `@container transcript` 对称放宽且禁止单元格劈词/劈数字 | 完成 | `test/transcript.test.mjs::isWideTable marks dense or wide multi-column tables while keeping compact tables narrow` |

## v1.4.4：全链路性能优化、流式滚动去抖、SSH 提速与 Markdown `~` 反引号修复

| 功能 | 状态 | 自动测试 |
|---|---|---|
| 修复 Markdown 中 `~` 紧接反引号（如 `` ~`42 ms` ``）导致整段行内代码与粗体错位（静态与流式分块统一生效） | 完成 | `test/transcript.test.mjs::tilde before backtick does not invert subsequent inline codespans or bold` |
| `session.open` 剥离无用 `Block.raw`、8K 裁剪 `Live` 工具输出、`since_seq` 零拷贝增量重连、`session.close` 退订与 `remote.rs` `RawValue` 透传 | 完成 | `tests/daemon.rs::session_open_since_seq_and_close_and_raw_stripping` `src/daemon/live.rs::sanitize_strips_block_raw_and_clamps_long_tool_output` `src/daemon/remote.rs::raw_passthrough_skips_unwatched_session_events_and_renames_open_reply` |
| `usage.jsonl` 增量尾读缓存（兼容外部追加与截断）、`deploy_web` 确定性内容摘要防每次重传、历史/流式块拆分 memo 与流式滚动保位 | 完成 | `src/usage.rs::incremental_cache_tracks_appends_and_resets_on_truncation` `src/daemon/remote.rs::web_bundle_digest_is_deterministic_and_ignores_maps_and_appledouble` `test/transcript.test.mjs::committedBlocks preserves stable block identity while streaming deltas append` `test/ui/tools.ui.mjs::opening a group keeps its line where it is` |

## v1.4.0–v1.4.2：后台任务跨更新保留、会话树重排、Side Chat 与流式抗卡顿

| 功能 | 状态 | 自动测试 |
|---|---|---|
| 更新重启 `irisd` 保留非交互后台任务（`setsid` + 磁盘日志直写 + tail 监听 + PID/启动时间防复用认领 + 重启空窗期补报），普通 ⌘Q 仍杀本机命令 | 完成 | `tests/update_resume.rs::background_task_survives_update_restart_and_wakes_session_on_wake_on_and_exit` `tests/update_resume.rs::background_task_finishing_during_restart_window_reports_on_boot_while_normal_quit_kills` |
| 已有 Session 实时感知模型增删改（不改 System Prompt 100% 保 KV-Cache，一次性 `<available_models_updated>`）+ `spawn_session` 跨 Provider 大小写不敏感匹配与全量模型纠偏提示 | 完成 | `tests/background.rs::existing_session_sees_added_models_without_mutating_system_prompt` `tests/background.rs::spawn_session_matches_models_case_insensitively_across_providers_and_lists_all_on_mismatch` |
| 树深度上限（现为 5 层）、单树并发上限放宽至 32、根 Session 专属 `reparent_session` 无损重排树、生命周期清理引导与移除 Session `description` 展示/编辑 | 完成 | `tests/session_meta.rs::root_can_reparent_running_worker_and_depth_limit_and_permissions_are_enforced` `tests/session_meta.rs::agent_can_rename_itself_and_descendant_sessions` `src/prompt.rs::the_model_is_told_what_background_tasks_are_and_how_to_use_them` |
| 流式抗卡顿加固（分层自适应 `first_token_timeout_ms` / `stream_idle_timeout_ms`、SSE `: keepalive` / `event: ping` 免疫 deadline、TCP keepalive 与池清理、重试重建连接、过滤 0/0 中止用量） | 完成 | `src/config.rs::phased_timeouts_adapt_to_thinking_mode_and_retries` `src/transport.rs::sse_comments_never_extend_deadline` `tests/replay.rs::ping_only_stream_times_out_and_retries_without_zero_usage` `tests/replay.rs::mid_stream_ping_stall_times_out_at_stream_idle` |
| 右侧 `Side Chat`：Per-Session `Ask` 只读旁路问答（复刻主线前缀保 KV-Cache、按用户隔离、不写入不阻塞主线）+ 整机共享 `Team` 人类聊天室（持久化 `~/.iris/team-chat.json`、跨 Session 实时广播与来源跳转、0 token） | 完成 | `tests/side_chat.rs::side_ask_reuses_prefix_isolates_clients_and_never_touches_main_history` |
| Web Share 原生 HTTP 流式文件上传（50MB 上限、防路径穿越）与流式下载/内联预览；移除 Web 端 `Watch` 开关与修复弹窗搜索框双层边框 | 完成 | `tests/web_share.rs::web_share_http_file_upload_and_streaming_download` `test/ui/stage2.ui.mjs::rename, fork, edit, archive and delete` |

## v1.3.0：SSH 远端整机 Web Share、Schedules V2-A 重构、实时 `+N -M` 行数统计与简介清空

| 功能 | 状态 | 自动测试 |
|---|---|---|
| SSH 远端整机 Web Share：未鉴权 Gate 拦截与资产 401 隔离、单链 `#token` 兑换 `HttpOnly; SameSite=Lax` Cookie、IP 限流（429）、WebSocket 同源 `Origin` 校验、高危 RPC 硬拦截与配置脱敏、Lock / Reset link / 单人 Revoke（WS 1008）/ Stop | 完成 | `tests/web_share.rs::web_share_auth_isolation_presence_and_revocation` `src/daemon/share.rs::redeem_rate_limits_and_revokes_individually` `src/daemon/web.rs::origin_check_allows_same_host_and_rejects_cross_origin` |
| 两种对外方式：Address + Port（支持端口/范围/`$ENV`/`auto` 与自签/自定义 TLS HTTPS）与 URL（静态反代或通用 `publish_command` / `unpublish_command` 本地钩子）；双栈 `[::]`（IPv6 + IPv4）监听兼容集群/容器反代 | 完成 | `tests/web_share.rs::web_share_publish_command_and_rate_limit` `tests/web_share.rs::web_share_self_signed_https` `src/daemon/share.rs::extract_url_prefers_https_and_strips_decoration` |
| 桌面端与 Web 端双向 Presence（顶栏在线清单跳转、同 Session 输入提示、Map 节点在线徽标、访客名签与 Watch 观战锁）及 Agent 工具 `share_status` / `share_start` / `share_manage`（内核层对 Web turn 硬拒绝） | 完成 | `tests/web_share.rs::web_share_auth_isolation_presence_and_revocation` `test/ui/stage2.ui.mjs::rename, fork, edit, archive and delete` |
| 右侧边栏 Schedules V2-A 重构：三列紧凑行（调度主机时刻 + `GMT±H:MM` 时区、纯标题、图标暂停/恢复按钮）与内凹展开抽屉 | 完成 | `src/cron.rs::computes_next_every_four_hours_in_local_time` `tests/cron.rs::an_agent_created_cron_wakes_the_session_and_rpc_manages_it` |
| `Wrote` / `Edited` / `Patched` 文件行与工作组头行实时流式与完成后精确 `+N -M` 增删行数 | 完成 | `test/transcript.test.mjs::streaming write, edit and patch line counts update dynamically` |
| 侧栏、Map 与 `update_session_meta` 精简为纯标题（底层保留旧 JSON 字段向后兼容） | 完成 | `tests/session_meta.rs::agent_can_rename_itself_and_descendant_sessions` |

## v1.2.2：原样 URL、长程自动唤醒修复、Cron 远端与健壮性、工具同步与远端更新续跑

| 功能 | 状态 | 自动测试 |
|---|---|---|
| 各协议 `base_url` 原样拼接路径（不再强插 `/v1`/`/v1beta`），保存不探测改写，`GET /models` 原样前缀优先并回落兼容 | 完成 | `src/provider/tests.rs::url_of_appends_path_verbatim_without_injecting_version` `src/daemon/discover.rs::list_urls_tries_exact_prefix_first_then_version_fallbacks` `tests/daemon_sessions.rs::a_service_without_a_version_segment_is_found_and_used_there` |
| 自动唤醒改为 60 秒滑动窗口高频熔断（长程自治永不卡死、熔断瞬间即时提示不静默），未读子会话报告合并保留不覆盖 | 完成 | `src/control.rs::only_so_many_turns_start_without_the_user` `src/control.rs::slow_autonomous_wakes_outside_window_never_exhaust` `src/control.rs::unread_session_report_is_preserved_when_followup_arrives` |
| Cron 修复：非 ASCII 间隔不再 UTF-8 panic、SSH 远端 `crons` 事件转发与 `session_id` 前缀补全、`cron_delete` 会话归属校验、定时触发排队不打断进行中工具 | 完成 | `src/cron.rs::parses_intervals_and_describes_them` `src/daemon/cron.rs::store_persists_lists_toggles_and_claims_due_jobs` `src/daemon/remote.rs::cron_results_and_events_get_host_prefixed_session_ids` `tests/cron.rs::an_agent_created_cron_wakes_the_session_and_rpc_manages_it` |
| 老 Session 升级后自动同步当前版本新增内置工具（同版本零改动保缓存）；新增 `delete_session` 给 Agent 级联删除树内后代会话 | 完成 | `src/store.rs::sync_builtin_tools_appends_missing_tools_and_is_noop_when_current` `tests/session_meta.rs::older_session_receives_newly_added_builtin_tools_after_reopen` `tests/session_meta.rs::agent_can_delete_descendant_sessions_and_not_self_or_outsiders` |
| SSH 远端版本更新自动打断并替换运行中的旧 `irisd`，等待 `remote.configure` 推完配置后自动用 `<update_restart>` 续跑被打断的远端 Session | 完成 | `tests/update_resume.rs::remote_update_marker_waits_for_configure_before_resuming` `tests/ssh.rs::an_older_irisd_is_replaced_and_a_bad_host_is_reported` |

## v1.2.1：Agent 定时唤醒（Cron）

| 功能 | 状态 | 自动测试 |
|---|---|---|
| Agent 用 `cron_create` 给自己的 Session 建定时任务：5 位本地 cron（`0 */4 * * *`）或间隔（`30m`/`4h`/`1d`），到点把任务提示作为新一轮注入同一 Session，可直接调用外部 CLI 或脚本等任意工具 | 完成 | `tests/cron.rs::an_agent_created_cron_wakes_the_session_and_rpc_manages_it` `src/cron.rs::parses_standard_and_alias_cron_expressions` `src/cron.rs::computes_next_every_four_hours_in_local_time` `src/cron.rs::parses_intervals_and_describes_them` |
| 调度持久化在 `~/.iris/crons.json`，由本机 `irisd` 每秒检查；⌘Q 退出 Iris 后本机调度随守护进程停止，SSH 主机上的调度在远端继续 | 完成 | `src/daemon/cron.rs::store_persists_lists_toggles_and_claims_due_jobs` `tests/cron.rs::cron_list_is_scoped_to_the_session` |
| `cron_list` / `cron_delete` 管理；右侧栏 *Schedules* 卡片可暂停/恢复、Run now、删除；对话里定时触发显示为无框折叠时间线 | 完成 | `tests/cron.rs::an_agent_created_cron_wakes_the_session_and_rpc_manages_it` `src/daemon/cron.rs::fire_message_wraps_the_prompt_in_a_structured_block` `test/cron-transcript.test.mjs::parseCronEvent extracts attributes and the task body` |
| 版本更新重启后自动续跑：安装更新前标记正在运行的 Session，新 daemon 启动后注入 `<update_restart>` 提示让 Agent 从中断处继续；普通 ⌘Q 不写标记、不自动续跑 | 完成 | `tests/update_resume.rs::update_marker_resumes_the_interrupted_session_after_daemon_restart` `src/daemon/update_resume.rs::marker_roundtrips_and_is_consumed_once` `src/daemon/update_resume.rs::resume_prompt_names_the_version_and_the_interruption` |
| Agent 可用 `update_session_meta` 改自己或树内后代 Session 的标题/简介（运行中也可改、不打断），越权改无关 Session 被拒绝 | 完成 | `tests/session_meta.rs::agent_can_rename_itself_and_descendant_sessions` `src/prompt.rs::the_model_is_told_what_background_tasks_are_and_how_to_use_them` |

## v1.1.3：热修与 Gemini 协议修复

| 功能 | 状态 | 自动测试 |
|---|---|---|
| 钥匙串写/删统一走稳定 `/usr/bin/security` CLI + 进程内缓存，添加/改名/删除模型不再重复弹窗 | 完成 | `src/secrets.rs::keychain_file_roundtrips_and_deletes` `tests/daemon_sessions.rs::model_services_are_edited_and_keys_kept_in_the_keychain` |
| 修复打字闪屏：草稿按 key 独立订阅、textarea 零塌缩自适应高度、Ultracode 彩虹文字独立合成层 | 完成 | `test/ui/stage3.ui.mjs::mentions, attachments, commands of yours and slash commands` `test/ui/stage2.ui.mjs::model services, the Keychain, switching models, context and compaction` |
| 更新下载进度卡与输入框（`.composer-box`）底部平齐 | 完成 | `test/ui/stage2.ui.mjs::model services, the Keychain, switching models, context and compaction` |
| Gemini 协议：拆分 `functionResponse` 与普通 `user` 文本避免 400、省略空 tools/system、缺省 args 补 `{}`、忽略 `FINISH_REASON_UNSPECIFIED`、保存已有服务保留 `exact_url` | 完成 | `src/provider/tests.rs::gemini_separates_function_responses_from_user_text_and_handles_edge_cases` |
| 清理 1.0 之前的开发版兼容字段（`default_mode`、`reasoning`） | 完成 | `src/thinking.rs::each_model_has_its_own_levels` |

## v1.1.1：使用反馈修复

| 功能 | 状态 | 自动测试 |
|---|---|---|
| 输入框编号/符号列表的自动缩进、Shift+Enter 续编号、Tab 嵌套（修复未定义的 `INDENT`） | 完成 | `test/composer-lists.test.mjs::Shift+Enter on a numbered item continues with the next number` `test/composer-lists.test.mjs::typing the space after "1." auto-indents the item` |
| Ultracode 选中态为彩虹动画、去掉闪电图标、模型按钮芯片不再重复 Ultracode | 完成 | `test/ui/tools.ui.mjs::Esc leaves the command running, and nothing starts until you say something` `test/ui/stage2.ui.mjs::model services, the Keychain, switching models, context and compaction` |
| 后台更新下载进度条（百分比） | 完成 | `test/update.test.mjs`（updater 进度协议）+ 构建 |
| 钥匙串项开放 ACL 并迁移旧项，更新后不再重复授权 | 完成（开放 ACL 的 CLI 分支在本机手工验证；临时钥匙串分支由集成测试覆盖） | `tests/daemon_sessions.rs::model_services_are_edited_and_keys_kept_in_the_keychain` |

## v1.1：界面反馈与内核质量

| 功能 | 状态 | 自动测试 |
|---|---|---|
| Effort/Speed 选中一档后整个菜单自动关闭 | 完成 | `test/ui/stage2.ui.mjs::model services, the Keychain, switching models, context and compaction` |
| Ultracode 从 Effort 二级菜单移到输入框工具条，成为模型按钮旁的独立开关 | 完成 | `test/ui/tools.ui.mjs::Esc leaves the command running, and nothing starts until you say something` `test/ui/stage2.ui.mjs::model services, the Keychain, switching models, context and compaction` |
| 内置斜杠只留 `/goal`、`/compact`；自定义命令和技能的 `/名字` 保留 | 完成 | `test/docs.test.mjs::the guide covers every settings page and built-in command` `test/ui/stage3.ui.mjs::mentions, attachments, commands of yours and slash commands` |
| 运行中的子 Session 可从 Map 直接停止并唤醒父 Session | 完成 | `test/ui/stage4.ui.mjs::a running child session is stopped from the Map and notifies its parent` `test/ui/stage4.ui.mjs::a child session tree, Map view, quiet timeline, and a goal that carries on until it is reached` |
| 内置 `grep_files`（正则内容搜索）和 `glob_files`（glob 找文件），返回 path:line，跳过隐藏与依赖目录 | 完成 | `src/tools/search.rs::grep_finds_literal_and_regex_with_line_numbers` `src/tools/search.rs::glob_matches_recursive_and_basename_patterns` `src/tools/search.rs::grep_skips_hidden_and_dependency_dirs` |
| 系统提示加入工作纪律（不扩大任务、如实报告、并行调用、path:line）；搜索建议按本机是否有 rg 给出 | 完成 | `src/prompt.rs::the_prompt_names_dedicated_search_tools_and_work_discipline` |
| 每轮按消息相关性推送最多 3 个技能（英文词 + 中文二元组匹配） | 完成 | `src/skills.rs::english_keywords_rank_matching_skills` `src/skills.rs::cjk_bigrams_match_chinese_descriptions` |
| 自动压缩连续失败 3 次后熔断（手动 `/compact` 仍可用并复位）；压缩输入里旧工具结果分层更短 | 完成 | `src/compact.rs::old_tool_results_are_cut_harder_than_recent_ones` `tests/replay.rs::manual_compaction_and_its_failures` |

## 贯穿各阶段

| 要求 | 状态 | 自动测试 |
|---|---|---|
| 清掉其他几个代理的内容 | 完成 | `test/docs.test.mjs::nothing of the other agents is left in the app` |
| 运行数据都在数据目录（Electron 数据在 `app/`） | 完成 | `tests/cli.rs::read_edit_test_restart_and_continue` `test/ui/final.ui.mjs::from an empty data folder: read code, fix it, run the tests, restart and go on` |
| 四种协议原有的内核测试继续通过 | 完成 | `tests/replay.rs::text_reasoning_and_tool_calls_round_trip` `tests/history.rs::sent_history_only_grows_except_at_compaction` `tests/rules.rs::anthropic_pairing_and_prefix` `tests/rules.rs::responses_pairing_and_reasoning` `tests/rules.rs::chat_pairing` `tests/rules.rs::gemini_order_and_signatures` |
| 界面上没有小于 14px 的文字 | 完成 | `test/ui/stage6.ui.mjs::usage adds up what the replies reported and survives deleting the conversation`（每次截图都由 `smallText` 检查） |
| 界面测试不弹窗口、不抢焦点 | 完成 | `test/ui/hidden.ui.mjs::under test the app shows no window and no Dock icon, and still draws` |
