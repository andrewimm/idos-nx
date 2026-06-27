use idos_api::{
    compat::VMRegisters,
    syscall::memory::{map_memory, unmap_memory},
};

use crate::{mode::SupportedVideoMode, realmode::video_bios_interrupt};

/// VBE Info struct returned by VBE 0x4F00 function. This struct returns basic
/// information about the VBE implementation. Most importantly, it points to the
/// list of supported video modes, and lists the available video memory.
#[repr(C, packed)]
pub struct VbeInfoBlock {
    pub signature: [u8; 4],
    pub version: u16,
    oem_string_ptr: u32,
    capabilities: u32,
    video_mode_ptr: u32,
    total_memory_blocks: u16,
    oem_software_rev: u16,
    oem_vendor_name_ptr: u32,
    oem_product_name_ptr: u32,
    oem_product_rev_ptr: u32,
    reserved: [u8; 222],
    oem_data: [u8; 256],
}

impl VbeInfoBlock {
    pub fn is_valid(&self) -> bool {
        self.signature == *b"VESA"
    }

    pub fn get_total_memory_bytes(&self) -> usize {
        (self.total_memory_blocks as usize) * 64 * 1024
    }

    /// Return the physical address of the video mode list.
    /// This must be mapped into the current memory space before it can be read.
    pub fn get_video_mode_ptr(&self) -> u32 {
        let offset = self.video_mode_ptr & 0xFFFF;
        let segment = self.video_mode_ptr >> 16;
        let linear_address = (segment << 4) + offset;
        linear_address
    }

    pub fn get_video_modes(&self) -> VideoModeIter {
        let vaddr = self.get_video_mode_ptr();
        VideoModeIter::new(vaddr)
    }
}

pub struct InMemoryVbeInfoBlock {
    pub address: u32,
}

impl InMemoryVbeInfoBlock {
    /// allocate a page of memory. When this struct is dropped, it'll be unmapped.
    pub fn new() -> Self {
        let mapped_page = map_memory(Some(0x9000), 0x1000, None).unwrap();
        InMemoryVbeInfoBlock {
            address: mapped_page,
        }
    }

    pub fn get_info_block_ptr(&self) -> *mut VbeInfoBlock {
        self.address as *mut VbeInfoBlock
    }
}

impl core::ops::Deref for InMemoryVbeInfoBlock {
    type Target = VbeInfoBlock;

    fn deref(&self) -> &Self::Target {
        unsafe { &*(self.address as *const VbeInfoBlock) }
    }
}

impl Drop for InMemoryVbeInfoBlock {
    fn drop(&mut self) {
        unmap_memory(self.address, 0x1000).unwrap();
    }
}

pub struct VideoModeIter {
    first_addr: u32,
    offset: u32,
}

impl VideoModeIter {
    pub fn new(vaddr: u32) -> Self {
        VideoModeIter {
            first_addr: vaddr,
            offset: 0,
        }
    }
}

impl Iterator for VideoModeIter {
    type Item = u16;

    fn next(&mut self) -> Option<Self::Item> {
        let mode_ptr = (self.first_addr + self.offset) as *const u16;
        let mode = unsafe { core::ptr::read_volatile(mode_ptr) };
        if mode == 0xffff {
            return None;
        }
        self.offset += 2;
        Some(mode)
    }
}

/// Mode Info struct returned by VBE 0x4F01 function
#[repr(C, packed)]
pub struct ModeInfoStruct {
    // 1.0 fields
    attributes: u16,
    win_a_attributes: u8,
    win_b_attributes: u8,
    win_granularity: u16,
    win_size: u16,
    win_segment_a: u16,
    win_segment_b: u16,
    win_func_ptr: u32,
    bytes_per_scanline: u16,

    // 1.2 fields
    res_x: u16,
    res_y: u16,
    char_size_x: u8,
    char_size_y: u8,
    num_planes: u8,
    bits_per_pixel: u8,
    num_banks: u8,
    mem_model: u8,
    bank_size: u8,
    image_pages: u8,
    reserved0: u8,

    // Color fields
    red_mask_size: u8,
    red_position: u8,
    green_mask_size: u8,
    green_position: u8,
    blue_mask_size: u8,
    blue_position: u8,
    reserved_mask_size: u8,
    reserved_position: u8,
    direct_color_attributes: u8,

    // 2.0 fields
    base_ptr_paddr: u32,
    off_screen_mem_offset: u32,
    off_screen_mem_size: u16,

    // 3.0 fields
    linear_bytes_per_scanline: u16,
    banked_number_of_image_pages: u8,
    linear_number_of_image_pages: u8,
    linear_red_mask_size: u8,
    linear_red_position: u8,
    linear_green_mask_size: u8,
    linear_green_position: u8,
    linear_blue_mask_size: u8,
    linear_blue_position: u8,
    linear_reserved_mask_size: u8,
    linear_reserved_position: u8,

