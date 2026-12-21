use idos_api::syscall::memory::map_dma_memory;

use crate::virtio::{
    arena::VirtioArena,
    queue::{
        chain::{ChainElement, ChainToken},
        QueueError, Virtq,
    },
};

use super::{
    get_next_resource_id,
    protocol::{
        CtrlHdr, MemEntry, Rect, ResourceAttachBacking, ResourceCreate2d,
        ResourceFlush, ResourceId, RespDisplayInfo, ScanoutId, SetScanout, TransferToHost2d,
        CMD_ATTACH_BACKING, CMD_GET_DISPLAY_INFO, CMD_RESOURCE_CREATE_2D, CMD_RESOURCE_FLUSH,
        CMD_SET_SCANOUT, CMD_TRANSFER_TO_HOST_2D,
    },
};

/// Reasons a request can fail before any response comes back from the device
#[derive(Debug)]
pub enum CommandError {
    /// The virtqueue could not accept the chain
    Queue(QueueError),
    /// Memory for a backing store could not be allocated
    OutOfMemory,
    /// The request referenced something that doesn't exist or isn't supported
    InvalidArgument,
}

impl From<QueueError> for CommandError {
    fn from(err: QueueError) -> Self {
        CommandError::Queue(err)
    }
}

#[derive(Copy, Clone)]
pub enum ResponseType {
    NoData {
        response_ptr: *mut CtrlHdr,
    },
    DisplayInfo {
        response_ptr: *mut RespDisplayInfo,
    },
    CreateResource {
        response_ptr: *mut CtrlHdr,
        resource_id: ResourceId,
    },
    AttachBacking {
        response_ptr: *mut CtrlHdr,
        backing_paddr: u32,
    },
    // TODO: add the others as they're supported
}

impl ResponseType {
    pub fn is_success(&self) -> bool {
        match self {
            ResponseType::NoData { response_ptr }
            | ResponseType::CreateResource { response_ptr, .. }
            | ResponseType::AttachBacking { response_ptr, .. } => unsafe {
                let response = core::ptr::read(*response_ptr);
                response.cmd_type == super::protocol::RESPONSE_OK_NODATA
            },
            ResponseType::DisplayInfo { response_ptr } => unsafe {
                let response = core::ptr::read(*response_ptr);
                response.ctrl_hdr.cmd_type == super::protocol::RESPONSE_OK_DISPLAY_INFO
            },
        }
    }
}

pub unsafe fn get_display_info<const N: usize>(
    arena: &mut VirtioArena,
    virtq: &mut Virtq<N>,
) -> Result<(ChainToken, ResponseType), QueueError> {
    let (hdr_ptr, hdr_paddr) = arena.alloc_type::<CtrlHdr>();
    core::ptr::write(hdr_ptr, CtrlHdr::of_type(CMD_GET_DISPLAY_INFO));

    let (response_ptr, response_paddr) = arena.alloc_type::<RespDisplayInfo>();

    let chain = [
        ChainElement::Read {
            paddr: hdr_paddr,
            len: core::mem::size_of::<CtrlHdr>() as u32,
        },
        ChainElement::Write {
            paddr: response_paddr,
            len: core::mem::size_of::<RespDisplayInfo>() as u32,
        },
    ];
    let token = virtq.try_submit(&chain)?;

    Ok((token, ResponseType::DisplayInfo { response_ptr }))
}

/// Create a 2D surface with given parameters.
/// In IDOS, the graphics driver is always responsible for allocating memory.
/// It can hand the physical address of the framebuffer back to the kernel / caller,
/// through the Surface struct.
/// To create a surface with virtio-gpu, we need to
/// - create a resource
/// - allocate a framebuffer in memory
/// - attach the framebuffer to the resource
pub unsafe fn create_surface<const N: usize>(
    arena: &mut VirtioArena,
    virtq: &mut Virtq<N>,
    width: u32,
    height: u32,
    format: u32,
) -> Result<[(ChainToken, ResponseType); 2], CommandError> {
    // 4 bytes per pixel for all supported formats
    let framebuffer_size = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or(CommandError::InvalidArgument)?;
    let framebuffer_pages = (framebuffer_size + 0xfff) / 0x1000;
    let (fb_vaddr, fb_paddr) =
        map_dma_memory(framebuffer_pages * 0x1000).map_err(|_| CommandError::OutOfMemory)?;
    // don't show stale memory if the surface is presented before it's drawn
    core::ptr::write_bytes(fb_vaddr as *mut u8, 0, framebuffer_size as usize);
    let resource_id = get_next_resource_id();
    let (resource_token, resource_response) =
        resource_create_2d(arena, virtq, resource_id, width, height, format)?;
    let (attach_token, attach_response) =
        attach_backing(arena, virtq, resource_id, fb_paddr, framebuffer_size)?;

    Ok([
        (resource_token, resource_response),
        (attach_token, attach_response),
    ])
}

