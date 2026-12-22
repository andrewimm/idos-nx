use core::sync::atomic::AtomicU32;

use crate::{
    compat::VMRegisters,
    io::{
        handle::Handle,
        sync::{close_sync, open_sync, read_sync},
    },
};

/// The userspace loader that sets up a program's memory and starts it.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Loader {
    Elf = 0,
    /// Runs DOS .COM and MZ .EXE programs
    Dos = 1,
}

impl Loader {
    /// How much of the start of a file `detect` wants to see.
    pub const HEADER_LEN: usize = 4;

    pub fn from_u32(value: u32) -> Option<Self> {
        match value {
            0 => Some(Self::Elf),
            1 => Some(Self::Dos),
            _ => None,
        }
    }

    /// Picks the loader for a file from its first bytes and its path. A file
    /// shorter than `HEADER_LEN` is passed in whole.
    pub fn detect(header: &[u8], path: &str) -> Option<Self> {
        if header.starts_with(&[0x7f, b'E', b'L', b'F']) {
            return Some(Self::Elf);
        }
        if header.starts_with(b"MZ") || header.starts_with(b"ZM") {
            return Some(Self::Dos);
        }
        // A .COM file is a raw memory image, with no header to recognize
        let path = path.as_bytes();
        if path.len() >= 4 && path[path.len() - 4..].eq_ignore_ascii_case(b".COM") {
            return Some(Self::Dos);
        }
        None
    }
}

/// Argument block for the load executable syscall
#[repr(C)]
pub struct ExecRequest {
    pub task_id: u32,
    pub path_ptr: u32,
    pub path_len: u32,
    pub loader: u32,
}

pub fn terminate(code: u32) -> ! {
    super::syscall(0, code, 0, 0);
    unreachable!();
}
pub fn yield_coop() {
    super::syscall(1, 0, 0, 0);
}

pub fn futex_wait_u32(atomic: &AtomicU32, value: u32, timeout_opt: Option<u32>) -> u32 {
    let timeout = timeout_opt.unwrap_or(0xffff_ffff);
    super::syscall(0x13, atomic.as_ptr() as u32, value, timeout)
}

pub fn create_task() -> (Handle, u32) {
    let (handle, task_id) = super::syscall_2(0x20, 0, 0, 0);
    (Handle::new(handle), task_id)
}

pub fn add_args(task_id: u32, args_ptr: *const u8, args_len: u32) {
    super::syscall(0x05, task_id, args_ptr as u32, args_len);
}

/// Starts `path` in a task, reading the file to find out which loader it
/// needs.
pub fn load_executable(task_id: u32, path: &str) -> bool {
    match detect_loader(path) {
        Some(loader) => load_executable_with(task_id, path, loader),
        None => false,
    }
}

pub fn load_executable_with(task_id: u32, path: &str, loader: Loader) -> bool {
    let request = ExecRequest {
        task_id,
        path_ptr: path.as_ptr() as u32,
        path_len: path.len() as u32,
        loader: loader as u32,
    };
    let result = super::syscall(0x06, &request as *const ExecRequest as u32, 0, 0);
    result != 0xffff_ffff
}

fn detect_loader(path: &str) -> Option<Loader> {
    let file = super::io::create_file_handle();
    open_sync(file, path, 0).ok()?;
    let mut header = [0u8; Loader::HEADER_LEN];
    let read = read_sync(file, &mut header, 0);
    let _ = close_sync(file);
    let length = (read.ok()? as usize).min(header.len());
    Loader::detect(&header[..length], path)
}

pub fn enter_8086(regs: &mut VMRegisters, flags: u32) -> u32 {
    super::syscall(0x07, regs as *mut VMRegisters as u32, flags, 0)
}

pub fn enter_protected_mode(regs: &mut VMRegisters) -> u32 {
    super::syscall(0x0b, regs as *mut VMRegisters as u32, 0, 0)
}
