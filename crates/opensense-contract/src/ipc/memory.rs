//! An in-memory byte stream between two ends, like a pipe (tests run the JSON-RPC layer over it).

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::sync::{Arc, Condvar, Mutex};

#[derive(Default)]
struct Channel {
    state: Mutex<ChannelState>,
    ready: Condvar,
}

#[derive(Default)]
struct ChannelState {
    bytes: VecDeque<u8>,
    /// The writing end is gone: the reader sees the end of the stream once the bytes are read.
    writer_closed: bool,
    /// The reading end is gone: writes fail as on a broken pipe.
    reader_closed: bool,
}

/// Reads what the other end writes.
pub struct MemoryReader(Arc<Channel>);

/// Writes what the other end reads.
pub struct MemoryWriter(Arc<Channel>);

/// Two connected ends: each one's writer feeds the other one's reader. Dropping a writer ends the other side's stream;
/// dropping a reader breaks the other side's writes.
pub fn duplex() -> ((MemoryReader, MemoryWriter), (MemoryReader, MemoryWriter)) {
    let a_to_b = Arc::new(Channel::default());
    let b_to_a = Arc::new(Channel::default());
    (
        (MemoryReader(b_to_a.clone()), MemoryWriter(a_to_b.clone())),
        (MemoryReader(a_to_b), MemoryWriter(b_to_a)),
    )
}

impl Read for MemoryReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if !state.bytes.is_empty() {
                let n = buf.len().min(state.bytes.len());
                for (slot, byte) in buf.iter_mut().zip(state.bytes.drain(..n)) {
                    *slot = byte;
                }
                return Ok(n);
            }
            if state.writer_closed {
                return Ok(0);
            }
            state = self.0.ready.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }
}

impl Drop for MemoryReader {
    fn drop(&mut self) {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner()).reader_closed = true;
    }
}

impl Write for MemoryWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.reader_closed {
            return Err(io::Error::from(io::ErrorKind::BrokenPipe));
        }
        state.bytes.extend(buf);
        self.0.ready.notify_all();
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for MemoryWriter {
    fn drop(&mut self) {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner()).writer_closed = true;
        self.0.ready.notify_all();
    }
}
