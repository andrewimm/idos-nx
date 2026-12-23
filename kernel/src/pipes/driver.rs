use core::sync::atomic::{AtomicUsize, Ordering};

use alloc::boxed::Box;
use alloc::vec::Vec;
use idos_api::io::error::{IoError, IoResult};
use spin::{Once, RwLock};

use crate::collections::SlotList;
use crate::files::path::Path;
use crate::io::driver::kernel_driver::KernelDriver;
use crate::io::filesystem::driver::AsyncIOCallback;
use crate::io::filesystem::driver::DriverID;
use crate::memory::address::VirtualAddress;
use crate::memory::user_buffer::UserBuffer;
use crate::task::map::get_task;

pub static PIPES: RwLock<SlotList<Pipe>> = RwLock::new(SlotList::new());
pub static OPEN_PIPES: RwLock<SlotList<PipeEnd>> = RwLock::new(SlotList::new());
const BUFFER_SIZE: usize = 512;

// TODO: Move this into its own mod when we've cleaned up legacy pipes

/// Pipe is not a general-purpose read-write buffer. It's designed to the use
/// case of async handles.
/// Reading: If data is available in the buffer, the read will immediately
/// finish and the Op will be completed. If there is not enough data yet, the
/// Op callback data will be stored for a future write to complete the Op.
/// Writing: If there is no active read, data is stored in a buffer to be read
/// later. If the buffer fills up, the write will "succeed," but will reflect
/// how many bytes were actually written. If there is an active read that is
/// blocked on data, the write will directly put bytes in the read buffer until
/// it's full. Any remainder will be stored in the Pipe buffer. If the read
/// completes, the write method `take`s the callback data from the stored
/// `Option` and uses it to complete the original read Op.
///
/// TODO: do you want this to be super efficient and lock-free like the
/// ringbuffer? It could be, but it's tricky to synchronize 3 atomic pointers,
/// and I'd rather unblock it and move onto other things.
pub struct Pipe {
    read_callback: RwLock<Option<AsyncIOCallback>>,
    read_buffer: RwLock<Option<UserBuffer>>,
    read_len: AtomicUsize,
    read_progress: AtomicUsize,

    pipe_buffer: RwLock<Box<[u8]>>,
    write_head: AtomicUsize,
    write_tail: AtomicUsize,

    open_readers: AtomicUsize,
    open_writers: AtomicUsize,
}

pub enum ReadMode {
    NonBlocking,
    Blocking(AsyncIOCallback),
}

impl Pipe {
    pub fn new() -> Self {
        let mut buffer: Vec<u8> = Vec::with_capacity(BUFFER_SIZE);
        for _ in 0..BUFFER_SIZE {
            buffer.push(0);
        }
        Self {
            read_callback: RwLock::new(None),
            read_buffer: RwLock::new(None),
            read_len: AtomicUsize::new(0),
            read_progress: AtomicUsize::new(0),

            pipe_buffer: RwLock::new(buffer.into_boxed_slice()),
            write_head: AtomicUsize::new(0),
            write_tail: AtomicUsize::new(0),

            open_readers: AtomicUsize::new(1),
            open_writers: AtomicUsize::new(1),
        }
    }

    /// Returns the number of bytes that can be read immediately without blocking
    pub fn available_len(&self) -> usize {
        let write_head = self.write_head.load(Ordering::SeqCst);
        let write_tail = self.write_tail.load(Ordering::SeqCst);
        write_head - write_tail
    }

