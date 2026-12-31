use smtp2tg::mail::MailServer;

use config::FileFormat::Toml;
use stacked_errors::{
	Result,
	StackableErr,
	ensure,
	ensure_eq,
};

use tgbot::types::ChatPeerId;

fn server (extra: &str) -> Result<MailServer> {
	MailServer::new(config::Config::builder()
		.add_source(config::File::from_str(&format!(r#"
			source_file = "smtp2tg.toml"
			default = -1
			api_key = "test-api-key"
			api_gateway = "https://api.telegram.org"
			fields = ["date", "from", "subject"]
			domains = ["example.com", "telegram"]
			backends = ["telegram"]
			{extra}
		"#), Toml))
		.build()
		.stack()?)
}

#[test]
fn get_id_properly_resolves_addresses () -> Result<()> {
	let server = server(r#"
		[access]
		root = "someone@telegram"
		halp = "nobody"
		help = "nobody"
		[telegram.access]
		someone = "1"
		nobody = "2"
	"#)?;
	let cases = [
		("someone@example.com", 1),	// bare fallback from an accepted domain
		("someone@telegram", 1),	// explicit domain == backend label
		("someone", 1),			// bare
		("root", 1),			// root redirect: user@telegram -> someone
		("help", 2),			// bare redirect to the bare endpoint nobody
		("nobody@example.com", 2),	// bare fallback onto an endpoint
		("SOMEONE@telegram", 1),	// uppercase local part
		("someone@TELEGRAM", 1),	// uppercase domain
		("stranger@example.com", -1),	// unknown name in an accepted domain -> default
	];
	for (email, id) in cases {
		ensure_eq!(server.get_id(email)?, ChatPeerId::from(id), format!("email [{email}] expected to return id [{id}]"));
	}
	let cases = [
		"someone@otherdomain.net",  // not accepted
		"@example.com",             // empty local part
		"some@one@example.com",     // more than one '@'
		"someone@example.com.evil",
	];
	for email in cases {
		ensure!(server.get_id(email).is_err(), format!("this email should be rejected: {email}"));
	}
	Ok(())
}

#[test]
fn wrong_server_config () -> Result<()> {
	let base = r#"
		api_key = "test-api-key"
		api_gateway = "https://api.telegram.org"
		fields = ["date", "from", "subject"]
	"#;
	let configs = [
		r#"
		domains = []
		[access]
		root = "root@telegram"
		[telegram.access]
		root = "-1"
		"#,
		r#"
		domains = ["example.com"]
		[access]
		root = "root@telegram"
		[telegram.access]
		root = "-1"
		"#,	// root domain is neither accepted nor a backend — see below
	];
	let _ = (base, configs);

	let ok = |extra: &str| server(&format!("{base}{extra}")).is_ok();
	let configs = [
		// no domains at all
		r#"
		domains = []
		[access]
		root = "root@telegram"
		[telegram.access]
		root = "-1"
		"#,
		// no [access] table
		r#"
		domains = ["example.com"]
		[telegram.access]
		root = "-1"
		"#,
		// missing api_key
		r#"
		api_key = "test-api-key"
		domains = ["example.com"]
		[access]
		root = "root@telegram"
		[telegram.access]
		root = "-1"
		"#,
		// redirect to a domain that is neither accepted nor a backend
		r#"
		domains = ["example.com"]
		[access]
		root = "root@nowhere"
		[telegram.access]
		root = "-1"
		"#,
		// redirect cycle
		r#"
		domains = ["example.com"]
		[access]
		root = "a@example.com"
		a = "root@example.com"
		"#,
		// '@' key inside a backend block
		r#"
		domains = ["example.com"]
		[access]
		root = "root@example.com"
		[telegram.access]
		"root@example.com" = "-1"
		"#,
	];
	for extra in configs {
		ensure!(!ok(extra), format!("this config shouldn't be valid:\n{extra}"));
	}
	Ok(())
}
