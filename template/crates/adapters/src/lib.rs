//! I/O edge of the system: HTTP in, storage out, telemetry.
//!
//! Everything that arrives here is untrusted. It is converted into `domain` types with
//! `TryFrom` at the boundary, so nothing unvalidated ever reaches the core.

pub mod http;
pub mod mem;
// kit:pg-begin
pub mod pg;
// kit:pg-end
pub mod telemetry;
