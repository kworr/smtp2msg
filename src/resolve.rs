//! Delivery-endpoint resolver.
//!
//! `[access]` and every `[<backend>.access]` share one key space. A value is a
//! redirect when it is mail-shaped (`user` or `user@domain`), and an endpoint
//! otherwise (a Telegram chat id, a webhook URL).
//!
//! Everything is resolved once, eagerly, so a broken configuration refuses to
//! start instead of failing on the first message.

use std::{
	collections::{
		HashMap,
		HashSet,
	},
	fmt::Debug,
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

use crate::backend::Backend;

/// Local part: must start with an alphanumeric, then letters/digits/`._-`.
pub static RE_LOCAL: LazyLock<Regex> = LazyLock::new(|| {
	RegexBuilder::new(r"^[a-z0-9][a-z0-9._-]*$")
		.case_insensitive(true).build().expect("Invalid local part regex")
});
pub static RE_DOMAIN: LazyLock<Regex> = LazyLock::new(|| {
	Regex::new(r"^[a-z0-9]([-a-z0-9]*[a-z0-9])?(\.[a-z0-9]([-a-z0-9]*[a-z0-9])?)*$").expect("Invalid domain regex")
});

/// One configured entry: either an unresolved redirect or a concrete target.
#[derive(Clone, Debug)]
pub enum Entry {
	/// Address (unresolved).
	Pointer(String),
	/// Endpoint value and the backend that owns it.
	Target(String, Arc<dyn Backend>),
}

/// A concrete destination.
#[derive(Clone, Debug)]
pub struct Endpoint {
	pub backend: Arc<dyn Backend>,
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
	/// Configured entries, lowercase key -> entries.
	entries: HashMap<Arc<Mailbox>, Vec<Entry>>,
	/// Fully resolved mailbox -> destinations.
	resolved: HashMap<Arc<Mailbox>, Vec<Endpoint>>,
}

impl Resolver {
	/// Builds and resolves the routing table.
	///
	/// # Arguments
	/// * `backends` - backend labels; these also name virtual domains in
	///   redirects.
	/// * `domains` - accepted mail domains, lowercase.
	/// * `entries` - every key from `[access]` and the backend blocks.
	///
	/// # Errors
	/// Returns an error for an `@` key in a backend block, a redirect to a
	/// domain that is neither accepted nor a backend label, or a redirect whose
	/// target cannot be resolved.
	pub fn new (
		backends: HashMap<String, Arc<dyn Backend>>,
		domains: HashSet<String>,
		entries: HashMap<Arc<Mailbox>, Vec<Entry>>,
	) -> Result<Resolver> {
		let known: HashSet<String> = domains.iter()
			.chain(backends.keys()).cloned().collect();

		for (key, entries) in &entries {
			for entry in entries {
				match entry {
					Entry::Target(_, _) => {
						if key.domain()?.is_some() {
							bail!("Config error: key {key:?} contains '@domain' inside a backend block.\n\
								Addressed mailboxes belong in [access]; backend blocks hold endpoints only.");
						}
					},
					Entry::Pointer(target) => {
						if let Some(domain) = mail_domain(target)
							&& !known.contains(&domain)
						{
							bail!("Config error: {key:?} points to {target:?}, but domain {domain:?} \
								is neither accepted in `domains` nor a backend label.");
						}
					},
				}
			}
		}

		let mut resolver = Resolver {
			domains,
			entries,
			resolved: HashMap::new(),
		};
		resolver.resolve_all()?;
		Ok(resolver)
	}

	/// Resolves a recipient address.
	///
	/// # Returns
	/// `Ok(Some(endpoints))` for a known mailbox, `Ok(None)` for an unknown
	/// name (the SMTP layer falls back to its default), and `Err` for an
	/// address from a domain that is not accepted.
	pub fn lookup (&self, address: &str) -> Result<Option<&[Endpoint]>> {
		let mailbox = Mailbox::new(address);
		if let Some(domain) = mailbox.domain()?
			&& !self.domains.contains(domain)
		{
			bail!("Email address {address:?} is not from an allowed domain.");
		}
		if let Some(endpoints) = self.resolved.get(&mailbox) {
			return Ok(Some(endpoints.as_slice()));
		}
		// The exact address is looked up as configured; when it is not there,
		// the bare name it would fall back to is.
		let bare = Mailbox::new(mailbox.user()?);
		Ok(self.resolved.get(&bare).map(Vec::as_slice))
	}

	/// Number of resolved mailboxes (diagnostics and tests).
	pub fn resolved_count (&self) -> usize {
		self.resolved.len()
	}

	/// Iteratively resolves entries until no new mailbox can be resolved.
	///
	/// Direct targets resolve first; redirects resolve once every target they
	/// point to is already resolved. When a pass makes no progress while
	/// entries remain, those entries are dangling or cyclic.
	fn resolve_all (&mut self) -> Result<()> {
		let mut pending: Vec<Arc<Mailbox>> = self.entries.keys().cloned().collect();
		loop {
			let mut next: Vec<Arc<Mailbox>> = Vec::new();
			let mut resolved_now: Vec<(Arc<Mailbox>, Vec<Endpoint>)> = Vec::new();
			for key in pending {
				match self.resolve_one(&key)? {
					Some(endpoints) => resolved_now.push((key, endpoints)),
					None => next.push(key),
				}
			}
			let progress = !resolved_now.is_empty();
			for (key, endpoints) in resolved_now {
				self.resolved.insert(key, endpoints);
			}
			if next.is_empty() {
				return Ok(());
			}
			if !progress {
				let mut names: Vec<&str> = next.iter().map(|key| key.address.as_str()).collect();
				names.sort_unstable();
				bail!("Config error: unresolved mailbox entries: {}", names.join(", "));
			}
			pending = next;
		}
	}

	/// Resolves every entry of one mailbox, or returns `None` when a redirect
	/// target has not been resolved yet.
	fn resolve_one (&self, key: &Arc<Mailbox>) -> Result<Option<Vec<Endpoint>>> {
		let entries = self.entries.get(key)
			.with_context(|| format!("Missing configured entry for {key:?}"))?;
		let mut endpoints = Vec::new();
		for entry in entries {
			match entry {
				Entry::Target(value, backend) => endpoints.push(Endpoint {
					backend: backend.clone(),
					value: value.clone(),
				}),
				Entry::Pointer(target) => {
					let target = Mailbox::new(target);
					let candidate = if self.entries.contains_key(&target) {
						target
					} else {
						let bare = Mailbox::new(target.user()?);
						if self.entries.contains_key(&bare) {
							bare
						} else {
							bail!("Config error: {key:?} points to {target:?}, which is not configured.");
						}
					};
					match self.resolved.get(&candidate) {
						Some(found) => endpoints.extend(found.iter().cloned()),
						None => return Ok(None),
					}
				},
			}
		}
		Ok(Some(endpoints))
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
