# Changelog

## 2.1.1

- After you press Esc, an unfinished task list stays in the interrupted turn instead of following every later one. The agent is told to send an updated list if it resumes that work.
- When you send a message while the agent works through a task list, it is reminded to update the list or clear it.
- Send `/compact` to replace the conversation history with a summary. Press Esc to cancel. It is the only command; any other text that starts with a slash goes to the agent as typed.

## 2.1.0

- Code search now uses bundled ripgrep. No separate installation is required. Content and file-name searches respect `.gitignore` and `.ignore` and stop at the result limit.
- Press Esc to stop a search without waiting for disk I/O. Searches time out after 30 seconds and suggest narrowing the scope. Iris cleans up its search process on cancellation or timeout.

## 2.0.3

- Conversation summaries can use the model's full configured output budget instead of stopping at 4,096 tokens. Iris shortens the source transcript when needed to make room.
- Large child-session requests upload two at a time. Root conversations and small requests skip the queue, and a child releases its slot before waiting for the reply.
- New large, opaque PNGs from tools use a same-resolution JPEG copy when it saves at least 25%. Original files, user attachments and existing history are unchanged.

## 2.0.2

- Existing conversations use a saved provider key and settings on their next request, without interrupting a reply in progress.
- The thinking slider stays on the selected level when you release it. The label and model button stay in place.

## 2.0.1

- Removed the floating **Latest** button. Scroll to the bottom or send a message to follow new output again.

## 2.0.0

Iris 2 runs on your Mac. Pin projects and conversations, follow work across sessions on the Map, and review file changes alongside the conversation. This release removes SSH hosts, Web Share and Side Chat. If you need their local settings or chat history, back them up before updating.

**Working in Iris**

- The sidebar groups conversations under **Pinned**, **Projects** and **Recents**. A running border shows when a conversation or one of its children is working. Map connections stay gray.
- Review writes and edits in the conversation or open the diff in the right pane to see added and removed lines.
- Models at the same provider can use different protocols: Anthropic, Gemini, OpenAI Responses or OpenAI Chat Completions.
- The composer accepts plain text and attachments. Goal mode and the command menu have been removed.

**Removed**

- **Web Share**: the *Share* entry, web visitors, who is online, and the agent's `share_*` tools.
- **SSH hosts**: the *SSH hosts* settings page, choosing a machine for a new conversation, the `irisd` that was installed on hosts (and its Linux builds), and the *Local only* switch of a model, which only meant something to a host.
- **Side Chat**, both *Ask* and *Team*.
- **Automatic reports between sessions**: a parent is no longer told when a child session finishes, fails, is stopped or removed, or when you step into it. See below for what replaces them.
- On a Map card: *+ Spawn*, *Fork*, *Edit* and *Stop*. In the `iris` command-line client: child sessions, which now exist in the app only.

**Sessions message each other when they decide to**

- **`send_message`** is the one way sessions hear from each other. A session calls it when it has something to say, to any session on this Mac (or `parent`, the session that started it): a final report, new or changed work, a blocker, an answer. Nothing is passed on automatically, so a child that finishes without reporting leaves its parent at rest.
- A recipient at rest starts a turn to read the message, with everything it did before; one that is working reads it before its next step; one you stopped with Esc reads it when you next have it work. A message that has not been read yet is kept on disk, so quitting Iris does not lose it.
- In the conversation a message shows as one line, *Received a message from …* or *Sent a message to …*: open it to read the text, *Open ↗* goes to the other session.
- **`view_chat`** lets any session read the conversation of any other session on this Mac, without disturbing it, and `list_sessions` can list them all. A parent that wants to know how a child is doing looks instead of waiting.

**Archive**

- Archiving is a button on each row of the sidebar and on each Map card. It takes the sessions under a conversation with it and stops any that are still working (after asking once).
- Archived chats are no longer in the sidebar or the Map. **Settings → Archived chats** lists them by folder, to *Unarchive* or *Delete*. An archived chat is not kept in memory, runs no schedules and takes no messages.

**What you can do with a conversation**

- In the sidebar: *Rename*, *Fork*, *Archive* (the button) and *Remove*. On a Map card: *Rename*, *Archive* and *Remove*.
- **Fork makes a sibling**: the copy stands beside the conversation it was made from instead of under it.

**Performance**

- Long conversations, large diffs and syntax highlighting prioritize what's visible. Find can jump to older messages without rendering the entire conversation.
- Streaming tables and simple lists keep completed rows in place so you can select text while the answer grows.
- Read-only tools no longer reload the file pane. Edits refresh affected previews and folders.
- Running borders pause offscreen and when the window is inactive. Background commands do less work while waiting for output.

**Updating**

- When Iris starts it deletes what the removed features kept (`hosts.json`, `share.json`, `team-chat.json` and the sharing certificate) and takes `local_only` out of `config.toml`, which could not be read otherwise. Conversations on SSH hosts are not touched: they stay on those hosts, out of Iris's reach.
- A conversation from an earlier version loses the tools that no longer exist, gets the new ones, and is told once how sessions talk to each other now; its history, including the reports it received before, reads as it did.

## 1.5.6

- **Panels belong to their conversation.** The file pane (and whether it is maximized), the conversation details, Side Chat and the terminal now open and close per conversation: opening one in a conversation no longer opens it in the others, and it is there again when you come back. A new conversation starts with all of them closed. The list of conversations and the terminal's height stay as they are for the whole window.

