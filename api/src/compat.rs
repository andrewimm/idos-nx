/// Exit reasons returned by enter_8086 syscall
pub const VM86_EXIT_GPF: u32 = 0;
pub const VM86_EXIT_DEBUG: u32 = 1;

/// Exit reasons returned by enter_protected_mode syscall.
/// For DPMI_EXIT_INT, the interrupt number is in bits [23:16].
pub const DPMI_EXIT_INT: u32 = 2;
pub const DPMI_EXIT_FAULT: u32 = 3;

/// Parameters for modifying an LDT descriptor via syscall 0x09.
/// Passed by pointer in ebx (selector) + ecx (pointer to this struct).
#[derive(Clone, Copy)]
#[repr(C)]
pub struct LdtDescriptorParams {
    pub base: u32,
    pub limit: u32,
    pub access: u8,
    pub flags: u8,
}

/// IRQ mask for enter_8086 syscall — bit N = deliver IRQ N as a virtual interrupt
pub const VM86_IRQ_TIMER: u32 = 1 << 0;
pub const VM86_IRQ_KEYBOARD: u32 = 1 << 1;

#[derive(Clone)]
pub struct VMRegisters {
    pub eax: u32,
    pub ebx: u32,
    pub ecx: u32,
    pub edx: u32,
    pub esi: u32,
    pub edi: u32,
    pub ebp: u32,

    pub eip: u32,
    pub cs: u32,
    pub eflags: u32,
    pub esp: u32,
    pub ss: u32,

    pub es: u32,
    pub ds: u32,
    pub fs: u32,
    pub gs: u32,
}

impl VMRegisters {
    pub fn ah(&self) -> u8 {
        ((self.eax & 0xff00) >> 8) as u8
    }

    pub fn al(&self) -> u8 {
        (self.eax & 0xff) as u8
    }

    pub fn set_al(&mut self, al: u8) {
        self.eax &= 0xffffff00;
        self.eax |= al as u32;
    }

    pub fn set_ah(&mut self, ah: u8) {
        self.eax &= 0xffff00ff;
        self.eax |= (ah as u32) << 8;
    }

    pub fn set_ax(&mut self, ax: u16) {
        self.eax &= 0xffff0000;
        self.eax |= ax as u32;
    }

    pub fn dl(&self) -> u8 {
        (self.edx & 0xff) as u8
    }

    pub fn dh(&self) -> u8 {
        ((self.edx & 0xff00) >> 8) as u8
    }

    pub fn bh(&self) -> u8 {
        ((self.ebx & 0xff00) >> 8) as u8
    }

    pub fn bl(&self) -> u8 {
        (self.ebx & 0xff) as u8
    }

    pub fn ch(&self) -> u8 {
        ((self.ecx & 0xff00) >> 8) as u8
    }

    pub fn cl(&self) -> u8 {
        (self.ecx & 0xff) as u8
    }

    pub fn set_cx(&mut self, cx: u16) {
        self.ecx &= 0xffff0000;
        self.ecx |= cx as u32;
    }

    pub fn set_dx(&mut self, dx: u16) {
        self.edx &= 0xffff0000;
        self.edx |= dx as u32;
    }

    /// If the vm registers are currently pointing to a privileged instruction,
    /// this function will emulate it and update the registers.
    /// Calls to enter_8086 return if a privileged instruction is encountered.
    /// The host program can handle any operations that have special meaning,
    /// and then call this method to emulate any other instructions and avoid
    /// repeating code.
    /// Returns true if it actually emulated an instruction, false if the
    /// instruction didn't match the emulation set.
    pub fn handle_privileged_instruction(&mut self) -> bool {
        let op_ptr = ((self.cs << 4) + self.eip) as *const u8;
        unsafe {
            let opcode = *op_ptr;
            match opcode {
                0x9c => {
                    // PUSHF
                    self.esp = self.esp.wrapping_sub(2) & 0xffff;
                    let stack_addr = ((self.ss << 4) + self.esp) as *mut u16;
                    core::ptr::write_volatile(stack_addr, self.eflags as u16);
                    self.eip += 1;
                    true
                }
                0x9d => {
                    // POPF
                    let stack_addr = ((self.ss << 4) + self.esp) as *const u16;
                    let flags = core::ptr::read_volatile(stack_addr) as u32;
                    self.esp = self.esp.wrapping_add(2) & 0xffff;
                    // preserve vm flag and iopl, update the rest
                    self.eflags = (self.eflags & 0xfff2_0000) | (flags & 0x0000_ffff);
                    self.eip += 1;
                    true
                }
                0xcd => {
                    // INT nn
                    // no-op if not handled by the host
                    self.eip += 2;
                    true
                }
                0xcf => {
                    // IRET
                    let stack_addr = ((self.ss << 4) + self.esp) as *const u16;
                    let new_ip = core::ptr::read_volatile(stack_addr) as u32;
                    self.esp = self.esp.wrapping_add(2) & 0xffff;

                    let new_cs = core::ptr::read_volatile(stack_addr.add(1)) as u32;
                    self.esp = self.esp.wrapping_add(2) & 0xffff;

                    let new_flags = core::ptr::read_volatile(stack_addr.add(2)) as u32;
                    self.esp = self.esp.wrapping_add(2) & 0xffff;

                    self.eip = new_ip;
                    self.cs = new_cs;
                    self.eflags = (self.eflags & 0xfff2_0000) | (new_flags & 0x0000_ffff);
                    true
                }
                0xf4 => {
                    // HLT
                    // no-op if not handled by the host
                    self.eip += 1;
                    true
                }
                0xfa => {
                    // CLI
                    self.eflags &= !0x200; // clear IF
                    self.eip += 1;
                    true
                }
                0xfb => {
                    // STI
                    self.eflags |= 0x200; // set IF
                    self.eip += 1;
                    true
                }
                _ => false,
            }
        }
    }
}
