use alloc::vec::Vec;
use idos_api::{
    graphics::types::{
        Capabilities, ModeInfo, OutputId, OutputInfo, PixelFormat, Surface, SurfaceId,
    },
    syscall::{
        io::futex_wake,
        memory::{map_memory, unmap_memory},
    },
};

use crate::{
    gpu::{
        commands::{
            create_surface, get_display_info, present_resource, set_scanout, CommandError,
            ResponseType,
        },
        protocol::{
            ResourceId, ScanoutId, DISPLAY_INFO_MAX_SCANOUTS, FORMAT_B8G8R8X8, FORMAT_X8B8G8R8,
            FORMAT_X8R8G8B8,
        },
    },
    virtio::{
        arena::VirtioArena,
        queue::{chain::ChainToken, Virtq},
    },
};

/// The most virtqueue chains a single request can be split into
pub const MAX_CHAINS_PER_REQUEST: usize = 4;

/// Each chain submitted for a request, paired with the location of its response
pub type RequestTokens = [Option<(ChainToken, ResponseType)>; MAX_CHAINS_PER_REQUEST];

/// The pixel format reported for every mode. All virtio-gpu 2D formats are
/// 32 bits per pixel; this is the one every host is required to support.
pub const DEFAULT_PIXEL_FORMAT: PixelFormat = PixelFormat::Xrgb8888;

/// A surface that has been handed out to the kernel. Surface IDs are not the
/// same as virtio resource IDs, since not every resource is a surface.
#[derive(Copy, Clone)]
pub struct SurfaceRecord {
    pub id: SurfaceId,
    pub resource_id: ResourceId,
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub paddr: u32,
}

/// Driver-side bookkeeping that outlives individual requests
pub struct DriverState {
    surfaces: Vec<SurfaceRecord>,
    next_surface_id: u32,
    /// Which surface, if any, is currently displayed on each scanout
    scanouts: [Option<SurfaceId>; DISPLAY_INFO_MAX_SCANOUTS],
}

impl DriverState {
    pub fn new() -> Self {
        Self {
            surfaces: Vec::new(),
            next_surface_id: 1,
            scanouts: [None; DISPLAY_INFO_MAX_SCANOUTS],
        }
    }

    pub fn get_surface(&self, id: SurfaceId) -> Option<&SurfaceRecord> {
        self.surfaces.iter().find(|surface| surface.id == id)
    }

    fn add_surface(
        &mut self,
        resource_id: ResourceId,
        width: u32,
        height: u32,
        format: PixelFormat,
        paddr: u32,
    ) -> SurfaceRecord {
        let id = SurfaceId(self.next_surface_id);
        self.next_surface_id += 1;
        let record = SurfaceRecord {
            id,
            resource_id,
            width,
            height,
            format,
            paddr,
        };
        self.surfaces.push(record);
        record
    }
}

/// enum directly corresponding to the kernel<>driver constants defined in idos_api::graphics::types
pub enum Request {
    GetCapabilities {
        caps: MappedPtr<Capabilities>,
    },
    GetOutputs {
        outputs: MappedPtr<OutputInfo>,
        max_outputs: u32,
    },
    GetModes {
        output_id: OutputId,
        modes: MappedPtr<ModeInfo>,
        max_modes: u32,
    },
    CreateSurface {
        width: u32,
        height: u32,
        format: PixelFormat,
        surface: MappedPtr<Surface>,
    },
    SetScanout {
        output_id: OutputId,
        surface_id: SurfaceId,
        width: u32,
        height: u32,
    },

    Present,
}

