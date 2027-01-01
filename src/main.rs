//! Simple SMTP-to-message gateway. Can parse email and send it as messages
//! through configured backends (Telegram chats, webhooks); specify which
//! email addresses are available in configuration, everything else goes to
//! the default address.

use std::{
	net::TcpListener,
	os::unix::fs::PermissionsExt,
	path::Path,
};

use clap::Parser;
use smol::fs::metadata;
use stacked_errors::{
	Result,
	StackableErr,
	bail,
};

use smtp2msg::mail::MailServer;

/// SMTP-to-message gateway
#[derive(Parser, Debug)]
#[command(name = "smtp2msg")]
#[command(about = format!("SMTP-to-message gateway v{}, (C) 2024 - 2026", env!("CARGO_PKG_VERSION")), long_about = None)]
struct Args {
	/// Set configuration file location
	#[arg(short, long, default_value = "smtp2msg.toml")]
	config: String,
}

/// Main asynchronous entry point for the application. Runs the gateway using
/// the configuration selected on the command line.
///
/// The configuration file must use owner-only permissions. Once configured,
/// the SMTP server runs until it stops or encounters an error.
///
/// # Errors
/// Returns an error if the configuration file is missing, inaccessible,
/// insecure, malformed, or contains invalid required settings.
/// Also returns an error if the system hostname cannot be read or is not
/// valid UTF-8, or if mail server initialisation fails.
///
/// # Panics
/// Panics if configuring or serving the SMTP server fails.
fn main () -> Result<()> {
	smol::block_on(async move{
		let args = Args::parse();
		let settings = {
			// Load configuration defaults and overrides after checking file permissions.
			let config_file = Path::new(&args.config);
			if !config_file.try_exists().stack()? {
				bail!("Configuration file not found: {config_file:?}\n\
					Hint: Ensure the file exists and the path is correct.");
			};
			{
				let meta = metadata(config_file).await.stack()?;
				if (!0o100600 & meta.permissions().mode()) > 0 {
					bail!("Configuration file permissions are insecure {config_file:?}\n\
						Current permissions: {:o}\n\
						Required: 0600 (owner read/write only).\n\
						Fix with: chmod 600 {config_file:?}",
						meta.permissions().mode());
			}	}
			config::Config::builder()
				.set_default("source_file", args.config.as_ref()).stack()?
				
				.set_default("fields", vec!["date", "from", "subject"]).stack()?
				.set_default("hostname", "smtp2msg").stack()?
				.set_default("listen_on", "127.0.0.1:1025").stack()?
				.set_default("domains", vec!["localhost",
					hostname::get().context("Failed to get current hostname")?
					.to_str().context("Can't convert hostname to string, bad UTF-8?")?]).stack()?
				.add_source(config::File::from(config_file))
				.build()
				.with_context(|| format!(
					"Failed to parse configuration file: {config_file:?}\n\
					Check syntax against smtp2msg.toml.example.\n\
					Common issues: missing quotes, trailing commas in inline tables, or invalid types."
				))?
		};

		let listen_on = settings.get_string("listen_on").stack()?;
		let server_name = settings.get_string("hostname").stack()?;
		let core = MailServer::new(settings)?;
		let mut server = mailin_embedded::Server::new(core);

		// The port is bound explicitly in the main loop, so mailin starts once
		// this future is polled and no thread touches the socket before that.
		let listener = TcpListener::bind(&listen_on).stack()?;
		server.with_tcp_listener(listener);

		// TODO: remove unwraps when mailin-embedded bumps with better error handling
		server.with_name(server_name)
			.with_ssl(mailin_embedded::SslConfig::None).unwrap()
			.with_num_threads(1);
		server.serve().unwrap();

		Ok(())
	})
}
