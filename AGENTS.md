# smtp2msg

SMTP gateway that receives mail, parses it, and routes it to configured backends.

## Quick Reference

| What | Value |
|------|-------|
| Language | Rust (edition 2024) |
| Package | `smtp2msg` 0.7.0 |
| Entry point | `src/main.rs` |
| Library | `src/lib.rs` |
| Build | `cargo build` |
| Test | `cargo test --offline` |

## Architecture

SMTP receive and mail parsing live in `mail.rs`; recipient routing lives in `resolve.rs`; delivery transports implement `backend::Backend`. `mail.rs` never names a concrete backend.

| Module | Path | Purpose |
|--------|------|---------|
| Backend contract | `src/backend.rs` | `Backend` trait, `MailMessage`, `Attachment` |
| Backend registry | `src/backends/mod.rs` | Loads configured backend blocks in `backends` order |
| Telegram backend | `src/backends/telegram.rs` | Telegram config, HTML rendering, validation, API delivery |
| Discord backend | `src/backends/discord.rs` | Discord embed rendering, limit validation, JSON/multipart webhook delivery |
| Webhook backend | `src/backends/webhook.rs` | JSON template rendering and HTTP POST delivery |
| Resolver | `src/resolve.rs` | Mailbox parsing, mailbox/endpoint routing, eager resolution |
| Mail server | `src/mail.rs` | `mailin_embedded::Handler`, config routing table, mail parsing |
| CLI/config | `src/main.rs` | Config loading, defaults, permission check, SMTP listener |

### Backend boundary

```rust
#[async_trait]
pub trait Backend: Debug + Send + Sync {
    async fn debug(&self, to: &str, msg: &str) -> Result<()>;
    async fn deliver(&self, to: &str, message: &MailMessage) -> Result<()>;
    fn decode_endpoint(&self, key: &str, value: config::Value) -> Result<String>;
}
```

- `MailMessage` is transport-neutral: selected header fields as booleans, subject/thread/from/date, text parts, attachments.
- `decode_endpoint` lets each backend interpret its own `[<backend>.access]` values.
- `backends::load` dispatches on each block's required `backend` field: `"telegram"`, `"discord"` or `"webhook"`. Block labels are arbitrary.
- `MailServer::with_backends` is the test seam for injecting a recording backend.

## Routing and Config

Global keys:

- `listen_on` (default `127.0.0.1:1025`)
- `hostname` (default `smtp2msg`)
- `fields` (default `["date", "from", "subject"]`)
- `domains` (default `["localhost", <system hostname>]`)
- `default` (required key or address resolved through the routing table)
- `backends` (required non-empty list of backend labels)

Tables:

- `[access]`: redirects; values are strings or arrays of strings pointing at another mailbox/address.
- `[<label>]`: backend block; label is arbitrary, `backend` field selects `telegram`, `discord` or `webhook`.
- `[<label>.access]`: endpoints owned by that backend; keys must not contain `@`.
- `[telegram]`: `api_key` required; `api_gateway` optional, defaults to `https://api.telegram.org`.
- `[discord]`: `username` optional (default `smtp2msg`), `user_agent` optional (default `DiscordBot (https://fs.b1t.name/smtp2msg, <version>)`).
- `[webhook]`: exactly one of `template` (inline JSON string) or `template_file` (JSON path relative to config); optional `debug_template` or `debug_template_file` with the same rules for diagnostics (fallback: delivery template); `user_agent` optional, defaults to `smtp2msg/<version>`.

Lookup for `user@domain`:

1. exact `user@domain` resolved entry
2. bare `user` resolved entry
3. unknown name in an accepted domain -> `default` endpoints
4. domain not in `domains` -> error/reject

Validation at startup:

- keys are lowercased
- duplicate keys across `[access]` and backend access blocks fail
- backend labels and accepted `domains` form the allowed redirect domains
- redirect targets must exist; resolution runs iteratively until no progress, then remaining entries fail
- there is no cycle detection; an unresolved cyclic chain fails as no-progress
- `default` must resolve to a configured mailbox

### Telegram specifics