    max_pixel_clock: u32,
    //reserved1: [u8; 189],
}

impl ModeInfoStruct {
    pub fn is_supported(&self) -> bool {
        (self.attributes & 0x1) != 0
    }

    pub fn is_graphics_mode(&self) -> bool {
        (self.attributes & 0x90) == 0x90
    }

    /// Underlying memory model used by the mode.
    /// 0x00: Text mode
    /// 0x01: CGA graphics
    /// 0x02: Hercules graphics
    /// 0x03: Planar graphics
    /// 0x04: Packed pixel graphics
    /// 0x05: Non-chain 4, 256-color graphics
    /// 0x06: Direct color graphics
    /// 0x07: YUV graphics
    pub fn get_memory_model(&self) -> u8 {
        self.mem_model
    }

    pub fn to_supported_video_mode(&self, mode_number: u16) -> SupportedVideoMode {
        SupportedVideoMode {
            mode_number,
            width: self.res_x,
            height: self.res_y,
            bpp: self.bits_per_pixel,
            pitch: self.linear_bytes_per_scanline,
            framebuffer: self.base_ptr_paddr,

            red_mask_size: self.linear_red_mask_size,
            red_position: self.linear_red_position,
            green_mask_size: self.linear_green_mask_size,
            green_position: self.linear_green_position,
            blue_mask_size: self.linear_blue_mask_size,
            blue_position: self.linear_blue_position,
        }
    }
}

pub fn get_vbe_info(regs: &mut VMRegisters, stack_top: u32) -> Result<InMemoryVbeInfoBlock, u32> {
    let info_block = InMemoryVbeInfoBlock::new();
    let data_frame = info_block.address;
    // set the signature to "VBE2" to indicate that we want VBE 2.0 information
    unsafe {
        let signature_ptr = data_frame as *mut u8;
        *signature_ptr.add(0) = b'V';
        *signature_ptr.add(1) = b'B';
        *signature_ptr.add(2) = b'E';
        *signature_ptr.add(3) = b'2';
    }

    regs.es = data_frame as u32 >> 4; // segment
    regs.edi = 0;

    video_bios_interrupt(0x4f00, regs, stack_top);

    if regs.eax != 0x004F {
        return Err(regs.eax);
    }
    Ok(info_block)
}

pub fn get_mode_info_struct(
    mode: u16,
    regs: &mut VMRegisters,
    stack_top: u32,
) -> Result<ModeInfoStruct, u32> {
    let data_frame = map_memory(Some(0x0000_a000), 0x1000, None).unwrap();

    regs.ecx = mode as u32;
    regs.es = 0;
    regs.edi = data_frame as u32;

    video_bios_interrupt(0x4F01, regs, stack_top);

    let mode_info = unsafe { core::ptr::read_volatile(data_frame as *const ModeInfoStruct) };

    unmap_memory(data_frame, 0x1000).unwrap();

    if regs.eax != 0x004F {
        return Err(regs.eax);
    }
    Ok(mode_info)
}

pub struct VbeModeInfo {
    pub width: u16,
    pub height: u16,
    pub pitch: u16,
    pub bpp: u8,
    pub framebuffer: u32,
}

/// Legacy graphics method for fetching VBE mode info
pub fn get_vbe_mode_info(
    mode: u16,
    regs: &mut VMRegisters,
    stack_top: u32,
) -> Result<VbeModeInfo, u32> {
    let data_frame = map_memory(Some(0x0000_b000), 0x1000, None).unwrap();

    regs.ecx = mode as u32;
    regs.es = 0;
    regs.edi = data_frame as u32;

    video_bios_interrupt(0x4F01, regs, stack_top);

    let mode_info = unsafe { &mut *(data_frame as *mut ModeInfoStruct) };

    let mode_info = VbeModeInfo {
        width: mode_info.res_x,
        height: mode_info.res_y,
        pitch: mode_info.linear_bytes_per_scanline,
        bpp: mode_info.bits_per_pixel,
        framebuffer: mode_info.base_ptr_paddr,
    };
    unmap_memory(data_frame, 0x1000).unwrap();

    if regs.eax != 0x004F {
        return Err(regs.eax);
    }
    Ok(mode_info)
}

/// Legacy graphics method for setting VGA mode
pub fn set_vga_mode(mode: u8, regs: &mut VMRegisters, stack_top: u32) {
    video_bios_interrupt(mode as u16, regs, stack_top)
}

/// Legacy graphics method for setting VBE mode
pub fn set_vbe_mode(mode: u16, regs: &mut VMRegisters, stack_top: u32) {
    regs.ebx = (mode as u32) | 0x4000; // bit 14 sets linear framebuffer
    video_bios_interrupt(0x4F02, regs, stack_top)
}
