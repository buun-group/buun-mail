# Desktop shell source

The Rust side of the app. Commands are thin; the mailbox sits on the routing file and the local store, and every message comes in through `ingest`.

## Standards

Code here follows:
- [Code organisation](../../../../.standards/docs/standards/core/code-organisation.md) - commands parse and answer, nothing more
- [Error handling](../../../../.standards/docs/standards/core/error-handling.md) - `LoadError` names the message or rule at fault

## Contents

| Path | Purpose |
|---|---|
| `main.rs` | The binary; calls `run` |
| `agent/` | The MCP server agents connect to: `settings` (on, port, token in `agent.json`), `protocol`, `tools`, `server` (local only, token, no web origins), `state` |
| `lib.rs` | Builds the app: plugins, the mailbox as state, the commands |
| `sync/` | Collecting mail from Buun Mail Gateways, event-driven. [Its README](sync/README.md) |
| `oauth/` | Signing in to a service from the app (OAuth 2.1 for installed apps), shared by dissolve.email and CryptFlare. [Its README](oauth/README.md) |
| `dissolve/` | dissolve.email's inboxes as a workspace, and its agent identities. [Its README](dissolve/README.md) |
| `cryptflare/` | Saving dissolve.email agent identities to a CryptFlare workspace automatically. [Its README](cryptflare/README.md) |
| `send/` | Sending through Resend or a mail server: `resend` and `smtp` (each says whether a failed message certainly did not go or may have), `settings` (`senders.json`, readable by you only), `service` (which sender covers which domain, sending a draft threaded, keeping a copy in Sent; a copy that fails never makes a sent message look unsent) |
| `later/` | Messages scheduled to go later, and reminders. A message is marked as being sent, on disk, before it is handed over, and one that may have gone waits for you |
| `one_click.rs` | Leaving a mailing list with one POST: https, public addresses only, no redirects |
| `paths.rs` | Where the routing file and the store live on this platform; writes the example routing file on first run; `private_file` and `private_folder`, readable by this user only from creation |
| `ingest.rs` | Parse, route, run the rules on and store one message. Every mail source goes through it; mail from a source that forgets it is kept as it came, tagged `unreadable`, when it cannot be read |
| `mailbox/` | What the UI and agents read and change: `read` (lists, search, activity), `change` (tags, moves, read state), `rules` (an agent's rule may only file mail), `import`, `export` (attachments to open go in a private folder, marked as downloaded); every change logged with who made it |
| `commands.rs` | The thin Tauri commands |
| `events.rs` | What the Rust side tells the UI unasked: `mail-arrived` |
| `dto.rs` | The shapes sent to the UI, mirrored in `ui/src/api/types.ts` |
| `error.rs` | `AppError`, sent to the UI as its message |
