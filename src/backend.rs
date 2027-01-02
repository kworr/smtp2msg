//! Transport-independent backend interface and message types.

use std::{
	fmt::Debug,
	io::Cursor,
	time::Duration,
};

use async_trait::async_trait;
use config::ValueKind;
use stacked_errors::{
	Result,
	StackableErr,
	bail,
};

/// Overall deadline for backend HTTP requests, from DNS lookup to response body.
pub const HTTP_TIMEOUT: Duration = Duration::from_secs(30);

/// Creates a `ureq` agent with the shared backend HTTP deadline.
pub fn http_agent () -> ureq::Agent {
	ureq::Agent::config_builder()
		.timeout_global(Some(HTTP_TIMEOUT))
		.build()
		.into()
}

/// Validates and returns an HTTP(S) endpoint URL from the backend's config block.
pub fn decode_http_endpoint (backend: &str, key: &str, value: config::Value) -> Result<String> {
	let url = match value.kind {
		ValueKind::String(url) => url,
		kind => bail!("{backend} endpoint {key:?} must be a string URL, got {kind}."),
	};
	let uri: ureq::http::Uri = url.parse()
		.with_context(|| format!("{backend} endpoint {key:?} must be a valid HTTP(S) URL: {url:?}."))?;
	if !matches!(uri.scheme_str(), Some("http" | "https")) {
		bail!("{backend} endpoint {key:?} must be an HTTP(S) URL: {url:?}.");
	}
	if !matches!(uri.host(), Some(host) if !host.is_empty()) {
		bail!("{backend} endpoint {key:?} must have a host: {url:?}.");
	}
	Ok(url)
}

/// One file or text part carried by a [`MailMessage`].
#[derive(Clone, Debug)]
pub struct Attachment {
	pub data: Cursor<Vec<u8>>,
	pub name: String,
}

/// Parsed mail in a form that every backend can deliver.
#[derive(Clone, Debug)]
pub struct MailMessage {
	pub subject: Option<String>,
	pub thread: Option<String>,
	pub from: String,
	pub date: Option<String>,
	pub show_subject: bool,
	pub show_from: bool,
	pub show_date: bool,
	pub text_parts: Vec<String>,
	pub attachments: Vec<Attachment>,
}

/// Destination backend. Endpoints are opaque strings interpreted by the
/// backend that owns them (Telegram chat id, webhook URL, etc.).
#[async_trait]
pub trait Backend: Debug + Send + Sync {
	/// Sends a diagnostic message to an endpoint.
	async fn debug (&self, to: &str, msg: &str) -> Result<()>;

	/// Delivers a parsed message to an endpoint.
	async fn deliver (&self, to: &str, message: &MailMessage) -> Result<()>;

	/// Decodes one endpoint value from the backend's config block.
	fn decode_endpoint (&self, key: &str, value: config::Value) -> Result<String> {
		value.into_string()
			.with_context(|| format!("Endpoint {key:?} must be a string."))
	}
}
