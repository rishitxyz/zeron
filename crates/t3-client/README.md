# Zeron T3 client

This Rust crate speaks directly to a local T3 Code server. It runs independently of Zeron's desktop UI and engine. Tested with T3 Code `v0.1.17-nightly.20261218.6399`, orchestration protocol 2.

## Try it

With T3 Code running and `t3` on PATH, run these from the repository root. The first command prints counts and reads a conversation if the current directory belongs to a T3 project. The other two print project and thread names or message contents.

```sh
cargo run -p zeron-t3-client --example inspect
cargo run -p zeron-t3-client --example inspect -- list
cargo run -p zeron-t3-client --example inspect -- show THREAD_ID
```

The example requests read-only access. It uses `T3CODE_HOME` or the default `~/.t3`. It never starts a server or sends a message.

## Use from Rust

- `Client::local(base, Access::ReadOnly)` reads the port from the local server's runtime file and calls the installed T3 CLI to issue a five-minute session. Use `Access::Operate` to send messages, interrupt runs, and answer approvals. If you already have a scoped bearer, use `Client::connect(port, bearer)` instead. The client exchanges the bearer for a short-lived WebSocket ticket.
- `workspace()` returns the live shell snapshot. Check `Project::archived_at` before displaying projects. Use `archived_threads()` for the complete archive, which T3 loads separately. `thread(id)` reads a conversation once. `watch_thread(id)` returns history and a subscription together, so events that arrive during rendering stay queued. Drop the subscription to stop listening.
- Register an existing folder with `add_project`. Use `rename_project` and `set_project_model` to update its name and model default. Use `rename_thread` for chat titles. Both `archive_project` and `archive_thread` take a boolean. Pass `false` to restore.
- `watch_workspace()` and `watch_providers()` each return an initial snapshot and a stream. Apply workspace updates with `update(&mut workspace)`. Replace the model catalog with each provider update, including the results of startup discovery.
- Call `create_thread` with a provider instance and model supported by the server. It creates an approval-required thread. Open the subscription before calling `send` on an idle thread. Match the returned message ID to `Run::user_message_id`. A successful send means T3 accepted the command. Completion comes through a run update. Use `send_with` to select a model or queue a follow-up behind an active run.
- Replace messages by ID as text arrives. Match the approval prompt's request ID to a pending runtime request before offering a decision. Call `respond` only after a user decision. Use the exact run ID with `interrupt`.
- Match `History::inputs` and `Event::Input` to pending `user_input` requests by ID. Pass the current request and a map keyed by question ID to `answer`. Preserve exact option values, falling back to labels when no value is supplied. Multiple selections use arrays.
- Merge `History::activities` and `Event::Activity` by item ID. Group messages and activities by run ID and order them by ordinal. For omitted output, call `tool_output(thread, item)` on demand. Use `turn_diff(thread, turn)` for ready checkpoints on completed, interrupted or cancelled runs. Failed runs can have file counts without a readable patch.
- Call `upload_files` at send time, then pass its result to `send_attached`. Sent files appear in `Message::attachments`. Fetch image bytes by attachment ID with `attachment_image`.
- On a disconnect or subscription error, reconnect and load a fresh snapshot. A timed-out write may already have succeeded. Check history before retrying.

The client targets local IPv4 loopback and full thread snapshots. Remote pairing and automatic reconnection are outside this crate. The [T3 protocol](https://github.com/pingdotgg/t3code/blob/v0.1.17-nightly.20261218.6399/packages/contracts/src/orchestrationV2.ts) can change between releases.

## Verify

```sh
cargo test -p zeron-t3-client
cargo test -p zeron-t3-client --test live -- --ignored
```

The second command runs the [conversation test](tests/live.rs) on Unix with `t3` and Python 3 on PATH. It starts a real T3 server with temporary storage and a [scripted Codex provider](tests/codex.py). The test exercises project and thread management, uploads a file and an image, checks tool activity and a streamed reply, declines an approval, answers two questions and interrupts a turn. It also reads history from a new read-only connection and verifies T3 refuses writes. Python is only used by this test.
