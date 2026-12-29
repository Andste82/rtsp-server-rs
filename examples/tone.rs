//! Turns one second of a test tone into RTP packets.

use rtsp_server::rtp::{Packetizer, HEADER_LEN};
use rtsp_server::AudioFormat;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let format = AudioFormat {
        sample_rate: 48_000,
        channels: 1,
    };
    let mut packetizer = Packetizer::new(format, 96, 0x1234_5678, 0, 0)?;
    let mut pcm = [0i16; 480];
    let mut packet = [0u8; HEADER_LEN + 960];
    let (mut packets, mut bytes) = (0, 0);

    let step = 440.0 * std::f32::consts::TAU / format.sample_rate as f32;
    let mut phase = 0.0f32;
    for _ in 0..100 {
        for sample in &mut pcm {
            *sample = (phase.sin() * 8_000.0) as i16;
            phase = (phase + step) % std::f32::consts::TAU;
        }
        bytes += packetizer.write(&pcm, &mut packet)?;
        packets += 1;
    }
    println!("{packets} packets, {bytes} bytes");
    Ok(())
}
