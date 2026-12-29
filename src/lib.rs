//! A lean RTSP server library.
//!
//! The library is under construction. See `docs/plan.md` for the milestones.
//! So far it contains two building blocks, both without network code and heap
//! allocations: turning PCM samples into RTP packets, and the RTSP protocol.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod format;
#[doc(hidden)]
pub mod protocol;
pub mod rtp;

pub use format::AudioFormat;
