//! SMTP server implementation for receiving and processing emails.
//!
//! This module handles SMTP connections, email parsing, and forwarding to
//! Telegram.

use crate::{
	Cursor,
	resolve::{
		Entry,
		Resolver,
		Section,
	},
	telegram::TelegramTransport,
	utils::{
		Attachment,
		RE_DOMAIN,
		validate,
	},
};

use std::{
	collections::{
		HashMap,
		HashSet,
	},
	io::Error,
	sync::Arc,
};

use async_compat::Compat;
use mailin_embedded::{
	Response,
	response::{
		INTERNAL_ERROR,
		INVALID_CREDENTIALS,
		NO_MAILBOX,
		OK
	},
};
use stacked_errors::{
	Result,
	StackableErr,
	bail,
};
use tgbot::types::ChatPeerId;

/// `SomeHeaders` object to store data through SMTP session
#[derive(Clone, Debug)]
struct SomeHeaders {
	from: String,
	to: Vec<String>,
}

/// `MailServer` Central object with TG api and configuration
#[derive(Clone, Debug)]
pub struct MailServer {
	data: Vec<u8>,
	headers: Option<SomeHeaders>,
	tg: Arc<TelegramTransport>,
	/// Where diagnostics go; resolved from `[access] root`.
	debug_to: ChatPeerId,
	resolver: Arc<Resolver>,
	fields: HashSet<String>,
}

impl MailServer {
	/// Initializes the mail server: sets up the Telegram API client and
	/// validates all required configuration values.
	///
	/// # Arguments
	/// * `settings` - Parsed application configuration.
	///
	/// # Errors
	/// Returns an error if required configuration values are missing or invalid,
	/// Telegram API client creation fails, or the address regex cannot be built.
	pub fn new (settings: config::Config) -> Result<MailServer> {
		let api_key = settings.get_string("api_key")
			.context("[smtp2tg.toml] missing \"api_key\" parameter.\n")?;
		let fields = HashSet::<String>::from_iter(settings.get_array("fields")
			.context("[smtp2tg.toml] \"fields\" should be an array")?
			.iter().map(|x| x.clone().into_string().context("should be strings"))
			.collect::<Result<Vec<String>>>()?);
		let mut domains: HashSet<String> = HashSet::new();
		let extra_domains = settings.get_array("domains").stack()?;
		for domain in extra_domains {
			let domain = domain.to_string().to_lowercase();
			if RE_DOMAIN.is_match(&domain) {
				domains.insert(domain);
			} else {
				bail!("Invalid domain in configuration: '{domain}'\n\
					Domains must be valid (e.g., 'example.com', 'localhost').\n\
					Check 'domains' array in smtp2tg.toml.");
		}	}
		if domains.is_empty() {
			bail!("No domains, need at least one: default `localhost` would do.");
		}

		// Routing table: endpoints in the backend blocks, redirects in [access].
		let mut entries: HashMap<String, Entry> = HashMap::new();
		// Leaf values of a nested table: `[access]` may hold `[access.x]`-style
		// sub-tables, which the `config` crate exposes as nested maps.
		let access = flatten(settings.get_table("access")
			.context("[smtp2tg.toml] missing table \"access\".\n")?);
		for (key, value) in access
		{
			let value = value.into_string()
				.context("[smtp2tg.toml] \"access\" values should be strings.\n")?;
			let key = key.to_lowercase();
			if entries.insert(key.clone(), Entry {
				target: value.clone(),
				section: Section::Access,
				backend: String::new(),
			}).is_some() {
				bail!("Config error: duplicate entry {key:?} across [access] blocks.");
			}
		}
		let backends: Vec<String> = settings.get_array("default.backends")
			.context("[smtp2tg.toml] missing \"backends\" list in [default].\n")?
			.iter().map(|name| name.clone().into_string()
				.context("[smtp2tg.toml] \"backends\" entries should be strings.\n"))
			.collect::<Result<Vec<String>>>()?;
		if backends.is_empty() {
			bail!("[smtp2tg.toml] \"backends\" must not be empty: nothing would know where mail goes.");
		}
		// Backend blocks carry endpoints only; their keys join the shared space.
		for backend in &backends {
			let Some(_table) = settings.get_table(backend).ok() else {
				bail!("[smtp2tg.toml] backend {backend:?} is listed in \"backends\" but has no [{backend}] block.");
			};
			let Ok(access) = settings.get_table(&format!("{backend}.access")) else {
				continue;
			};
			for (key, value) in flatten(access) {
				let value = value.into_string()
					.context("[smtp2tg.toml] backend endpoint values should be strings.\n")?;
				let key = key.to_lowercase();
				if entries.insert(key.clone(), Entry {
					target: value,
					section: Section::Backend,
					backend: backend.clone(),
				}).is_some() {
					bail!("Config error: duplicate entry {key:?} across [access] and [{backend}.access].");
				}
			}
		}
		let tg = Arc::new(TelegramTransport::new(api_key, &settings)?);
		let resolver = Resolver::new(&backends, &domains, entries)?;
		let debug_to = resolver.lookup("root")
			.context("[smtp2tg.toml] missing \"root\" in [access]; diagnostics need a destination.\n")?
			.and_then(|endpoint| endpoint.value.parse::<i64>().ok())
			.map(ChatPeerId::from)
			.context("[smtp2tg.toml] \"root\" must resolve to a Telegram chat id to receive diagnostics.\n")?;

		Ok(MailServer {
			data: vec![],
			headers: None,
			tg,
			debug_to,
			resolver: Arc::new(resolver),
			fields,
		})
	}

