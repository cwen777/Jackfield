//! Incremental SSE framing and a side-channel tap for usage/error extraction.

pub mod framer;
pub mod tap;

pub use framer::{RawEvent, SseFramer, MAX_EVENT_BYTES};
pub use tap::{StreamTap, TapError, TapOutcome};
