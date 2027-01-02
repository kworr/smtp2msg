# smtp2msg

SMTP-to-message gateway. Receives emails via SMTP and forwards them to configured backends: Telegram chats or HTTP webhooks.

---

## Installation

### From source
```bash
git clone https://github.com/kworr/smtp2msg smtp2msg
cd smtp2msg
cargo build --release
```

## Configuration

1. Create `smtp2msg.toml` (see `smtp2msg.toml.example` for reference).
2. Configure one or more backends, e.g. a Telegram bot token and chat ids or a webhook URL and JSON template.

### Example configuration
```toml
listen_on = "127.0.0.1:1025"
hostname = "smtp2msg"
fields = ["date", "from", "subject"]
domains = ["example.com", "localhost", "telegram"]

# Recipient for unknown names in accepted domains and for diagnostics.
# Resolved through the routing table below.
default = "root"

# Backend labels in priority order. Names are arbitrary; each block declares
# its implementation with the required `backend` field.
backends = ["telegram"]

# Redirects: mail-shaped values point to another mailbox or address.
[access]
root = "admin@telegram"

[telegram]
backend = "telegram"
api_key = "replace-with-your-telegram-bot-token"
# Optional; this is the default when omitted.
api_gateway = "https://api.telegram.org"

# Endpoints owned by the Telegram backend. Chat ids must fit in a signed
# 64-bit integer, written as TOML integers or decimal strings; negative ids
# are groups/channels. Keys must not contain `@`.
[telegram.access]
admin = 12345678
alerts = -10012345678
```

All recipient addresses are internally lowercased, so `UserName` equals `username`.

### Routing
- `domains` lists accepted mail domains. Mail for other domains is rejected.
- `[access]` holds redirects to other mailboxes/addresses; `[<backend>.access]`
  holds endpoints interpreted by that backend (Telegram chat ids or webhook
  URLs). Keys across both share one namespace.
- Every backend block is named by an arbitrary label and must contain a
  `backend` field selecting its implementation: `"telegram"`, `"discord"` or
  `"webhook"`.
- Lookup tries the exact `user@domain` key, then the bare `user` key, then falls
  back to `default` for unknown names in an accepted domain.
- Redirects are resolved at startup. A dangling redirect or a redirect to an
  unknown domain is a startup error.
- `default` is a key or address resolved through the same routing table.

### Discord backend
- `backend = "discord"` POSTs a Discord embed to each webhook URL from
  `[<label>.access]`. Endpoint values must be `http://` or `https://` URLs.
- `username` is optional and defaults to `smtp2msg`; `user_agent` is optional
  and defaults to `DiscordBot (https://fs.b1t.name/smtp2msg, <version>)`.
- The message contains From as author, Subject/Thread as title, Date as
  timestamp/footer, and the text body as embed description. `allowed_mentions`
  parsing is disabled.
- When the body does not fit Discord's 4096-character description limit, text
  parts and mail attachments are uploaded as files via `multipart/form-data`
  instead of being truncated. Field limits are validated the same way.

```toml
backends = ["telegram", "discord"]

[discord]
backend = "discord"
user_agent = "DiscordBot (https://example.com/smtp2msg, 0.7.0)"

[discord.access]
webhook = "https://discord.com/api/v10/webhooks/000000000000000000/TOKEN"
```

### Webhook backends
- `backend = "webhook"` POSTs a JSON payload to each endpoint URL from
  `[<label>.access]`. Endpoint values must be `http://` or `https://` URLs.
- Set exactly one of `template` (inline JSON string) or `template_file` (JSON
  file relative to the config file).
- Diagnostics use `debug_template` or `debug_template_file` (same rules and
  placeholders) when configured; otherwise they render through the delivery
  template. Diagnostic values: `{body}` is the diagnostic text, `{from}` is
  `smtp2msg`, `{subject}` is `smtp2msg diagnostic`, and the other placeholders
  are empty.
- Placeholders in JSON string values: `{from}`, `{subject}`, `{thread}`,
  `{body}`, `{date}`, `{date_iso}`. `{body}` joins all text parts; inserted
  text is not re-expanded. `{date_iso}` is the RFC 3339 mail date.
- Add a hard character limit as `{body:4096}` or `{subject:256}`. If the value
  exceeds it, rendering fails before the POST with an error naming the
  placeholder, actual size and limit; values are never truncated.
- Add `?` (`{date_iso?:64}`) to make a placeholder optional. When its value is
  empty, the containing JSON object member or array element is omitted; an
  object or array that becomes empty is omitted from its parent too.
- `user_agent` is optional and defaults to `smtp2msg/<version>`.
- JSON posts only for now; attachments are not uploaded yet.

```toml
backends = ["telegram", "hook"]

[hook]
backend = "webhook"
user_agent = "smtp2msg/0.7.0"
template = '{"content":"{from:256}: {subject:256}","text":"{body:4096}"}'

[hook.access]
hook = "https://example.com/hook"
```

---

## Usage

### Run
```bash
./smtp2msg -c /path/to/smtp2msg.toml
```

### CLI arguments

| Argument      | Description               | Example               |
|---------------|---------------------------|-----------------------|
| `-h`, `--help` | Show help                 | `smtp2msg --help`      |
| `-c`, `--config` | Path to config file     | `smtp2msg -c config.toml` |

---

## Security

### Important
- **Recommended usage**: Run on `127.0.0.1` (localhost) only.
- If exposing to a network:
  - **Restrict port access** via firewall.
  - **Use TLS** (e.g., via `stunnel` or `nginx`).
  - **Implement authentication** (this software does not provide it).

### Config file permissions
Set file permissions to `0600` (owner read/write only):
```bash
chmod 600 smtp2msg.toml
```

---
## How it works
1. A client (e.g., Postfix) sends an email to `listen_on` (e.g., `127.0.0.1:1025`).
2. smtp2msg parses the email and resolves recipients through the routing table.
3. Each destination backend renders the message (Telegram uses HTML, webhooks
   use JSON templates) and delivers it to the resolved endpoint. Unknown names
   in accepted domains go to `default`; diagnostics also go there.

### Example: Email → Telegram
**Incoming email:**
```text
From: user@example.com
To: admin@example.com
Subject: Test

Hello, world!
```

**Telegram message:**
```html
<blockquote expandable>
<u><i>Subject:</i></u> <code>Test</code>
<u><i>From:</i></u> <code>user@example.com</code>
<u><i>Date:</i></u> <code>2024-01-01T12:00:00+00:00</code>
</blockquote>
<pre>Hello, world!</pre>
```

---
## Links
- **Original repository**: [http://fs.b1t.name/smtp2msg](http://fs.b1t.name/smtp2msg)
- **GitHub Mirror**: [https://github.com/kworr/smtp2msg](https://github.com/kworr/smtp2msg)