## 1.5.5

- Iris now sends stable instructions at the start of the conversation for GPT-6.2 and later GPT-6.x Responses models so more of the prompt can be cached.
- Cache hit percentages show up to two decimal places. Hover over the last request to see exact token counts. Usage totals include cache reads from web searches.
- Gemini web searches use Low effort when available, independently of the conversation, and time out after 60 seconds. Search failures report the finish reason and reasoning tokens when available.
- Running searches show elapsed time. After two consecutive failures, further searches pause until the next turn. The agent can still fetch a known URL.
- The Mac rechecks Local Only settings before forwarding a model request from an SSH host.

## 1.5.4

- **Signing in with ChatGPT is removed.** On that route OpenAI's newest models are served almost without prompt caching, so every step of a conversation was charged for its whole context, and there is no way to read what is left of the plan. Everything 1.5.2 and 1.5.3 added for it is gone; the rest of the app is as it was in 1.5.1.
- When Iris starts it takes the ChatGPT service out of `config.toml` and deletes `~/.iris/chatgpt.json`. This does not tell OpenAI: sign out in 1.5.3 before updating, or remove Iris under ChatGPT Settings → Usage.

## 1.5.3

- **Signing in with ChatGPT now completes.** OpenAI registers the app on the first sign-in but refuses the code that comes with that registration (`invalid_grant`). Iris now does what OpenAI's own client does: it keeps the client it was issued and sends the browser straight back to ask as that client, so the first sign-in takes one more account choice in the browser instead of failing. A later attempt no longer registers Iris again.
- Something else that reaches the sign-in port no longer ends the attempt, and a refused sign-in is noted in `irisd.log` without any secret.

## 1.5.2

Use your ChatGPT plan:

- **Continue with ChatGPT** in Settings → Models signs you in through the browser, following OpenAI's [Sign in with ChatGPT](https://developers.openai.com/siwc/token-sharing-open-source) guide for open-source apps. The plan's models then appear in the model menu and their requests use what the plan includes; no API key is needed. *Manage usage* opens ChatGPT's usage page, where you can cap what Iris may use, *Edit* chooses which models to show, and *Sign out* tells OpenAI and takes the models away.
- **It stays on this Mac**: the sign-in is kept in `~/.iris/chatgpt.json`, readable by you alone, and the plan's models are always local only. SSH hosts are not given them, cannot use them and do not reach them through this Mac.
- **Limits and expiry say what to do**: a plan limit is reported once (not retried) with a *Manage usage* button, and a sign-in that has ended asks you to sign in again instead of sending requests that would fail.
- Tested against a stand-in for OpenAI's sign-in service only; it has not been run against the real one.

## 1.5.1

Web Share presence race fix and JS-safe web client ids:

- **Fixed duplicate "Owner" entries in Web Share online presence**: moved `presence.update` out of `is_concurrent` so it executes strictly before WebSocket disconnect cleanup, added `Hub::is_connected` and `Hub::client_role` guards (also enforced in `methods::handle` and `workspace::route`) so a late RPC from a disconnected Web visitor can never be misclassified as a permanent zombie `"Owner"` entry.
- **Fixed Web visitor `client_id` precision collision in JavaScript**: lowered `WEB_CLIENT_BASE` from `1 << 62` (above JS `Number.MAX_SAFE_INTEGER`) to `1 << 32` so every WebSocket visitor keeps a distinct, exact integer `client_id` in frontend JSON and React keys.

## 1.5.0

Models that stay on this Mac, and fixes for long thinking, replayed history, settings pushed to SSH hosts and keys:

- **Local only models**: a new switch beside *Images*, *Fast* and *Ultrafast* keeps a model on this Mac. SSH hosts are not given it (nor a service, or its key, when every model of it is local only), do not offer it in menus or to `spawn_session`, and refuse to call it: a host conversation already using it reports an error at its next request until you pick another model. A host that is disconnected learns of the change when it reconnects.
- **Long silent thinking is no longer cut off**: a model whose thinking blocks carry no words (the service keeps them to itself) is waited for up to `idle_timeout_ms`, also after the app restarts, instead of being retried after 75 s; the same applies to pauses between its words under heavy effort.
- **Replayed history stays acceptable**: old tool images are now left out six at a time instead of one per new image, which keeps the prompt cache far longer; Anthropic thinking whose past has changed (images left out, or built-in tools added by an upgrade) is no longer sent back, so models that check it do not refuse the conversation.
- **SSH hosts keep the latest settings**: pushes to a host are sent one at a time, so a slow earlier save can no longer overwrite a later one.
- **Keys no longer show in the process list**: they are written to the Keychain through the standard input of `security` (keys longer than about 4000 bytes excepted). The documents now say plainly that programs running as you, the model's commands included, can read a saved key.
- **Documents** brought up to date with the code, with checks for broken heading links and removed features.

## 1.4.8

Agent image reading (local & SSH), multi-image viewing, and Claude-style visual tool thumbnails:

