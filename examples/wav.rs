//! Serves a 16-bit WAV file in a loop at `rtsp://localhost:8554/wav`.
//!
//! `cargo run --release --example wav -- music.wav`

use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::time::{Duration, Instant};

use rtsp_server::{AudioFormat, AudioSource, RtspServer, ServerConfig, SourceError, Stream};

struct Wav {
    file: BufReader<File>,
    format: AudioFormat,
    /// Position and length of the samples in the file.
    data: (u64, u64),
    left: u64,
    next: Instant,
}

impl Wav {
    fn open(path: &str) -> io::Result<Self> {
        let unsupported =
            || io::Error::new(io::ErrorKind::InvalidData, "not a 16-bit PCM WAV file");
        let mut file = BufReader::new(File::open(path)?);
        let mut riff = [0; 12];
        file.read_exact(&mut riff)?;
        if &riff[..4] != b"RIFF" || &riff[8..] != b"WAVE" {
            return Err(unsupported());
        }
        let mut format = None;
        loop {
            let mut head = [0; 8];
            file.read_exact(&mut head)?;
            let len = u32::from_le_bytes([head[4], head[5], head[6], head[7]]);
            match &head[..4] {
                b"fmt " if len >= 16 => {
                    let mut fmt = [0; 16];
                    file.read_exact(&mut fmt)?;
                    // PCM, or the extensible format that newer programs write.
                    let pcm = matches!(u16::from_le_bytes([fmt[0], fmt[1]]), 1 | 0xfffe);
                    if !pcm || fmt[14] != 16 || fmt[3] != 0 {
                        return Err(unsupported());
                    }
                    format = Some(AudioFormat {
                        sample_rate: u32::from_le_bytes([fmt[4], fmt[5], fmt[6], fmt[7]]),
                        channels: fmt[2],
                    });
                    file.seek_relative(i64::from(len - 16 + len % 2))?;
                }
                b"data" => {
                    let format = format.ok_or_else(unsupported)?;
                    let frame = u64::from(format.channels).max(1) * 2;
                    let start = file.stream_position()?;
                    let available = file.get_ref().metadata()?.len() - start;
                    let len = u64::from(len).min(available) / frame * frame;
                    if len == 0 {
                        return Err(unsupported());
                    }
                    return Ok(Self {
                        file,
                        format,
                        data: (start, len),
                        left: len,
                        next: Instant::now(),
                    });
                }
                _ => file.seek_relative(i64::from(len) + i64::from(len % 2))?,
            }
        }
    }
}

impl AudioSource for Wav {
    fn format(&self) -> AudioFormat {
        self.format
    }

    fn start(&mut self) -> Result<(), SourceError> {
        self.next = Instant::now();
        Ok(())
    }

    fn read(&mut self, pcm: &mut [i16]) -> Result<usize, SourceError> {
        if self.left == 0 {
            // Return `Err(SourceError::Ended)` here to play the file only once.
            self.file
                .seek(SeekFrom::Start(self.data.0))
                .map_err(|_| SourceError::Failed)?;
            self.left = self.data.1;
        }
        let count = (self.left / 2).min(pcm.len() as u64) as usize;
        for sample in &mut pcm[..count] {
            let mut bytes = [0; 2];
            self.file
                .read_exact(&mut bytes)
                .map_err(|_| SourceError::Failed)?;
            *sample = i16::from_le_bytes(bytes);
        }
        self.left -= count as u64 * 2;

        std::thread::sleep(self.next.saturating_duration_since(Instant::now()));
        let frames = count as u64 / u64::from(self.format.channels);
        self.next +=
            Duration::from_nanos(frames * 1_000_000_000 / u64::from(self.format.sample_rate));
        Ok(count)
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args().nth(1).ok_or("usage: wav <file.wav>")?;
    // Reading files needs more stack than the default for microphones.
    let stream = Stream::new()
        .source_stack_size(64 * 1024)
        .audio(Wav::open(&path)?);
    let mut server = RtspServer::new(ServerConfig::default());
    server.add("/wav", stream)?;
    server.run(|handle| println!("rtsp://localhost:{}/wav", handle.address().port()))?;
    Ok(())
}