    /// Attempts to fill a buffer with a series of bytes. If it cannot be
    /// immediately filled, the callback info is stored and the function
    /// returns None. When a write provides enough data to fill the buffer, it
    /// will use the callback info to complete the async io operation.
    /// If it can be immediately filled, it returns Some number of bytes read,
    /// so that the caller can immediately resolve the file operation
    /// associated with this read.
    /// Fails if it would have to wait and the buffer is not mapped memory.
    pub fn read(&self, buffer: &mut [u8], read_mode: ReadMode) -> Result<Option<usize>, IoError> {
        // Taken before any pipe state is read: a write on another core must
        // see either none or all of a blocking read's registration.
        let pipe_buffer = self.pipe_buffer.write();
        let write_head = self.write_head.load(Ordering::SeqCst);
        let mut write_tail = self.write_tail.load(Ordering::SeqCst);
        let available_data = write_head - write_tail;
        let mut written = 0;
        loop {
            // if the buffer has been filled, complete the request immediately
            if written == buffer.len() {
                self.write_tail.store(write_tail, Ordering::SeqCst);
                return Ok(Some(written));
            }
            // if the buffer has been emptied, block until a future write
            if written >= available_data {
                break;
            }
            let buffer_index = write_tail % BUFFER_SIZE;
            buffer[written] = pipe_buffer[buffer_index];
            write_tail += 1;
            written += 1;
        }
        self.write_tail.store(write_tail, Ordering::SeqCst);

        if let ReadMode::Blocking(callback) = read_mode {
            let address = VirtualAddress::new(buffer.as_ptr() as u32);
            let target =
                UserBuffer::capture(address, buffer.len()).ok_or(IoError::InvalidArgument)?;
            self.read_len.store(buffer.len(), Ordering::SeqCst);
            self.read_progress.store(written, Ordering::SeqCst);
            self.read_buffer.write().replace(target);

            if let Some(_) = self.read_callback.write().replace(callback) {
                panic!("Pipe: mutiple parallel reads should not be possible");
            }

            Ok(None)
        } else {
            Ok(Some(written))
        }
    }

    /// Write a buffer of bytes to the pipe, to be read out the other end.
    /// If a read is alreading pending, those bytes will be written directly to
    /// the read buffer. If enough bytes are provided, the read will be
    /// completed.
    /// After any pending read, remaining bytes are written to the Pipe's
    /// internal buffer. These will be available to future read calls.
    /// If there is not enough room in the Pipe's internal buffer to store the
    /// write buffer, it will cleanly exit, having filled as much space as it
    /// could. The callsite can attempt further writes to get the rest of the
    /// data through the pipe.
    /// The function returns a tuple with 2 elements:
    ///   - The first element is the number of bytes that were successfully
    ///   written. If it's less than the buffer len, that means the pipe was
    ///   filled and another write should be attempted later.
    ///   - The second element is callback info for any read that was completed
    ///   as a result of this write. If a read did finish, it will contain the
    ///   info necessary for the Pipe driver to complete the original read op
    pub fn write(&self, buffer: &[u8]) -> (usize, Option<(usize, AsyncIOCallback)>) {
        let mut pipe_buffer = self.pipe_buffer.write();
        let mut write_head = self.write_head.load(Ordering::SeqCst);
        let write_tail = self.write_tail.load(Ordering::SeqCst);
        let mut read_progress = self.read_progress.load(Ordering::SeqCst);
        let read_len = self.read_len.load(Ordering::SeqCst);
        let mut written = 0;

        let callback = if read_len > 0 {
            // write directly to the read buffer, rather than the pipe
            if let Some(target) = self.read_buffer.read().as_ref() {
                written = target.write_at(read_progress, buffer);
                read_progress += written;
            }
            self.read_progress.store(read_progress, Ordering::SeqCst);
            if read_progress >= read_len {
                self.read_buffer.write().take();
                self.read_callback.write().take().map(|cb| (read_len, cb))
            } else {
                None
            }
        } else {
            None
        };

        loop {
            let data_available = write_head - write_tail;
            // buffer is full
            if data_available % BUFFER_SIZE >= BUFFER_SIZE - 1 {
                break;
            }
            if written == buffer.len() {
                break;
            }
            let buffer_index = write_head % BUFFER_SIZE;
            pipe_buffer[buffer_index] = buffer[written];
            write_head += 1;
            written += 1;
            read_progress += 1;
        }
        self.write_head.store(write_head, Ordering::SeqCst);

        return (written, callback);
    }

    pub fn open_reader(&self) {
        let prev = self.open_readers.fetch_add(1, Ordering::SeqCst);
        if prev == 0 {
            panic!("Cannot reopen a closed pipe");
        }
    }

