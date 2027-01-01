//! SMTP-to-message gateway main library.
//!
//! This lib provides the core functionality for receiving emails via SMTP
//! and forwarding them to configured backends (Telegram chats, Discord
//! webhooks, generic webhooks).
//!
//! As we are not actually exporting this lib there would be no local Error's
//! for now, everything will be just .stack()?'ed and propagated like in real
//! bin. The lib here is just to separate all tests from main code into tests/

pub mod backend;
pub mod backends;
pub mod mail;
pub mod resolve;

use std::io::Cursor;
