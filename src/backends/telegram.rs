//! Telegram backend: configuration, HTML rendering and API delivery.

use std::{
	borrow::Cow,
	io::Cursor,
	sync::{
		Arc,
		LazyLock,
	},
};

use async_trait::async_trait;
use config::ValueKind;
use html_escape::encode_text;
use regex::{
	Regex,
	RegexBuilder,
};
use stacked_errors::{
	Result,
	StackableErr,
	bail,
};
use tgbot::{
	api::Client,
	types::{
		ChatPeerId,
		InputFile,
		InputFileReader,
		InputMediaDocument,
		InputText,
		MediaGroup,
		MediaGroupItem,
		ParseMode::Html,
		SendDocument,
		SendMediaGroup,
		SendMessage,
	},
};

use crate::backend::{
	Attachment,
	Backend,
	MailMessage,
};

pub static RE_CLOSING: LazyLock<Regex> = LazyLock::new(|| {
	RegexBuilder::new(r"</[ \t]*(pre|code)[ \t]*>")
		.case_insensitive(true).build().expect("Invalid closing tag regex")
});

/// Validates text to ensure it doesn't break Telegram's preformatted blocks.
///
/// Escapes HTML special characters to prevent injection.
///
/// # Errors
/// Returns an error if the text contains Telegram closing tags (`</pre>`, `</code>`).
pub fn validate (text: &str) -> Result<Cow<'_, str>> {
	if RE_CLOSING.is_match(text) {
		bail!("Text contains a Telegram closing tag (e.g., </pre>, </code>).");
	}
	Ok(encode_text(text))
}

/// Renders a neutral mail message into Telegram HTML and its extra files.
///
/// The first text part is inlined when it fits into one message. Remaining
/// text parts become `Attachment.txt` documents.
pub fn render_message (message: &MailMessage) -> Result<(String, Vec<Attachment>)> {
	let mut reply = String::with_capacity(256);
	reply.push_str("<blockquote expandable>\n");
	if message.show_subject {
		if let Some(subject) = &message.subject {
			reply.push_str("<u><i>Subject:</i></u> <code>");
			reply.push_str(&validate(subject)?);
			reply.push_str("</code>\n");
		} else if let Some(thread) = &message.thread {
			reply.push_str("<u><i>Thread:</i></u> <code>");
			reply.push_str(&validate(thread)?);
			reply.push_str("</code>\n");
		}
	}
	if message.show_from {
		reply.push_str("<u><i>From:</i></u> <code>");
		reply.push_str(&validate(&message.from)?);
		reply.push_str("</code>\n");
	}
	if message.show_date
		&& let Some(date) = &message.date
	{
		reply.push_str("<u><i>Date:</i></u> <code>");
		reply.push_str(date);
		reply.push_str("</code>\n");
	}
	reply.push_str("</blockquote><pre>");

	let mut body = String::new();
	let mut text_num = 0;
	if let Some(first) = message.text_parts.first() {
		let text = validate(first)?;
		// 6: `</pre>` suffix.
		if text.len() < 4096 - (reply.len() + 6) {
			body = text.into_owned();
			text_num = 1;
		}
	}
	let msg = format!("{reply}{body}</pre>");

	let mut files: Vec<Attachment> = message.text_parts.iter().skip(text_num)
		.map(|part| Attachment {
			data: Cursor::new(part.as_bytes().to_vec()),
			name: "Attachment.txt".into(),
		})
		.collect();
	files.extend(message.attachments.iter().cloned());
	Ok((msg, files))
}

#[derive(Debug)]
pub struct TelegramTransport {
	tg: Client,
}

impl TelegramTransport {
	/// Creates a new `TelegramTransport` from the `[<label>]` config block.
	///
	/// # Errors
	/// Returns an error if required configuration values are missing or if
	/// Telegram API client creation fails.
	pub fn new (settings: &config::Config, label: &str) -> Result<Arc<TelegramTransport>> {
		let api_key = settings.get_string(&format!("{label}.api_key"))
			.with_context(|| format!("[{label}] missing \"api_key\" parameter.\n"))?;
		let api_gateway = settings.get_string(&format!("{label}.api_gateway"))
			.unwrap_or_else(|_| "https://api.telegram.org".into());

		let tg = Client::new(api_key)
			.context("Failed to create API.\n")?
			.with_host(api_gateway);

		Ok(Arc::new(TelegramTransport { tg }))
	}

	/// Converts a resolved endpoint value (a chat id) to `ChatPeerId`.
	///
	/// # Errors
	/// Returns an error when the value is not a signed 64-bit integer.
	pub fn chat_id (&self, value: &str) -> Result<ChatPeerId> {
		let id = value.parse::<i64>()
			.with_context(|| format!("Telegram endpoint {value:?} is not a chat id."))?;
		Ok(ChatPeerId::from(id))
	}

	async fn send_raw (&self, to: &str, msg: &str) -> Result<()> {
		let to = self.chat_id(to)?;
		self.tg.execute(
			SendMessage::new(to, InputText::from(msg).with_format(Html))
		).await.stack()?;
		Ok(())
	}

	async fn send_group_raw (&self, to: &str, media: Vec<Attachment>, msg: &str) -> Result<()> {
		let to = self.chat_id(to)?;
		if media.len() > 1 {
			let mut attach = vec![];
			let mut pos = media.len();
			for file in media {
				let mut doc = InputMediaDocument::from(
					InputFile::from(
						InputFileReader::from(file.data)
							.with_file_name(file.name)
					)
				);
				if pos == 1 {
					doc = doc.with_caption(InputText::from(msg)
						.with_format(Html));
				}
				pos -= 1;
				attach.push(MediaGroupItem::from(doc));
			}
			self.tg.execute(SendMediaGroup::new(to, MediaGroup::new(attach).stack()?)).await.stack()?;
		} else {
			if media.is_empty() {
				bail!("At least one attachment is required.");
			}
			self.tg.execute(
				SendDocument::new(
					to,
					InputFileReader::from(media[0].data.clone())
						.with_file_name(media[0].name.clone())
				).with_caption(InputText::from(msg)
					.with_format(Html))
			).await.stack()?;
		}
		Ok(())
	}
}

#[async_trait]
impl Backend for TelegramTransport {
	async fn debug (&self, to: &str, msg: &str) -> Result<()> {
		let body = format!("<pre>{}</pre>", validate(msg)?);
		self.send_raw(to, &body).await
	}

	async fn deliver (&self, to: &str, message: &MailMessage) -> Result<()> {
		let (msg, files) = render_message(message)?;
		if files.is_empty() {
			self.send_raw(to, &msg).await
		} else {
			self.send_group_raw(to, files, &msg).await
		}
	}

	fn decode_endpoint (&self, key: &str, value: config::Value) -> Result<String> {
		let id = match value.kind {
			ValueKind::String(value) => value.parse::<i64>()
				.with_context(|| format!("Telegram endpoint {key:?} is not an i64 chat id: {value:?}."))?,
			ValueKind::I64(value) => value,
			ValueKind::I128(value) => i64::try_from(value)
				.with_context(|| format!("Telegram endpoint {key:?} does not fit into i64: {value}."))?,
			ValueKind::U64(value) => i64::try_from(value)
				.with_context(|| format!("Telegram endpoint {key:?} does not fit into i64: {value}."))?,
			ValueKind::U128(value) => i64::try_from(value)
				.with_context(|| format!("Telegram endpoint {key:?} does not fit into i64: {value}."))?,
			kind => bail!("Telegram endpoint {key:?} must be a string or integer, got {kind}."),
		};
		Ok(id.to_string())
	}
}
