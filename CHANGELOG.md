# Changelog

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
