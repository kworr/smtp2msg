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
	http_agent,
};

#[derive(Debug)]
pub struct WebhookTransport {
	user_agent: String,
	template: JsonValue,
	debug_template: Option<JsonValue>,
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
		let template = load_template(settings, &table, label, &source_file, "template", "template_file", true)?
			.context(format!("[{source_file}] backend {label:?} needs either \"template\" or \"template_file\"."))?;
		let debug_template = load_template(settings, &table, label, &source_file,
			"debug_template", "debug_template_file", false)?;
		let user_agent = settings.get_string(&format!("{label}.user_agent"))
			.unwrap_or_else(|_| format!("smtp2msg/{}", env!("CARGO_PKG_VERSION")));
		Ok(Arc::new(WebhookTransport { user_agent, template, debug_template }))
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
		render_template(&self.template, &values)
	}

	/// Renders a diagnostic message through `debug_template`, or the delivery
	/// template when no separate diagnostic template is configured.
	fn render_debug (&self, msg: &str) -> Result<JsonValue> {
		let template = self.debug_template.as_ref().unwrap_or(&self.template);
		let values = HashMap::from([
			("from", "smtp2msg".to_owned()),
			("subject", "smtp2msg diagnostic".to_owned()),
			("thread", String::new()),
			("body", msg.to_owned()),
			("date", String::new()),
			("date_iso", String::new()),
		]);
		render_template(template, &values)
	}

	async fn post_json (&self, url: &str, payload: JsonValue) -> Result<()> {
		let body = serde_json::to_vec(&payload)
			.with_context(|| format!("Failed to serialize webhook payload for {url:?}."))?;
		let url = url.to_owned();
		let user_agent = self.user_agent.clone();
		smol::unblock(move || -> Result<()> {
			http_agent().post(&url)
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
		self.post_json(to, self.render_debug(msg)?).await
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

/// Loads a JSON template from `field` or `file_field` in the backend block.
/// Returns `None` when both are absent and `required` is false.
fn load_template (
	settings: &config::Config,
	table: &HashMap<String, config::Value>,
	label: &str,
	source_file: &str,
	field: &str,
	file_field: &str,
	required: bool,
) -> Result<Option<JsonValue>> {
	let has_template = table.contains_key(field);
	let has_file = table.contains_key(file_field);
	let template_text = match (has_template, has_file) {
		(true, true) => bail!("[{source_file}] backend {label:?} sets both {field:?} and {file_field:?}."),
		(false, false) => {
			if !required {
				return Ok(None);
			}
			bail!("[{source_file}] backend {label:?} needs either {field:?} or {file_field:?}.")
		},
		(true, false) => settings.get_string(&format!("{label}.{field}"))
			.with_context(|| format!("[{source_file}] backend {label:?} {field:?} must be a JSON string."))?,
		(false, true) => {
			let template_file = settings.get_string(&format!("{label}.{file_field}"))
				.with_context(|| format!("[{source_file}] backend {label:?} {file_field:?} must be a path."))?;
			let path = Path::new(&template_file);
			let path = if path.is_absolute() {
				path.to_path_buf()
			} else {
				let base = Path::new(source_file).parent().unwrap_or(Path::new("."));
				base.join(path)
			};
			std::fs::read_to_string(&path)
				.with_context(|| format!("[{source_file}] cannot read template file {path:?}."))?
		},
	};
	let template: JsonValue = serde_json::from_str(&template_text)
		.with_context(|| format!("[{source_file}] backend {label:?} {field:?} is not valid JSON."))?;
	Ok(Some(template))
}

/// Renders `template` with the substituted placeholder values.
fn render_template (template: &JsonValue, values: &HashMap<&str, String>) -> Result<JsonValue> {
	match render_value(template, values)? {
		Some(value) => Ok(value),
		None => Ok(match template {
			JsonValue::Object(_) => JsonValue::Object(Map::new()),
			JsonValue::Array(_) => JsonValue::Array(Vec::new()),
			JsonValue::String(_) => JsonValue::String(String::new()),
			other => other.clone(),
		}),
	}
}

/// Replaces `{placeholder}` references in JSON string values without
/// re-expanding inserted text. Placeholders may carry a hard character limit,
/// e.g. `{body:4096}`; exceeding it is an error, not a truncation. An optional
/// placeholder (`{date_iso?:64}`) renders as empty and omits the containing JSON
/// member or array element when its value is empty; objects and arrays left
/// with no remaining members are omitted as well.
fn render_value (value: &JsonValue, values: &HashMap<&str, String>) -> Result<Option<JsonValue>> {
	match value {
		JsonValue::String(text) => {
			let rendered = substitute(text, values)?;
			Ok(if rendered.omit { None } else { Some(JsonValue::String(rendered.text)) })
		},
		JsonValue::Array(items) => {
			let mut rendered = Vec::with_capacity(items.len());
			for item in items {
				if let Some(item) = render_value(item, values)? {
					rendered.push(item);
				}
			}
			if !items.is_empty() && rendered.is_empty() {
				Ok(None)
			} else {
				Ok(Some(JsonValue::Array(rendered)))
			}
		},
		JsonValue::Object(object) => {
			let mut rendered = Map::new();
			for (key, value) in object {
				if let Some(value) = render_value(value, values)? {
					rendered.insert(key.clone(), value);
				}
			}
			if !object.is_empty() && rendered.is_empty() {
				Ok(None)
			} else {
				Ok(Some(JsonValue::Object(rendered)))
			}
		},
		other => Ok(Some(other.clone())),
	}
}

struct Substitution {
	text: String,
	omit: bool,
}

fn substitute (input: &str, values: &HashMap<&str, String>) -> Result<Substitution> {
	let mut output = String::with_capacity(input.len());
	let mut rest = input;
	let mut had_optional = false;
	while let Some(start) = rest.find('{') {
		output.push_str(&rest[..start]);
		let after_open = &rest[start + 1..];
		if let Some(end) = after_open.find('}') {
			let spec = &after_open[..end];
			if let Some((name, limit, optional)) = parse_placeholder(spec, values)?
				&& let Some(value) = values.get(name)
			{
				if let Some(limit) = limit {
					let actual = value.chars().count();
					if actual > limit {
						bail!("Template placeholder {{{spec}}} exceeds its limit: {actual} characters, max {limit}.");
					}
				}
				if optional {
					had_optional = true;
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
	Ok(Substitution {
		omit: had_optional && output.is_empty(),
		text: output,
	})
}

fn parse_placeholder<'a> (spec: &'a str, values: &HashMap<&str, String>)
	-> Result<Option<(&'a str, Option<usize>, bool)>>
{
	let (raw_name, raw_limit) = match spec.split_once(':') {
		Some((name, limit)) => (name, Some(limit)),
		None => (spec, None),
	};
	let (name, optional_name) = match raw_name.strip_suffix('?') {
		Some(name) => (name, true),
		None => (raw_name, false),
	};
	let (limit_text, optional_limit) = match raw_limit {
		Some(limit) => match limit.strip_suffix('?') {
			Some(limit) => (Some(limit), true),
			None => (Some(limit), false),
		},
		None => (None, false),
	};
	if !values.contains_key(name) {
		return Ok(None);
	}
	let limit = match limit_text {
		Some(limit_text) => {
			let limit = limit_text.parse::<usize>()
				.with_context(|| format!("Invalid character limit in template placeholder {{{spec}}}."))?;
			if limit == 0 {
				bail!("Template placeholder {{{spec}}} must have a positive character limit.");
			}
			Some(limit)
		},
		None => None,
	};
	Ok(Some((name, limit, optional_name || optional_limit)))
}