- **Agent image reading across all toolsets & protocols**: added a built-in `view_image` tool (accepts a single `path` or a `paths` array of up to 8 images per call, runs in parallel, and auto-syncs into existing sessions), upgraded `read_file` to auto-detect and visually return PNG/JPEG/GIF/WebP images (passing compact images under `1568px` / `1 MB` through losslessly while automatically downscaling oversized high-DPI/4K images in pure Rust to `1568px` longest edge with adaptive PNG/JPEG compression and reporting original `orig_w×orig_h` dimensions), and passed MCP `image` tool-result parts straight through. `Entry::ToolResult` carries optional `images` (backwards-compatible with existing `.jsonl` histories), serializes natively across Anthropic Messages (`tool_result.content` image blocks), OpenAI Responses (`function_call_output.output` `input_image` parts), Gemini (`inlineData` follow-up turn), and OpenAI Chat Completions (`image_url` follow-up user turn), caps in-flight historical tool images to the 12 most recent / 12 MB base64 (replacing older ones with text placeholders to prevent HTTP 413 payload blowups before compaction), and strips all images cleanly when switching to a text-only model (`images = false`).
- **Claude-style image strip & multi-image lightbox in the transcript**: tool steps now read as `Viewing …` / `Viewed plot.png` / `Viewed 3 images`; collapsed tool groups display a compact thumbnail strip directly beneath the summary row (single showcase card for 1 image, horizontal filmstrip of up to 6 thumbnails + `+N` overflow tile for multi-image batches) so you can immediately see what the Agent inspected without expanding steps. Clicking any thumbnail opens a multi-image lightbox with `←` / `→` arrow & keyboard navigation, a clickable filmstrip, and a quick *Open* button to jump straight into the File Pane.
- **Raised session tree nesting depth to 5 levels**: expanded `MAX_DEPTH` from 2 (3 levels) to 4 (5 levels total: depth 0 root through depth 4 leaf) across `spawn_session`, `reparent_session`, and prompt/tool guidance.

## 1.4.7

Gemini leaked `<ctrlN>` control-token hotfix, stream stall hardening, and streaming fade-in fix:

- **Stopped Gemini `<ctrlN>` (e.g. `<ctrl46>`) snowball loops & cleaned poisoned history**: `GeminiParser` now buffers split `<ctrlN>` prefixes across SSE chunk boundaries, strips leaked trailing `<ctrlN>` tokens at part/turn boundaries (preserving legitimate mid-prose mentions verbatim), and breaks out cleanly as `EndTurn`/`ToolUse` as soon as 3 consecutive `<ctrlN>` tokens arrive—ending the turn immediately with the clean prose intact instead of burning thousands of tokens forever. `model_parts` also scrubs leaked trailing `<ctrlN>` runs (including truncated `<ctrl...` tails from interrupted turns) when replaying history to Gemini, immediately curing already-poisoned sessions without altering stored `.jsonl` files.
- **Prevented pure-whitespace streams from extending `stream_idle` indefinitely**: `stream_reply` in `src/agent.rs` now only resets the mid-stream idle deadline on updates that contain non-whitespace text/thinking, tool arguments, tool calls, or completion.
- **Fixed trailing-character flashing during streaming (`ui.jsx`)**: `fadeInTail` now subtracts skipped whitespace/KaTeX/SVG node lengths from its character budget instead of spilling that count onto earlier visible text, and `updateMarkdownBlocks` skips fade-in replay when only trailing whitespace grew.

## 1.4.6

Markdown table wrapping, dense 3-column wide-table support, and centering fix:

- **Fixed long inline code clipping table columns**: replaced `white-space: nowrap` on `.markdown :is(th, td) code` with `white-space: normal; overflow-wrap: break-word;` so multi-word shell commands inside table cells wrap cleanly at spaces instead of pushing trailing columns past the right edge, while keeping `word-break: normal` on `.markdown table` so numbers, units, and words stay intact.
- **Dense 3-column wide-table breakout & container centering fix**: lowered `isWideTable()`'s minimum column threshold from 4 to 3 (sampling up to 20 rows and measuring Markdown link labels instead of hidden URLs) so dense 3-column tables (e.g., command/result summaries) expand symmetrically on wide viewports; removed the duplicate `.transcript-inner .markdown { max-width: 678px; }` rule in `app.css` that previously overrode the `@container transcript` 732 px centering baseline, and scoped `.table-wrap.wide` breakout to top-level reply Markdown blocks so nested cards never overflow.
- **Subtle horizontal scroll cue on overflowing tables**: gave `:where(.markdown .table-wrap)::-webkit-scrollbar-thumb` a faint default thumb tint so tables that genuinely require horizontal scrolling on narrow viewports stay visibly scrollable instead of looking silently truncated.

## 1.4.5

Web Share blank-screen hotfix and adaptive wide Markdown tables:

- **Fixed Web Share blank screen (`ReferenceError: webVisitor is not defined`)**: restored the `webVisitor` store selector in `Sidebar.jsx` that was accidentally removed in `1.4.3`, fixing the runtime crash that caused authenticated Web Share browser sessions to render a blank dark screen on load.
- **Adaptive wide Markdown tables & no mid-word cell splitting**: wrapped Markdown tables in `.table-wrap` (`marked` `renderer.table`), overrode inherited `word-break: break-word` inside table cells (`word-break: normal` + `white-space: nowrap` on inline `<code>` pills) so numbers, units, and words no longer split mid-token, switched table header backgrounds to theme-aware `var(--surface)` with hairline borders, and used CSS container queries (`@container transcript`) so wide multi-column tables automatically expand symmetrically up to `min(1120px, 100cqi - 96px)` when viewport space allows while compact tables stay flush-left with the 690 px prose column and narrow panes scroll smoothly inside `.table-wrap`.

