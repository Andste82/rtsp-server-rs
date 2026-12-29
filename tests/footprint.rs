//! Guards the memory budget from `docs/plan.md`.
//!
//! Stack use depends on optimization, so the stack checks only run in release
//! builds: `cargo test --release --test footprint -- --nocapture`

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use rtsp_server::protocol::{
    parse, Connection, Context, Message, StreamInfo, MAX_REQUEST_LEN, MAX_RESPONSE_LEN,
};
use rtsp_server::rtp::{Packetizer, HEADER_LEN};
use rtsp_server::AudioFormat;

const FORMAT: AudioFormat = AudioFormat {
    sample_rate: 48_000,
    channels: 1,
};
/// 10 ms of audio at 48 kHz mono.
const SAMPLES: usize = 480;

struct Counting;

thread_local! {
    static ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
}

fn count() {
    ALLOCATIONS.with(|n| n.set(n.get() + 1));
}

// SAFETY: every call is forwarded unchanged to the system allocator.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        System.alloc(layout)
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count();
        System.realloc(ptr, layout, new_size)
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout)
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Heap allocations that `f` makes on this thread.
fn allocations(f: impl FnOnce()) -> usize {
    let before = ALLOCATIONS.with(Cell::get);
    f();
    ALLOCATIONS.with(Cell::get) - before
}

#[test]
fn the_allocation_counter_works() {
    assert_eq!(allocations(|| drop(std::hint::black_box(vec![1u8]))), 1);
}

#[test]
fn packets_are_written_without_heap() {
    let mut packetizer = Packetizer::new(FORMAT, 96, 1, 0, 0).unwrap();
    let pcm = [0i16; SAMPLES];
    let mut out = [0u8; HEADER_LEN + SAMPLES * 2];
    let count = allocations(|| {
        for _ in 0..1_000 {
            packetizer.write(&pcm, &mut out).unwrap();
        }
    });
    assert_eq!(count, 0);
}

const DIALOG: [&str; 5] = [
    "OPTIONS * RTSP/1.0\r\nCSeq: 1\r\n\r\n",
    "DESCRIBE rtsp://h/mic0 RTSP/1.0\r\nCSeq: 2\r\n\r\n",
    "SETUP rtsp://h/mic0/trackID=0 RTSP/1.0\r\nCSeq: 3\r\n\
     Transport: RTP/AVP;unicast;client_port=5000-5001\r\n\r\n",
    "PLAY rtsp://h/mic0 RTSP/1.0\r\nCSeq: 4\r\nSession: 0000000000000001\r\n\r\n",
    "TEARDOWN rtsp://h/mic0 RTSP/1.0\r\nCSeq: 5\r\nSession: 0000000000000001\r\n\r\n",
];

/// Lets one client go through a complete session.
fn run_dialog(streams: &[StreamInfo], out: &mut [u8]) {
    let context = Context {
        streams,
        server: std::net::Ipv4Addr::LOCALHOST.into(),
        udp_ports: Some((6970, 6971)),
    };
    let mut connection = Connection::new(1);
    for input in DIALOG {
        match parse(input.as_bytes()) {
            Ok(Some(parsed)) => match parsed.message {
                Message::Request(request) => {
                    let reply = connection.handle(&request, &context, out);
                    assert!(out[..reply.len].starts_with(b"RTSP/1.0 200 OK"));
                }
                _ => unreachable!(),
            },
            _ => unreachable!(),
        }
    }
}

fn streams() -> [StreamInfo; 1] {
    [StreamInfo {
        path: "/mic0".into(),
        format: FORMAT,
        payload_type: 96,
        packet_ms: 10,
    }]
}

#[test]
fn requests_are_answered_without_heap() {
    let streams = streams();
    let mut out = [0u8; MAX_RESPONSE_LEN];
    assert_eq!(allocations(|| run_dialog(&streams, &mut out)), 0);
}

#[test]
fn a_client_fits_its_budget() {
    let size = std::mem::size_of::<Connection>() + MAX_REQUEST_LEN + MAX_RESPONSE_LEN;
    println!("protocol memory per client: {size} bytes");
    assert!(size <= 3 * 1024, "{size} bytes, budget is 3072");
}

#[cfg(all(target_os = "linux", not(debug_assertions)))]
mod stack {
    use super::*;
    use std::hint::black_box;
    use std::ptr;

    const PATTERN: u8 = 0xa5;
    /// Kept free for the frames of the measurement itself.
    const MARGIN: usize = 1024;
    const DEPTH: usize = 64 * 1024;

    /// Peak stack use of `f` in bytes, accurate to about `MARGIN`.
    ///
    /// Fills the unused stack with a pattern and checks how much `f` overwrote.
    fn stack_use(f: fn()) -> usize {
        #[inline(never)]
        fn measure(f: fn()) -> usize {
            let marker = 0u8;
            let top = black_box(&marker) as *const u8 as usize;
            let (low, high) = (top - DEPTH, top - MARGIN);
            // SAFETY: the range lies in the unused part of this thread's own
            // stack, which is far larger than `DEPTH`. Nothing else uses it.
            unsafe {
                for address in low..high {
                    ptr::write_volatile(address as *mut u8, PATTERN);
                }
                black_box(f)();
                let untouched = (low..high)
                    .take_while(|&a| ptr::read_volatile(a as *const u8) == PATTERN)
                    .count();
                top - (low + untouched)
            }
        }
        std::thread::Builder::new()
            .stack_size(1024 * 1024)
            .spawn(move || measure(f))
            .unwrap()
            .join()
            .unwrap()
    }

    #[inline(never)]
    fn uses_eight_kilobytes() {
        black_box([1u8; 8 * 1024]);
    }

    #[test]
    fn the_stack_measurement_works() {
        let used = stack_use(uses_eight_kilobytes);
        assert!((8 * 1024..12 * 1024).contains(&used), "measured {used}");
    }

    fn write_packets() {
        static PCM: [i16; SAMPLES] = [0; SAMPLES];
        let mut packetizer = Packetizer::new(FORMAT, 96, 1, 0, 0).unwrap();
        let mut out = [0u8; HEADER_LEN + SAMPLES * 2];
        for _ in 0..10 {
            packetizer
                .write(black_box(&PCM), black_box(&mut out))
                .unwrap();
        }
    }

    #[test]
    fn packets_fit_the_source_thread_stack() {
        let used = stack_use(write_packets);
        println!("stack for writing packets: {used} bytes");
        assert!(used <= 4 * 1024, "used {used} bytes, budget is 4096");
    }

    fn answer_requests() {
        // The network thread keeps its buffers elsewhere, so `out` is static.
        static OUT: std::sync::Mutex<[u8; MAX_RESPONSE_LEN]> =
            std::sync::Mutex::new([0; MAX_RESPONSE_LEN]);
        run_dialog(&streams(), &mut *OUT.lock().unwrap());
    }

    #[test]
    fn requests_fit_the_network_thread_stack() {
        let used = stack_use(answer_requests);
        println!("stack for answering requests: {used} bytes");
        assert!(
            used <= 4 * 1024,
            "used {used} bytes, half of the 8 KB budget"
        );
    }
}
