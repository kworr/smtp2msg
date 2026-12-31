//! Telegram API integration for sending messages and attachments.

use crate::{
	resolve::{
		Attachment,
		Backend,
	},
};

use std::{
	borrow::Cow,
	collections::HashMap,
	fmt::Debug,
	sync::{
		Arc,
		LazyLock,
	},
};

use async_trait::async_trait;
use html_escape::encode_text;
use regex::{
	Regex,
	RegexBuilder,
};
use stacked_errors::{
	bail,
	Result,
	StackableErr,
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

pub static RE_CLOSING: LazyLock<Regex> = LazyLock::new(|| {
	RegexBuilder::new(r"</[ \t]*(pre|code)[ \t]*>")
		.case_insensitive(true).build().expect("Invalid closing tag regex")
});

#[derive(Debug)]
pub struct TelegramTransport {
	tg: Client,
}

impl TelegramTransport {
	/// Converts a resolved endpoint value (a chat id) to `ChatPeerId`.
	///
	/// # Errors
	/// Returns an error when the value is not a signed 64-bit integer.
	pub fn chat_id (&self, value: &str) -> Result<ChatPeerId> {
		let id = value.parse::<i64>()
			.with_context(|| format!("Telegram endpoint {value:?} is not a chat id."))?;
		Ok(ChatPeerId::from(id))
	}
}

#[async_trait]
impl Backend for TelegramTransport {
	/// Creates a new `TelegramTransport` instance.
	///
	/// # Arguments
	/// * `api_key` - Telegram Bot API token.
	/// * `settings` - Additional configuration (API gateway, default chat).
	///
	/// # Errors
	/// Returns an error if configuration values cannot be read or if Telegram
	/// API client creation fails.
	fn new (config: HashMap<String, Cow<str>>) -> Result<Arc<TelegramTransport>> {
		let api_gateway = config.get("api_gateway").cloned().unwrap_or("http".into());
		let api_key = config.get("api_key").cloned()
			.context("Configuration misses Telegram `api_key`.")?;

		let tg = Client::new(api_key)
			.context("Failed to create API.\n")?
			.with_host(api_gateway);

		Ok(Arc::new(TelegramTransport {
			tg,
		}))
	}

	/// Sends a diagnostic message to an explicit chat.
	///
	/// # Arguments
	/// * `to` - Target chat ID.
	/// * `msg` - Diagnostic text to send.
	///
	/// # Returns
	/// * `Result<Message>` - Telegram API response.
	///
	/// # Errors
	/// Returns an error if `msg` contains a closing Telegram tag or sending fails.
	async fn debug (&self, to: &str, msg: &str) -> Result<()> {
		self.send(to, &format!("<pre>{}</pre>", Self::validate(msg).stack()?)).await?;
		Ok(())
	}

	/// Sends a text message to a specified chat.
	///
	/// # Arguments
	/// * `to` - Target chat ID.
	/// * `msg` - Message text (supports HTML formatting).
	///
	/// # Returns
	/// * `Result<Message>` - Telegram API response.
	async fn send (&self, to: &str, msg: &str) -> Result<()> {
		let to = self.chat_id(to)?;
		self.tg.execute(
			SendMessage::new(to, InputText::from(msg).with_format(Html))
		).await.stack()?;
		Ok(())
	}

	/// Sends a message with attachments to a specified chat.
	///
	/// # Arguments
	/// * `to` - Target chat ID.
	/// * `media` - List of attachments, non-empty.
	/// * `msg` - Message text (supports HTML formatting).
	///
	/// # Returns
	/// * `Result<()>` - fails if `media` is empty, problems forming media
	///   group, request fails.
	async fn sendgroup (&self, to: &str, media: Vec<Attachment>, msg: &str) -> Result<()> {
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

	/// Validates text to ensure it doesn't break Telegram's preformatted blocks.
	///
	/// Escapes HTML special characters to prevent injection.
	///
	/// # Arguments
	/// * `text` - Text to validate and escape.
	///
	/// # Returns
	/// * `Result<Cow<'a, str>>` - Escaped text or error if invalid.
	///
	/// # Errors
	/// Returns an error if the text contains Telegram closing tags (`</pre>`, `</code>`).
	fn validate (text: &str) -> Result<Cow<str>> {
		if RE_CLOSING.is_match(text) {
			bail!("Text contains a Telegram closing tag (e.g., </pre>, </code>).");
		} else {
			Ok(encode_text(text))
	}	}
}