    pub fn close_reader(&self) {
        let prev = self.open_readers.fetch_sub(1, Ordering::SeqCst);
        if prev == 0 {
            panic!("Pipe already closed");
        }
    }

    pub fn close_writer(&self) {
        let prev = self.open_writers.fetch_sub(1, Ordering::SeqCst);
        if prev == 0 {
            panic!("Pipe already closed");
        }
    }

    pub fn is_write_open(&self) -> bool {
        let open = self.open_writers.load(Ordering::SeqCst);
        open > 0
    }

    pub fn is_read_open(&self) -> bool {
        let open = self.open_readers.load(Ordering::SeqCst);
        open > 0
    }
}

pub enum PipeEnd {
    Reader(usize),
    Writer(usize),
}

pub fn create_pipe() -> (u32, u32) {
    let pipe_index = PIPES.write().insert(Pipe::new());
    let mut open_pipes = OPEN_PIPES.write();
    let reader = PipeEnd::Reader(pipe_index);
    let writer = PipeEnd::Writer(pipe_index);
    (
        open_pipes.insert(reader) as u32,
        open_pipes.insert(writer) as u32,
    )
}

struct PipeDriver {}

impl PipeDriver {
    fn begin_read(
        pipe_index: usize,
        buffer: &mut [u8],
        io_callback: AsyncIOCallback,
    ) -> Option<IoResult> {
        let pipes = PIPES.read();
        let pipe = match pipes.get(pipe_index) {
            Some(pipe) => pipe,
            None => return Some(Err(IoError::NotFound)),
        };
        if !pipe.is_write_open() {
            // if the write end is not open, flush any remaining contents
            // and then allow the read to complete without blocking
            return Some(
                pipe.read(buffer, ReadMode::NonBlocking)
                    .map(|bytes_read| bytes_read.unwrap_or(0) as u32),
            );
        }
        match pipe.read(buffer, ReadMode::Blocking(io_callback)) {
            Ok(bytes_read) => bytes_read.map(|count| Ok(count as u32)),
            Err(error) => Some(Err(error)),
        }
    }

    fn write(pipe_index: usize, buffer: &[u8]) -> Option<IoResult> {
        let pipes = PIPES.read();
        let pipe = match pipes.get(pipe_index) {
            Some(pipe) => pipe,
            None => return Some(Err(IoError::NotFound)),
        };
        if !pipe.is_read_open() {
            return Some(Err(IoError::WriteToClosedIO));
        }
        let (written, callback_opt) = pipe.write(buffer);
        if let Some((read, callback)) = callback_opt {
            let (task_id, io_index, op_id) = callback;
            let task_lock = match get_task(task_id) {
                Some(lock) => lock,
                None => return Some(Ok(written as u32)),
            };
            let io_entry = task_lock.read().async_io_complete(io_index);
            if let Some(entry) = io_entry {
                entry.inner().async_complete(op_id, Ok(read as u32));
            }
        }
        Some(Ok(written as u32))
    }

    fn close_reader(pipe_index: usize) {
        let mut pipes = PIPES.write();
        let pipe = match pipes.get(pipe_index) {
            Some(pipe) => pipe,
            None => return,
        };
        pipe.close_reader();
        if pipe.is_read_open() || pipe.is_write_open() {
            return;
        }
        // if the pipe has no more readers or writers, delete the pipe
        pipes.remove(pipe_index);
    }

    fn close_writer(pipe_index: usize) {
        let mut pipes = PIPES.write();
        let pipe = match pipes.get(pipe_index) {
            Some(pipe) => pipe,
            None => return,
        };
        pipe.close_writer();
        if pipe.is_read_open() || pipe.is_write_open() {
            return;
        }
        pipes.remove(pipe_index);
    }

    /*
    pub fn get_open_pipes() -> Vec<usize> {
        let pipes = PIPES.read();
        pipes.enumerate().map(|(index, _)| index).collect()
    }
    */
}

impl KernelDriver for PipeDriver {
    fn open(&self, _path: Option<Path>, _flags: u32, _io_callback: AsyncIOCallback) -> Option<IoResult> {
        Some(Err(IoError::UnsupportedOperation))
    }

