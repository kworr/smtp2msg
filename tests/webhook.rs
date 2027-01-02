use std::{
	fs,
	io::{
		Read,
		Write,
	},
	net::TcpListener,
	path::PathBuf,
	sync::atomic::{
		AtomicUsize,
		Ordering,
	},
	thread,
	time::Duration,
};

use config::FileFormat::Toml;
use serde_json::Value as JsonValue;
use smtp2msg::{
	backend::{
		Backend,
		MailMessage,
	},
	backends::webhook::WebhookTransport,
};
use stacked_errors::{
	Result,
	StackableErr,
	ensure,
	ensure_eq,
};

fn config (toml: &str) -> Result<config::Config> {
	config::Config::builder()
		.add_source(config::File::from_str(toml, Toml))
		.build()
		.stack()
}

fn message () -> MailMessage {
	MailMessage {
		subject: Some("Hi {from}".into()),
		thread: None,
		from: "sender@example.com".into(),
		date: Some("2024-01-01T12:00:00Z".into()),
		show_subject: true,
		show_from: true,
		show_date: true,
		text_parts: vec!["line1".into(), "line2 {subject}".into()],
		attachments: vec![],
	}
}

fn transport (extra: &str) -> Result<std::sync::Arc<WebhookTransport>> {
	let settings = config(&format!(r#"
		source_file = "smtp2msg.toml"
		[discord]
		backend = "webhook"
		{extra}
	"#))?;
	WebhookTransport::new(&settings, "discord")
}

#[test]
fn inline_template_renders_placeholders_once () -> Result<()> {
	let transport = transport(r#"
		template = '{"content":"{from}: {subject}","body":"{body}","iso":"{date_iso}","keep":"{unknown}"}'
	"#)?;
	let payload = transport.render(&message())?;
	ensure_eq!(payload.get("content").and_then(JsonValue::as_str),
		Some("sender@example.com: Hi {from}"));
	ensure_eq!(payload.get("body").and_then(JsonValue::as_str),
		Some("line1\n\nline2 {subject}"));
	ensure_eq!(payload.get("iso").and_then(JsonValue::as_str),
		Some("2024-01-01T12:00:00Z"));
	ensure_eq!(payload.get("keep").and_then(JsonValue::as_str), Some("{unknown}"));
	Ok(())
}

#[test]
fn template_file_is_relative_to_config () -> Result<()> {
	static NEXT: AtomicUsize = AtomicUsize::new(0);
	let dir: PathBuf = std::env::temp_dir().join(format!("smtp2msg-webhook-{}-{}",
		std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
	fs::create_dir(&dir).stack()?;
	let template_path = dir.join("payload.json");
	fs::write(&template_path, r#"{"content":"{subject}"}"#).stack()?;
	let debug_path = dir.join("debug.json");
	fs::write(&debug_path, r#"{"text":"{body}"}"#).stack()?;
	let source_file = dir.join("smtp2msg.toml");
	let source = format!(r#"
		source_file = "{}"
		[discord]
		backend = "webhook"
		template_file = "payload.json"
		debug_template_file = "debug.json"
	"#, source_file.display());
	let settings = config(&source)?;

	let transport = WebhookTransport::new(&settings, "discord")?;
	let payload = transport.render(&message())?;
	ensure_eq!(payload.get("content").and_then(JsonValue::as_str), Some("Hi {from}"));
	fs::remove_dir_all(&dir).stack()?;
	Ok(())
}

#[test]
fn bounded_placeholders_count_characters_and_reject_overflow () -> Result<()> {
	let mut message = message();
	message.subject = Some("Привіт".into());
	let fitting = transport(r#"
		template = '{"subject":"{subject:6}"}'
	"#)?;
	let payload = fitting.render(&message)?;
	ensure_eq!(payload.get("subject").and_then(JsonValue::as_str), Some("Привіт"));

	let too_small = transport(r#"
		template = '{"subject":"{subject:5}"}'
	"#)?;
	let error = too_small.render(&message).expect_err("overflow must fail");
	let text = error.to_string();
	ensure!(text.contains("subject:5"), "error must name the placeholder: {text}");
	ensure!(text.contains("6 characters"), "error must report the actual size: {text}");
	ensure!(text.contains("max 5"), "error must report the limit: {text}");
	Ok(())
}

#[test]
fn optional_empty_placeholders_omit_fields_and_empty_objects () -> Result<()> {
	let transport = transport(r#"
		template = '{"content":"{from}","timestamp":"{date_iso?:64}","footer":{"text":"{date?:2048}"},"marker":"x{date?}","tags":["{thread?}","{from}"]}'
	"#)?;
	let mut without_date = message();
	without_date.date = None;
	without_date.thread = None;
	let payload = transport.render(&without_date)?;
	ensure_eq!(payload.get("content").and_then(JsonValue::as_str), Some("sender@example.com"));
	ensure!(payload.get("timestamp").is_none(), "empty optional timestamp must be omitted");
	ensure!(payload.get("footer").is_none(), "empty nested optional object must be omitted");
	ensure_eq!(payload.get("marker").and_then(JsonValue::as_str), Some("x"));
	ensure_eq!(payload.get("tags").and_then(JsonValue::as_array).map(Vec::len), Some(1));

	let payload = transport.render(&message())?;
	ensure_eq!(payload.get("timestamp").and_then(JsonValue::as_str), Some("2024-01-01T12:00:00Z"));
	ensure_eq!(payload["footer"]["text"].as_str(), Some("2024-01-01T12:00:00Z"));
	Ok(())
}

#[test]
fn malformed_placeholder_limit_fails () -> Result<()> {
	let zero = transport(r#"template = '{"body":"{body:0}"}'"#)?;
	ensure!(zero.render(&message()).is_err(), "zero limit must fail");
	let invalid = transport(r#"template = '{"body":"{body:abc}"}'"#)?;
	ensure!(invalid.render(&message()).is_err(), "non-numeric limit must fail");
	Ok(())
}

#[test]
fn template_and_template_file_are_mutually_exclusive () -> Result<()> {
	ensure!(transport("").is_err(), "neither template nor template_file must fail");
	ensure!(transport(r#"
		template = '{}'
		template_file = "payload.json"
	"#).is_err(), "both template and template_file must fail");
	ensure!(transport(r#"template = "not json""#).is_err(), "invalid JSON template must fail");
	Ok(())
}

#[test]
fn debug_template_must_be_valid_and_unambiguous () -> Result<()> {
	ensure!(transport(r#"
		template = '{}'
		debug_template = '{}'
		debug_template_file = "payload.json"
	"#).is_err(), "both debug templates must fail");
	ensure!(transport(r#"
		template = '{}'
		debug_template = "not json"
	"#).is_err(), "invalid JSON debug template must fail");
	ensure!(transport(r#"
		template = '{}'
		debug_template_file = "missing-debug-template.json"
	"#).is_err(), "missing debug template file must fail");
	Ok(())
}

fn capture_post () -> Result<(String, thread::JoinHandle<String>)> {
	let listener = TcpListener::bind("127.0.0.1:0").stack()?;
	let address = listener.local_addr().stack()?;
	let capture = thread::spawn(move || {
		let (mut stream, _) = listener.accept().unwrap();
		stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
		let mut request = Vec::new();
		let mut buffer = [0_u8; 4096];
		loop {
			let read = stream.read(&mut buffer).unwrap();
			if read == 0 {
				break;
			}
			request.extend_from_slice(&buffer[..read]);
			if let Some(head_end) = request.windows(4).position(|window| window == b"\r\n\r\n") {
				let headers = String::from_utf8_lossy(&request[..head_end]);
				let content_length = headers.lines()
					.find_map(|line| line.strip_prefix("Content-Length: ")
						.or_else(|| line.strip_prefix("content-length: ")))
					.and_then(|value| value.trim().parse::<usize>().ok())
					.unwrap_or(0);
				if request.len() >= head_end + 4 + content_length {
					break;
				}
			}
		}
		stream.write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
		String::from_utf8_lossy(&request).into_owned()
	});
	Ok((format!("http://{address}/hook"), capture))
}

#[test]
fn debug_uses_debug_template_or_delivery_template () -> Result<()> {
	let (url, capture) = capture_post()?;
	let with_debug = transport(r#"
		template = '{"text":"{body}"}'
		debug_template = '{"alert":"{body}","source":"{from}","topic":"{subject}"}'
	"#)?;
	smol::block_on(with_debug.debug(&url, "delivery failed")).stack()?;
	let request = capture.join().unwrap();
	let body = request.split("\r\n\r\n").nth(1).unwrap_or("");
	let payload: JsonValue = serde_json::from_str(body).stack()?;
	ensure_eq!(payload.get("alert").and_then(JsonValue::as_str), Some("delivery failed"));
	ensure_eq!(payload.get("source").and_then(JsonValue::as_str), Some("smtp2msg"));
	ensure_eq!(payload.get("topic").and_then(JsonValue::as_str), Some("smtp2msg diagnostic"));

	let (url, capture) = capture_post()?;
	let fallback = transport(r#"template = '{"text":"{body}"}'"#)?;
	smol::block_on(fallback.debug(&url, "delivery failed")).stack()?;
	let request = capture.join().unwrap();
	let body = request.split("\r\n\r\n").nth(1).unwrap_or("");
	let payload: JsonValue = serde_json::from_str(body).stack()?;
	ensure_eq!(payload.get("text").and_then(JsonValue::as_str), Some("delivery failed"));
	Ok(())
}

#[test]
fn endpoints_must_be_http_urls () -> Result<()> {
	let transport = transport(r#"template = "{}""#)?;
	let uri = transport.decode_endpoint("hook", config::Value::from("https://example.com/hook"))?;
	ensure_eq!(uri, "https://example.com/hook");
	ensure!(transport.decode_endpoint("hook", config::Value::from("not-a-url")).is_err());
	ensure!(transport.decode_endpoint("hook", config::Value::from("http://")).is_err());
	ensure!(transport.decode_endpoint("hook", config::Value::from("https://")).is_err());
	ensure!(transport.decode_endpoint("hook", config::Value::from("http:///path")).is_err());
	ensure!(transport.decode_endpoint("hook", config::Value::from("http://:80/hook")).is_err());
	ensure!(transport.decode_endpoint("hook", config::Value::from("ftp://example.com/hook")).is_err());
	ensure!(transport.decode_endpoint("hook", config::Value::from(42)).is_err());
	Ok(())
}

#[test]
fn loader_dispatches_on_backend_field_for_arbitrary_labels () -> Result<()> {
	let settings = config(r#"
		source_file = "smtp2msg.toml"
		default = "root"
		fields = []
		domains = ["example.com"]
		backends = ["discord"]
		[access]
		root = "hook"
		[discord]
		backend = "webhook"
		template = '{"content":"{subject}"}'
		[discord.access]
		hook = "https://example.com/hook"
	"#)?;
	let server = smtp2msg::mail::MailServer::new(settings)?;
	let endpoints = server.destinations("stranger@example.com")?;
	ensure_eq!(endpoints.len(), 1);
	ensure_eq!(endpoints[0].value, "https://example.com/hook");

	let mut missing_backend = config(r#"
		source_file = "smtp2msg.toml"
		default = "root"
		fields = []
		domains = ["example.com"]
		backends = ["discord"]
		[access]
		root = "hook"
		[discord]
		template = "{}"
		[discord.access]
		hook = "https://example.com/hook"
	"#)?;
	ensure!(smtp2msg::mail::MailServer::new(missing_backend.clone()).is_err(),
		"backend field must be required");
	missing_backend = config(r#"
		source_file = "smtp2msg.toml"
		default = "root"
		fields = []
		domains = ["example.com"]
		backends = ["discord"]
		[access]
		root = "hook"
		[discord]
		backend = "unknown"
		template = "{}"
		[discord.access]
		hook = "https://example.com/hook"
	"#)?;
	ensure!(smtp2msg::mail::MailServer::new(missing_backend).is_err(),
		"unknown backend type must fail");
	Ok(())
}

#[test]
fn deliver_posts_rendered_json_with_user_agent () -> Result<()> {
	let (url, capture) = capture_post()?;
	let transport = transport(r#"
		user_agent = "TestAgent/1"
		template = '{"content":"{from}: {subject}"}'
	"#)?;
	smol::block_on(transport.deliver(&url, &message())).stack()?;
	let request = capture.join().unwrap();
	let lower = request.to_ascii_lowercase();
	ensure!(request.starts_with("POST /hook HTTP/1.1\r\n"), "unexpected request: {request}");
	ensure!(lower.contains("user-agent: testagent/1"), "missing user-agent: {request}");
	ensure!(lower.contains("content-type: application/json"), "missing content-type: {request}");
	let body = request.split("\r\n\r\n").nth(1).unwrap_or("");
	let payload: JsonValue = serde_json::from_str(body).stack()?;
	ensure_eq!(payload.get("content").and_then(JsonValue::as_str),
		Some("sender@example.com: Hi {from}"));
	Ok(())
}
