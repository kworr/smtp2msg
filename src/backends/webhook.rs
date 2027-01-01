//! Generic webhook backend: POSTs rendered JSON templates to endpoint URLs.

use std::{
	collections::HashMap,
	path::Path,
	sync::Arc,
};

use async_trait::async_trait;
use config::ValueKind;
use serde_json::{
	Map,
	Value as JsonValue,
};
use stacked_errors::{
	Result,
	StackableErr,
	bail,
};

use crate::backend::{
	Backend,
	MailMessage,
};

#[derive(Debug)]
pub struct WebhookTransport {
	user_agent: String,
	template: JsonValue,
}

impl WebhookTransport {
	/// Builds a webhook backend from the `[<label>]` config block.
	///
	/// Requires exactly one of `template` (inline JSON string) or
	/// `template_file` (JSON file, relative to the config file).
	pub fn new (settings: &config::Config, label: &str) -> Result<Arc<WebhookTransport>> {
		let source_file = settings.get_string("source_file")
			.context("Missing variable with original file name.\n")?;
		let table = settings.get_table(label)
			.with_context(|| format!("[{source_file}] backend {label:?} has no [{label}] block."))?;
		let has_template = table.contains_key("template");
		let has_file = table.contains_key("template_file");
		let template_text = match (has_template, has_file) {
			(true, true) => bail!("[{source_file}] backend {label:?} sets both \"template\" and \"template_file\"."),
			(false, false) => bail!("[{source_file}] backend {label:?} needs either \"template\" or \"template_file\"."),
			(true, false) => settings.get_string(&format!("{label}.template"))
				.with_context(|| format!("[{source_file}] backend {label:?} \"template\" must be a JSON string."))?,
			(false, true) => {
				let template_file = settings.get_string(&format!("{label}.template_file"))
					.with_context(|| format!("[{source_file}] backend {label:?} \"template_file\" must be a path."))?;
				let path = Path::new(&template_file);
				let path = if path.is_absolute() {
					path.to_path_buf()
				} else {
					let base = Path::new(&source_file).parent().unwrap_or(Path::new("."));
					base.join(path)
				};
				std::fs::read_to_string(&path)
					.with_context(|| format!("[{source_file}] cannot read template file {path:?}."))?
			},
		};
		let template: JsonValue = serde_json::from_str(&template_text)
			.with_context(|| format!("[{source_file}] backend {label:?} template is not valid JSON."))?;
		let user_agent = settings.get_string(&format!("{label}.user_agent"))
			.unwrap_or_else(|_| format!("smtp2msg/{}", env!("CARGO_PKG_VERSION")));
		Ok(Arc::new(WebhookTransport { user_agent, template }))
	}

	/// Renders the configured template for a mail message.
	pub fn render (&self, message: &MailMessage) -> Result<JsonValue> {
		let values = HashMap::from([
			("from", message.from.clone()),
			("subject", message.subject.clone().unwrap_or_default()),
			("thread", message.thread.clone().unwrap_or_default()),
			("body", message.text_parts.join("\n\n")),
			("date", message.date.clone().unwrap_or_default()),
			("date_iso", message.date.clone().unwrap_or_default()),
		]);
		render_value(&self.template, &values)
	}

	fn debug_payload (msg: &str) -> JsonValue {
		serde_json::json!({
			"content": msg,
			"allowed_mentions": {"parse": []},
		})
	}

	async fn post_json (&self, url: &str, payload: JsonValue) -> Result<()> {
		let body = serde_json::to_vec(&payload)
			.with_context(|| format!("Failed to serialize webhook payload for {url:?}."))?;
		let url = url.to_owned();
		let user_agent = self.user_agent.clone();
		smol::unblock(move || -> Result<()> {
			ureq::post(&url)
				.header("User-Agent", user_agent.as_str())
				.header("Content-Type", "application/json")
				.send(body)
				.stack()
				.with_context(|| format!("Webhook POST to {url:?} failed."))?;
			Ok(())
		}).await
	}
}

#[async_trait]
impl Backend for WebhookTransport {
	async fn debug (&self, to: &str, msg: &str) -> Result<()> {
		self.post_json(to, Self::debug_payload(msg)).await
	}

	async fn deliver (&self, to: &str, message: &MailMessage) -> Result<()> {
		self.post_json(to, self.render(message)?).await
	}

	fn decode_endpoint (&self, key: &str, value: config::Value) -> Result<String> {
		let url = match value.kind {
			ValueKind::String(url) => url,
			kind => bail!("Webhook endpoint {key:?} must be a string URL, got {kind}."),
		};
		if !(url.starts_with("http://") || url.starts_with("https://")) {
			bail!("Webhook endpoint {key:?} must be an HTTP(S) URL: {url:?}.");
		}
		Ok(url)
	}
}

/// Replaces `{placeholder}` references in JSON string values without
/// re-expanding inserted text. Placeholders may carry a hard character limit,
/// e.g. `{body:4096}`; exceeding it is an error, not a truncation.
fn render_value (value: &JsonValue, values: &HashMap<&str, String>) -> Result<JsonValue> {
	match value {
		JsonValue::String(text) => Ok(JsonValue::String(substitute(text, values)?)),
		JsonValue::Array(items) => Ok(JsonValue::Array(items.iter()
			.map(|item| render_value(item, values))
			.collect::<Result<Vec<_>>>()?)),
		JsonValue::Object(object) => Ok(JsonValue::Object(object.iter()
			.map(|(key, value)| Ok((key.clone(), render_value(value, values)?)))
			.collect::<Result<Map<String, JsonValue>>>()?)),
		other => Ok(other.clone()),
	}
}

fn substitute (input: &str, values: &HashMap<&str, String>) -> Result<String> {
	let mut output = String::with_capacity(input.len());
	let mut rest = input;
	while let Some(start) = rest.find('{') {
		output.push_str(&rest[..start]);
		let after_open = &rest[start + 1..];
		if let Some(end) = after_open.find('}') {
			let spec = &after_open[..end];
			let placeholder = match spec.split_once(':') {
				Some((name, limit_text)) if values.contains_key(name) => {
					let limit = limit_text.parse::<usize>()
						.with_context(|| format!("Invalid character limit in template placeholder {{{spec}}}."))?;
					if limit == 0 {
						bail!("Template placeholder {{{spec}}} must have a positive character limit.");
					}
					Some((name, Some(limit)))
				},
				None if values.contains_key(spec) => Some((spec, None)),
				_ => None,
			};
			if let Some((name, limit)) = placeholder
				&& let Some(value) = values.get(name)
			{
				if let Some(limit) = limit {
					let actual = value.chars().count();
					if actual > limit {
						bail!("Template placeholder {{{spec}}} exceeds its limit: {actual} characters, max {limit}.");
					}
				}
				output.push_str(value);
				rest = &after_open[end + 1..];
				continue;
			}
		}
		output.push('{');
		rest = after_open;
	}
	output.push_str(rest);
	Ok(output)
}
