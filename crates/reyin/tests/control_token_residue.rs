//! The control token is not left behind in freed heap blocks by `ControlClient::connect`.
//!
//! This test binary installs a global allocator that scans every block the client's thread
//! frees (or moves, on a growth) for the canary token. Zeroizing a buffer only helps when
//! no earlier, smaller buffer that held the same bytes was freed on the way: a `String` that
//! grows while the `auth` line is built leaves its old block, token included, in the heap.
//! It has its own binary so the allocator does not affect any other test.
#![cfg(all(unix, feature = "control-client"))]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::UnixListener;
use std::sync::atomic::{AtomicUsize, Ordering};

use reyin::control::ControlClient;

/// A made-up token (64 characters, the length of a real one).
const CANARY: &str = "residuecanary0123456789abcdefresiduecanary0123456789abcdefghijkl";

thread_local! {
    /// Set on the thread under test only: the fake server's own buffers hold the token too.
    static SCAN: Cell<bool> = const { Cell::new(false) };
}

/// Blocks that were freed or moved while they held the canary.
static HITS: AtomicUsize = AtomicUsize::new(0);

struct Scanning;

fn scan(ptr: *mut u8, len: usize) {
    if SCAN.try_with(Cell::get).unwrap_or(false) {
        // SAFETY: the allocator contract says `ptr` points to `len` initialised-or-not bytes
        // of a live block; reading them as bytes is what a scanner of freed memory does.
        let block = unsafe { std::slice::from_raw_parts(ptr, len) };
        if block
            .windows(CANARY.len())
            .any(|window| window == CANARY.as_bytes())
        {
            HITS.fetch_add(1, Ordering::SeqCst);
        }
    }
}

// SAFETY: every call is forwarded to `System`; the scan only reads the block.
unsafe impl GlobalAlloc for Scanning {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        scan(ptr, layout.size());
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        scan(ptr, layout.size());
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Scanning = Scanning;

#[tokio::test]
async fn connect_leaves_no_token_in_freed_blocks() {
    let dir = tempfile::tempdir().unwrap();
    let data = std::fs::canonicalize(dir.path()).unwrap();
    std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o700)).unwrap();
    // A trailing newline, as an editor or a shell leaves one.
    let token = data.join("control.token");
    std::fs::write(&token, format!("{CANARY}\n")).unwrap();
    std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o600)).unwrap();
    let listener = UnixListener::bind(data.join("reyind.sock")).unwrap();
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert!(line.contains(CANARY), "the server did not get the token");
        let mut stream = stream;
        stream
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"authenticated\":true}}\n")
            .unwrap();
        // Hold the connection until the client is gone.
        let mut rest = String::new();
        let _ = reader.read_line(&mut rest);
    });

    // Positive control: the scanner does see a freed block that holds the token.
    SCAN.with(|s| s.set(true));
    let control: Vec<u8> = std::hint::black_box(CANARY.as_bytes().to_vec());
    drop(control);
    SCAN.with(|s| s.set(false));
    assert!(HITS.swap(0, Ordering::SeqCst) > 0, "the scanner is blind");

    SCAN.with(|s| s.set(true));
    let client = ControlClient::connect(&data).await;
    SCAN.with(|s| s.set(false));
    let client = client.unwrap();
    assert_eq!(
        HITS.load(Ordering::SeqCst),
        0,
        "a block that held the token was freed or moved without being cleared"
    );
    drop(client);
    server.join().unwrap();
}
