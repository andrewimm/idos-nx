use alloc::boxed::Box;
use alloc::rc::Rc;
use core::future::Future;
use core::pin::Pin;
use core::sync::atomic::Ordering;
use core::task::{Context, Poll};

use idos_api::io::error::{IoError, IoResult};
use idos_api::io::{
    AsyncOp, Handle, ASYNC_OP_CLOSE, ASYNC_OP_OPEN, ASYNC_OP_READ, ASYNC_OP_SHARE,
    ASYNC_OP_WRITE,
};

use idos_api::syscall::memory::submit_map_file;

use super::buf::{IoBuf, IoBufMut};
use super::reactor::OpSlot;
use super::runtime;

/// A submitted op. Resolves to the kernel's result and hands back the buffer
/// that was lent to it.
pub struct Op<B: 'static> {
    slot: Rc<OpSlot>,
    buffer: Option<B>,
}

impl<B: 'static> Unpin for Op<B> {}

impl<B: 'static> Future for Op<B> {
    type Output = (IoResult, B);

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        if !self.slot.done.get() {
            *self.slot.waker.borrow_mut() = Some(cx.waker().clone());
            return Poll::Pending;
        }
        let value = self.slot.op.return_value.load(Ordering::SeqCst);
        let result = if value & 0x8000_0000 != 0 {
            Err(IoError::try_from(value & 0x7fff_ffff).unwrap_or(IoError::Unknown))
        } else {
            Ok(value)
        };
        let buffer = self.buffer.take().expect("Op polled after completion");
        Poll::Ready((result, buffer))
    }
}

impl<B: 'static> Drop for Op<B> {
    fn drop(&mut self) {
        if self.slot.done.get() {
            return;
        }
        if let Some(buffer) = self.buffer.take() {
            *self.slot.kept.borrow_mut() = Some(Box::new(buffer));
        }
    }
}

/// Submit an arbitrary op. `keep` is held until the kernel has finished with
/// the op and is then handed back.
///
/// # Safety
/// Any memory `args` points to must stay valid at the same address for as
/// long as `keep` is alive, even if `keep` is moved.
pub unsafe fn raw_op<B: 'static>(handle: Handle, op_code: u32, args: [u32; 3], keep: B) -> Op<B> {
    let op = AsyncOp::new(op_code, args[0], args[1], args[2]);
    Op {
        slot: runtime().reactor.submit(handle, op),
        buffer: Some(keep),
    }
}

pub fn read<B: IoBufMut>(handle: Handle, buffer: B, offset: u32) -> Op<B> {
    let args = [buffer.io_ptr() as u32, buffer.io_len() as u32, offset];
    unsafe { raw_op(handle, ASYNC_OP_READ, args, buffer) }
}

pub fn write<B: IoBuf>(handle: Handle, buffer: B, offset: u32) -> Op<B> {
    let args = [buffer.io_ptr() as u32, buffer.io_len() as u32, offset];
    unsafe { raw_op(handle, ASYNC_OP_WRITE, args, buffer) }
}

pub fn open<P: IoBuf>(handle: Handle, path: P, flags: u32) -> Op<P> {
    let args = [path.io_ptr() as u32, path.io_len() as u32, flags];
    unsafe { raw_op(handle, ASYNC_OP_OPEN, args, path) }
}

pub async fn close(handle: Handle) -> IoResult {
    unsafe { raw_op(handle, ASYNC_OP_CLOSE, [0, 0, 0], ()) }.await.0
}

pub async fn share(handle: Handle, transfer_to: u32) -> IoResult {
    unsafe { raw_op(handle, ASYNC_OP_SHARE, [transfer_to, 0, 0], ()) }
        .await
        .0
}

/// Map a file into this task's memory. Resolves to the address of the
/// mapping once it is usable.
pub async fn map_file(
    virtual_address: Option<u32>,
    size: u32,
    path: &str,
    file_offset: u32,
    flags: u32,
) -> Result<u32, IoError> {
    let mut address = None;
    let slot = runtime()
        .reactor
        .submit_with(AsyncOp::new(0, 0, 0, 0), |op, wake_set| {
            address = submit_map_file(
                virtual_address,
                size,
                path,
                file_offset,
                flags,
                op,
                Some(wake_set),
            )
            .ok();
            address.is_some()
        });
    let (result, ()) = Op {
        slot,
        buffer: Some(()),
    }
    .await;
    match address {
        Some(address) => result.map(|_| address),
        None => Err(IoError::InvalidArgument),
    }
}
