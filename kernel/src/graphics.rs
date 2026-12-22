use core::sync::atomic::Ordering;

use alloc::{boxed::Box, vec::Vec};
use idos_api::{
    graphics::{
        methods::GraphicsMethod,
        types::{ModeInfo, OutputId, OutputInfo, PixelFormat, Surface, SurfaceId},
    },
    ipc::Message,
};

use crate::{
    exec::exec_program,
    memory::address::VirtualAddress,
    sync::futex::futex_wait,
    task::{
        actions::{
            handle::create_task,
            memory::{map_memory, unmap_memory},
            send_message,
        },
        id::{AtomicTaskID, TaskID},
        memory::MemoryBacking,
        paging::get_current_physical_address,
    },
};

/// Sentinel stored in GFX_TASK while no driver has registered
const NO_GFX_TASK: TaskID = TaskID::new(0xffff_ffff);

static GFX_TASK: AtomicTaskID = AtomicTaskID::new(0xffff_ffff);

/// Store a task ID in the GFX_TASK variable if one is not already set. Returns
/// true if the task ID was stored, false if one was already set.
pub fn maybe_register_graphics_driver(id: TaskID) -> bool {
    let prev = GFX_TASK.compare_exchange(
        NO_GFX_TASK,
        id,
        Ordering::SeqCst,
        Ordering::SeqCst,
    );
    match prev {
        Ok(_) => true,
        Err(_) => false,
    }
}

/// Launch the driver at `path` and register it as the graphics driver. If a
/// driver has already claimed the role (for example, a PCI driver that
/// registered itself through the syscall), nothing is launched, which lets
/// the configured driver act as a fallback.
pub fn register_graphics_driver(path: &str) -> bool {
    if GFX_TASK.load(Ordering::SeqCst) != NO_GFX_TASK {
        return false;
    }
    let (_, gfx_task) = create_task();
    let _ = exec_program(gfx_task, path, idos_api::syscall::exec::Loader::Elf);

    maybe_register_graphics_driver(gfx_task)
}

#[derive(Copy, Clone, Default)]
pub struct VbeModeInfo {
    pub width: u16,
    pub height: u16,
    pub pitch: u16,
    pub bpp: u8,
    pub framebuffer: u32,
}

pub fn get_vbe_mode_info(mode_info: &mut VbeModeInfo, mode: u16) {
    let gfx_task = GFX_TASK.load(Ordering::SeqCst);
    let mut signal = Box::<u32>::new(0);
    let signal_addr = VirtualAddress::new(&mut *signal as *mut u32 as u32);
    let mode_info_addr = VirtualAddress::new(mode_info as *mut VbeModeInfo as u32);
    send_message(
        gfx_task,
        Message {
            unique_id: 0,
            message_type: 0x11, // get VBE mode info
            args: [
                mode as u32,
                get_current_physical_address(signal_addr).unwrap().as_u32(),
                get_current_physical_address(mode_info_addr)
                    .unwrap()
                    .as_u32(),
                0,
                0,
                0,
            ],
        },
        0xffff_ffff,
    );
    futex_wait(signal_addr, 0, None);
}

pub fn set_vbe_mode(mode: u16) {
    let gfx_task = GFX_TASK.load(Ordering::SeqCst);
    let mut signal = Box::<u32>::new(0);
    let signal_addr = VirtualAddress::new(&mut *signal as *mut u32 as u32);
    send_message(
        gfx_task,
        Message {
            unique_id: 0,
            message_type: 0x12,
            args: [
                mode as u32,
                get_current_physical_address(signal_addr).unwrap().as_u32(),
                0,
                0,
                0,
                0,
            ],
        },
        0xffff_ffff,
    );
    futex_wait(signal_addr, 0, None);
}

pub fn set_display_start_point(x: u16, y: u16) {
    let gfx_task = GFX_TASK.load(Ordering::SeqCst);
    let mut signal = Box::<u32>::new(0);
    let signal_addr = VirtualAddress::new(&mut *signal as *mut u32 as u32);
    send_message(
        gfx_task,
        Message {
            unique_id: 0,
            message_type: 0x17,
            args: [
                x as u32,
                y as u32,
                get_current_physical_address(signal_addr).unwrap().as_u32(),
                0,
                0,
                0,
            ],
        },
        0xffff_ffff,
    );
    futex_wait(signal_addr, 0, None);
}

// == new graphics API ==

/// Value a driver writes to the signal when a request fails
const SIGNAL_ERROR: u32 = 0xffff_ffff;

pub fn send_driver_command(
    method: u32,
    signal_ptr: VirtualAddress,
    args: [u32; 5],
) -> Result<(), ()> {
    let gfx_task = GFX_TASK.load(Ordering::SeqCst);
    if gfx_task == NO_GFX_TASK {
        // without a driver, nothing would ever wake the caller
        return Err(());
    }
    let signal_paddr = get_current_physical_address(signal_ptr).ok_or(())?.as_u32();
    send_message(
        gfx_task,
        Message {
            unique_id: 0,
            message_type: method,
            args: [signal_paddr, args[0], args[1], args[2], args[3], args[4]],
        },
        0xffff_ffff,
    );
    Ok(())
}