impl Request {
    /// Submit all of the virtqueue chains needed to fulfill this request.
    /// Requests that can be answered without talking to the device return no
    /// tokens at all.
    pub fn send_to_device<const N: usize>(
        &self,
        arena: &mut VirtioArena,
        queue: &mut Virtq<N>,
        state: &DriverState,
    ) -> Result<RequestTokens, CommandError> {
        let mut tokens: RequestTokens = [None; MAX_CHAINS_PER_REQUEST];
        unsafe {
            match self {
                Request::GetCapabilities { .. } | Request::GetOutputs { .. } => {
                    tokens[0] = Some(get_display_info(arena, queue)?);
                }
                Request::GetModes { .. } => {
                    // we don't support multiple modes, so just get the default
                    // display info and pick out the entry indexed by output_id.
                    tokens[0] = Some(get_display_info(arena, queue)?);
                }
                Request::CreateSurface {
                    width,
                    height,
                    format,
                    ..
                } => {
                    let device_format =
                        pixel_format_to_device(*format).ok_or(CommandError::InvalidArgument)?;
                    if *width == 0 || *height == 0 {
                        return Err(CommandError::InvalidArgument);
                    }
                    let [pair_a, pair_b] =
                        create_surface(arena, queue, *width, *height, device_format)?;
                    tokens[0] = Some(pair_a);
                    tokens[1] = Some(pair_b);
                }
                Request::SetScanout {
                    output_id,
                    surface_id,
                    width,
                    height,
                } => {
                    if output_id.0 as usize >= DISPLAY_INFO_MAX_SCANOUTS {
                        return Err(CommandError::InvalidArgument);
                    }
                    let surface = state
                        .get_surface(*surface_id)
                        .ok_or(CommandError::InvalidArgument)?;
                    // the scanout rect can't extend beyond the surface
                    let width = match *width {
                        0 => surface.width,
                        w => w.min(surface.width),
                    };
                    let height = match *height {
                        0 => surface.height,
                        h => h.min(surface.height),
                    };
                    tokens[0] = Some(set_scanout(
                        arena,
                        queue,
                        surface.resource_id,
                        ScanoutId(output_id.0),
                        width,
                        height,
                    )?);
                }
                Request::Present => {
                    // Push the contents of every surface that is attached to
                    // a scanout. Each one needs two chains (transfer + flush).
                    let mut presented: [Option<SurfaceId>; MAX_CHAINS_PER_REQUEST / 2] =
                        [None; MAX_CHAINS_PER_REQUEST / 2];
                    let mut count = 0;
                    for bound in state.scanouts.iter().flatten() {
                        if presented[..count].contains(&Some(*bound)) {
                            continue;
                        }
                        if count >= presented.len() {
                            break;
                        }
                        let Some(surface) = state.get_surface(*bound) else {
                            continue;
                        };
                        let [transfer, flush] = present_resource(
                            arena,
                            queue,
                            surface.resource_id,
                            surface.width,
                            surface.height,
                        )?;
                        tokens[count * 2] = Some(transfer);
                        tokens[count * 2 + 1] = Some(flush);
                        presented[count] = Some(*bound);
                        count += 1;
                    }
                    if count == 0 {
                        // nothing has been attached to an output yet
                        return Err(CommandError::InvalidArgument);
                    }
                }
            }
        }
        Ok(tokens)
    }
}

pub struct PendingRequest {
    pub request: Request,
    pub signal: MappedSignal,
}

pub struct ActiveRequest {
    pub request: Request,
    pub signal: MappedSignal,

    /// Store all of the tokens associated with this request, so that they can
    /// be resolved when a single chain completes. This is necessary because a
    /// single request may be split into multiple chains, and each chain will
    /// have its own token and pointer to a result.
    pub tokens: RequestTokens,
    pub pending_tokens: usize,
    pub success: bool,
}

impl ActiveRequest {
    pub fn new(request: Request, signal: MappedSignal, tokens: RequestTokens) -> Self {
        let pending_tokens = tokens.iter().filter(|token| token.is_some()).count();
        Self {
            request,
            signal,
            tokens,
            pending_tokens,
            success: true,
        }
    }

    /// Mark one of the chains as complete. Returns false if the token does
    /// not belong to this request.
    pub fn token_complete(&mut self, token: ChainToken) -> bool {
        for entry in self.tokens.iter() {
            if let Some((t, res)) = entry {
                if *t == token {
                    self.success &= res.is_success();
                    self.pending_tokens = self.pending_tokens.saturating_sub(1);
                    return true;
                }
            }
        }
        false
    }

    pub fn is_complete(&self) -> bool {
        self.pending_tokens == 0
    }

    /// Find the display info response among this request's chains
    fn display_info(&self) -> Option<&crate::gpu::protocol::RespDisplayInfo> {
        self.tokens.iter().flatten().find_map(|(_, res)| match res {
            ResponseType::DisplayInfo { response_ptr } => Some(unsafe { &**response_ptr }),
            _ => None,
        })
    }

