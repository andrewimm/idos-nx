//! Exercises idos_sdk::exec against the real kernel. Results go to the
//! LOG:\ASYNCTST endpoint, one line per check, so they can be read from the
//! serial log.

#![no_std]
#![no_main]

extern crate alloc;
extern crate idos_api;
extern crate idos_sdk;

use alloc::boxed::Box;
use alloc::format;
use alloc::rc::Rc;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;

use idos_api::io::error::IoError;
use idos_api::io::handle::dup_handle;
use idos_api::io::{Handle, Message};
use idos_api::syscall::io::{create_file_handle, create_message_queue_handle, create_pipe_handles};
use idos_api::syscall::memory::{map_memory, unmap_memory, MMAP_SHARED};
use idos_api::syscall::syscall;
use idos_api::syscall::time::get_monotonic_ms;
use idos_sdk::exec::{self, Either};
use idos_sdk::log::SysLogger;

const TEST_FILE: &str = "C:\\COMMAND.ELF";

struct Report {
    logger: SysLogger,
    passed: u32,
    failed: u32,
}

impl Report {
    fn check(&mut self, name: &str, ok: bool) {
        if ok {
            self.passed += 1;
        } else {
            self.failed += 1;
        }
        let verdict = if ok { "ok" } else { "FAILED" };
        self.logger.log(&format!("{}: {}", name, verdict));
    }
}

#[no_mangle]
pub extern "C" fn main() {
    let mut report = Report {
        logger: SysLogger::new("ASYNCTST"),
        passed: 0,
        failed: 0,
    };
    if idos_sdk::env::args().nth(1) == Some("eth") {
        // Not part of the default run: it takes packets away from the net
        // stack, and needs traffic arriving on the wire to finish.
        exec::block_on(async {
            report.check("overlapping device reads", overlapping_reads().await);
        });
    } else {
        exec::block_on(run(&mut report));
    }
    let summary = format!("done: {} passed, {} failed", report.passed, report.failed);
    report.logger.log(&summary);
    report.logger.flush();
}

async fn run(report: &mut Report) {
    report.check("sleep order", sleep_order().await);
    report.check("select timeout", select_timeout().await);
    report.check("file read", file_read().await);
    report.check("two ops on one handle", two_ops_one_handle().await);
    report.check("dropped op", dropped_op().await);
    report.check("refused op", refused_op().await);
    report.check("close of duplicate handle", close_duplicate().await);
    report.check("pipe", pipe().await);
    report.check("message source keeps events", message_source().await);
    report.check("map file", map_file().await);
    report.check("map of missing file", map_missing_file().await);
    report.check("syscall buffer still on disk", buffer_on_disk().await);
}

async fn sleep_order() -> bool {
    let order = Rc::new(RefCell::new(Vec::new()));
    let start = get_monotonic_ms();
    let slow = exec::spawn({
        let order = order.clone();
        async move {
            exec::sleep(80).await;
            order.borrow_mut().push(80);
        }
    });
    let fast = exec::spawn({
        let order = order.clone();
        async move {
            exec::sleep(20).await;
            order.borrow_mut().push(20);
        }
    });
    exec::join(slow, fast).await;
    let elapsed = get_monotonic_ms() - start;
    *order.borrow() == [20, 80] && elapsed >= 80 && elapsed < 1000
}

async fn select_timeout() -> bool {
    let start = get_monotonic_ms();
    let first = exec::select(exec::sleep(20), exec::sleep(2000)).await;
    first == Either::Left(()) && get_monotonic_ms() - start < 1000
}

async fn open_test_file() -> Option<Handle> {
    let handle = create_file_handle();
    let (result, _) = exec::open(handle, TEST_FILE, 0).await;
    result.ok().map(|_| handle)
}

async fn file_read() -> bool {
    let Some(handle) = open_test_file().await else {
        return false;
    };
    let (result, buffer) = exec::read(handle, vec![0u8; 4], 0).await;
    let closed = exec::close(handle).await;
    result == Ok(4) && buffer == [0x7f, b'E', b'L', b'F'] && closed.is_ok()
}

async fn map_file() -> bool {
    let Ok(address) = exec::map_file(None, 0x1000, TEST_FILE, 0, MMAP_SHARED).await else {
        return false;
    };
    let mapped = unsafe { core::slice::from_raw_parts(address as *const u8, 4) };
    let matches = mapped == [0x7f, b'E', b'L', b'F'];
    matches && unmap_memory(address, 0x1000).is_ok()
}

/// A failed mapping has to give its address back, or mapping there again
/// would be moved somewhere else.
async fn map_missing_file() -> bool {
    const ADDRESS: u32 = 0x4000_0000;
    let failed = exec::map_file(Some(ADDRESS), 0x1000, "C:\\NOSUCH.BIN", 0, 0)
        .await
        .is_err();
    let reused = map_memory(Some(ADDRESS), 0x1000, None);
    let _ = unmap_memory(ADDRESS, 0x1000);
    failed && reused == Ok(ADDRESS)
}

