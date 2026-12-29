//! A lean RTSP server library for live audio.
//!
//! Attach any number of [`Stream`]s to an [`RtspServer`], start it, and every
//! common player can listen, for example with
//! `ffplay rtsp://localhost:8554/mic0`. The audio is sent as uncompressed
//! 16-bit PCM.
//!
//! There are two ways to deliver audio:
//!
//! - Implement [`AudioSource`], and the server reads it in a thread of its own
//!   while somebody is listening.
//! - Write samples into an [`AudioInput`], if the application needs the same
//!   audio elsewhere.
//!
//! All memory is reserved when the server starts. After that it does not use
//! the heap any more.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod channel;
mod error;
mod format;
mod memory;
mod network;
mod password;
#[doc(hidden)]
pub mod protocol;
mod random;
mod ring;
mod rtcp;
mod rtp;
mod server;
mod signal;
mod source;
mod stream;

pub use error::Error;
pub use format::AudioFormat;
pub use password::Password;
pub use server::{RtspServer, ServerConfig, ServerHandle, StreamStatus};
pub use source::{AudioSource, SourceError};
pub use stream::{AudioInput, Stream};