    fn read(
        &self,
        instance: u32,
        buffer: &mut [u8],
        _offset: u32,
        io_callback: AsyncIOCallback,
    ) -> Option<IoResult> {
        let pipe_index: usize = {
            match OPEN_PIPES.read().get(instance as usize) {
                Some(PipeEnd::Reader(index)) => *index,
                None => return Some(Err(IoError::FileHandleInvalid)),
                _ => return Some(Err(IoError::FileHandleWrongType)),
            }
        };
        Self::begin_read(pipe_index, buffer, io_callback)
    }

    fn write(
        &self,
        instance: u32,
        buffer: &[u8],
        _offset: u32,
        _io_callback: AsyncIOCallback,
    ) -> Option<IoResult> {
        let pipe_index: usize = {
            match OPEN_PIPES.read().get(instance as usize) {
                Some(PipeEnd::Writer(index)) => *index,
                None => return Some(Err(IoError::FileHandleInvalid)),
                _ => return Some(Err(IoError::FileHandleWrongType)),
            }
        };
        Self::write(pipe_index, buffer)
    }

    fn close(&self, instance: u32, _io_callback: AsyncIOCallback) -> Option<IoResult> {
        match OPEN_PIPES.read().get(instance as usize) {
            Some(PipeEnd::Reader(index)) => {
                Self::close_reader(*index);
            }
            Some(PipeEnd::Writer(index)) => {
                Self::close_writer(*index);
            }
            None => return Some(Err(IoError::FileHandleInvalid)),
        }

        OPEN_PIPES.write().remove(instance as usize);
        Some(Ok(0))
    }
}

pub static PIPE_DRIVER_ID: Once<DriverID> = Once::new();

pub fn install() {
    PIPE_DRIVER_ID
        .call_once(|| crate::io::filesystem::install_kernel_fs("", Box::new(PipeDriver {})));
}

pub fn get_pipe_drive_id() -> DriverID {
    *PIPE_DRIVER_ID.get().expect("PIPE FS not initialized")
}

#[cfg(test)]
mod tests {
    use super::{Pipe, ReadMode};
    use crate::io::async_io::{AsyncOpID, ASYNC_OP_READ};
    use crate::io::handle::{Handle, PendingHandleOp};
    use crate::task::actions::handle::{
        create_kernel_task, create_pipe_handles, handle_op_close, handle_op_read, handle_op_write,
        transfer_handle,
    };
    use crate::task::actions::lifecycle::terminate;
    use crate::task::actions::yield_coop;
    use crate::task::id::TaskID;
    use idos_api::io::error::IoError;

    // pipe tests

    #[test_case]
    fn pipe_basic_rw() {
        let pipe = Pipe::new();
        let mut read_buffer: [u8; 3] = [0; 3];
        let write_buffer: [u8; 4] = [0xaa, 0xbb, 0xcc, 0xdd];
        pipe.write(&write_buffer);
        let mut read_result = pipe.read(
            &mut read_buffer,
            ReadMode::Blocking((TaskID::new(0), 0, AsyncOpID::new(0))),
        );
        assert_eq!(read_result, Ok(Some(3)));
        assert_eq!(read_buffer, [0xaa, 0xbb, 0xcc]);

        pipe.write(&write_buffer);
        read_result = pipe.read(
            &mut read_buffer,
            ReadMode::Blocking((TaskID::new(0), 0, AsyncOpID::new(0))),
        );
        assert_eq!(read_result, Ok(Some(3)));
        assert_eq!(read_buffer, [0xdd, 0xaa, 0xbb]);
    }

    #[test_case]
    fn blocking_read() {
        let pipe = Pipe::new();
        let mut read_buffer: [u8; 3] = [0; 3];
        let write_buffer: [u8; 4] = [0xaa, 0xbb, 0xcc, 0xdd];

        let callback = (TaskID::new(0), 1, AsyncOpID::new(2));
        let read_result = pipe.read(&mut read_buffer, ReadMode::Blocking(callback));
        assert_eq!(read_result, Ok(None));

        let write_result = pipe.write(&write_buffer);
        assert_eq!(write_result, (4, Some((3, callback))));
        assert_eq!(pipe.available_len(), 1);

        assert_eq!(read_buffer, [0xaa, 0xbb, 0xcc]);
    }

