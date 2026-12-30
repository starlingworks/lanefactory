//! The stream parser holds one line at a time: a 50 MB stream read through
//! `stream::parse_reader` never makes an allocation near the stream's size. A counting
//! global allocator records the largest single allocation of this test binary.

use std::alloc::{GlobalAlloc, Layout, System};
use std::io::{BufReader, Read};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Largest;

static LARGEST: AtomicUsize = AtomicUsize::new(0);

// SAFETY: forwards to the system allocator; only records the requested size.
unsafe impl GlobalAlloc for Largest {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        LARGEST.fetch_max(l.size(), Ordering::Relaxed);
        // SAFETY: same layout contract as the caller's.
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        // SAFETY: `p` came from `System.alloc` with `l`.
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        LARGEST.fetch_max(new, Ordering::Relaxed);
        // SAFETY: `p` came from `System` with `l`.
        unsafe { System.realloc(p, l, new) }
    }
}

#[global_allocator]
static ALLOC: Largest = Largest;

/// `lines` copies of `line`, produced on the fly.
struct Repeat {
    line: Vec<u8>,
    lines: usize,
    at: usize,
}

impl Read for Repeat {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let total = self.line.len() * self.lines;
        let mut n = 0;
        while n < buf.len() && self.at < total {
            let off = self.at % self.line.len();
            let k = (self.line.len() - off).min(buf.len() - n).min(total - self.at);
            buf[n..n + k].copy_from_slice(&self.line[off..off + k]);
            n += k;
            self.at += k;
        }
        Ok(n)
    }
}

#[test]
fn a_50_mb_stream_is_parsed_one_line_at_a_time() {
    // 10 KiB lines that are not JSON objects: each is read whole and counted.
    let mut line = vec![b'x'; 10 * 1024 - 1];
    line.push(b'\n');
    let lines = 50 * 1024 * 1024 / line.len();
    let reader = BufReader::new(Repeat { line, lines, at: 0 });
    LARGEST.store(0, Ordering::Relaxed);
    let s = lanefactory::stream::parse_reader(reader).unwrap();
    let largest = LARGEST.load(Ordering::Relaxed);
    assert_eq!((s.bad_lines, s.torn_tail), (lines, false));
    assert!(largest < 1024 * 1024, "largest allocation {largest} bytes");
}
