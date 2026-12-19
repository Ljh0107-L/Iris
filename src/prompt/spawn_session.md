Start a persistent child session that works in parallel in the same project. The result gives its session ID and effective settings. The tree supports five levels including the root.

Choose a task with a clear handoff. A broad search across modules, an independent review or a change in a separate set of files can save time. A single lookup or a small edit is usually faster to do here. For a build, test run or server, use `exec_command` directly.

Choose the starting context:

- `fork=false` starts a fresh conversation with your assignment. Use it when you can state the problem in a few sentences or want an independent opinion. For a second review, give the relevant paths, behavior to check and evidence you want back. Let the reviewer form its own hypothesis.
- `fork=true` copies the conversation up to the request that led to this call. Use it when the child needs decisions, traces or examples already in the conversation. Include any findings from this same response in the assignment. Later conversation stays separate.

Both share files immediately. Assign one owner per file and spell out read-only work. For example: "Trace how queued messages survive restart in the inbox module. Read only. Send the parent a reproduction or the test that covers it, with paths and line numbers." For implementation, include the interface to preserve, files to edit, checks to run and what to send back via `send_message`.

Use the configured model IDs. On the same model, omitted settings inherit the parent's preferences. On another model they use that model's defaults. Choose effort for the difficulty of the task and stay within the parent's speed tier. Check the settings in the result.

Keep the ID for follow-ups. Work on your part while the child runs. A message from the child can start your next turn. For another question about the same investigation, send it to that child so it can use its existing context.
