//! HTTP request handlers, split by endpoint family:
//!
//! * [`plain`]    — plaintext GETs (Plain mode only).
//! * [`pir`]      — PIR meta / setup / query endpoints.
//! * [`miss`]     — encrypted-miss forwarding.
//! * [`report`]   — explicit DP reports (PirFull only).
//! * [`internal`] — internal CDN-to-CDN and origin-to-CDN glue
//!                  (snapshot, stats, promotion, eviction, origin batch).
//!
//! All mode enforcement is centralised in
//! `crate::cdn::origin_cache::reject_if_mode_mismatch` via
//! `EndpointKind` variants — see that module for the rules.

pub mod internal;
pub mod miss;
pub mod pir;
pub mod plain;
pub mod report;
