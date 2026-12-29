//! A lean RTSP server library.
//!
//! The library is under construction. See `docs/plan.md` for the milestones.
//! So far it contains the first building block: turning PCM samples into RTP
//! packets without allocating memory.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod format;
pub mod rtp;

pub use format::AudioFormat;
