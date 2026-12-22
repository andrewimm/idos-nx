use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use idos_api::io::Message;

/// A buffer the kernel can read from while an op is pending.
///
/// # Safety
/// The memory at `io_ptr` must stay valid, and at the same address, until the
/// value is dropped — including when the value itself is moved.
pub unsafe trait IoBuf: 'static {
    fn io_ptr(&self) -> *const u8;
    fn io_len(&self) -> usize;
}

/// A buffer the kernel can write into while an op is pending.
///
/// # Safety
/// As for [`IoBuf`], and the memory must be writable.
pub unsafe trait IoBufMut: IoBuf {}

unsafe impl IoBuf for Vec<u8> {
    fn io_ptr(&self) -> *const u8 {
        self.as_ptr()
    }
    fn io_len(&self) -> usize {
        self.len()
    }
}
unsafe impl IoBufMut for Vec<u8> {}

unsafe impl IoBuf for Box<[u8]> {
    fn io_ptr(&self) -> *const u8 {
        self.as_ptr()
    }
    fn io_len(&self) -> usize {
        self.len()
    }
}
unsafe impl IoBufMut for Box<[u8]> {}

unsafe impl<const N: usize> IoBuf for Box<[u8; N]> {
    fn io_ptr(&self) -> *const u8 {
        self.as_ptr()
    }
    fn io_len(&self) -> usize {
        N
    }
}
unsafe impl<const N: usize> IoBufMut for Box<[u8; N]> {}

unsafe impl IoBuf for Box<Message> {
    fn io_ptr(&self) -> *const u8 {
        &**self as *const Message as *const u8
    }
    fn io_len(&self) -> usize {
        core::mem::size_of::<Message>()
    }
}
unsafe impl IoBufMut for Box<Message> {}

unsafe impl IoBuf for String {
    fn io_ptr(&self) -> *const u8 {
        self.as_ptr()
    }
    fn io_len(&self) -> usize {
        self.len()
    }
}

unsafe impl IoBuf for &'static [u8] {
    fn io_ptr(&self) -> *const u8 {
        self.as_ptr()
    }
    fn io_len(&self) -> usize {
        self.len()
    }
}

unsafe impl IoBuf for &'static str {
    fn io_ptr(&self) -> *const u8 {
        self.as_ptr()
    }
    fn io_len(&self) -> usize {
        self.len()
    }
}
