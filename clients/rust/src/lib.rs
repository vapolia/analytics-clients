//! Rust client for the Vapolia audience-measurement collector (`POST {endpoint}/{source}`), written for server-side callers. It batches
//! on a background thread and never blocks the caller. It needs no async runtime and works inside one.
//!
//! Two rules this crate cannot enforce and the caller must hold up: pass through the install id the device generated, never one derived
//! from a user id or a session, and set [`Device::country`] from the device's region setting, never from the client address.
//!
//! ```no_run
//! use std::time::Duration;
//! use vapolia_analytics::{Client, Device, Options, Props};
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let client = Client::new(Options::new("https://analytics.example.com/<sourceName>"))?;
//!
//! let session = client
//!     .session("11111111-0000-0000-0000-000011111111", Device::new("FR"))
//!     .with_context([("plan", "free")]);
//! session.track("app_open", Props::new());
//! session.track("game_end", Props::new().with("result", "win").with("moves", 34));
//!
//! client.close(Duration::from_secs(5))?;
//! # Ok(())
//! # }
//! ```
//!
//! # Renewed server token
//!
//! The `oidc` feature adds `OidcTokenProvider`, for a server whose platform gives it an OIDC token, such as a Kubernetes pod.
//!
//! # Desktop apps
//!
//! The `desktop` feature adds `DesktopAnalytics`, for an app that runs on the person's own machine. It holds the install id, the
//! person's answer and the events that could not be sent.
#![forbid(unsafe_code)]

mod clean;
mod client;
#[cfg(feature = "desktop")]
mod desktop;
#[cfg(feature = "oidc")]
mod oidc;
mod options;
mod props;
mod transport;
mod wire;

#[cfg(test)]
mod tests;

pub use clean::{MAX_CONTEXT_KEYS, MAX_EVENT_AGE, MAX_EVENTS_PER_BATCH, MAX_PROPS_PER_EVENT, MAX_VALUE_LENGTH};
pub use client::{Client, FlushError, Session, Stats};
#[cfg(feature = "desktop")]
pub use desktop::{
    AppOptions, DesktopAnalytics, InstallSeed, PRIOR_CONSENT_COUNTRIES, SeedFn, Storage, TimeZoneFn, install_age_bucket,
    locale_requires_prior_consent,
};
#[cfg(feature = "oidc")]
pub use oidc::{OidcOptions, OidcOptionsError, OidcTokenProvider, OidcTokenType};
pub use options::{AdvancedOptions, ContextFn, Device, ErrorHandler, Logger, NewClientError, NowFn, Options};
pub use props::{Props, Value};
pub use transport::{BoxError, CLIENT_ADDRESS_HEADER, Request, Response, TokenProvider, Transport};
