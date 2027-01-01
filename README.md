# smtp2tg

SMTP-to-Telegram gateway. Receives emails via SMTP and forwards them to Telegram chats.

---

## Installation

### From source
```bash
git clone https://github.com/kworr/smtp2tg
cd smtp2tg
cargo build --release
```

## Configuration

1. Create `smtp2tg.toml` (see `smtp2tg.toml.example` for reference).
2. Get a Telegram Bot Token from [@BotFather](https://t.me/BotFather).
3. Get your chat ID (use [@getidsbot](https://t.me/getidsbot) or debug mode in Telegram client).

### Example configuration
```toml
listen_on = "127.0.0.1:1025"
hostname = "smtp.2.tg"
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
alerts = "alerts@telegram"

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
  `backend` field selecting its implementation: `"telegram"` or `"webhook"`.
- Lookup tries the exact `user@domain` key, then the bare `user` key, then falls
  back to `default` for unknown names in an accepted domain.
- Redirects are resolved at startup. A dangling redirect or a redirect to an
  unknown domain is a startup error.
- `default` is a key or address resolved through the same routing table.

### Webhook backends
- `backend = "webhook"` POSTs a JSON payload to each endpoint URL from
  `[<label>.access]`. Endpoint values must be `http://` or `https://` URLs.
- Set exactly one of `template` (inline JSON string) or `template_file` (JSON
  file relative to the config file, mode `0600`).
- Placeholders in JSON string values: `{from}`, `{subject}`, `{thread}`,
  `{body}`, `{date}`, `{date_iso}`. `{body}` joins all text parts; inserted
  text is not re-expanded. `{date_iso}` is the RFC 3339 mail date.
- `user_agent` is optional and defaults to `smtp2tg/<version>`.
- JSON posts only for now; attachments are not uploaded yet.

```toml
backends = ["telegram", "discord"]

[discord]
backend = "webhook"
user_agent = "DiscordBot (https://example.com/smtp2tg, 0.7.0)"
template_file = "discord.example.json"

[discord.access]
webhook = "https://discord.com/api/v10/webhooks/000000000000000000/TOKEN"
```

---

## Usage

### Run
```bash
./smtp2tg -c /path/to/smtp2tg.toml
```

### CLI arguments

| Argument      | Description               | Example               |
|---------------|---------------------------|-----------------------|
| `-h`, `--help` | Show help                 | `smtp2tg --help`      |
| `-c`, `--config` | Path to config file     | `smtp2tg -c config.toml` |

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
chmod 600 smtp2tg.toml
```

---
## How it works
1. A client (e.g., Postfix) sends an email to `listen_on` (e.g., `127.0.0.1:1025`).
2. smtp2tg parses the email and resolves recipients through the routing table.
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
- **Original repository**: [http://fs.b1t.name/smtp2tg](http://fs.b1t.name/smtp2tg)
- **GitHub Mirror**: [https://github.com/kworr/smtp2tg](https://github.com/kworr/smtp2tg)