	/// Resolves a recipient address to a Telegram chat id.
	///
	/// # Errors
	/// Returns an error if the address is not from an accepted domain or does
	/// not resolve to a configured mailbox.
	pub fn get_id (&self, name: &str) -> Result<ChatPeerId> {
		match self.resolver.lookup(name).stack()? {
			Some(endpoint) => Ok(self.tg.chat_id(&endpoint.value).stack()?),
			None => bail!("email address {name:?} is not configured"),
		}
	}

	/// Forwards the buffered email to each distinct destination chat, using the
	/// default chat for allowed addresses without a configured recipient.
	///
	/// Inlines the first plain-text body if the escaped message is below 4096
	/// bytes. Sends remaining text parts and decoded attachments as documents;
	/// HTML body parts are omitted. Leaves the buffered data and envelope intact.
	///
	/// # Errors
	/// Returns an error for a missing envelope, no recipients, a disallowed
	/// address, mail parsing or part extraction failures, or rejected closing
	/// `pre`/`code` tags in text passed to validation. Propagates media-group
	/// construction and Telegram request errors, including diagnostic sends.
	/// Delivery to earlier chats is not rolled back if a later send fails.
	async fn relay_mail (&self) -> Result<()> {
		if let Some(headers) = &self.headers {
			let mail = mail_parser::MessageParser::new().parse(&self.data)
				.context("Failed to parse mail.")?;

			// Adding all known addresses to recipient list
			let mut rcpt: HashSet<ChatPeerId> = HashSet::new();
			if headers.to.is_empty() {
				bail!("Relaying is disabled, and there's no destination address");
			}
			for item in &headers.to {
				rcpt.insert(self.get_id(item)?);
			};

			// preparing message header
			let mut reply = String::with_capacity(256);
			reply.push_str("<blockquote expandable>\n");
			if self.fields.contains("subject") {
				if let Some(subject) = mail.subject() {
					reply.push_str("<u><i>Subject:</i></u> <code>");
					reply.push_str(&validate(subject).stack()?);
					reply.push_str("</code>\n");
				} else if let Some(thread) = mail.thread_name() {
					reply.push_str("<u><i>Thread:</i></u> <code>");
					reply.push_str(&validate(thread).stack()?);
					reply.push_str("</code>\n");
				}
			}
			// do we need to replace spaces here?
			if self.fields.contains("from") {
				reply.push_str("<u><i>From:</i></u> <code>");
				reply.push_str(&validate(&headers.from).stack()?);
				reply.push_str("</code>\n");
			}
			if self.fields.contains("date")
				&& let Some(date) = mail.date()
			{
				reply.push_str("<u><i>Date:</i></u> <code>");
				reply.push_str(&format!("{date}"));
				reply.push_str("</code>\n");
			}
			reply.push_str("</blockquote><pre>");

			let text_parts = mail.text_body().len();
			let html_parts = mail.html_body().len();
			if html_parts != text_parts {
				self.tg.debug(&self.debug_to, &format!("Hm, we have {html_parts} HTML parts and {text_parts} text parts.")).await?;
			}
			let mut text_num = 0;
			// Display the first text part as the body if it fits.
			let mut body = String::new();
			if text_parts > 0 {
				let text = mail.body_text(0)
					.context("Failed to extract text from message")?
					.replace("\r\n", "\n");
				let text = validate(&text).stack()?;
				// 6:
				// - (headers)
				// - (mail text)
				// - 6: </pre>
				if text.len() < 4096 - ( reply.len() + 6 ) {
					body = text.into_owned();
					text_num = 1;
				}
			};
			let msg = format!("{}{}</pre>", reply, body);

			// Send remaining text-body parts followed by attachments.
			let files_to_send: Vec<_> = mail.text_body().skip(text_num)
				.chain(mail.attachments()).collect();

			for chat in rcpt {
				if !files_to_send.is_empty() {
					let mut files = vec![];
					for chunk in &files_to_send {
						let data: Vec<u8> = chunk.decoded().to_vec();
						let mut filename: Option<String> = None;
						for header in chunk.headers().iter()
							.filter(|header| header.raw_name().eq_ignore_ascii_case("Content-Type"))
						{
							match header.value() {
								mail_parser::HeaderValue::ContentType(contenttype) => {
									if let Some(fname) = contenttype.attribute("name") {
										filename = Some(fname.to_owned());
									}
								},
								_ => {
									self.tg.debug(&self.debug_to, "Attachment has bad ContentType header.").await?;
								},
							};
						};
						files.push(Attachment {
							data: Cursor::new(data),
							name: filename.unwrap_or_else(|| "Attachment.txt".into()),
						});
					}
					self.tg.sendgroup(&chat, files, &msg).await?;
				} else {
					self.tg.send(&chat, &msg).await?;
				}
			}
		} else {
			bail!("Required headers were not found.");
		}
		Ok(())
	}
}