    /// Based on the request type and the device's responses, write the
    /// appropriate data back to the caller and wake it through the signal.
    /// This must run before the command arena is reset, since the responses
    /// live there.
    pub fn respond(&self, state: &mut DriverState) {
        let value = if self.success {
            self.write_result(state).unwrap_or(SIGNAL_ERROR)
        } else {
            SIGNAL_ERROR
        };
        self.signal.write(value);
    }

    /// Returns the value to place in the signal
    fn write_result(&self, state: &mut DriverState) -> Result<u32, ()> {
        match &self.request {
            Request::GetCapabilities { caps } => {
                let display_info = self.display_info().ok_or(())?;
                let num_outputs = display_info
                    .pmodes
                    .iter()
                    .filter(|mode| mode.enabled != 0)
                    .count() as u32;
                let supported_formats = [
                    PixelFormat::Xrgb8888,
                    PixelFormat::Bgrx8888,
                    PixelFormat::Rgbx8888,
                ]
                .iter()
                .fold(0u32, |mask, format| mask | (1 << (*format as u32 - 1)));
                unsafe {
                    core::ptr::write_volatile(
                        caps.as_ptr(),
                        Capabilities {
                            // 2D only until virgl is wired up
                            flags: 0,
                            num_outputs,
                            // the device doesn't advertise a limit for 2D resources
                            max_width: 0,
                            max_height: 0,
                            supported_formats,
                            _reserved: [0; 3],
                        },
                    );
                }
                Ok(1)
            }
            Request::GetOutputs {
                outputs,
                max_outputs,
            } => {
                let display_info = self.display_info().ok_or(())?;
                let max_outputs = (*max_outputs as usize).min(outputs.capacity());
                let mut num_outputs: usize = 0;
                for (i, mode) in display_info.pmodes.iter().enumerate() {
                    if num_outputs >= max_outputs {
                        break;
                    }
                    if mode.enabled == 0 {
                        continue;
                    }
                    unsafe {
                        core::ptr::write_volatile(
                            outputs.as_ptr().add(num_outputs),
                            mode.to_output_info(OutputId(i as u32)),
                        );
                    }
                    num_outputs += 1;
                }
                Ok(num_outputs as u32)
            }
            Request::GetModes {
                output_id,
                modes,
                max_modes,
            } => {
                let display_info = self.display_info().ok_or(())?;
                let output_info = display_info.pmodes.get(output_id.0 as usize).ok_or(())?;
                if output_info.enabled == 0 {
                    return Err(());
                }
                if *max_modes == 0 || modes.capacity() == 0 {
                    return Ok(0);
                }
                // virtio-gpu will scale any resource to the host window, so
                // the only mode worth advertising is the preferred one.
                unsafe {
                    core::ptr::write_volatile(
                        modes.as_ptr(),
                        ModeInfo {
                            width: output_info.rect.width as u16,
                            height: output_info.rect.height as u16,
                            format: DEFAULT_PIXEL_FORMAT,
                        },
                    );
                }
                Ok(1)
            }
            Request::CreateSurface {
                width,
                height,
                format,
                surface,
            } => {
                // TODO: if either step failed, the framebuffer memory (and
                // possibly the resource) allocated for this surface is leaked
                let (_, resource_result) = self.tokens[0].ok_or(())?;
                let ResponseType::CreateResource { resource_id, .. } = resource_result else {
                    return Err(());
                };
                let (_, backing_result) = self.tokens[1].ok_or(())?;
                let ResponseType::AttachBacking { backing_paddr, .. } = backing_result else {
                    return Err(());
                };
                let record =
                    state.add_surface(resource_id, *width, *height, *format, backing_paddr);
                unsafe {
                    core::ptr::write_volatile(
                        surface.as_ptr(),
                        Surface {
                            id: record.id,
                            paddr: record.paddr,
                            width: record.width,
                            height: record.height,
                            // all supported formats are 4 bytes per pixel
                            stride: record.width * 4,
                            format: record.format,
                        },
                    );
                }
                Ok(1)
            }
            Request::SetScanout {
                output_id,
                surface_id,
                ..
            } => {
                let slot = state.scanouts.get_mut(output_id.0 as usize).ok_or(())?;
                *slot = Some(*surface_id);
                Ok(1)
            }
            Request::Present => Ok(1),
        }
    }
}

/// Value written to a signal when a request fails
pub const SIGNAL_ERROR: u32 = 0xffff_ffff;