/// Allocate a graphics memory area for a 2D resource. The resource ID is
/// provided by the caller, and will continue to be associated with this area
/// of memory until the resource is destroyed.
pub unsafe fn resource_create_2d<const N: usize>(
    arena: &mut VirtioArena,
    virtq: &mut Virtq<N>,
    resource_id: ResourceId,
    width: u32,
    height: u32,
    format: u32,
) -> Result<(ChainToken, ResponseType), QueueError> {
    let (resource_create_ptr, resource_create_paddr) = arena.alloc_type::<ResourceCreate2d>();
    core::ptr::write(
        resource_create_ptr,
        ResourceCreate2d {
            ctrl_hdr: CtrlHdr::of_type(CMD_RESOURCE_CREATE_2D),
            resource_id,
            format,
            width,
            height,
        },
    );

    let (response_ptr, response_paddr) = unsafe { arena.alloc_type::<CtrlHdr>() };

    let chain = [
        ChainElement::Read {
            paddr: resource_create_paddr,
            len: core::mem::size_of::<ResourceCreate2d>() as u32,
        },
        ChainElement::Write {
            paddr: response_paddr,
            len: core::mem::size_of::<CtrlHdr>() as u32,
        },
    ];
    let token = virtq.try_submit(&chain)?;

    Ok((
        token,
        ResponseType::CreateResource {
            response_ptr,
            resource_id,
        },
    ))
}

/// Attach an area of system memory to a graphics resource.
pub unsafe fn attach_backing<const N: usize>(
    arena: &mut VirtioArena,
    virtq: &mut Virtq<N>,
    resource_id: ResourceId,
    fb_paddr: u32,
    fb_len: u32,
) -> Result<(ChainToken, ResponseType), QueueError> {
    // attach has a two-descriptor read chain, one-descriptor write
    let (attach_ptr, attach_paddr) = arena.alloc_type::<ResourceAttachBacking>();
    core::ptr::write(
        attach_ptr,
        ResourceAttachBacking {
            ctrl_hdr: CtrlHdr::of_type(CMD_ATTACH_BACKING),
            resource_id,
            num_entries: 1,
        },
    );

    let (entry_ptr, entry_paddr) = arena.alloc_type::<MemEntry>();
    core::ptr::write(
        entry_ptr,
        MemEntry {
            addr: fb_paddr as u64,
            length: fb_len,
            padding: 0,
        },
    );
    let (response_ptr, response_paddr) = arena.alloc_type::<CtrlHdr>();

    let chain = [
        ChainElement::Read {
            paddr: attach_paddr,
            len: core::mem::size_of::<ResourceAttachBacking>() as u32,
        },
        ChainElement::Read {
            paddr: entry_paddr,
            len: core::mem::size_of::<MemEntry>() as u32,
        },
        ChainElement::Write {
            paddr: response_paddr,
            len: core::mem::size_of::<CtrlHdr>() as u32,
        },
    ];
    let token = virtq.try_submit(&chain)?;

    Ok((
        token,
        ResponseType::AttachBacking {
            response_ptr,
            backing_paddr: fb_paddr,
        },
    ))
}