## 1.4.4

End-to-end performance optimization, smooth scroll anchoring during streaming, SSH tunnel speedups, and Markdown inline-code fix:

- **Eliminated background event storms & head-of-line blocking**: switching sessions now unsubscribes inactive sessions via `session.close` (keeping an LRU cache with `since_seq` incremental re-open so switching back is instant without re-transferring megabytes), guards remote `session.close` when multiple local clients watch the same session, skips JSON serialization in `irisd` when no client is watching, batches high-frequency `session` events in the Electron main process (16 ms) and `flushEvents`, and runs read/query RPCs (`usage.get`, `files.*`, `git.branch`, `commands.list`, `providers.discover`, cold `session.open`, etc.) concurrently off the serial client loop.
- **Instant Usage page & lighter session snapshots**: added incremental tail-read caching for `usage.jsonl` (handling external CLI appends and truncation), cached local session `.info.json` listings in `Hub`, throttled routine `updated`-only `.info.json` disk writes, stripped unused protocol `Block.raw` blobs and clamped `tool_result.output` to the 8K UI display cap in `Live` snapshots, and switched `remote.rs` to zero-copy `RawValue` passthrough for `session` events and `session.open` `live` payloads.
- **Faster SSH tunnels & reconnects**: enabled SSH `-C` compression on long-lived `irisd attach` tunnels, fixed `deploy_web`'s gzip-timestamp checksum bug (replacing it with a cached deterministic content digest so web assets are no longer re-archived and re-uploaded on every connect), cached local `irisd` binary checksums, skipped redundant deploy probes on reconnect, and limited post-reconnect re-open to only the active session.
- **Smooth scrolling during streaming & responsive typing**: rewrote transcript scroll anchoring so gentle upward trackpad scrolls never snap back to the bottom within 24 px, streaming tokens at the bottom never touch `scrollTop` while reading history, and above-viewport virtual row expansions compensate synchronously via `offsetTop` without stale RAF bookmarks; split `SessionView` into `SessionTranscript` and `SessionDock`, partitioned `transcripts` and `presence` store subscriptions, adopted native CSS `field-sizing: content` for the composer, replaced `.transcript`'s full-viewport `mask-image` with lightweight edge overlays, stopped idle `SessionMap` RAF loops, and split committed vs. live reply memoization in `Conversation` / `VirtualHistory`.
- **Fixed Markdown `~` before backtick misalignment**: patched `marked`'s GFM `inlineText` rule (`^([`~]+|[^`~])` → `` ^(`+|~+|[^`~]) ``) so constructs like `` ~`42 ms` 加速 **`2.0x`** `` no longer swallow the opening backtick and invert subsequent inline code spans and bold formatting in both static and streaming renders.

## 1.4.3

Simplified UI and daemon by removing *Requests* and per-session *All | Mine* filtering:

- **Removed *Requests* feature**: removed the *Requests* sidebar view, canvas/drawer, daemon state machine (`requests.*` RPCs), `track_request` / `resolve_request` tools, and `# Async Requests` prompt section. Existing session transcripts remain fully readable.
- **Removed per-session *All | Mine* filter**: removed the header *All | Mine* toggle, collapsed-turn bands, and `for_users` attribution plumbing so every session renders one straightforward shared timeline. *Side Chat* (`Ask` and host-wide `Team` chat) and *Web Share* remain intact.

## 1.4.2

Streaming stall protection, connection hygiene, and cleaner message action rows:

- **Faster recovery from stalled model requests & SSE keepalive immunity**: replaced the single 5-minute idle timer with progress-based phased deadlines (`first_token_timeout_ms` and `stream_idle_timeout_ms`, configurable under `[limits]`). Standard turns now detect first-token stalls in **45 s** (doubling on retries up to `idle_timeout_ms`), heavy streamed-thinking turns in **75 s**, while heavy hidden-reasoning models retain the full `idle_timeout_ms` ceiling; once output starts, mid-stream stalls trigger in **45 s** (or **90 s** under heavy thinking). SSE `: keepalive` comments, `event: ping`, and empty `message_start` frames no longer reset the stall timer.
- **TCP keepalive, idle pool hygiene & fresh retry sockets**: enabled 15 s TCP keepalive and 30 s idle pool expiration on outbound HTTP clients, and rebuilt the HTTP client on transient retry so retried requests always open a fresh TCP/TLS connection instead of reusing a wedged socket.
- **Prevent zero-token aborted frames from zeroing context usage**: `AnthropicParser` and `Agent` now ignore all-zero usage records from aborted `message_start` frames so context window meters and `usage.jsonl` stay accurate.
- **Cleaner message footers & aligned action icons**: removed the inline *Ask aside* text button below user bubbles and assistant replies (the topbar *Side Chat* button remains), and unified `.user-actions` / `.turn-action` / `.code-copy` alignment (`26×26` centered square icons flush with the bubble edge).

## 1.4.1

Hotfix for Web Share auto-restore, Requests noise/GC & Map-style cards, and canvas layout polish:

