//! SMTP server implementation for receiving and processing emails.
//!
//! This module handles SMTP connections, email parsing, and routing to
//! configured backends.

use crate::{
	Cursor,
	backend::{
		Attachment,
		Backend,
		MailMessage,
	},
	backends,
	resolve::{
		Endpoint,
		Entry,
		Mailbox,
		RE_DOMAIN,
		Resolver,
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
use config::ValueKind;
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

/// `SomeHeaders` object to store data through SMTP session
#[derive(Clone, Debug)]
struct SomeHeaders {
	from: String,
	to: Vec<String>,
}

/// `MailServer` Central object with configuration, resolver and SMTP state.
#[derive(Clone, Debug)]
pub struct MailServer {
	data: Vec<u8>,
	headers: Option<SomeHeaders>,
	/// Destination for unknown recipients and diagnostics.
	default: Vec<Endpoint>,
	resolver: Arc<Resolver>,
	fields: HashSet<String>,
}

impl MailServer {
	/// Initializes the mail server from configuration, loading all configured
	/// backends.
	///
	/// # Errors
	/// Returns an error if required configuration values are missing or invalid,
	/// a backend cannot be created, or routing entries cannot be resolved.
	pub fn new (settings: config::Config) -> Result<MailServer> {
		let backends = backends::load(&settings)?;
		Self::with_backends(settings, backends)
	}

	/// Initializes the mail server with already constructed backends.
	///
	/// This is the test seam for injecting a recording backend. Production
	/// callers use [`MailServer::new`].
	pub fn with_backends (
		settings: config::Config,
		backends: Vec<(String, Arc<dyn Backend>)>,
	) -> Result<MailServer> {
		let source_file = settings.get_string("source_file")
			.context("Missing variable with original file name.\n")?;
		let fields = HashSet::<String>::from_iter(settings.get_array("fields")
			.with_context(|| format!("[{source_file}] \"fields\" should be an array.\n"))?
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
					Check 'domains' array in [{source_file}].");
		}	}
		if domains.is_empty() {
			bail!("No domains, need at least one: default `localhost` would do.");
		}

		// Routing table: endpoints in the backend blocks, redirects in [access].
		let mut entries: HashMap<Arc<Mailbox>, Vec<Entry>> = HashMap::new();
		// Leaf values of a nested table: `[access]` may hold `[access.x]`-style
		// sub-tables, which the `config` crate exposes as nested maps.
		let access = flat(settings.get_table("access")
			.with_context(|| format!("[{source_file}] missing table \"access\".\n"))?)?;
		for (key, value) in access {
			let pointers = string_values(&key, value)?
				.into_iter().map(Entry::Pointer).collect();
			if entries.insert(Mailbox::new(&key), pointers).is_some() {
				bail!("Config error: duplicate entry {key:?} across [access] blocks.");
			}
		}

		let mut backend_map: HashMap<String, Arc<dyn Backend>> = HashMap::new();
		for (label, backend) in backends {
			if let Ok(access) = settings.get_table(&format!("{label}.access")) {
				for (key, value) in flat(access)? {
					let targets = endpoint_values(&key, value, backend.as_ref())?
						.into_iter()
						.map(|target| Entry::Target(target, backend.clone()))
						.collect();
					if entries.insert(Mailbox::new(&key), targets).is_some() {
						bail!("Config error: duplicate entry {key:?} across [access] and [{label}.access].");
					}
				}
			}
			backend_map.insert(label, backend);
		}

		let resolver = Resolver::new(backend_map, domains, entries)?;
		// `default` catches mail for unknown names and carries diagnostics.
		let default_name = settings.get_string("default")
			.with_context(|| format!("[{source_file}] missing \"default\" recipient.\n"))?;
		let default = resolver.lookup(&default_name).stack()?
			.map(|endpoints| endpoints.to_vec())
			.with_context(|| format!("[{source_file}] \"default\" points to unknown mailbox {default_name:?}.\n"))?;
		if default.is_empty() {
			bail!("[{source_file}] \"default\" must resolve to at least one endpoint: {default_name:?}.\n");
		}

		Ok(MailServer {
			data: vec![],
			headers: None,
			default,
			resolver: Arc::new(resolver),
			fields,
		})
	}

	/// Resolves a recipient address to backend endpoints, falling back to
	/// `default` for an unknown name in an accepted domain.
	///
	/// # Errors
	/// Returns an error if the address is not from an accepted domain.
	pub fn destinations (&self, name: &str) -> Result<Vec<Endpoint>> {
		match self.resolver.lookup(name).stack()? {
			Some(endpoints) => Ok(endpoints.to_vec()),
			None => Ok(self.default.clone()),
		}
	}

	async fn debug (&self, msg: &str) -> Result<()> {
		for endpoint in &self.default {
			endpoint.backend.debug(&endpoint.value, msg).await?;
		}
		Ok(())
	}

	/// Forwards the buffered email to each distinct destination endpoint.
	///
	/// # Errors
	/// Returns an error for a missing envelope, no recipients, a disallowed
	/// address, mail parsing or part extraction failures, or backend delivery
	/// errors. Delivery to earlier destinations is not rolled back if a later
	/// send fails.
	async fn relay_mail (&self) -> Result<()> {
		let Some(headers) = &self.headers else {
			bail!("Required headers were not found.");
		};
		let mail = mail_parser::MessageParser::new().parse(&self.data)
			.context("Failed to parse mail.")?;

		// Adding all known addresses to recipient list.
		if headers.to.is_empty() {
			bail!("Relaying is disabled, and there's no destination address");
		}
		let mut rcpt: Vec<Endpoint> = Vec::new();
		for item in &headers.to {
			for endpoint in self.destinations(item)? {
				if !rcpt.iter().any(|known| known.value == endpoint.value
					&& Arc::ptr_eq(&known.backend, &endpoint.backend))
				{
					rcpt.push(endpoint);
				}
			}
		}

		let text_parts_count = mail.text_body().len();
		let html_parts = mail.html_body().len();
		if html_parts != text_parts_count {
			self.debug(&format!("Hm, we have {html_parts} HTML parts and {text_parts_count} text parts.")).await?;
		}

		let mut text_parts = Vec::new();
		if text_parts_count > 0 {
			let first = mail.body_text(0)
				.context("Failed to extract text from message")?
				.replace("\r\n", "\n");
			text_parts.push(first);
			for chunk in mail.text_body().skip(1) {
				let data = chunk.decoded().to_vec();
				text_parts.push(String::from_utf8_lossy(&data).into_owned());
			}
		}

		let mut attachments = Vec::new();
		for chunk in mail.attachments() {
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
						self.debug("Attachment has bad ContentType header.").await?;
					},
				};
			}
			attachments.push(Attachment {
				data: Cursor::new(data),
				name: filename.unwrap_or_else(|| "Attachment.txt".into()),
			});
		}

		let message = MailMessage {
			subject: mail.subject().map(str::to_owned),
			thread: mail.thread_name().map(str::to_owned),
			from: headers.from.clone(),
			date: mail.date().map(|date| format!("{date}")),
			show_subject: self.fields.contains("subject"),
			show_from: self.fields.contains("from"),
			show_date: self.fields.contains("date"),
			text_parts,
			attachments,
		};

		for endpoint in rcpt {
			endpoint.backend.deliver(&endpoint.value, &message).await?;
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
		if self.destinations(to).is_ok() {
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
				if let Err(err) = self.debug(&format!("Sending emails failed:\n{err:}")).await {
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

/// Check that there are no nested tables
fn flat (table: HashMap<String, config::Value>) -> Result<HashMap<String, config::Value>> {
	for value in table.values() {
		if let config::ValueKind::Table(..) = &value.kind { bail!("Nested tables are not supported here.") }
	}
	Ok(table)
}

/// Reads a string or an array of strings from one `[access]` value.
fn string_values (key: &str, value: config::Value) -> Result<Vec<String>> {
	match value.kind {
		ValueKind::String(value) => Ok(vec![value]),
		ValueKind::Array(items) => {
			if items.is_empty() {
				bail!("Field {key:?} must not be an empty array.");
			}
			items.into_iter()
				.map(|item| item.into_string()
					.with_context(|| format!("Only strings are accepted in {key:?}.")))
				.collect()
		},
		kind => bail!("Field {key:?} expects a string or array of strings, got {kind}."),
	}
}

/// Decodes backend endpoint values, letting the backend own their format.
fn endpoint_values (key: &str, value: config::Value, backend: &dyn Backend) -> Result<Vec<String>> {
	if matches!(&value.kind, ValueKind::Array(_)) {
		let ValueKind::Array(items) = value.kind else { unreachable!() };
		if items.is_empty() {
			bail!("Endpoint field {key:?} must not be an empty array.");
		}
		items.into_iter()
			.map(|item| backend.decode_endpoint(key, item))
			.collect()
	} else {
		Ok(vec![backend.decode_endpoint(key, value)?])
	}
}