/// Send a command to the graphics driver and block until it responds.
/// Returns the value the driver placed in the signal, or Err if the driver
/// reported a failure.
fn call_driver(method: GraphicsMethod, args: [u32; 5]) -> Result<u32, ()> {
    let mut signal = Box::<u32>::new(0);
    let signal_addr = VirtualAddress::new(&mut *signal as *mut u32 as u32);
    send_driver_command(method as u32, signal_addr, args)?;
    // The driver holds the physical address of the signal, so don't release
    // it until the driver has written its response.
    loop {
        match unsafe { core::ptr::read_volatile(&*signal) } {
            0 => futex_wait(signal_addr, 0, None),
            SIGNAL_ERROR => return Err(()),
            value => return Ok(value),
        }
    }
}

/// A page of memory that a driver fills with an array of results. The driver
/// only maps the single physical page containing the address it is given, so
/// lists are exchanged through a dedicated page rather than the heap, where
/// an allocation could straddle a page boundary.
struct DriverListPage {
    vaddr: VirtualAddress,
}

impl DriverListPage {
    fn new() -> Result<Self, ()> {
        let vaddr = map_memory(None, 0x1000, MemoryBacking::FreeMemory).map_err(|_| ())?;
        Ok(Self { vaddr })
    }

    fn capacity<T>(&self) -> usize {
        0x1000 / core::mem::size_of::<T>()
    }

    fn paddr(&self) -> Result<u32, ()> {
        get_current_physical_address(self.vaddr)
            .map(|paddr| paddr.as_u32())
            .ok_or(())
    }

    /// Copy out the first `count` entries the driver wrote
    fn read<T: Copy>(&self, count: usize) -> Vec<T> {
        let count = count.min(self.capacity::<T>());
        let ptr = self.vaddr.as_ptr::<T>();
        (0..count)
            .map(|i| unsafe { core::ptr::read_volatile(ptr.add(i)) })
            .collect()
    }
}

impl Drop for DriverListPage {
    fn drop(&mut self) {
        let _ = unmap_memory(self.vaddr, 0x1000);
    }
}

/// Get the list of outputs (monitors) connected to the system. The driver may
/// return fewer outputs than requested, but will never return more than the
/// requested number.
/// The returned output info contains a unique output ID, as well as the
/// preferred mode for that output.
pub fn get_outputs(max_outputs: Option<usize>) -> Result<Vec<OutputInfo>, ()> {
    let page = DriverListPage::new()?;
    let max = max_outputs
        .unwrap_or(8)
        .min(page.capacity::<OutputInfo>());
    if max == 0 {
        return Ok(Vec::new());
    }
    let written = call_driver(
        GraphicsMethod::GetOutputs,
        [page.paddr()?, max as u32, 0, 0, 0],
    )
    // an error is the sentinel for no outputs
    .unwrap_or(0);

    Ok(page.read::<OutputInfo>((written as usize).min(max)))
}

/// Get the list of modes supported by the given output. The driver may return
/// fewer modes than requested, but will never return more than the requested
/// amount. Each mode contains the width, height, and pixel format.
pub fn get_modes(output_id: OutputId, max_modes: Option<usize>) -> Result<Vec<ModeInfo>, ()> {
    let page = DriverListPage::new()?;
    let max = max_modes
        .unwrap_or(page.capacity::<ModeInfo>())
        .min(page.capacity::<ModeInfo>());
    if max == 0 {
        return Ok(Vec::new());
    }
    let written = call_driver(
        GraphicsMethod::GetModes,
        [*output_id, page.paddr()?, max as u32, 0, 0],
    )
    // an error is the sentinel for no modes
    .unwrap_or(0);

    Ok(page.read::<ModeInfo>((written as usize).min(max)))
}

/// Allocate a presentable buffer within the driver, and return a Surface.
/// The surface is always linear. Granted dimensions may exceed requested
/// dimensions, since the driver may need to round up, but the caller must honor
/// the stride provided in the Surface struct.
/// Each new allocated scanout surface is guaranteed to not overlap with the
/// rest. The raw Surface needs to be added to a rendering pipeline through 2d
/// or 3d methods, and then drawn to the screen by calling Present.
pub fn create_surface(width: u16, height: u16, format: PixelFormat) -> Result<Surface, ()> {
    let mut surface = Box::<Surface>::new(Surface::default());
    let surface_addr = VirtualAddress::new(&mut *surface as *mut Surface as u32);
    call_driver(
        GraphicsMethod::CreateSurface,
        [
            width as u32,
            height as u32,
            format as u32,
            get_current_physical_address(surface_addr)
                .ok_or(())?
                .as_u32(),
            0,
        ],
    )?;
    Ok(unsafe { core::ptr::read_volatile(&*surface) })
}

/// Set the given surface to be displayed on the given output. The surface must
/// have been allocated by the driver, and must be compatible with the output's
/// preferred mode. The driver may scale the surface to fit the output, but the
/// caller must ensure that the surface is compatible with the output's preferred
/// mode. The driver may return an error if the surface is not compatible.
pub fn set_scanout(
    output_id: OutputId,
    surface_id: SurfaceId,
    req_width: u16,
    req_height: u16,
) -> Result<(), ()> {
    call_driver(
        GraphicsMethod::SetScanout,
        [
            *output_id,
            surface_id.0,
            req_width as u32,
            req_height as u32,
            0,
        ],
    )?;
    Ok(())
}

/// Submit the current rendering pipeline to be displayed on the screen.
pub fn present() -> Result<(), ()> {
    call_driver(GraphicsMethod::Present, [0, 0, 0, 0, 0])?;
    Ok(())
}