- **Strict human-only `Requests` discipline & auto garbage collection**: separated programmatic Agent-to-Agent messages (`send_session`, spawn prompts, cron wakes, update restarts) from genuine human sends so internal check-ins never spawn spurious Requests; restricted new Request creation to root/orchestrator sessions with concise Map-card-style plain-text titles (markdown stripped, preferring delegated child titles over raw prompts, never pasting truncated raw markdown into summaries); added automatic GC removing cancelled requests, requests for deleted/archived sessions, and stale completed history; and tightened `# Async Requests` instructions in the system prompt and tool schemas.
- **Cleaner Map-style `Requests` cards & Markdown detail drawer**: removed 2-line description clutter from *Requests* canvas cards (`PH = 86`, `RH = 92`) so cards match the crisp 2-row *Map* aesthetic, and rendered detail-drawer summaries with `<Markdown>` (opening cleanly on click).
- **Reliable Web Share auto-restore across updates**: set `FD_CLOEXEC` on dual-stack Web Share listener sockets so detached update-surviving background commands never inherit the listening port, added transient `Address in use` retry backoff (up to 4s) in `auto_restore` while an older `irisd` finishes releasing the port, and set `COPYFILE_DISABLE=1` when packaging the web bundle for SSH hosts.
- **Strip `#token=` from URL bar on revisit**: `web-bridge.js` now clears any `#token=` hash immediately on SPA load even when a visitor already holds an active session cookie.
- **Requests & Map canvas layout fixes**: fixed `.map-stage` losing its centered transform (snapping to top-left under the topbar) when switching from an empty host/filter back to a populated graph in both *Requests* and *Session Map*; fixed `.person-node` vertical clipping; added collapsed-sidebar & mobile spacing offsets for floating toolbars; and unified `.tree-dot.running` to `--signal` blue.

## 1.4.0

Multi-user async collaboration (`Requests`, `All | Mine`, `Side Chat`), update-surviving background tasks, live model list sync, root tree reparenting, and native HTTP Web Share transfers:

- **Multi-user `Requests` canvas & truthful state machine**: added the **Requests** view below **Map** in the sidebar with a unified Map-style pan/zoom canvas for both *Mine* and *Everyone* (person root nodes with rainbow accent for yourself, Bézier flow edges, clean slide-over detail drawer, and `Open in chat ↗` jump-and-highlight). Backed by `~/.iris/requests.json` (`track_request` / `resolve_request` + kernel auto-tracking when a turn leaves running background work or child sessions), real-time status derivation (`Running` / `Paused` with reason & one-click `Resume` / `Done` — no false `Running` states), compaction preservation, and cross-host aggregation (Desktop can switch `All hosts | <Host> | This Mac`; Web Share sees only its own host).
- **Per-user `All | Mine` conversation filter with async attribution**: sessions gain an `All | Mine` toggle in the header. Background commands and spawned child sessions inherit the requesting user so when they finish hours later and wake the main session, those async reply turns carry `for_users` attribution and remain visible in your *Mine* view while unrelated teammates' turns fold into compact expandable bands.
- **Right-pane `Side Chat` (`Ask` + host-wide `Team` chat)**: added a mutually exclusive right pane (also reachable from any message via *Ask aside*). **Ask** is per-session, read-only, and private per user — reusing the session's system/tools/history prefix without blocking or mutating the main timeline. **Team** is a host-wide persisted human-only chat room (`~/.iris/team-chat.json`, 0 tokens, real-time WebSocket/SSH broadcast, `@mention` highlights, unread badges, click-to-jump session links, and accessible from Map / Requests as well).
- **Update-surviving background tasks**: non-interactive background commands now run in detached sessions writing stdout/stderr directly to disk logs and tailed by `irisd`. Ordinary ⌘Q quits still stop local commands, while update restarts (`update-resume.json` / `preserve_tasks`) persist surviving PIDs and start times to `preserved-tasks.json` so the new `irisd` re-adopts live commands cleanly (and reports any that exited during the restart window).
- **Root tree reparenting (`reparent_session`), 3-level tree cap & 32 concurrency**: root sessions can reorganize their tree without stopping running workers via `reparent_session` (strictly enforcing root-only permission, cycle freedom, and max 3 levels: root → leader → worker, `MAX_DEPTH = 2`), with automatic handoff notices to the new leader. Raised per-tree concurrent running limit to 32, added parent lifecycle cleanup guidance in the system prompt, and removed session `description` fields from the UI for cleaner Map cards.
- **Live model updates for existing sessions & better `spawn_session` matching**: adding or editing providers/models now injects a one-time `<available_models_updated>` notice into existing sessions on their next turn without modifying the system prompt prefix (preserving KV-cache). `spawn_session` matches models case-insensitively across all configured providers and lists all available models on mismatch.
- **Native HTTP Web Share file uploads & streaming downloads**: added authenticated `POST /api/files/upload` (up to 50 MB raw binary) and `GET /api/files/download` (streaming with MIME + inline preview support) so browser visitors can attach, download, and preview files and images seamlessly.
- **UI polish**: fixed the double-bordered search input in *Choose models* and *Add an SSH connection* modals, and removed the unused Web *Watch* toggle.

## 1.3.1

Dual-stack IPv6 + IPv4 networking fix for Web Share behind reverse proxies:

- **Dual-stack IPv6 + IPv4 Web Share listener**: Web Share now binds `[::]:<port>` with `IPV6_V6ONLY = 0` (falling back to `0.0.0.0:<port>` on IPv4-only hosts) in both *Address + Port* and *URL* modes, so cluster and container reverse proxies forwarding over IPv6 reach the listener cleanly alongside IPv4 and loopback clients.
- **Reverse-proxy client IP & origin handling**: canonicalizes IPv4-mapped IPv6 peer addresses, trusts `X-Forwarded-For` / `X-Real-IP` from local/private/ULA reverse proxies for per-visitor rate limiting, and allows `Origin` matching the active share's configured `base_url` host when proxies rewrite `Host`.

