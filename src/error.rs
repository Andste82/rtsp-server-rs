use std::{fmt, io};

/// Reasons why a stream cannot be added or the server cannot start.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The path must start with `/`, must not end with it, and may only contain
    /// up to 128 letters, digits and the characters `/ - _ . ~`.
    InvalidPath,
    /// Another stream already uses this path.
    DuplicatePath,
    /// The stream has neither a source nor an input.
    NoMedia,
    /// The sample rate or the channel count is zero.
    InvalidFormat,
    /// A value in the configuration is out of range. The text names it.
    InvalidConfig(&'static str),
    /// There is not enough memory for the buffers.
    OutOfMemory,
    /// The operating system refused a socket or a thread.
    Io(io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPath => f.write_str("the stream path is not valid"),
            Self::DuplicatePath => f.write_str("the stream path is already in use"),
            Self::NoMedia => f.write_str("the stream has no source and no input"),
            Self::InvalidFormat => f.write_str("the audio format is not valid"),
            Self::InvalidConfig(name) => write!(f, "the value of {name} is out of range"),
            Self::OutOfMemory => f.write_str("not enough memory for the buffers"),
            Self::Io(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}
