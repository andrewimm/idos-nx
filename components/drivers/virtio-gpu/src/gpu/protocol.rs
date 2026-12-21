use idos_api::graphics::types::{OutputId, OutputInfo};

// Convenience Structs:

#[derive(Copy, Clone, PartialEq, Eq, Default)]
#[repr(transparent)]
pub struct ResourceId(pub u32);

impl core::ops::Deref for ResourceId {
    type Target = u32;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[derive(Copy, Clone, PartialEq, Eq, Default)]
#[repr(transparent)]
pub struct ScanoutId(pub u32);

impl core::ops::Deref for ScanoutId {
    type Target = u32;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

// Consts:

// 2d commands
pub const CMD_GET_DISPLAY_INFO: u32 = 0x0100;
pub const CMD_RESOURCE_CREATE_2D: u32 = 0x0101;
pub const CMD_RESOURCE_UNREF: u32 = 0x0102;
pub const CMD_SET_SCANOUT: u32 = 0x0103;
pub const CMD_RESOURCE_FLUSH: u32 = 0x0104;
pub const CMD_TRANSFER_TO_HOST_2D: u32 = 0x0105;
pub const CMD_ATTACH_BACKING: u32 = 0x0106;
pub const CMD_DETACH_BACKING: u32 = 0x0107;
pub const CMD_GET_CAPSET_INFO: u32 = 0x0108;
pub const CMD_GET_CAPSET: u32 = 0x0109;
pub const CMD_GET_EDID: u32 = 0x010a;
pub const CMD_RESOURCE_ASSIGN_UUID: u32 = 0x010b;
pub const CMD_RESOURCE_CREATE_BLOG: u32 = 0x010c;
pub const CMD_SET_SCANOUT_BLOG: u32 = 0x010d;

// Responses
pub const RESPONSE_OK_NODATA: u32 = 0x1100;
pub const RESPONSE_OK_DISPLAY_INFO: u32 = 0x1101;
pub const RESPONSE_OK_CAPSET_INFO: u32 = 0x1102;
pub const RESPONSE_OK_CAPSET: u32 = 0x1103;
pub const RESPONSE_OK_EDID: u32 = 0x1104;
pub const RESPONSE_OK_RESOURCE_UUID: u32 = 0x1105;
pub const RESPONSE_OK_MAP_INFO: u32 = 0x1106;

// Error codes
pub const RESPONSE_ERR_UNSPEC: u32 = 0x1200;
pub const RESPONSE_ERR_OOM: u32 = 0x1201;
pub const RESPONSE_ERR_INVALID_SCANOUT_ID: u32 = 0x1202;
pub const RESPONSE_ERR_INVALID_RESOURCE_ID: u32 = 0x1203;
pub const RESPONSE_ERR_INVALID_CONTEXT_ID: u32 = 0x1204;
pub const RESPONSE_ERR_INVALID_PARAM: u32 = 0x1205;

// 3d commands
pub const CMD_CTX_CREATE: u32 = 0x0200;
pub const CMD_CTX_DESTROY: u32 = 0x0201;
pub const CMD_CTX_ATTACH_RESOURCE: u32 = 0x0202;
pub const CMD_CTX_DETACH_RESOURCE: u32 = 0x0203;
pub const CMD_RESOURCE_CREATE_3D: u32 = 0x0204;
pub const CMD_TRANSFER_TO_HOST_3D: u32 = 0x0205;
pub const CMD_TRANSFER_FROM_HOST_3D: u32 = 0x0206;
pub const CMD_SUBMIT_3D: u32 = 0x0207;
pub const CMD_RESOURCE_MAP_BLOB: u32 = 0x0208;
pub const CMD_RESOURCE_UNMAP_BLOB: u32 = 0x0209;

// cursor commands
pub const CMD_CURSOR_UPDATE: u32 = 0x0300;
pub const CMD_CURSOR_MOVE: u32 = 0x0301;

// byte formats
pub const FORMAT_B8G8R8A8: u32 = 1;
pub const FORMAT_B8G8R8X8: u32 = 2;
pub const FORMAT_A8R8G8B8: u32 = 3;
pub const FORMAT_X8R8G8B8: u32 = 4;
pub const FORMAT_R8G8B8A8: u32 = 67;
pub const FORMAT_X8B8G8R8: u32 = 68;
pub const FORMAT_A8B8G8R8: u32 = 121;
pub const FORMAT_R8G8B8X8: u32 = 134;

// capset indexes
pub const CAPSET_VIRGL: u32 = 1;
pub const CAPSET_VIRGL2: u32 = 2;
pub const CAPSET_GFXSTREAM: u32 = 3;
pub const CAPSET_VENUS: u32 = 4;
pub const CAPSET_CROSS_DOMAIN: u32 = 5;

// Command data structures

/// Fixed header used for all requests and responses
#[repr(C)]
pub struct CtrlHdr {
    /// type of request or response
    pub cmd_type: u32,
    /// field for storing request/response flags
    pub flags: u32,
    /// if the fence bit is set in a request, the response will only send after
    /// the fence has been processed
    pub fence_id: u64,
    /// rendering context, used for 3d commands
    pub ctx_id: u32,
    /// used for requests that use multiple rings
    pub ring_index: u8,
    _padding: [u8; 3],
}

impl CtrlHdr {
    pub fn of_type(cmd_type: u32) -> Self {
        Self {
            cmd_type,
            flags: 0,
            fence_id: 0,
            ctx_id: 0,
            ring_index: 0,
            _padding: [0; 3],
        }
    }
}

#[derive(Copy, Clone)]
#[repr(C)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

pub const DISPLAY_INFO_MAX_SCANOUTS: usize = 16;

/// Response for get-display-info command
#[repr(C)]
pub struct RespDisplayInfo {
    pub ctrl_hdr: CtrlHdr,
    pub pmodes: [DisplayOne; DISPLAY_INFO_MAX_SCANOUTS],
}

/// Info about a single attached display
/// The rect contains the preferred size
#[derive(Copy, Clone)]
#[repr(C)]
pub struct DisplayOne {
    pub rect: Rect,
    pub enabled: u32,
    pub flags: u32,
}

impl DisplayOne {
    pub fn to_output_info(&self, id: OutputId) -> OutputInfo {
        OutputInfo {
            id,
            flags: self.flags,
            preferred_width: self.rect.width as u16,
            preferred_height: self.rect.height as u16,
        }
    }
}

#[repr(C)]
pub struct GetEdid {
    pub ctrl_hdr: CtrlHdr,
    pub scanout: ScanoutId,
    pub padding: u32,
}

#[repr(C)]
pub struct RespEdid {
    pub ctrl_hdr: CtrlHdr,
    pub size: u32,
    pub padding: u32,
    pub edid: [u8; 1024],
}

#[repr(C)]
pub struct ResourceCreate2d {
    pub ctrl_hdr: CtrlHdr,
    /// guest-defined resource id
    pub resource_id: ResourceId,
    pub format: u32,
    pub width: u32,
    pub height: u32,
}

#[repr(C)]
pub struct ResourceUnref {
    pub ctrl_hdr: CtrlHdr,
    pub resource_id: ResourceId,
    pub padding: u32,
}

#[repr(C)]
pub struct SetScanout {
    pub ctrl_hdr: CtrlHdr,
    pub rect: Rect,
    pub scanout_id: ScanoutId,
    pub resource_id: ResourceId,
}

#[repr(C)]
pub struct ResourceFlush {
    pub ctrl_hdr: CtrlHdr,
    pub rect: Rect,
    pub resource_id: ResourceId,
    pub padding: u32,
}

/// Transfer from guest memory to host resource
#[repr(C)]
pub struct TransferToHost2d {
    pub ctrl_hdr: CtrlHdr,
    pub rect: Rect,
    pub offset: u64,
    pub resource_id: ResourceId,
    pub padding: u32,
}

/// This command is followed by `num_entries` `MemEntry` structs
#[repr(C)]
pub struct ResourceAttachBacking {
    pub ctrl_hdr: CtrlHdr,
    pub resource_id: ResourceId,
    pub num_entries: u32,
}

#[repr(C)]
pub struct MemEntry {
    pub addr: u64,
    pub length: u32,
    pub padding: u32,
}

#[repr(C)]
pub struct ResourceDetachBacking {
    pub ctrl_hdr: CtrlHdr,
    pub resource_id: ResourceId,
    pub padding: u32,
}

/// Get info associated with a specific capset
#[repr(C)]
pub struct GetCapsetInfo {
    pub ctrl_hdr: CtrlHdr,
    pub capset_index: u32,
    pub padding: u32,
}

#[repr(C)]
pub struct RespCapsetInfo {
    pub ctrl_hdr: CtrlHdr,
    pub capset_id: u32,
    pub capset_max_version: u32,
    pub capset_max_size: u32,
    pub padding: u32,
}

#[repr(C)]
pub struct GetCapset {
    pub ctrl_hdr: CtrlHdr,
    pub capset_id: u32,
    pub capset_version: u32,
}

#[repr(C)]
pub struct RespCapset {
    pub ctrl_hdr: CtrlHdr,
    pub capset_data: *const u8,
}

#[repr(C)]
pub struct CtxCreate {
    pub ctrl_hdr: CtrlHdr,
    pub name_len: u32,
    pub context_init: u32,
    pub debug_name: [u8; 64],
}

#[repr(C)]
pub struct CursorPos {
    pub scanout_id: ScanoutId,
    pub x: u32,
    pub y: u32,
    pub padding: u32,
}

#[repr(C)]
pub struct UpdateCursor {
    pub ctrl_hdr: CtrlHdr,
    pub pos: CursorPos,
    pub resource_id: ResourceId,
    pub hot_x: u32,
    pub hot_y: u32,
    pub padding: u32,
}