pub fn convert_raw_message_to_request(message: &idos_api::io::Message) -> Result<Request, ()> {
    use idos_api::graphics::methods::GraphicsMethod;

    let method_code = message.message_type;
    let request = if method_code == GraphicsMethod::GetCapabilities as u32 {
        // args are: [signal_paddr, capabilities_paddr, .. ]
        Request::GetCapabilities {
            caps: MappedPtr::at_paddr(message.args[1])?,
        }
    } else if method_code == GraphicsMethod::GetOutputs as u32 {
        // args are: [signal_paddr, outputs_paddr, max_outputs, .. ]
        Request::GetOutputs {
            outputs: MappedPtr::at_paddr(message.args[1])?,
            max_outputs: message.args[2],
        }
    } else if method_code == GraphicsMethod::GetModes as u32 {
        // args are: [signal_paddr, output_id, modes_paddr, max_modes, .. ]
        Request::GetModes {
            output_id: OutputId(message.args[1]),
            modes: MappedPtr::at_paddr(message.args[2])?,
            max_modes: message.args[3],
        }
    } else if method_code == GraphicsMethod::CreateSurface as u32 {
        // args are: [signal_paddr, width, height, format, surface_paddr]
        let format = PixelFormat::from(message.args[3]);
        // only accept formats the device can actually scan out
        if pixel_format_to_device(format).is_none() {
            return Err(());
        }
        Request::CreateSurface {
            width: message.args[1],
            height: message.args[2],
            format,
            surface: MappedPtr::at_paddr(message.args[4])?,
        }
    } else if method_code == GraphicsMethod::SetScanout as u32 {
        // args are: [signal_paddr, output_id, surface_id, width, height]
        Request::SetScanout {
            output_id: OutputId(message.args[1]),
            surface_id: SurfaceId(message.args[2]),
            width: message.args[3],
            height: message.args[4],
        }
    } else if method_code == GraphicsMethod::Present as u32 {
        // no args
        Request::Present
    } else {
        return Err(());
    };
    Ok(request)
}

/// A pointer to a struct (or the start of an array) owned by the caller of a
/// request. The caller passes a physical address, and the page containing it
/// is mapped into the driver's address space until this is dropped.
pub struct MappedPtr<T> {
    page_vaddr: u32,
    ptr: *mut T,
}

impl<T> MappedPtr<T> {
    pub fn at_paddr(paddr: u32) -> Result<Self, ()> {
        let page_vaddr = map_memory(None, 0x1000, Some(paddr & 0xffff_f000))?;
        let ptr = (page_vaddr + (paddr & 0xfff)) as *mut T;
        Ok(Self { page_vaddr, ptr })
    }

    pub fn as_ptr(&self) -> *mut T {
        self.ptr
    }

    /// How many consecutive T can be written before running off the end of
    /// the mapped page
    pub fn capacity(&self) -> usize {
        let offset = (self.ptr as u32 - self.page_vaddr) as usize;
        (0x1000 - offset) / core::mem::size_of::<T>().max(1)
    }
}

impl<T> Drop for MappedPtr<T> {
    fn drop(&mut self) {
        let _ = unmap_memory(self.page_vaddr, 0x1000);
    }
}

/// The futex-backed signal that a caller blocks on while its request is
/// processed. Writing a non-zero value wakes the caller.
pub struct MappedSignal {
    signal: MappedPtr<u32>,
}

impl MappedSignal {
    pub fn at_paddr(paddr: u32) -> Result<Self, ()> {
        Ok(Self {
            signal: MappedPtr::at_paddr(paddr)?,
        })
    }

    pub fn write(&self, value: u32) {
        unsafe {
            core::ptr::write_volatile(self.signal.as_ptr(), value);
        }
        futex_wake(self.signal.as_ptr() as u32, 1);
    }
}

/// Convert from the kernel<>driver interop format to one the virtio-gpu device
/// can use. The IDOS names describe a pixel as a packed little-endian word
/// (Xrgb8888 is 0xXXRRGGBB, so blue is the first byte in memory), while the
/// virtio names list the channels in memory byte order.
pub fn pixel_format_to_device(format: PixelFormat) -> Option<u32> {
    match format {
        PixelFormat::Xrgb8888 => Some(FORMAT_B8G8R8X8),
        PixelFormat::Bgrx8888 => Some(FORMAT_X8R8G8B8),
        PixelFormat::Rgbx8888 => Some(FORMAT_X8B8G8R8),
        _ => None,
    }
}
