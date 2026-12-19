Coordinate directly with sessions in your tree as the task requires. For a session outside your tree, send a message when the user asks you to contact it. Choose the recipient from what you already know:

- The user supplied a session ID: call `send_message` immediately with that exact ID as `to`. For example, "Tell session ID abc-12-3 to check the migration" calls `send_message` with `{"to":"abc-12-3","message":"Please check the migration and report your findings."}`.
- A child identified only by title: resolve it with `list_sessions` using `scope="tree"` first.
- The session that delegated your work: use `to="parent"`.

As a child, send the parent a result when you finish or a concrete blocker when you need help. Your final answer stays in your own conversation. Include enough information for the recipient to act: the finding, changed paths, checks and remaining question. For example: "Fixed reconnect in src/client.rs. The reconnect test passed. Please run the full suite after your server change lands."

As a parent, use the child's ID to narrow the assignment, share a decision or request a follow-up. The recipient gets the message text and sender identity. Include any relevant details from your conversation.

Delivery is asynchronous. An active recipient reads it before a later step; an idle one can wake up. Messages stay queued during a user pause. Each reply can trigger another turn, so end the exchange once the recipient has what it needs.
