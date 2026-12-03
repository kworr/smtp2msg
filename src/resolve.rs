//! Delivery-endpoint resolver.
//!
//! `[access]` and every `[<backend>.access]` share one key space. A value is a
//! redirect when it is mail-shaped (`user` or `user@domain`), and an endpoint
//! otherwise (a Telegram chat id, a webhook URL).
//!
//! Everything is resolved once, eagerly, so a broken configuration refuses to
//! start instead of failing on the first message.

use crate::utils::RE_DOMAIN;

use std::{
	collections::{
		HashMap,
		HashSet,
	},
	sync::LazyLock,
};

use regex::{
	Regex,
	RegexBuilder,
};
use stacked_errors::{
	Result,
	StackableErr,
	bail,
};

/// Local part: must start with an alphanumeric, then letters/digits/`._-`.
pub static RE_LOCAL: LazyLock<Regex> = LazyLock::new(|| {
	RegexBuilder::new(r"^[a-z0-9][a-z0-9._-]*$")
		.case_insensitive(true).build().expect("Invalid local part regex")
});

/// Where an entry was defined.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
	/// `[access]`, keyed by recipient name.
	Access,
	/// `[<backend>.access]`, keyed by recipient name, valued with endpoints.
	Backend,
}

/// One configured entry: the raw value and the block it came from.
#[derive(Clone, Debug)]
pub struct Entry {
	pub target: String,
	pub section: Section,
	/// Backend label; empty for `[access]` entries.
	pub backend: String,
}

/// A concrete destination.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Endpoint {
	pub backend: String,
	pub value: String,
}

/// Parsed name: `user` optionally followed by `@domain`. Always lowercase.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mailbox {
	pub user: String,
	pub domain: Option<String>,
}

impl Mailbox {
	/// Lowercase key used for lookup and cycle detection.
	pub fn key (&self) -> String {
		match &self.domain {
			Some(domain) => format!("{}@{domain}", self.user),
			None => self.user.clone(),
		}
	}
}

/// Routing table, resolved in full at construction.
#[derive(Debug)]
pub struct Resolver {
	domains: HashSet<String>,
	/// Configured entries, lowercase key -> entry.
	entries: HashMap<String, Entry>,
	/// Fully resolved mailbox -> destination (only names that resolve).
	resolved: HashMap<String, Endpoint>,
}

impl Resolver {
	/// Builds and resolves the routing table.
	///
	/// # Arguments
	/// * `backends` - backend labels in priority order; these name blocks and
	///   are also valid domains in redirects.
	/// * `domains` - accepted mail domains, lowercase.
	/// * `entries` - every key from `[access]` and the backend blocks.
	///
	/// # Errors
	/// Returns an error for an `@` key in a backend block, a mail-shaped
	/// endpoint value, a redirect to a domain that is neither accepted nor a
	/// backend label, a redirect cycle, or a redirect to a name that is not
	/// configured.
	pub fn new (
		backends: &[String],
		domains: &HashSet<String>,
		entries: HashMap<String, Entry>,
	) -> Result<Resolver> {
		let known: HashSet<String> = domains.iter()
			.chain(backends).cloned().collect();

		for (key, entry) in &entries {
			if entry.section == Section::Backend {
				if key.contains('@') {
					bail!("Config error: key {key:?} contains '@' inside a backend block.\n\
						Addressed mailboxes belong in [access]; backend blocks hold endpoints only.");
				}
				if looks_like_mail(&entry.target) {
					bail!("Config error: endpoint {key:?} has a mail-shaped value {:?}.\n\
						Endpoints are chat ids or URLs; redirects belong in [access].",
						entry.target);
				}
			}
			if let Some(domain) = mail_domain(&entry.target)
				&& !known.contains(&domain)
			{
				bail!("Config error: {key:?} points to {:?}, but domain {domain:?} \
					is neither accepted in `domains` nor a backend label.",
					entry.target);
			}
		}

		let mut resolver = Resolver {
			domains: domains.clone(),
			entries,
			resolved: HashMap::new(),
		};
		let keys: Vec<String> = resolver.entries.keys().cloned().collect();
		for key in keys {
			resolver.resolve_key(&key)
				.with_context(|| format!("while resolving {key:?}"))?;
		}
		Ok(resolver)
	}