## 1.3.0

Whole-host Web Share for SSH remote machines, redesigned Schedules panel with host timezone, live file diff counts, and clearing session descriptions:

- **Whole-host Web Share for SSH remote hosts**: share all sessions on any connected SSH host via a single link (`#token=<high-entropy-token>`) directly from the remote `irisd` — the link stays live 24/7 even after you close the Mac app. Visitors enter a display name on the minimal Gate page to redeem an `HttpOnly; SameSite=Lax` cookie (immediately clearing `#token` from the URL bar) and see the full Iris workspace with mobile responsiveness (`< 768px` drawer & vertical Session Map tree) and a read-only *Watch* toggle. Supports two exposure modes: **Address + Port** (fixed port, range, `$ENV_VAR`, or `auto`, with optional self-signed or custom TLS HTTPS) and **URL** (static reverse-proxy origin or generic `publish_command` / `unpublish_command` local hooks).
- **Strong authentication, isolation, and real-time collaborative presence**: unauthenticated requests to non-`/` routes return 401 without serving app assets; invite redemption enforces constant-time comparison and per-IP rate limiting (5 failures / 60s -> 429); WebSocket upgrades enforce same-origin `Origin` checks; web visitors are hard-blocked from sensitive RPCs (`providers.*`, `hosts.*`, `share.*`, `remote.configure`, `shutdown`) with sanitized settings; and web-triggered turns cannot call Agent `share_*` tools at the kernel level. Supports *Lock* (block new visitors while keeping online ones), *Reset link* (rotate token without dropping online visitors), single-visitor *Revoke* (immediate WebSocket 1008 disconnect + cookie invalidation), and *Stop*. Both desktop owner and web visitors share live bidirectional presence (online header popover with jump-to-session, `Alice is typing…` bar, Map node viewer pills, and message sender attribution).
- **Agent sharing tools & sidebar icons**: added `share_status`, `share_start`, and `share_manage` for owner-initiated turns so you can ask the Agent to start/stop/lock/rotate/revoke sharing directly. Added the **Share** sidebar entry below **Map** (desktop only, with live online visitor pill), moved the connected-nodes icon to **Share**, and gave **Map** a dedicated box-node tree icon.
- **Redesigned Schedules panel (V2-A) with host timezone**: simplified the right-sidebar *Schedules* card into compact 3-column rows (`HH:MM` + scheduler host `GMT±H:MM` timezone, clean 2-line title, icon Pause/Resume button) that expand into an inset drawer showing the full prompt, KV schedule summary (`Repeat` / `Next` / `Runs`), and `Run now` / `Pause` / delete actions.
- **Live `+N -M` line change counters**: `Wrote`, `Edited`, and `Patched` rows and work-group headers now display green/red line additions and removals dynamically while tool arguments stream, settling to exact diff counts on completion.
- **`update_session_meta` clears descriptions**: passing `description: ""` now clears an existing session description instead of being ignored.

## 1.2.2

Verbatim provider URLs, autonomous long-running session reliability, Cron fixes, upgraded tool declarations, and automatic remote daemon restarts:

- **Verbatim provider `base_url` & compatible `GET /models`**: request URLs now append each protocol's endpoint path directly to `base_url` without injecting `/v1` or `/v1beta`, fixing custom gateways mounted at bare paths (such as Gemini proxies without `/v1beta`). Saving a model service keeps the typed base prefix (stripping only pasted request paths/queries) without mutating it via probe heuristics; `GET /models` discovery tries `{base_url}/models` first and falls back to versioned/unversioned forms; Anthropic's preset placeholder now shows `https://example.com/v1`. Existing configs with `exact_url` continue to parse cleanly.
- **Sliding-window wake circuit breaker & preserved child reports**: replaced the 20-turn lifetime automatic wake cap (which could silently stall long-running autonomous session trees overnight) with a sliding 60-second window (20 wakes within 60s). Slow autonomous workflows run indefinitely without stalling; if a runaway loop trips the breaker, Iris immediately emits both a conversation notice and an attention alert instead of stalling silently. Unread waking `<session_event>` reports from a child session are merged rather than overwritten when a follow-up notice arrives for the same child.
- **Cron fixes**: fixed a UTF-8 byte-boundary panic in `parse_interval` on non-ASCII inputs; forwarded `crons` live events and host-prefixed `session_id` fields across SSH remote hosts so the right-hand *Schedules* panel updates live for remote sessions; enforced per-session ownership in `cron_delete`; and queued cron fires (`queue = true`) so scheduled runs do not interrupt mid-tool steps when a session is busy.
- **Automatic built-in tool upgrades for older sessions & `delete_session` tool**: opening an existing session created by an older Iris version now appends any newly added built-in tools (such as `update_session_meta`, `delete_session`, and `cron_*`) via an append-only `Tools` record while leaving same-version sessions untouched to preserve prompt caches. Added `delete_session` so an Agent can stop and cascade-delete obsolete descendant sessions (and their cron schedules) within its own tree, rejecting self or out-of-tree ids.
- **Automatic SSH remote daemon update restart & resume**: when connecting to an SSH host whose running `irisd` differs from the newly deployed binary, Iris now replaces it immediately even while sessions are running — atomically writing a remote `update-resume.json` marker with `wait_for_configure: true`, shutting down the older daemon, launching the new one, pushing credentials via `remote.configure`, and then resuming every interrupted remote session with an `<update_restart>` prompt (with updated tool declarations) and a toast notification.

