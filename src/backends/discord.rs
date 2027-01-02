//! Discord webhook backend: validates Discord limits, renders an embed, and
//! uploads long text parts or mail attachments over multipart/form-data.

use std::{
	io::Cursor,
	sync::Arc,
};

use async_trait::async_trait;
use config::ValueKind;
use serde_json::{
	Map,
	Value as JsonValue,
	json,
};
use stacked_errors::{
	Result,
	StackableErr,
	bail,
};
use ureq::unversioned::multipart::{
	Form,
	Part,
};

use crate::backend::{
	Attachment,
	Backend,
	MailMessage,
	http_agent,
};

const CONTENT_MAX: usize = 2000;
const AUTHOR_MAX: usize = 256;
const TITLE_MAX: usize = 256;
const DESCRIPTION_MAX: usize = 4096;
const EMBED_TOTAL_MAX: usize = 6000;
const FOOTER_MAX: usize = 2048;
const USERNAME_MAX: usize = 80;
const FILES_MAX: usize = 10;

/// Renders a Discord webhook payload and the files to upload with it.
///
/// The full body is inlined only when it fits Discord's description limit.
/// Oversized text parts and mail attachments are returned as files instead of
/// being truncated.
pub fn render_message (message: &MailMessage, username: &str) -> Result<(JsonValue, Vec<Attachment>)> {
	check_length("author.name", &message.from, AUTHOR_MAX)?;
	let subject = message.subject.as_deref().or(message.thread.as_deref());
	if let Some(subject) = subject {
		check_length("title", subject, TITLE_MAX)?;
	}

	if let Some(date) = &message.date {
		check_length("footer.text", date, FOOTER_MAX)?;
	}

	let mut content = message.from.clone();
	if let Some(subject) = subject {
		content.push_str(": ");
		content.push_str(subject);
	}
	check_length("content", &content, CONTENT_MAX)?;

	let metadata_chars = message.from.chars().count()
		+ subject.map(|value| value.chars().count()).unwrap_or(0)
		+ message.date.as_deref().map(|value| value.chars().count()).unwrap_or(0);
	let description_max = DESCRIPTION_MAX.min(EMBED_TOTAL_MAX.saturating_sub(metadata_chars));
	let mut files: Vec<Attachment> = Vec::new();
	let description = match message.text_parts.join("\n\n") {
		body if body.is_empty() => None,
		body if body.chars().count() <= description_max => Some(body),
		_ => match message.text_parts.first() {
			Some(first) if first.chars().count() <= description_max => {
				for part in message.text_parts.iter().skip(1) {
					push_file(&mut files, "Attachment.txt", part.as_bytes().to_vec());
				}
				Some(first.clone())
			},
			_ => {
				for part in &message.text_parts {
					push_file(&mut files, "Attachment.txt", part.as_bytes().to_vec());
				}
				let marker = "(body attached)";
				(marker.chars().count() <= description_max).then(|| marker.into())
			},
		},
	};
	for attachment in &message.attachments {
		push_file(&mut files, &attachment.name, attachment.data.get_ref().clone());
	}
	if files.len() > FILES_MAX {
		bail!("Discord accepts at most {FILES_MAX} files, got {}.", files.len());
	}

	let mut embed = Map::new();
	embed.insert("author".into(), json!({"name": message.from}));
	if let Some(subject) = subject {
		embed.insert("title".into(), json!(subject));
	}
	if let Some(description) = description {
		embed.insert("description".into(), json!(description));
	}
	if let Some(date) = &message.date {
		embed.insert("timestamp".into(), json!(date));
		embed.insert("footer".into(), json!({"text": date}));
	}

	let payload = json!({
		"username": username,
		"content": content,
		"allowed_mentions": {"parse": []},
		"embeds": [JsonValue::Object(embed)],
	});
	Ok((payload, files))
}

fn check_length (field: &str, value: &str, max: usize) -> Result<()> {
	let actual = value.chars().count();
	if actual > max {
		bail!("Discord field {field} exceeds its limit: {actual} characters, max {max}.");
	}
	Ok(())
}

fn push_file (files: &mut Vec<Attachment>, name: &str, data: Vec<u8>) {
	let name = unique_name(files, name);
	files.push(Attachment {
		data: Cursor::new(data),
		name,
	});
}

