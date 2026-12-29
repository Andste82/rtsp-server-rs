//! Guards the memory budget from `docs/plan.md` with a real server.
//!
//! Stack use depends on optimization, so the stack limits only apply to release
//! builds: `cargo test --release --test footprint -- --nocapture`

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicIsize, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use common::*;
use rtsp_server::{
    AudioFormat, AudioSource, Password, RtspServer, ServerConfig, SourceError, Stream,
};

struct Counting;

static COUNT: AtomicUsize = AtomicUsize::new(0);
static BYTES: AtomicIsize = AtomicIsize::new(0);

thread_local! {
    /// The test client allocates as it likes. Its thread is not counted.
    static IGNORED: Cell<bool> = const { Cell::new(false) };
}

fn count(bytes: isize, allocations: usize) {
    if !IGNORED.try_with(Cell::get).unwrap_or(false) {
        COUNT.fetch_add(allocations, Ordering::Relaxed);
        BYTES.fetch_add(bytes, Ordering::Relaxed);
    }
}

// SAFETY: every call is forwarded unchanged to the system allocator.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(layout.size() as isize, 1);
        System.alloc(layout)
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count(new_size as isize - layout.size() as isize, 1);
        System.realloc(ptr, layout, new_size)
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        count(-(layout.size() as isize), 0);
        System.dealloc(ptr, layout)
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// The counters are global, so only one test may run at a time.
static SERIAL: Mutex<()> = Mutex::new(());

/// Runs `f` without counting its allocations.
fn uncounted<T>(f: impl FnOnce() -> T) -> T {
    let before = IGNORED.replace(true);
    let result = f();
    IGNORED.set(before);
    result
}

struct Silence;

impl AudioSource for Silence {
    fn format(&self) -> AudioFormat {
        FORMAT
    }
    fn read(&mut self, pcm: &mut [i16]) -> Result<usize, SourceError> {
        thread::sleep(Duration::from_millis(2));
        pcm.fill(0);
        Ok(pcm.len())
    }
}

const LOGIN: &str = "me:secret@/mic0";

fn protected() -> ServerConfig {
    ServerConfig {
        password: Some(Password::new("me", "secret")),
        ..config()
    }
}

/// Uses everything a client can: both transports, all methods and errors.
fn use_the_server(address: std::net::SocketAddr) {
    let mut udp = Client::play_udp(address, LOGIN);
    let mut tcp = Client::play_tcp(address, LOGIN);
    for _ in 0..100 {
        udp.packet();
        tcp.packet();
    }
    udp.send_rtcp();
    tcp.send_rtcp();
    udp.report();
    for method in ["OPTIONS", "DESCRIBE", "GET_PARAMETER", "PAUSE", "SETUP"] {
        udp.request(method, "");
    }
    let mut refused = Client::connect(address, LOGIN);
    std::io::Write::write_all(&mut refused.socket, b"nonsense\r\n\r\n").unwrap();
    assert!(refused.response().starts_with("RTSP/1.0 400"));
    udp.request("TEARDOWN", "");
}

#[test]
fn a_running_server_uses_no_heap() {
    let _serial = SERIAL.lock();
    let mut server = RtspServer::new(protected());
    let stream = Stream::new().source_stack_size(64 * 1024).audio(Silence);
    server.add("/mic0", stream).unwrap();
    let handle = server.start().unwrap();
    uncounted(|| {
        // The operating system part of the standard library may allocate once
        // per thread.
        use_the_server(handle.address());
        for _ in 0..5 {
            eventually("free slots", || handle.status().all(|s| s.clients == 0));
            thread::sleep(Duration::from_millis(50));
            let before = COUNT.load(Ordering::Relaxed);
            use_the_server(handle.address());
            assert_eq!(handle.status().count(), 1);
            assert_eq!(COUNT.load(Ordering::Relaxed) - before, 0);
        }
    });
    handle.stop();
}

/// Heap in bytes that a server with these settings reserves.
fn heap(max_clients: usize, buffer_ms: u16) -> usize {
    let before = BYTES.load(Ordering::Relaxed);
    let mut server = RtspServer::new(ServerConfig {
        max_clients,
        ..config()
    });
    let stream = Stream::new()
        .buffer_ms(buffer_ms)
        .source_stack_size(64 * 1024)
        .audio(Silence);
    server.add("/mic0", stream).unwrap();
    let handle = server.start().unwrap();
    let used = BYTES.load(Ordering::Relaxed) - before;
    handle.stop();
    used.try_into().unwrap()
}