    #[test_case]
    fn write_exactly_fills_read() {
        let pipe = Pipe::new();
        let mut read_buffer: [u8; 3] = [0; 3];
        let write_buffer: [u8; 3] = [0xaa, 0xbb, 0xcc];

        let callback = (TaskID::new(0), 1, AsyncOpID::new(2));
        let read_result = pipe.read(&mut read_buffer, ReadMode::Blocking(callback));
        assert_eq!(read_result, Ok(None));

        let write_result = pipe.write(&write_buffer);
        assert_eq!(write_result, (3, Some((3, callback))));
        assert_eq!(pipe.available_len(), 0);
        assert_eq!(read_buffer, [0xaa, 0xbb, 0xcc]);
    }

    #[test_case]
    fn write_does_not_fill_read() {
        let pipe = Pipe::new();
        let mut read_buffer: [u8; 3] = [0; 3];
        let write_buffer: [u8; 2] = [0xaa, 0xbb];

        let callback = (TaskID::new(0), 1, AsyncOpID::new(2));
        let read_result = pipe.read(&mut read_buffer, ReadMode::Blocking(callback));
        assert_eq!(read_result, Ok(None));

        let mut write_result = pipe.write(&write_buffer);
        assert_eq!(write_result, (2, None));
        assert_eq!(pipe.available_len(), 0);
        write_result = pipe.write(&write_buffer);
        assert_eq!(write_result, (2, Some((3, callback))));
        assert_eq!(pipe.available_len(), 1);
        assert_eq!(read_buffer, [0xaa, 0xbb, 0xaa]);
    }

    // pipe fs tests

    #[test_case]
    fn same_task_write_then_read() {
        let (reader, writer) = create_pipe_handles();
        let write_op = handle_op_write(writer, &[1, 3, 5]);
        write_op.submit_io();
        assert_eq!(write_op.wait_for_completion(), 3);
        let mut read_buffer: [u8; 3] = [0; 3];
        let read_op = handle_op_read(reader, &mut read_buffer, 0);
        read_op.submit_io();
        assert_eq!(read_op.wait_for_completion(), 3);
        assert_eq!(read_buffer, [1, 3, 5]);
    }

    #[test_case]
    fn same_task_read_then_write() {
        // want to make sure this doesn't cause a deadlock somewhere
        let (reader, writer) = create_pipe_handles();
        let mut read_buffer: [u8; 3] = [0; 3];
        let read_op = handle_op_read(reader, &mut read_buffer, 0);
        read_op.submit_io();

        let write_op = handle_op_write(writer, &[2, 4, 6]);
        write_op.submit_io();
        assert_eq!(write_op.wait_for_completion(), 3);
        assert_eq!(read_op.wait_for_completion(), 3);
        assert_eq!(read_buffer, [2, 4, 6]);
    }

    #[test_case]
    fn write_then_read() {
        let (reader, writer) = create_pipe_handles();
        let write_op = handle_op_write(writer, &[12, 8]);
        write_op.submit_io();
        assert_eq!(write_op.wait_for_completion(), 2);

        fn child_task_body() -> ! {
            let reader = Handle::new(0);
            let mut read_buffer: [u8; 2] = [0; 2];
            let read_op = handle_op_read(reader, &mut read_buffer, 0);
            read_op.submit_io();
            assert_eq!(read_op.wait_for_completion(), 2);
            assert_eq!(read_buffer, [12, 8]);
            terminate(1);
        }

        let (child_handle, child_id) = create_kernel_task(child_task_body, Some("CHILD"));
        transfer_handle(reader, child_id);

        let op = PendingHandleOp::new(child_handle, ASYNC_OP_READ, 0, 0, 0);
        op.submit_io();
        op.wait_for_completion();
    }

