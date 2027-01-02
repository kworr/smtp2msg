use std::io::Cursor;

use serde_json::Value as JsonValue;
use smtp2msg::{
	backend::{
		Attachment,
		MailMessage,
	},
	backends::discord::render_message,
};
use stacked_errors::{
	Result,
	ensure,
	ensure_eq,
};

fn message () -> MailMessage {
	MailMessage {
		subject: Some("Hi".into()),
		thread: None,
		from: "sender@example.com".into(),
		date: Some("2024-01-01T12:00:00Z".into()),
		show_subject: true,
		show_from: true,
		show_date: true,
		text_parts: vec!["body".into()],
		attachments: vec![],
	}
}

#[test]
fn renders_embed_and_disables_mentions () -> Result<()> {
	let (payload, files) = render_message(&message(), "smtp2msg")?;
	ensure!(files.is_empty());
	ensure_eq!(payload.get("username").and_then(JsonValue::as_str), Some("smtp2msg"));
	ensure_eq!(payload.get("content").and_then(JsonValue::as_str), Some("sender@example.com: Hi"));
	ensure_eq!(payload.get("allowed_mentions").and_then(|v| v.get("parse"))
		.and_then(JsonValue::as_array).map(Vec::len), Some(0));
	let embed = &payload["embeds"][0];
	ensure_eq!(embed["author"]["name"].as_str(), Some("sender@example.com"));
	ensure_eq!(embed["title"].as_str(), Some("Hi"));
	ensure_eq!(embed["description"].as_str(), Some("body"));
	ensure_eq!(embed["timestamp"].as_str(), Some("2024-01-01T12:00:00Z"));
	ensure_eq!(embed["footer"]["text"].as_str(), Some("2024-01-01T12:00:00Z"));
	Ok(())
}

#[test]
fn oversized_body_becomes_attachment () -> Result<()> {
	let mut message = message();
	message.text_parts = vec!["x".repeat(4097)];
	let (payload, files) = render_message(&message, "smtp2msg")?;
	ensure_eq!(payload["embeds"][0]["description"].as_str(), Some("(body attached)"));
	ensure_eq!(files.len(), 1);
	ensure_eq!(files[0].name, "Attachment.txt");
	ensure_eq!(files[0].data.get_ref().len(), 4097);
	Ok(())
}

#[test]
fn extra_parts_and_mail_attachments_become_unique_files () -> Result<()> {
	let mut message = message();
	message.text_parts = vec!["x".repeat(4096), "second".into()];
	message.attachments = vec![Attachment {
		data: Cursor::new(b"payload".to_vec()),
		name: "Attachment.txt".into(),
	}];
	let (payload, files) = render_message(&message, "smtp2msg")?;
	ensure_eq!(payload["embeds"][0]["description"].as_str().map(str::len), Some(4096));
	ensure_eq!(files.len(), 2);
	ensure_eq!(files[0].name, "Attachment.txt");
	ensure_eq!(files[1].name, "Attachment-2.txt");
	Ok(())
}

#[test]
fn over_limit_fields_fail () -> Result<()> {
	let mut long_author = message();
	long_author.from = "a".repeat(257);
	ensure!(render_message(&long_author, "smtp2msg").is_err(), "oversized author must fail");
	let mut unicode_subject = message();
	unicode_subject.subject = Some("Привіт".into());
	let (_, files) = render_message(&unicode_subject, "smtp2msg")?;
	ensure!(files.is_empty());
	unicode_subject.subject = Some("я".repeat(257));
	ensure!(render_message(&unicode_subject, "smtp2msg").is_err(), "oversized title must fail");
	Ok(())
}