- Config block `[telegram]`; endpoints in `[telegram.access]`.
- Chat ids must fit in signed 64-bit `i64`, written as TOML integers or decimal strings; values are normalized to decimal strings. Bool/float/non-numeric strings fail at config load.
- `render_message` builds Telegram HTML: `<blockquote expandable>` header fields plus `<pre>` body; HTML special chars escaped; text containing closing `</pre>`/`</code>` is rejected.
- First text part is inlined only when escaped message fits under 4096 bytes; remaining text parts become `Attachment.txt` documents, followed by mail attachments.
- `Backend::debug` wraps text in `<pre>...</pre>` after `validate`.
- API auth is denied on SMTP; TLS config is `SslConfig::None`.

### Discord specifics

- Endpoint values must be `http://` or `https://` URLs.
- Embed: author name = From, title = Subject (or Thread), description = body, timestamp and footer = Date. Content is `From: Subject`. `allowed_mentions` parsing is disabled.
- Limits are checked in Unicode chars: content 2000, author/title 256, description 4096, footer 2048, username 1..=80, at most 10 files. Overflow is an error, never truncation.
- If the joined text parts exceed the description limit, the first part is inlined when it fits and the rest become `Attachment.txt` files; otherwise all text parts become files and the description says `(body attached)`. Mail attachments are uploaded too via `multipart/form-data` with `payload_json` and `files[n]`.
- `Backend::debug` sends a plain JSON content message.

### Webhook specifics

- Endpoint values must be `http://` or `https://` URLs.
- Templates are JSON with placeholders in string values: `{from}`, `{subject}`, `{thread}`, `{body}` (all text parts joined with `\n\n`), `{date}`, `{date_iso}` (both the RFC 3339 mail date). Substitution is single-pass, so inserted text is not re-expanded and unknown placeholders stay literal.
- A placeholder may carry a hard character limit (`{body:4096}`, `{subject:256}`), counted in Unicode chars. Overflow or an invalid limit fails rendering before the POST with an error; values are never truncated.
- An optional placeholder (`{date_iso?:64}`) omits its JSON object member or array element when the value is empty; objects/arrays left empty are omitted from their parent too. `discord.example.json` uses this for `timestamp` and nested `footer.text`.
- Delivery POSTs serialized JSON with `Content-Type: application/json` and the configured `User-Agent` through `ureq` inside `smol::unblock`.
- `debug` POSTs `{"content": msg, "allowed_mentions": {"parse": []}}`.
- Attachments are not uploaded by the webhook backend yet; only JSON payloads are posted.

## Mail Flow

1. `MailServer` implements `mailin_embedded::Handler`; AUTH methods reject, `rcpt` succeeds when `destinations(to)` resolves, `data_start` stores envelope, `data` buffers bytes.
2. `data_end` parses the buffered message, resolves all recipients to distinct endpoints (same backend Arc plus endpoint value deduplicated), extracts text parts and attachments, and calls each endpoint's `Backend::deliver`.
3. On relay failure, `data_end` returns `INTERNAL_ERROR` and sends the error to the `default` endpoints via `Backend::debug`.
4. Missing envelope, empty recipient list, parse/extraction errors become relay errors and produce `INTERNAL_ERROR`.

## Conventions

- Fallible functions return `stacked_errors::Result` and use `.stack()`/`.with_context()`; do not introduce plain `Result<_, E>` variants.
- Config file must have mode `0600`; `main.rs` rejects insecure permissions before parsing.
- `source_file` is injected as a config default for error messages and is not a user setting.
- Code uses tabs.
- Tests are integration tests in `tests/`: `cli.rs`, `mail.rs`, `mail_relay.rs`, `resolve.rs`, `telegram.rs`, `webhook.rs`. One CLI SMTP test is `#[ignore]` due to a port race.

## Gotchas

- `default` is generic routing data, not a Telegram chat id; unknown names in accepted domains fan out to all its endpoints.
- Diagnostics and unknown-recipient fallback use the same `default` endpoints.
- `fields` controls which header labels Telegram renders; `subject` falls back to `thread_name()`.
- Extra text MIME parts are delivered as text attachments by the Telegram backend, not appended to the inline body.
- `discord.example.json` is a sample JSON template for a generic `webhook` backend block (the native `discord` backend does not need a template).
- Webhook attachments are ignored for now; the Telegram and Discord backends upload them.