/// SMTP handler implementation for mailin-embedded.
impl mailin_embedded::Handler for MailServer {
	/// Just deny login auth
	fn auth_login (&mut self, _username: &str, _password: &str) -> Response {
		INVALID_CREDENTIALS
	}

	/// Just deny plain auth
	fn auth_plain (&mut self, _authorization_id: &str, _authentication_id: &str, _password: &str) -> Response {
		INVALID_CREDENTIALS
	}

	/// Verify whether address is deliverable
	fn rcpt (&mut self, to: &str) -> Response {
		if self.get_id(to).is_ok() {
			OK
		} else {
			NO_MAILBOX
		}
	}

	/// Save headers we need
	fn data_start (&mut self, _domain: &str, from: &str, _is8bit: bool, to: &[String]) -> Response {
		self.headers = Some(SomeHeaders{
			from: from.to_string(),
			to: to.to_vec(),
		});
		OK
	}

	/// Save chunk(?) of data
	fn data (&mut self, buf: &[u8]) -> std::result::Result<(), Error> {
		self.data.append(buf.to_vec().as_mut());
		Ok(())
	}

	/// Attempt to send email, return temporary error if that fails
	fn data_end (&mut self) -> Response {
		let mut result = OK;
		smol::block_on(Compat::new(async {
			// relay mail
			if let Err(err) = self.relay_mail().await {
				result = INTERNAL_ERROR;
				// in case that fails - inform default recipient
				if let Err(err) = self.tg.debug(&self.debug_to, &format!("Sending emails failed:\n{err:}")).await {
					// in case that also fails - write some logs and bail
					eprintln!("{err:?}");
				};
			};
		}));
		// clear - just in case
		self.data = vec![];
		self.headers = None;
		result
	}
}

/// Flattens nested config tables into dotted keys.
fn flatten (table: HashMap<String, config::Value>) -> HashMap<String, config::Value> {
	let mut out = HashMap::new();
	for (key, value) in table {
		match &value.kind {
			config::ValueKind::Table(inner) => {
				for (name, leaf) in flatten(inner.clone()) {
					out.insert(format!("{key}.{name}"), leaf);
				}
			},
			_ => {
				out.insert(key, value);
			},
		}
	}
	out
}
