//! Structures for implementing graphics drivers, and for programs that directly
//! communicate with graphics drivers.

pub mod methods;
pub mod types;

pub fn register_graphics_driver() -> Result<(), ()> {
    match crate::syscall::syscall(0x7f, 0, 0, 0) {
        0xffff_ffff => Err(()),
        _ => Ok(()),
    }
}
