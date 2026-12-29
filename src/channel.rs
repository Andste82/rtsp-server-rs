use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::ring::{Clock, Found, Ring};
use crate::signal::{lock, Signal};

/// Connects the thread that produces samples with the network thread.
#[derive(Debug, Default)]
pub(crate) struct Channel {
    /// Set when the server starts. Samples written earlier are ignored.
    link: OnceLock<Link>,
    /// Clients that are playing this stream.
    clients: AtomicU32,
    /// Set when the source reports an error, cleared by the network thread.
    ended: AtomicBool,
    /// Set when nobody can deliver samples any more.
    closed: AtomicBool,
    dropped: AtomicU32,
    source: Signal,
}

#[derive(Debug)]
struct Link {
    /// `None` after the server has stopped.
    ring: Mutex<Option<Ring>>,
    network: Arc<Signal>,
}

impl Channel {
    pub(crate) fn connect(&self, ring: Ring, network: Arc<Signal>) {
        let ring = Mutex::new(Some(ring));
        // Every channel belongs to one stream, which is added only once.
        let _ = self.link.set(Link { ring, network });
    }

    // Used by the thread that delivers samples:

    /// Adds samples. Without clients they are ignored.
    pub(crate) fn write(&self, pcm: &[i16]) {
        if self.is_wanted() && self.with_ring(false, |ring| ring.push(pcm)) {
            self.wake_network();
        }
    }

    pub(crate) fn is_wanted(&self) -> bool {
        self.clients() > 0 && !self.has_ended()
    }

    /// Blocks until `wake_source` is called.
    pub(crate) fn wait(&self) {
        self.source.wait();
    }

    /// Reports that no more samples come until the stream is played again.
    pub(crate) fn end(&self) {
        self.ended.store(true, Ordering::Release);
        self.wake_network();
    }

    /// Reports that no more samples will ever come.
    pub(crate) fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.wake_network();
    }

    fn wake_network(&self) {
        if let Some(link) = self.link.get() {
            link.network.raise();
        }
    }

    // Used by the network thread:

    pub(crate) fn wake_source(&self) {
        self.source.raise();
    }

    pub(crate) fn has_ended(&self) -> bool {
        self.ended.load(Ordering::Acquire) || self.closed.load(Ordering::Acquire)
    }

    /// Makes the stream available again after its clients are gone.
    pub(crate) fn reopen(&self) {
        self.ended.store(false, Ordering::Release);
        self.wake_source();
    }

    /// Registers a client and returns the number of its first packet.
    pub(crate) fn join(&self) -> u64 {
        let first = self.with_ring(0, |ring| {
            if self.clients() == 0 {
                self.ended.store(false, Ordering::Release);
                // Samples from before the pause must not be mixed with new ones.
                ring.discard_partial();
            }
            self.clients.fetch_add(1, Ordering::AcqRel);
            ring.head()
        });
        self.wake_source();
        first
    }

    pub(crate) fn leave(&self) {
        self.clients.fetch_sub(1, Ordering::AcqRel);
    }

    /// Copies a packet to the start of `out`. A client that has lost packets
    /// continues with the oldest one that is left.
    pub(crate) fn read(&self, position: &mut u64, out: &mut [u8]) -> Option<usize> {
        loop {
            match self.with_ring(Found::Nothing, |ring| ring.read(*position, out)) {
                Found::Packet(len) => {
                    *position += 1;
                    return Some(len);
                }
                Found::Nothing => return None,
                Found::Lost(packets) => {
                    *position += packets;
                    self.count_dropped(packets);
                }
            }
        }
    }

    /// Counts what a client loses while its connection takes nothing.
    pub(crate) fn skip_lost(&self, position: &mut u64) {
        let lost = self.with_ring(0, |ring| ring.lost(*position));
        if lost > 0 {
            *position += lost;
            self.count_dropped(lost);
        }
    }

    /// Number of the packet that will be completed next.
    pub(crate) fn head(&self) -> u64 {
        self.with_ring(0, |ring| ring.head())
    }

    pub(crate) fn clock(&self) -> Clock {
        self.with_ring(Clock::default(), |ring| ring.clock())
    }

    pub(crate) fn count_dropped(&self, packets: u64) {
        let packets = u32::try_from(packets).unwrap_or(u32::MAX);
        self.dropped.fetch_add(packets, Ordering::Relaxed);
    }

    /// Frees the buffer. Handles and inputs may exist much longer.
    pub(crate) fn release(&self) {
        if let Some(link) = self.link.get() {
            lock(&link.ring).take();
        }
    }

    fn with_ring<T>(&self, otherwise: T, f: impl FnOnce(&mut Ring) -> T) -> T {
        let Some(link) = self.link.get() else {
            return otherwise;
        };
        lock(&link.ring).as_mut().map_or(otherwise, f)
    }

    // Used for the status:

    pub(crate) fn clients(&self) -> u32 {
        self.clients.load(Ordering::Acquire)
    }

    pub(crate) fn dropped(&self) -> u32 {
        self.dropped.load(Ordering::Relaxed)
    }
}
