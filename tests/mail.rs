use smtp2msg::mail::MailServer;

use config::FileFormat::Toml;
use stacked_errors::{
	Result,
	StackableErr,
	ensure,
	ensure_eq,
};

fn parse_server (source: &str) -> Result<MailServer> {
	MailServer::new(config::Config::builder()
		.add_source(config::File::from_str(source, Toml))
		.build()
		.stack()?)
}

fn server (extra: &str) -> Result<MailServer> {
	parse_server(&format!(r#"
		source_file = "smtp2msg.toml"
		default = "fallback"
		fields = ["date", "from", "subject"]
		domains = ["example.com", "telegram"]
		backends = ["telegram"]
		[telegram]
		backend = "telegram"
		api_key = "test-api-key"
		api_gateway = "https://api.telegram.org"
		{extra}
	"#))
}

fn destination_values (server: &MailServer, address: &str) -> Result<Vec<String>> {
	Ok(server.destinations(address)?
		.into_iter()
		.map(|endpoint| endpoint.value)
		.collect())
}

#[test]
fn destinations_properly_resolves_addresses () -> Result<()> {
	let server = server(r#"
		[access]
		fallback = "defaultbox@telegram"
		root = "someone@telegram"
		halp = "nobody"
		help = "nobody"
		[telegram.access]
		defaultbox = "-1"
		someone = "1"
		nobody = "2"
		numeric = 168949603
	"#)?;
	let cases = [
		("someone@example.com", "1"),	// bare fallback from an accepted domain
		("someone@telegram", "1"),	// explicit domain == backend label
		("someone", "1"),		// bare
		("root", "1"),			// root redirect: user@telegram -> someone
		("help", "2"),			// bare redirect to the bare endpoint nobody
		("nobody@example.com", "2"),	// bare fallback onto an endpoint
		("SOMEONE@telegram", "1"),	// uppercase local part
		("someone@TELEGRAM", "1"),	// uppercase domain
		("numeric@example.com", "168949603"),	// native TOML integer endpoint
		("stranger@example.com", "-1"),	// unknown name in an accepted domain -> default
	];
	for (email, id) in cases {
		ensure_eq!(destination_values(&server, email)?, vec![id.to_string()],
			format!("email [{email}] expected to return id [{id}]"));
	}
	let cases = [
		"someone@otherdomain.net",  // not accepted
		"@example.com",             // empty local part
		"some@one@example.com",     // more than one '@'
		"someone@example.com.evil",
	];
	for email in cases {
		ensure!(server.destinations(email).is_err(), format!("this email should be rejected: {email}"));
	}
	Ok(())
}

#[test]
fn wrong_server_config () -> Result<()> {
	let configs = [
		// no domains at all
		r#"
		source_file = "smtp2msg.toml"
		default = "fallback"
		fields = []
		backends = ["telegram"]
		[telegram]
		backend = "telegram"
		api_key = "test-api-key"
		[access]
		fallback = "fallback@example.com"
		[telegram.access]
		fallback = "-1"
		"#,
		// no [access] table
		r#"
		source_file = "smtp2msg.toml"
		default = "fallback"
		fields = []
		domains = ["example.com"]
		backends = ["telegram"]
		[telegram]
		backend = "telegram"
		api_key = "test-api-key"
		[telegram.access]
		fallback = "-1"
		"#,
		// missing api_key
		r#"
		source_file = "smtp2msg.toml"
		default = "fallback"
		fields = []
		domains = ["example.com"]
		backends = ["telegram"]
		[telegram]
		backend = "telegram"
		api_gateway = "https://api.telegram.org"
		[access]
		fallback = "fallback@example.com"
		[telegram.access]
		fallback = "-1"
		"#,
		// redirect to a domain that is neither accepted nor a backend
		r#"
		source_file = "smtp2msg.toml"
		default = "fallback"
		fields = []
		domains = ["example.com"]
		backends = ["telegram"]
		[telegram]
		backend = "telegram"
		api_key = "test-api-key"
		[access]
		fallback = "fallback@nowhere"
		[telegram.access]
		fallback = "-1"
		"#,
		// redirect cycle (unresolved fixed point)
		r#"
		source_file = "smtp2msg.toml"
		default = "fallback"
		fields = []
		domains = ["example.com"]
		backends = ["telegram"]
		[telegram]
		backend = "telegram"
		api_key = "test-api-key"
		[access]
		fallback = "a@example.com"
		a = "fallback@example.com"
		"#,
		// '@' key inside a backend block
		r#"
		source_file = "smtp2msg.toml"
		default = "fallback"
		fields = []
		domains = ["example.com"]
		backends = ["telegram"]
		[telegram]
		backend = "telegram"
		api_key = "test-api-key"
		[access]
		fallback = "fallback"
		[telegram.access]
		"fallback@example.com" = "-1"
		"#,
		// Telegram endpoint is not an i64 chat id
		r#"
		source_file = "smtp2msg.toml"
		default = "fallback"
		fields = []
		domains = ["example.com"]
		backends = ["telegram"]
		[telegram]
		backend = "telegram"
		api_key = "test-api-key"
		[access]
		fallback = "fallback@example.com"
		[telegram.access]
		fallback = "@channel"
		"#,
		// missing default recipient
		r#"
		source_file = "smtp2msg.toml"
		fields = []
		domains = ["example.com"]
		backends = ["telegram"]
		[telegram]
		backend = "telegram"
		api_key = "test-api-key"
		[access]
		fallback = "fallback@example.com"
		[telegram.access]
		fallback = "-1"
		"#,
		// empty redirect array
		r#"
		source_file = "smtp2msg.toml"
		default = "fallback"
		fields = []
		domains = ["example.com"]
		backends = ["telegram"]
		[telegram]
		backend = "telegram"
		api_key = "test-api-key"
		[access]
		fallback = []
		"#,
		// empty endpoint array
		r#"
		source_file = "smtp2msg.toml"
		default = "fallback"
		fields = []
		domains = ["example.com"]
		backends = ["telegram"]
		[telegram]
		backend = "telegram"
		api_key = "test-api-key"
		[access]
		fallback = "fallback@example.com"
		[telegram.access]
		fallback = []
		"#,
	];
	for config in configs {
		ensure!(parse_server(config).is_err(), format!("this config shouldn't be valid:\n{config}"));
	}
	Ok(())
}