    #[test_case]
    fn read_then_write() {
        let (reader, writer) = create_pipe_handles();
        fn child_task_body() -> ! {
            let reader = Handle::new(0);
            let mut read_buffer: [u8; 2] = [0; 2];
            let read_op = handle_op_read(reader, &mut read_buffer, 0);
            read_op.submit_io();
            assert_eq!(read_op.wait_for_completion(), 2);
            assert_eq!(read_buffer, [22, 80]);
            terminate(1);
        }

        let (child_handle, child_id) = create_kernel_task(child_task_body, Some("CHILD"));
        transfer_handle(reader, child_id);
        yield_coop();
        let write_op = handle_op_write(writer, &[22, 80]);
        write_op.submit_io();
        assert_eq!(write_op.wait_for_completion(), 2);

        let op = PendingHandleOp::new(child_handle, ASYNC_OP_READ, 0, 0, 0);
        op.submit_io();
        op.wait_for_completion();
    }

    /// A read that has to wait, into a buffer that starts `before_boundary`
    /// bytes ahead of a page boundary
    fn waiting_read_at(before_boundary: u32, length: usize) {
        use crate::task::actions::memory::{map_memory, unmap_memory};
        use crate::task::memory::MemoryBacking;

        let region = map_memory(None, 0x4000, MemoryBacking::FreeMemory).unwrap();
        let start = region + 0x1000 - before_boundary;
        let read_buffer = unsafe { core::slice::from_raw_parts_mut(start.as_ptr_mut::<u8>(), length) };
        let data: alloc::vec::Vec<u8> = (0..length).map(|i| (i % 251) as u8).collect();

        let (reader, writer) = create_pipe_handles();
        let read_op = handle_op_read(reader, read_buffer, 0);
        read_op.submit_io();
        // The pipe holds 512 bytes, so a long read is fed in pieces
        let mut sent = 0;
        while sent < length {
            let write_op = handle_op_write(writer, &data[sent..(sent + 300).min(length)]);
            write_op.submit_io();
            sent += write_op.wait_for_completion() as usize;
        }
        assert_eq!(read_op.wait_for_completion() as usize, length);
        let received = unsafe { core::slice::from_raw_parts(start.as_ptr::<u8>(), length) };
        assert_eq!(received, &data[..]);
        unmap_memory(region, 0x4000).unwrap();
    }

    #[test_case]
    fn waiting_read_across_a_page_boundary() {
        waiting_read_at(8, 16);
    }

    #[test_case]
    fn waiting_read_across_three_pages() {
        waiting_read_at(0x10, 0x1020);
    }

    #[test_case]
    fn waiting_read_into_unmapped_memory_fails() {
        let (reader, _writer) = create_pipe_handles();
        let read_buffer = unsafe { core::slice::from_raw_parts_mut(0x7000_0000 as *mut u8, 16) };
        let read_op = handle_op_read(reader, read_buffer, 0);
        read_op.submit_io();
        assert_eq!(
            read_op.wait_for_completion(),
            0x80000000 | IoError::InvalidArgument as u32
        );
    }

    #[test_case]
    fn read_when_write_closed() {
        let (reader, writer) = create_pipe_handles();
        handle_op_write(writer, &[1, 2, 3, 4])
            .submit_io()
            .wait_for_completion();
        handle_op_close(writer).submit_io().wait_for_completion();
        let mut read_buffer: [u8; 4] = [0; 4];
        let mut read_op = handle_op_read(reader, &mut read_buffer, 0);
        read_op.submit_io();
        assert_eq!(read_op.wait_for_completion(), 4);
        assert_eq!(read_buffer, [1, 2, 3, 4]);
        read_op = handle_op_read(reader, &mut read_buffer, 0);
        read_op.submit_io();
        // does not block, immediately returns zero length / EOF
        assert_eq!(read_op.wait_for_completion(), 0);
    }

    #[test_case]
    fn write_when_read_closed() {
        let (reader, writer) = create_pipe_handles();
        handle_op_close(reader).submit_io().wait_for_completion();
        let write_op = handle_op_write(writer, &[12, 14, 18]);
        write_op.submit_io();
        assert_eq!(
            write_op.wait_for_completion(),
            0x80000000 | IoError::WriteToClosedIO as u32
        );
    }
}
