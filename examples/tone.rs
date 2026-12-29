//! Serves a 440 Hz test tone at `rtsp://localhost:8554/tone`.
//!
//! `cargo run --release --example tone`
//!
//! With a user name and a password, listeners have to log in:
//! `cargo run --release --example tone -- me secret`

use std::time::{Duration, Instant};

use rtsp_server::{
    AudioFormat, AudioSource, Password, RtspServer, ServerConfig, SourceError, Stream,
};

struct Tone {
    phase: f32,
    next: Instant,
}

impl AudioSource for Tone {
    fn format(&self) -> AudioFormat {
        AudioFormat {
            sample_rate: 48_000,
            channels: 1,
        }
    }

    fn start(&mut self) -> Result<(), SourceError> {
        self.next = Instant::now();
        Ok(())
    }

    fn read(&mut self, pcm: &mut [i16]) -> Result<usize, SourceError> {
        // A microphone would wait for its hardware here.
        std::thread::sleep(self.next.saturating_duration_since(Instant::now()));
        self.next += Duration::from_secs(1) * pcm.len() as u32 / self.format().sample_rate;

        let step = 440.0 * std::f32::consts::TAU / self.format().sample_rate as f32;
        for sample in pcm.iter_mut() {
            *sample = (self.phase.sin() * 8_000.0) as i16;
            self.phase = (self.phase + step) % std::f32::consts::TAU;
        }
        Ok(pcm.len())
    }
}

fn main() -> Result<(), rtsp_server::Error> {
    let tone = Tone {
        phase: 0.0,
        next: Instant::now(),
    };
    let mut arguments = std::env::args().skip(1);
    let password = match (arguments.next(), arguments.next()) {
        (Some(user), Some(password)) => Some(Password::new(&user, &password)),
        (Some(_), None) => {
            eprintln!("usage: tone [<user> <password>]");
            std::process::exit(2);
        }
        (None, _) => None,
    };
    let mut server = RtspServer::new(ServerConfig {
        password,
        ..Default::default()
    });
    server.add("/tone", Stream::new().audio(tone))?;
    server.run(|handle| println!("rtsp://localhost:{}/tone", handle.address().port()))
}
