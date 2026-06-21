use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::bus::pci::{PciBar, PciBarType, PciFunction};
use crate::bus::root::BusTopology;
use crate::device::core::DeviceCore;
use crate::hardware::pci::devices::PciDevice;
use crate::hardware::{pic::PIC, pit::PIT};
use crate::interrupts::idt::{IdtDescriptor, IDT};
use crate::memory::address::{PhysicalAddress, VirtualAddress};
use crate::memory::heap;
use crate::memory::physical::bios::BIOS_MEMORY_MAP_LOCATION;
use crate::memory::physical::init_allocator;
use crate::memory::physical::range::FrameRange;
use crate::task::actions::lifecycle::create_idle_task;
use crate::task::id::TaskID;
use crate::task::scheduling::get_lapic;
use crate::task::stack::{get_kernel_stack_virtual_offset, STACK_SIZE_IN_BYTES};
use crate::task::state::Task;
use core::arch::asm;
use core::sync::atomic::Ordering;

#[allow(improper_ctypes)]
extern "C" {
    #[link_name = "__kernel_start"]
    static mut label_kernel_start: ();
    //#[link_name = "__bss_start"]
    //static mut label_bss_start: u8;
    //#[link_name = "__bss_end"]
    //static label_bss_end: u8;
    #[link_name = "__kernel_end"]
    static label_kernel_end: ();
}

/// Initialize the IDT
pub unsafe fn init_cpu_tables() {
    crate::interrupts::idt::init_idt();
}

/// Initialize system memory, enabling virtual memory and paging.
/// Once virtual memory has been enabled, all references to kernel addresses
/// need to be or-ed with 0xc0000000 so that they can correctly point to the
/// kernel in all tasks.
pub unsafe fn init_memory() {
    let kernel_start_addr = &raw const label_kernel_start as u32;
    let kernel_end_addr = &label_kernel_end as *const () as u32;
    let kernel_range = FrameRange::new(
        PhysicalAddress::new(kernel_start_addr),
        kernel_end_addr - kernel_start_addr,
    );
    init_allocator(
        PhysicalAddress::new(kernel_end_addr),
        BIOS_MEMORY_MAP_LOCATION,
        kernel_range,
    );
    crate::kprint!("KERNEL RANGE: {:?}\n", kernel_range);

    let allocator_end = kernel_end_addr + crate::memory::physical::get_allocator_size() as u32;
    crate::kprint!("ALLOC END: {:X}\n", allocator_end);
    let heap_start = VirtualAddress::new(0xc0000000 + allocator_end);

    // activate paging and virtual memory
    let initial_mapped_range =
        VirtualAddress::new(kernel_start_addr)..VirtualAddress::new(allocator_end);
    let initial_pagedir =
        crate::memory::virt::create_initial_pagedir(initial_mapped_range, BIOS_MEMORY_MAP_LOCATION);
    initial_pagedir.make_active();
    crate::memory::virt::enable_paging();

    // relocate $esp to the virtual location of the initial kernel stack
    let stack_offset = get_kernel_stack_virtual_offset();
    asm!(
        "add esp, {offset}",
        offset = in(reg) stack_offset,
    );
    crate::memory::physical::with_allocator(|alloc| alloc.move_to_highmem());

    // enable the heap, so that the alloc crate can be used
    heap::init_allocator(heap_start);
}

/// Initialize the hardware necessary to run the PC architecture
pub fn init_hardware() {
    PIC::new().init();
    // set the PIT interrupt to approximately 100Hz
    PIT::new().set_divider(crate::hardware::pit::PIT_DIVIDER);

    init_fpu();

    let (device_core, device_topo) = init_device_topology().unwrap();
    if let Ok(tree) = device_core.dump_full_tree() {
        crate::kprintln!("Device Tree:\n{}", tree);
    }

    crate::time::system::initialize_time_from_rtc();
}

fn probe_all_pci_functions() -> Vec<PciFunction> {
    let mut pci_functions = Vec::new();

    for dev in crate::hardware::pci::get_bus_devices() {
        let mut bars = Vec::new();
        for bar in dev.bar.iter().flatten() {
            let bar_type = if bar.is_io() {
                PciBarType::Io
            } else {
                PciBarType::Mmio
            };

            bars.push(PciBar {
                bar_type,
                base: bar.get_address(),
                len: 0,              // TODO: actually probe the size of the BAR
                prefetchable: false, // TODO: determine if the BAR is prefetchable
            });
        }

        pci_functions.push(PciFunction {
            bus: dev.bus,
            device: dev.device,
            function: dev.function,
            vendor_id: dev.vendor_id,
            device_id: dev.device_id,
            class_code: dev.class_code,
            subclass_code: dev.subclass,
            prog_if: dev.programming_interface,
            irq: dev.irq.map(|x| x as u32),
            bars,
        })
    }

    pci_functions
}

fn init_device_topology() -> Result<(DeviceCore, BusTopology), &'static str> {
    let mut core = DeviceCore::new();
    let topology = crate::bus::root::seed_initial_topology(&mut core)
        .map_err(|_| "Failed to seed initial bus topology")?;

    crate::bus::platform::enumerate_platform_devices(&mut core, topology.platform0)
        .map_err(|_| "Failed to enumerate platform devices")?;

    crate::bus::pci::enumerate_pci_host(&mut core, topology.pci0, probe_all_pci_functions)
        .map_err(|_| "Failed to enumerate PCI devices")?;

    Ok((core, topology))
}

/// Set up the FPU and enable FXSAVE/FXRSTOR and SSE instructions.
fn init_fpu() {
    unsafe {
        core::arch::asm!(
            // CR0: clear EM (bit 2), set MP (bit 1) + NE (bit 5)
            "mov eax, cr0",
            "and eax, 0xFFFFFFFB", // clear EM
            "or eax, 0x00000022",  // set MP + NE
            "mov cr0, eax",

            // CR4: set OSFXSR (bit 9) + OSXMMEXCPT (bit 10)
            "mov eax, cr4",
            "or eax, 0x00000600",
            "mov cr4, eax",

            // Initialize the FPU to a known state
            "fninit",

            out("eax") _,
        );
    }
}

/// Populate the DEV: FS with drivers for the devices detected on this PC
pub fn init_device_drivers() {
    crate::hardware::com::driver::install();
}

pub fn init_bsp() {}

pub extern "C" fn init_ap(id: u32, stack_top: VirtualAddress) {
    crate::kprintln!("Hello from AP {}", id);
    let stack_bottom = stack_top - STACK_SIZE_IN_BYTES as u32;

    let stack = unsafe { Box::from_raw(stack_bottom.as_ptr_mut::<[u8; STACK_SIZE_IN_BYTES]>()) };
    let idle_id = create_idle_task(stack);

    crate::kprintln!("This core's Idle task is {:?}", idle_id);

    let cpu_index = crate::hardware::cpu::CPU_COUNT.fetch_add(1, Ordering::SeqCst);

    crate::task::scheduling::create_cpu_scheduler(cpu_index, idle_id, true);

    unsafe {
        let mut idtr = IdtDescriptor::new();
        idtr.point_to(&IDT);
        idtr.load();
    }

    get_lapic().enable();

    loop {
        unsafe { asm!("sti; hlt") }
        crate::task::scheduling::switch();
        unsafe { asm!("cli") }
    }
}
