//! Standalone Rust Mailer service extracted from the Passi backend workspace.

mod admin_cookie;
mod http_mailler;
pub mod http_static;
mod mailer_oidc;
mod pg_pool;
mod query;
pub mod telemetry_shipper;

pub use http_mailler::{MaillerState, with_mailler};
