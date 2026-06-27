use idos_api::{compat::VMRegisters, syscall::exec::enter_8086};

pub fn video_bios_interrupt(function: u16, regs: &mut VMRegisters, stack_top: u32) {
    // Read the segment::offset from the IVT for interrupt 0x10
    let int_10_offset: u16 = unsafe { core::ptr::read_volatile(0x0000_0040 as *const u16) };
    let int_10_segment: u16 = unsafe { core::ptr::read_volatile(0x0000_0042 as *const u16) };
    regs.eax = function as u32;
    // Simulate the INT call:
    // We push fake values onto the stack because we're calling from protected
    // mode, and these values mean nothing. The enter_8086 function will return
    // on a privileged IRET instruction, at which point we can end the interrupt
    // routine.
    regs.eip = int_10_offset as u32;
    regs.cs = int_10_segment as u32;
    regs.esp = stack_top;
    unsafe {
        // push fake flags
        regs.esp = regs.esp.wrapping_sub(2) & 0xffff;
        *(regs.esp as *mut u16) = 0;
        // push fake cs
        regs.esp = regs.esp.wrapping_sub(2) & 0xffff;
        *(regs.esp as *mut u16) = 0;
        // push fake ip
        regs.esp = regs.esp.wrapping_sub(2) & 0xffff;
        *(regs.esp as *mut u16) = 0;
    }

    loop {
        let exit_reason = enter_8086(regs, 0);

        if exit_reason == idos_api::compat::VM86_EXIT_GPF {
            let mut op_ptr = ((regs.cs << 4) + regs.eip) as *const u8;
            unsafe {
                match *op_ptr {
                    0xcf => {
                        // IRET -- exit the loop, we finished the interrupt handler
                        break;
                    }
                    // other instructions get the default behavior
                    _ => {
                        let _ = regs.handle_privileged_instruction();
                    }
                }
            }
        }
    }
}