fn unique_name (files: &[Attachment], name: &str) -> String {
	if !files.iter().any(|file| file.name == name) {
		return name.to_owned();
	}
	let (stem, extension) = match name.rsplit_once('.') {
		Some((stem, extension)) => (stem, format!(".{extension}")),
		None => (name, String::new()),
	};
	let mut index = 2;
	loop {
		let candidate = format!("{stem}-{index}{extension}");
		if !files.iter().any(|file| file.name == candidate) {
			return candidate;
		}
		index += 1;
	}
}

#[derive(Debug)]
pub struct DiscordTransport {
	username: String,
	user_agent: String,
}

impl DiscordTransport {
	/// Creates a DiscordTransport from the `[<label>]` config block.
	pub fn new (settings: &config::Config, label: &str) -> Result<Arc<DiscordTransport>> {
		let username = settings.get_string(&format!("{label}.username"))
			.unwrap_or_else(|_| "smtp2msg".into());
		let username_len = username.chars().count();
		if username_len == 0 || username_len > USERNAME_MAX {
			bail!("Discord username length is {username_len}; expected 1..={USERNAME_MAX} characters.");
		}
		let user_agent = settings.get_string(&format!("{label}.user_agent"))
			.unwrap_or_else(|_| format!("DiscordBot (https://fs.b1t.name/smtp2msg, {})", env!("CARGO_PKG_VERSION")));
		Ok(Arc::new(DiscordTransport { username, user_agent }))
	}

	fn debug_payload (&self, msg: &str) -> Result<JsonValue> {
		check_length("content", msg, CONTENT_MAX)?;
		Ok(json!({
			"username": self.username,
			"content": msg,
			"allowed_mentions": {"parse": []},
		}))
	}

	async fn post_json (&self, url: &str, payload: JsonValue) -> Result<()> {
		let body = serde_json::to_vec(&payload)
			.with_context(|| format!("Failed to serialize Discord payload for {url:?}."))?;
		let url = url.to_owned();
		let user_agent = self.user_agent.clone();
		smol::unblock(move || -> Result<()> {
			http_agent().post(&url)
				.header("User-Agent", user_agent.as_str())
				.header("Content-Type", "application/json")
				.send(body)
				.stack()
				.with_context(|| format!("Discord POST to {url:?} failed."))?;
			Ok(())
		}).await
	}

	async fn post_multipart (&self, url: &str, payload: JsonValue, files: Vec<Attachment>) -> Result<()> {
		let payload = serde_json::to_string(&payload)
			.with_context(|| format!("Failed to serialize Discord payload for {url:?}."))?;
		let files: Vec<(String, Vec<u8>)> = files.into_iter()
			.map(|mut file| (file.name, std::mem::take(file.data.get_mut())))
			.collect();
		let url = url.to_owned();
		let user_agent = self.user_agent.clone();
		smol::unblock(move || -> Result<()> {
			let field_names: Vec<String> = (0..files.len())
				.map(|index| format!("files[{index}]"))
				.collect();
			let mut form = Form::new().text("payload_json", payload.as_str());
			for (index, (name, data)) in files.iter().enumerate() {
				let part = Part::bytes(data.as_slice())
					.file_name(name.as_str())
					.mime_str("application/octet-stream")
					.stack()?;
				form = form.part(field_names[index].as_str(), part);
			}
			http_agent().post(&url)
				.header("User-Agent", user_agent.as_str())
				.send(form)
				.stack()
				.with_context(|| format!("Discord multipart POST to {url:?} failed."))?;
			Ok(())
		}).await
	}
}

#[async_trait]
impl Backend for DiscordTransport {
	async fn debug (&self, to: &str, msg: &str) -> Result<()> {
		self.post_json(to, self.debug_payload(msg)?).await
	}

	async fn deliver (&self, to: &str, message: &MailMessage) -> Result<()> {
		let (payload, files) = render_message(message, &self.username)?;
		if files.is_empty() {
			self.post_json(to, payload).await
		} else {
			self.post_multipart(to, payload, files).await
		}
	}

	fn decode_endpoint (&self, key: &str, value: config::Value) -> Result<String> {
		let url = match value.kind {
			ValueKind::String(url) => url,
			kind => bail!("Discord endpoint {key:?} must be a string URL, got {kind}."),
		};
		if !(url.starts_with("http://") || url.starts_with("https://")) {
			bail!("Discord endpoint {key:?} must be an HTTP(S) URL: {url:?}.");
		}
		Ok(url)
	}
}