#[test]
fn the_heap_stays_within_the_budget() {
    let _serial = SERIAL.lock();
    heap(1, 80); // initializes the standard library
    let three = heap(3, 80);
    let four = heap(4, 80);
    let deep = heap(3, 200);
    let ring = 9 * PACKET;
    println!("heap, 1 stream and 3 clients: {three} bytes");
    println!("heap per additional client: {} bytes", four - three);
    println!("heap for 200 instead of 80 ms: {} bytes", deep - three);
    assert!(four - three <= 3 * 1024);
    assert!(deep - three <= 12 * 1024);
    // 32 KB in total minus the stacks of both threads.
    assert!(three <= (32 - 8 - 4) * 1024, "ring alone: {ring} bytes");
}

#[cfg(all(target_os = "linux", not(debug_assertions)))]
mod stack {
    use super::*;
    use std::hint::black_box;
    use std::ptr;

    const PATTERN: u8 = 0xa5;
    /// Kept free for the frames of the measurement itself.
    const MARGIN: usize = 512;
    const DEPTH: usize = 64 * 1024;

    /// Peak stack use of `f` in bytes, accurate to about `MARGIN`.
    ///
    /// Fills the unused stack with a pattern and checks how much `f` overwrote.
    /// `f` must run on a thread with much more than `DEPTH` of stack.
    #[inline(never)]
    fn stack_use(f: impl FnOnce()) -> usize {
        let marker = 0u8;
        let top = black_box(&marker) as *const u8 as usize;
        let (low, high) = (top - DEPTH, top - MARGIN);
        // SAFETY: the range lies in the unused part of this thread's own stack,
        // which is far larger than `DEPTH`. Nothing else uses it.
        unsafe {
            for address in low..high {
                ptr::write_volatile(address as *mut u8, PATTERN);
            }
        }
        call(f);
        // SAFETY: as above, and the bytes were written before.
        let untouched = (low..high)
            .take_while(|&a| unsafe { ptr::read_volatile(a as *const u8) } == PATTERN)
            .count();
        top - (low + untouched)
    }

    #[inline(never)]
    fn call(f: impl FnOnce()) {
        f();
    }

    fn on_large_stack<T: Send>(f: impl FnOnce() -> T + Send) -> T {
        thread::scope(|scope| {
            thread::Builder::new()
                .stack_size(1024 * 1024)
                .spawn_scoped(scope, f)
                .unwrap()
                .join()
                .unwrap()
        })
    }

    #[inline(never)]
    fn uses_eight_kilobytes() {
        black_box([1u8; 8 * 1024]);
    }

    #[test]
    fn the_stack_measurement_works() {
        let used = on_large_stack(|| stack_use(uses_eight_kilobytes));
        assert!((8 * 1024..12 * 1024).contains(&used), "measured {used}");
    }

    #[test]
    fn the_network_thread_fits_its_stack() {
        let _serial = SERIAL.lock();
        let (stream, input) = Stream::new().audio_input(FORMAT);
        let mut server = RtspServer::new(protected());
        server.add("/mic0", stream).unwrap();
        // Includes opening the sockets and reserving the memory.
        let used = on_large_stack(|| {
            stack_use(|| {
                server
                    .run(|handle| {
                        thread::spawn(move || {
                            let done = std::sync::atomic::AtomicBool::new(false);
                            thread::scope(|scope| {
                                scope.spawn(|| {
                                    while !done.load(Ordering::Relaxed) {
                                        input.write(&[0; SAMPLES]);
                                        thread::sleep(Duration::from_millis(2));
                                    }
                                });
                                use_the_server(handle.address());
                                done.store(true, Ordering::Relaxed);
                            });
                            handle.stop();
                        });
                    })
                    .unwrap();
            })
        });
        println!("stack of the network thread: {used} bytes");
        assert!(used <= 6 * 1024, "used {used} of 8192 bytes");
    }

    /// What the source thread runs besides the source itself.
    #[test]
    fn writing_samples_needs_little_stack() {
        let _serial = SERIAL.lock();
        let (handle, input) = server(config());
        let _client = Client::play_udp(handle.address(), "/mic0");
        let used = on_large_stack(|| stack_use(|| input.write(&[0; 5 * SAMPLES])));
        handle.stop();
        println!("stack for writing samples: {used} bytes");
        assert!(used <= 1024, "used {used} bytes");
    }
}
