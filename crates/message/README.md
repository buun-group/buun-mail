# Message

Reads raw mail into the parts Buun Mail shows: sender, the address it was delivered to, subject, date, a preview and
the readable text. Pure: bytes in, values out, no files and no clock, so every mail source shares it.

## Standards

Code here follows:
- [Type-driven design](../../../../.standards/docs/standards/core/type-driven-design.md) - one `Parsed` value per message, addresses lower case
- [Error handling](../../../../.standards/docs/standards/core/error-handling.md) - `MessageError` says what the message is missing
- [Testing strategy](../../../../.standards/docs/standards/core/testing-strategy.md) - each module tests its own rules

## Contents

| Path | Purpose |
|---|---|
| `src/lib.rs` | The public surface and an example |
| `src/parse.rs` | `parse` (summary for the list), `parse_delivered` (the same with the envelope recipient), `unreadable` (a summary for mail that cannot be read) and `body_text` (text for the reader) |
| `src/content.rs` | The HTML with its pictures inside, up to 32 MiB, and the attachments |
| `src/auth.rs` | `authentication`: whether DMARC passed for the shown sender, read only from the header our own receiver wrote |
| `src/words.rs` | Names and subjects without control, direction or invisible characters |
| `src/recipient.rs` | Who a message was delivered to when no envelope came with it: Delivered-To, X-Original-To, Envelope-To, then To |
| `src/mbox.rs` | `is_mbox` and `split_mbox` for `.mbox` exports |
| `src/id.rs` | `content_id`: SHA-256 of the bytes, so a message is stored once |
| `src/time.rs` | `rfc3339` for the UI |
| `src/error.rs` | `MessageError` |
