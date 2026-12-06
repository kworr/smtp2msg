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
	sync::{
		Arc,
		LazyLock,
	},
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
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Mailbox {
	pub address: String,
	pos: Option<usize>,
}

impl Mailbox {
	/// Parses `user` or `user@domain`, lowercasing both parts.
	pub fn new (address: &str) -> Arc<Mailbox> {
		let address = address.to_lowercase().to_owned();
		let pos = address.find('@');
		Arc::new(Mailbox{ address, pos })
	}

	pub fn user (&self) -> Result<&str> {
		let user = if let Some(pos) = self.pos {
			&self.address[..pos]
		} else {
			&self.address
		};
		if user.is_empty() || user.contains('@') || !RE_LOCAL.is_match(user) {
			bail!("Invalid email address {:?}: bad local part.", self.address);
		}
		Ok(user)
	}

	pub fn domain (&self) -> Result<Option<&str>> {
		let domain = self.pos.map(|pos| &self.address[pos+1..]);
		if let Some(domain) = domain && domain.is_empty() {
			bail!("Invalid email address {:?}: malformed domain.", self.address);
		}
		Ok(domain)
	}
}

/// Routing table, resolved in full at construction.
#[derive(Debug)]
pub struct Resolver {
	domains: HashSet<String>,
	/// Configured entries, lowercase key -> entry.
	entries: HashMap<Arc<Mailbox>, Entry>,
	/// Fully resolved mailbox -> destination (only names that resolve).
	resolved: HashMap<Arc<Mailbox>, Endpoint>,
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
		domains: HashSet<String>,
		entries: HashMap<Arc<Mailbox>, Entry>,
	) -> Result<Resolver> {
		let known: HashSet<String> = domains.iter()
			.chain(backends).cloned().collect();

		for (key, entry) in &entries {
			if entry.section == Section::Backend && key.domain()?.is_some() {
				bail!("Config error: key {key:?} contains '@domain' inside a backend block.\n\
					Addressed mailboxes belong in [access]; backend blocks hold endpoints only.");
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
			domains,
			entries,
			resolved: HashMap::new(),
		};
		let keys: Vec<Arc<Mailbox>> = resolver.entries.keys().cloned().collect();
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
		let mailbox = Mailbox::new(address);
		if let Some(domain) = mailbox.domain()?
			&& !self.domains.contains(domain)
		{
			bail!("Email address {address:?} is not from an allowed domain.");
		}
		// The exact address is looked up as configured; when it is not there,
		// the bare name it would fall back to is.
		Ok(self.resolved.get(&mailbox)
			.or(self.resolved.get(&Mailbox::new(mailbox.user()?))))
	}

	/// Number of resolved mailboxes (diagnostics and tests).
	pub fn resolved_count (&self) -> usize {
		self.resolved.len()
	}

	fn resolve_key (&mut self, key: &Arc<Mailbox>) -> Result<Option<Endpoint>> {
		// Walk the redirect chain. `depth` stores all endpoint reached
		let mut depth: HashSet<Arc<Mailbox>> = HashSet::new();
		let mut current = key.clone();
		loop {
			if !depth.insert(current.clone()) {
				bail!("Duplicate found when resolving {key:?}: checked: {depth:?}");
			}
			if let Some(endpoint) = self.endpoint_of(&current)? {
				let target = Mailbox::new(&endpoint.value);
				if target.domain()?.is_some() {
					current = target;
					continue
				}
				self.resolved.insert(key.clone(), endpoint.clone());
				return Ok(Some(endpoint));
			}
			if let Some(done) = self.resolved.get(&current).cloned() {
				self.resolved.insert(key.to_owned(), done.clone());
				return Ok(Some(done));
			}
			let Some(entry) = self.entries.get(&current) else {
				bail!("Config error: {current:?} is not configured.");
			};
			current = self.next_hop(&Mailbox::new(&entry.target))?;
		}
	}

	/// The endpoint a configured key stands for, if it is one.
	fn endpoint_of (&self, key: &Arc<Mailbox>) -> Result<Option<Endpoint>> {
		let entry = self.entries.get(key)
			.or(self.entries.get(&Mailbox::new(key.user()?)));
		if let Some(entry) = entry {
			Ok((entry.section == Section::Backend).then(|| Endpoint {
				backend: entry.backend.clone(),
				value: entry.target.clone(),
			}))
		} else {
			Ok(None)
		}
	}

	/// Next key to try for a redirect value, and whether it is a fallback.
	///
	/// A `user@domain` value matches the exact key first, then falls back to the
	/// bare `user`, because the domain part is usually just where the same
	/// mailbox lives.
	fn next_hop (&self, target: &Arc<Mailbox>) -> Result<Arc<Mailbox>> {
		if self.entries.contains_key(target) {
			return Ok(target.clone());
		}
		let user = Mailbox::new(target.user()?);
		if self.entries.contains_key(&user) {
			return Ok(user)
		}
		bail!("Mailbox {target:?} not found.");
	}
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