async fn two_ops_one_handle() -> bool {
    let Some(handle) = open_test_file().await else {
        return false;
    };
    let ((first, head), (second, tail)) = exec::join(
        exec::read(handle, vec![0u8; 4], 0),
        exec::read(handle, vec![0u8; 3], 1),
    )
    .await;
    let _ = exec::close(handle).await;
    first == Ok(4) && head == [0x7f, b'E', b'L', b'F'] && second == Ok(3) && tail == *b"ELF"
}

async fn dropped_op() -> bool {
    let Some(handle) = open_test_file().await else {
        return false;
    };
    for _ in 0..8 {
        drop(exec::read(handle, vec![0u8; 2048], 0));
    }
    // Allocate while the abandoned reads are still landing: if their buffers
    // had been freed, these would overlap them.
    let mut scratch = Vec::new();
    for _ in 0..8 {
        scratch.push(vec![0xa5u8; 2048]);
    }
    exec::sleep(200).await;
    let intact = scratch.iter().all(|b| b.iter().all(|byte| *byte == 0xa5));
    let (result, buffer) = exec::read(handle, vec![0u8; 4], 0).await;
    let _ = exec::close(handle).await;
    intact && result == Ok(4) && buffer == [0x7f, b'E', b'L', b'F']
}

async fn refused_op() -> bool {
    let (result, _) = exec::read(Handle::new(9999), vec![0u8; 4], 0).await;
    result == Err(IoError::FileHandleInvalid)
}

async fn close_duplicate() -> bool {
    let Some(handle) = open_test_file().await else {
        return false;
    };
    let Some(duplicate) = dup_handle(handle) else {
        return false;
    };
    let closed = exec::close(duplicate).await;
    let (result, _) = exec::read(handle, vec![0u8; 4], 0).await;
    let _ = exec::close(handle).await;
    closed.is_ok() && result == Ok(4)
}

fn send_to_self(message_type: u32) {
    let own_id = syscall(0x03, 0, 0, 0);
    let outgoing = Box::new(Message {
        message_type,
        unique_id: 0,
        args: [0; 6],
    });
    syscall(0x11, own_id, &*outgoing as *const Message as u32, 0xffff_ffff);
}

async fn message_source() -> bool {
    let mut messages = exec::messages(create_message_queue_handle());

    let timed_out = exec::select(messages.next(), exec::sleep(20)).await == Either::Right(());
    send_to_self(1);
    send_to_self(2);
    exec::sleep(20).await;
    send_to_self(3);

    let mut received = Vec::new();
    for _ in 0..3 {
        match exec::select(messages.next(), exec::sleep(500)).await {
            Either::Left(Ok((_, message))) => received.push(message.message_type),
            _ => return false,
        }
    }
    timed_out && received == [1, 2, 3]
}

async fn overlapping_reads() -> bool {
    let first = create_file_handle();
    let second = create_file_handle();
    if exec::open(first, "DEV:\\ETH", 0).await.0.is_err()
        || exec::open(second, "DEV:\\ETH", 0).await.0.is_err()
    {
        return false;
    }
    let reads = exec::join(
        exec::read(first, vec![0u8; 2048], 0),
        exec::read(second, vec![0u8; 2048], 0),
    );
    match exec::select(reads, exec::sleep(15000)).await {
        Either::Left(((first, _), (second, _))) => {
            matches!(first, Ok(len) if len > 0) && matches!(second, Ok(len) if len > 0)
        }
        Either::Right(()) => false,
    }
}

/// Nothing reads this before the test, so its pages are still in the
/// executable file when the kernel is handed a pointer into it.
static UNTOUCHED: [u8; 0x3000] = [b'x'; 0x3000];

async fn buffer_on_disk() -> bool {
    // 16 bytes across the boundary between the two pages that lie entirely
    // inside the array, so no other data can have brought them in
    let base = UNTOUCHED.as_ptr() as usize;
    let boundary = ((base + 0xfff) & !0xfff) + 0x1000 - base;
    let source = &UNTOUCHED[boundary - 8..boundary + 8];

    let (reader, writer) = create_pipe_handles();
    let pending = exec::spawn(exec::read(reader, vec![0u8; 16], 0));
    exec::yield_now().await;
    let (written, _) = exec::write(writer, source, 0).await;
    let (read, buffer) = pending.await;
    written == Ok(16) && read == Ok(16) && buffer == [b'x'; 16]
}

async fn pipe() -> bool {
    let (reader, writer) = create_pipe_handles();
    let pending = exec::spawn(exec::read(reader, vec![0u8; 5], 0));
    exec::yield_now().await;
    let (written, _) = exec::write(writer, &b"hello"[..], 0).await;
    let (read, buffer) = pending.await;
    written == Ok(5) && read == Ok(5) && buffer == *b"hello"
}