	/// Resolves a recipient address.
	///
	/// # Returns
	/// `Ok(Some(endpoint))` for a known mailbox, `Ok(None)` for an unknown name
	/// (the SMTP layer refuses it), and `Err` for an address from a domain that
	/// is not accepted.
	pub fn lookup (&self, address: &str) -> Result<Option<&Endpoint>> {
		let mailbox = parse_mailbox(address)?;
		if let Some(domain) = &mailbox.domain
			&& !self.domains.contains(domain)
		{
			bail!("Email address {address:?} is not from an allowed domain.");
		}
		// The exact address is looked up as configured; when it is not there,
		// the bare name it would fall back to is.
		Ok(self.resolved.get(&mailbox.key())
			.or_else(|| self.resolved.get(&mailbox.user)))
	}

	/// Number of resolved mailboxes (diagnostics and tests).
	pub fn resolved_count (&self) -> usize {
		self.resolved.len()
	}

	fn resolve_key (&mut self, key: &str) -> Result<Option<Endpoint>> {
		// Walk the redirect chain. `depth` counts how many times each name was
		// reached: reaching the same name twice is fine only when the second
		// time goes through the bare-name fallback (`user@dom` -> `user`), and
		// three times is never productive.
		let mut depth: HashMap<String, u8> = HashMap::new();
		let mut current = key.to_owned();
		loop {
			if let Some(endpoint) = self.endpoint_of(&current) {
				self.resolved.insert(key.to_owned(), endpoint.clone());
				return Ok(Some(endpoint));
			}
			if let Some(done) = self.resolved.get(&current).cloned() {
				self.resolved.insert(key.to_owned(), done.clone());
				return Ok(Some(done));
			}
			let Some(entry) = self.entries.get(&current) else {
				bail!("Config error: {current:?} is not configured.");
			};
			let target = entry.target.to_lowercase();
			let Some((next, fell_back)) = self.next_hop(&target) else {
				bail!("Config error: redirect from {key:?} leads nowhere: \
					{target:?} is neither an entry nor a known mailbox.");
			};
			// Reaching a name twice is allowed only via a bare-name fallback;
			// anything else means the chain is going in circles.
			let count = depth.entry(next.clone()).or_default();
			if *count > 0 && !fell_back {
				bail!("Config error: redirect cycle involving {next:?}.");
			}
			*count += 1;
			if *count > 2 {
				bail!("Config error: redirect cycle involving {next:?}.");
			}
			current = next;
		}
	}

	/// The endpoint a configured key stands for, if it is one.
	fn endpoint_of (&self, key: &str) -> Option<Endpoint> {
		let entry = self.entries.get(key)?;
		(entry.section == Section::Backend).then(|| Endpoint {
			backend: entry.backend.clone(),
			value: entry.target.clone(),
		})
	}

	/// Next key to try for a redirect value, and whether it is a fallback.
	///
	/// A `user@domain` value matches the exact key first, then falls back to the
	/// bare `user`, because the domain part is usually just where the same
	/// mailbox lives.
	fn next_hop (&self, target: &str) -> Option<(String, bool)> {
		if self.entries.contains_key(target) {
			return Some((target.to_owned(), false));
		}
		let (user, _) = target.rsplit_once('@')?;
		self.entries.contains_key(user).then(|| (user.to_owned(), true))
	}
}

/// Is the value mail-shaped: exactly one `@`, with a sane local part and a
/// domain. Hostname-shaped values without `@` (e.g. a chat id) are endpoints.
fn looks_like_mail (value: &str) -> bool {
	matches!(value.to_lowercase().rsplit_once('@'),
		Some((user, domain)) if !user.is_empty() && !user.contains('@')
			&& RE_DOMAIN.is_match(domain))
}

/// The domain of a mail-shaped value, if any.
fn mail_domain (value: &str) -> Option<String> {
	let lowered = value.to_lowercase();
	if RE_DOMAIN.is_match(&lowered) {
		return None;
	}
	lowered.rsplit_once('@')
		.map(|(_, domain)| domain.to_owned())
		.filter(|domain| !domain.is_empty())
}

/// Parses `user` or `user@domain`, lowercasing both parts.
pub fn parse_mailbox (address: &str) -> Result<Mailbox> {
	let address = address.to_lowercase();
	match address.rsplit_once('@') {
		Some((user, domain)) => {
			if user.is_empty() || user.contains('@') || domain.is_empty() {
				bail!("Invalid email address {address:?}: malformed local part or domain.");
			}
			Ok(Mailbox {
				user: user.to_owned(),
				domain: Some(domain.to_owned()),
			})
		},
		None => {
			if !RE_LOCAL.is_match(&address) {
				bail!("Invalid email address {address:?}: bad local part.");
			}
			Ok(Mailbox {
				user: address,
				domain: None,
			})
		},
	}
}