/// Set the scanout to display a specific resource.
pub unsafe fn set_scanout<const N: usize>(
    arena: &mut VirtioArena,
    virtq: &mut Virtq<N>,
    resource_id: ResourceId,
    scanout_id: ScanoutId,
    width: u32,
    height: u32,
) -> Result<(ChainToken, ResponseType), QueueError> {
    let (display_ptr, display_paddr) = arena.alloc_type::<SetScanout>();
    core::ptr::write(
        display_ptr,
        SetScanout {
            ctrl_hdr: CtrlHdr::of_type(CMD_SET_SCANOUT),
            rect: Rect {
                x: 0,
                y: 0,
                width,
                height,
            },
            scanout_id,
            resource_id,
        },
    );

    let (res_ptr, res_paddr) = arena.alloc_type::<CtrlHdr>();

    let chain = [
        ChainElement::Read {
            paddr: display_paddr,
            len: core::mem::size_of::<SetScanout>() as u32,
        },
        ChainElement::Write {
            paddr: res_paddr,
            len: core::mem::size_of::<CtrlHdr>() as u32,
        },
    ];
    let token = virtq.try_submit(&chain)?;

    Ok((
        token,
        ResponseType::NoData {
            response_ptr: res_ptr,
        },
    ))
}

/// Implements a "present" operation, which both transfers the contents of a
/// backing resource to the host, and then flushes it to ensure it is visible.
pub unsafe fn present_resource<const N: usize>(
    arena: &mut VirtioArena,
    virtq: &mut Virtq<N>,
    resource_id: ResourceId,
    width: u32,
    height: u32,
) -> Result<[(ChainToken, ResponseType); 2], QueueError> {
    let (transfer_token, transfer_response) =
        transfer_to_host_2d(arena, virtq, resource_id, width, height)?;
    let (flush_token, flush_response) = resource_flush(arena, virtq, resource_id, width, height)?;

    Ok([
        (transfer_token, transfer_response),
        (flush_token, flush_response),
    ])
}

/// Transfer the contents of a resource to the host for display. This is
/// typically called after drawing to a resource, to ensure that the host has
/// the latest copy for display.
pub unsafe fn transfer_to_host_2d<const N: usize>(
    arena: &mut VirtioArena,
    virtq: &mut Virtq<N>,
    resource_id: ResourceId,
    width: u32,
    height: u32,
) -> Result<(ChainToken, ResponseType), QueueError> {
    let (transfer_ptr, transfer_paddr) = arena.alloc_type::<TransferToHost2d>();
    core::ptr::write(
        transfer_ptr,
        TransferToHost2d {
            ctrl_hdr: CtrlHdr::of_type(CMD_TRANSFER_TO_HOST_2D),
            resource_id,
            rect: Rect {
                x: 0,
                y: 0,
                width,
                height,
            },
            offset: 0,
            padding: 0,
        },
    );

    let (res_ptr, res_paddr) = arena.alloc_type::<CtrlHdr>();

    let chain = [
        ChainElement::Read {
            paddr: transfer_paddr,
            len: core::mem::size_of::<TransferToHost2d>() as u32,
        },
        ChainElement::Write {
            paddr: res_paddr,
            len: core::mem::size_of::<CtrlHdr>() as u32,
        },
    ];
    let token = virtq.try_submit(&chain)?;

    Ok((
        token,
        ResponseType::NoData {
            response_ptr: res_ptr,
        },
    ))
}

/// Flush a resource to ensure that any pending writes are visible to the host.
pub unsafe fn resource_flush<const N: usize>(
    arena: &mut VirtioArena,
    virtq: &mut Virtq<N>,
    resource_id: ResourceId,
    width: u32,
    height: u32,
) -> Result<(ChainToken, ResponseType), QueueError> {
    let (flush_ptr, flush_paddr) = arena.alloc_type::<ResourceFlush>();
    core::ptr::write(
        flush_ptr,
        ResourceFlush {
            ctrl_hdr: CtrlHdr::of_type(CMD_RESOURCE_FLUSH),
            rect: Rect {
                x: 0,
                y: 0,
                width,
                height,
            },
            resource_id,
            padding: 0,
        },
    );

    let (res_ptr, res_paddr) = arena.alloc_type::<CtrlHdr>();

    let chain = [
        ChainElement::Read {
            paddr: flush_paddr,
            len: core::mem::size_of::<ResourceFlush>() as u32,
        },
        ChainElement::Write {
            paddr: res_paddr,
            len: core::mem::size_of::<CtrlHdr>() as u32,
        },
    ];
    let token = virtq.try_submit(&chain)?;

    Ok((
        token,
        ResponseType::NoData {
            response_ptr: res_ptr,
        },
    ))
}