## 1.2.1

Agent-owned scheduled tasks (Cron), automatic session resume after updates, and Agent-facing session renaming:

- **Cron schedules for the Agent**: the Agent can now create recurring or one-style scheduled wake-ups for its own session with `cron_create` (standard 5-field local cron expressions such as `0 */4 * * *`, or intervals like `30m` / `4h` / `1d`), inspect them with `cron_list`, and remove them with `cron_delete`. At each fire the session receives a structured `<cron_event>` prompt and runs the task with its full tool set — for example "every 4 hours call the notify CLI and send a message" works as a natural-language request. Schedules persist in `~/.iris/crons.json`, are evaluated by the local `irisd` scheduler (second granularity), and show as quiet collapsible timeline rows (`Scheduled` + name + task preview, expand for the full prompt).
- **Schedules panel in the right sidebar**: the Conversation details panel gains a *Schedules* card listing each session's tasks with human-readable schedule, next run, run count and last status, plus pause/resume switch, *Run now*, and delete (with confirmation).
- **SSH-host schedules keep running**: cron jobs belong to sessions and are driven by that host's own `irisd`; schedules on SSH hosts continue on the remote machine after the Mac app quits. A normal Cmd+Q stops the local daemon and therefore local schedules, as intended.
- **Automatic session resume after an update**: installing an update now writes a resume marker for the sessions whose turns were running at quit time. The swapped-in app starts a new daemon; on startup it consumes the marker and injects an `<update_restart>` prompt into each interrupted session so the Agent reviews the persisted conversation and continues from where it stopped (pending tool calls are closed and recorded by the restart). The conversation shows an `Updated · Iris x.y.z` timeline row, and the app shows a toast with an *Open* action for the first resumed session. Ordinary Cmd+Q never writes the marker and stays idle.
- Cron parsing is covered by unit tests (aliases, ranges, DST-safe local next-run, leap days, POSIX DOM/DOW semantics) and end-to-end daemon tests cover Agent-created fires, RPC management, session scoping, cascade cleanup, and the update marker/restart cycle.

## 1.2.0

First-class Session Trees, Session Map, cross-model delegation, and streaming Gemini tool arguments:

- **Unified Session Trees (replacing Subagents, Agent Types, and Ultracode)**: every delegated task is now a first-class, persisted `Session` linked by `parent_id`, surviving restarts with its full conversation history and composer. Removed `AgentTabs`, read-only subagent views, `agent_types`, and the `Ultracode` switch.
- **Multi-level nesting & cross-provider / cross-model delegation**: child sessions can nest up to depth 4 (up to 12 running child sessions per tree) and run on any configured provider/model/effort via `spawn_session`, `send_session`, `stop_session`, and `list_sessions`. Available configured models are injected into the system prompt so agents can pick models directly.
- **Session Map**: added the **Map** button (`⌘⇧M`) below **+ New** in the sidebar, with a clean Perfetto-style damped pan/zoom canvas (`Current` / `All` scopes, Bezier edges, hover actions for `+ Spawn`, `Fork`, `Edit`, `Stop`, `Remove`, and rainbow-accented Command Sheets for spawning/forking and editing title & description). Sidebar lists root sessions only, with aggregated subtree status dots and branch counts.
- **Two-phase parent notifications & quiet timeline**: stepping into a child session as a human records a passive status notice to its direct parent while the child works, then merges your message and the child's latest reply into a single waking report once the child settles. Manual Map spawns, stops, and cascading subtree removals notify the direct parent as well. Inter-session spawn and report events render as borderless, collapsible single-line timeline rows (`Spawned` / `From` + `Open ↗`) showing the full message when expanded, with breadcrumb navigation (`Root › Parent › Current`) and `Edit` / `Map` actions in the header.
- **Gemini streaming tool arguments**: enabled `streamFunctionCallArguments: true` for Gemini endpoints that support it (such as Vertex/custom endpoints) and incrementally streamed `partialArgs` into `Update::ToolArgs` so file edits and creations stream live.
- **macOS Tahoe titlebar spacing**: moved the sidebar collapse button away from the top-left traffic lights and widened `.main-head.no-sidebar` padding so controls no longer crowd the window buttons.

## 1.1.3

Polish, Keychain, composer flicker and Gemini protocol fixes:

- Keychain: adding, renaming or deleting model services no longer triggers repeated Keychain authorization prompts. Production delete now goes through `/usr/bin/security` (instead of `SecKeychain::find_generic_password`), new writes replace any legacy item with a clean `-A` ACL and write the migration marker immediately, reads distinguish missing items (`exit 44`) without falling back to the C API, and an in-process cache plus single-pass settings lookup avoids redundant Keychain access.
- Composer flicker: typing in the message box no longer flickers the window. Draft updates subscribe per draft key instead of notifying the whole app store, textarea auto-sizing avoids collapsing to `height: auto` on every keystroke (preventing full flex reflows of the masked transcript above), `@` mention caret tracking only runs when needed, and the Ultracode rainbow text runs on its own compositing layer.
- Update progress card: aligned horizontally with the message input box (`.composer-box`) and kept non-blocking (`pointer-events: none`) at 14px type.
- Gemini protocol: separated `functionResponse` parts from plain user text (such as background task news or steers) into distinct `user` turns so Gemini does not reject mixed trailing turns with `400: Requests ending with a model turn are not supported.`; omitted empty `tools` / `systemInstruction`; defaulted missing tool `args` to `{}`; ignored `FINISH_REASON_UNSPECIFIED`; and preserved `exact_url = true` when saving an existing provider whose `base_url` did not change.
- Cleanup: removed pre-1.0 development compatibility fields (`default_mode` and `reasoning`) from configuration loading.

