//! Backend registry and configuration loading.

pub mod discord;
pub mod telegram;
pub mod webhook;

use std::sync::Arc;

use stacked_errors::{
	Result,
	StackableErr,
	bail,
};

use crate::backend::Backend;

/// Builds every backend listed in `backends`, preserving list order.
pub fn load (settings: &config::Config) -> Result<Vec<(String, Arc<dyn Backend>)>> {
	let source_file = settings.get_string("source_file")
		.context("Missing variable with original file name.\n")?;
	let names: Vec<String> = settings.get_array("backends")
		.with_context(|| format!("[{source_file}] missing \"backends\" list.\n"))?
		.iter().map(|name| name.to_string())
		.collect();
	if names.is_empty() {
		bail!("[{source_file}] \"backends\" must not be empty: nothing would know where mail goes.");
	}

	let mut backends: Vec<(String, Arc<dyn Backend>)> = Vec::with_capacity(names.len());
	for name in names {
		if settings.get_table(&name).is_err() {
			bail!("[{source_file}] backend {name:?} is listed in \"backends\" but has no [{name}] block.");
		}
		let backend_type = settings.get_string(&format!("{name}.backend"))
			.with_context(|| format!("[{source_file}] backend {name:?} needs a \"backend\" field."))?;
		let backend: Arc<dyn Backend> = match backend_type.as_str() {
			"telegram" => telegram::TelegramTransport::new(settings, &name)?,
			"webhook" => webhook::WebhookTransport::new(settings, &name)?,
			"discord" => discord::DiscordTransport::new(settings, &name)?,
			other => bail!("[{source_file}] backend {name:?} uses unknown backend type {other:?}."),
		};
		backends.push((name, backend));
	}
	Ok(backends)
}
