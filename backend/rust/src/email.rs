//! The person's own mailboxes over IMAP and SMTP (pinned Node server/email/): the sealed store of mailboxes and their
//! passwords, the rules for what a connect or an outgoing-server check may carry and what it answers, and the mail
//! protocol clients.
pub mod discover;
pub mod rules;
pub mod service;
pub mod store;
pub mod tools;
pub mod wire;