## 1.1.2

Urgent fixes after 1.1.1:

- Keychain: quitting and reopening Iris no longer asks for the keychain password again. The 1.1.1 migration rewrote the legacy item in place with `-U -A`, which kept its old per-binary ACL, so the new ad-hoc `irisd` was still blocked. 1.1.2 reads the key through Apple's stable, code-signed `/usr/bin/security` binary (whose trust survives Iris updates) and recreates the item once with a genuinely open ACL — delete then `add-generic-password -A`, tracked by a per-account marker. The first launch of 1.1.2 may show one final authorization prompt for the old item; choose **Always Allow**, after which restarts and updates stop asking.
- Ultracode: the on state now colors the letters themselves with the Iris rainbow (a slowly shifting gradient clipped to the text) instead of a flowing rainbow block.

## 1.1.1

A small feedback release from using 1.1.0:

- Numbered and bulleted lists in the composer now indent and continue correctly. The list typing helper referenced an `INDENT` constant that was never defined (broken since 1.0.0, with no test coverage); typing `1. ` used to throw and break auto-indent. Added direct unit tests for continuation, nesting and auto-indent.
- The Ultracode switch no longer repeats "Ultracode" in the model button's status chip; its on state is now an animated Iris-rainbow pill, and the lightning icon is removed.
- Background updates show a progress card with the download percentage (the updater already reported progress; the interface now draws it).
- Keychain access no longer asks for permission after every update. Provider keys are written with an open access list (the `security -A` equivalent) and existing items are migrated once on read, so a new ad-hoc-signed `irisd` no longer triggers the keychain dialog per release. The first launch of 1.1.1 may still ask once for the old item; after migration it stops.

## 1.1.0

A polish and agent-quality release, informed by a close read of Claude Code's leaked 2.1.88 source and the local 2.1.331 install. The Mac app stays the focus; no hooks, SDK or plugin platform in this round.

- The Effort menu closes as soon as you pick a level; Speed picks close it too.
- Ultracode is now a standalone switch in the composer bar, beside the model button, instead of a row at the bottom of the Effort submenu.
- The built-in slash menu keeps only `/goal` and `/compact`. New conversation, model services, context details and key help all have their own buttons or pages. Your own commands and skills — including `.claude/commands` and `.claude/skills` — stay in the `/` menu.
- A running subagent tab now has a stop button right on the tab; the close × appears once the subagent has ended.
- New built-in `grep_files` (regular-expression content search) and `glob_files` (glob file lookup) tools return `path:line` results, skip hidden and dependency directories, and run in the kernel — the agent no longer recommends `rg` on machines that do not have it, and the system prompt probes what search is available.
- New built-in `review` subagent type: an independent read-only checker for a finished change that runs the checks itself and ends its report with exactly `VERDICT: PASS` or `VERDICT: FAIL`; the spawn guidance asks for it before reporting substantial changes.
- The system prompt gains the work-discipline rules (do not widen the task, report failures faithfully, run independent calls in parallel, cite `path:line`), and subagents get a report contract that asks for absolute paths.
- Relevant skills are surfaced as a short per-turn hint (English words plus Chinese bigram matching) instead of relying on the model to pick from the whole list.
- Compaction is more robust: automatic compaction backs off after three consecutive failures for the session (manual `/compact` still works and clears the counter), and old tool results are cut harder than recent ones in the compaction input.

## 1.0.0

The first release: a coding agent for this Mac and your SSH hosts, with a Rust kernel and the `irisd`
daemon under a thin Mac app. It talks to model services directly.

- Four protocols: Anthropic Messages, OpenAI Responses, OpenAI Chat Completions and Gemini, through any
  compatible service. Each model has its own context window, output limit, effort levels (low to max),
  images and, where the service sells it, Fast and Ultrafast.
- Enter steers the reply being written, Tab queues, Esc stops the turn. A command being waited on moves to
  the background instead of being killed, and the model is told.
- Background tasks: commands that outlive their call are listed beside the conversation. The model is told
  when one ends, prints what it watches for, has been quiet too long, or is stopped by you, and starts a turn
  of its own for it instead of polling.
- Subagents run in the background (general, explore, fork and types from `.claude/agents` or
  `.iris/agents`), each in a tab of its own; their reports carry none of your authority. Ultracode makes
  the model use them readily.
- Going back to any message, with or without the files Iris changed; forking; compaction; `/goal`; `!`
  commands; custom `/` commands, skills and MCP servers.
- SSH hosts: conversations run on the host and go on when the app quits.
- Usage by model and day, context use, TTFT, cache hits and token totals.
- Check for Updates in the Iris menu, and a check every six hours, from GitHub Releases.
