use crate::virtio::{
    arena::VirtioArena,
    queue::{
        chain::{ChainElement, ChainToken},
        QueueError, Virtq,
    },
};

use super::protocol::{
    CtrlHdr, DisplayOne, MemEntry, Rect, ResourceAttachBacking, ResourceCreate2d, ResourceFlush,
    RespDisplayInfo, SetScanout, TransferToHost2d, CMD_ATTACH_BACKING, CMD_GET_DISPLAY_INFO,
    CMD_RESOURCE_CREATE_2D, CMD_RESOURCE_FLUSH, CMD_SET_SCANOUT, CMD_TRANSFER_TO_HOST_2D,
};

pub unsafe fn get_display_info<const N: usize>(
    arena: &mut VirtioArena,
    virtq: &mut Virtq<N>,
) -> Result<(ChainToken, *mut RespDisplayInfo), QueueError> {
    let (hdr_ptr, hdr_paddr) = arena.alloc_type::<CtrlHdr>();
    core::ptr::write(hdr_ptr, CtrlHdr::of_type(CMD_GET_DISPLAY_INFO));

    let (resp_ptr, resp_paddr) = arena.alloc_type::<RespDisplayInfo>();

    let chain = [
        ChainElement::Read {
            paddr: hdr_paddr,
            len: core::mem::size_of::<CtrlHdr>() as u32,
        },
        ChainElement::Write {
            paddr: resp_paddr,
            len: core::mem::size_of::<RespDisplayInfo>() as u32,
        },
    ];
    let token = virtq.try_submit(&chain)?;

    Ok((token, resp_ptr))
}

pub unsafe fn resource_create_2d<const N: usize>(
    arena: &mut VirtioArena,
    virtq: &mut Virtq<N>,
    resource_id: u32,
    width: u32,
    height: u32,
    format: u32,
) -> Result<(ChainToken, *mut CtrlHdr), QueueError> {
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

    let (res_ptr, res_paddr) = unsafe { arena.alloc_type::<CtrlHdr>() };

    let chain = [
        ChainElement::Read {
            paddr: resource_create_paddr,
            len: core::mem::size_of::<ResourceCreate2d>() as u32,
        },
        ChainElement::Write {
            paddr: res_paddr,
            len: core::mem::size_of::<CtrlHdr>() as u32,
        },
    ];
    let token = virtq.try_submit(&chain)?;

    Ok((token, res_ptr))
}

pub unsafe fn attach_backing<const N: usize>(
    arena: &mut VirtioArena,
    virtq: &mut Virtq<N>,
    resource_id: u32,
    fb_paddr: u32,
    fb_len: u32,
) -> Result<(ChainToken, *mut CtrlHdr), QueueError> {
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
    let (res_ptr, res_paddr) = arena.alloc_type::<CtrlHdr>();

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
            paddr: res_paddr,
            len: core::mem::size_of::<CtrlHdr>() as u32,
        },
    ];
    let token = virtq.try_submit(&chain)?;

    Ok((token, res_ptr))
}

pub unsafe fn set_scanout<const N: usize>(
    arena: &mut VirtioArena,
    virtq: &mut Virtq<N>,
    resource_id: u32,
    scanout_id: u32,
    width: u32,
    height: u32,
) -> Result<(ChainToken, *mut CtrlHdr), QueueError> {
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

    Ok((token, res_ptr))
}

pub unsafe fn transfer_to_host_2d<const N: usize>(
    arena: &mut VirtioArena,
    virtq: &mut Virtq<N>,
    resource_id: u32,
    width: u32,
    height: u32,
) -> Result<(ChainToken, *mut CtrlHdr), QueueError> {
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

    Ok((token, res_ptr))
}

pub unsafe fn resource_flush<const N: usize>(
    arena: &mut VirtioArena,
    virtq: &mut Virtq<N>,
    resource_id: u32,
    width: u32,
    height: u32,
) -> Result<(ChainToken, *mut CtrlHdr), QueueError> {
    let (flush_ptr, flush_paddr) = arena.alloc_type::<ResourceFlush>();
    core::ptr::write(
        flush_ptr,
        ResourceFlush {
            ctrL_hdr: CtrlHdr::of_type(CMD_RESOURCE_FLUSH),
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

    Ok((token, res_ptr))
}
