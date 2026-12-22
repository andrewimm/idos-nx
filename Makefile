diskimage := build/bootdisk.img
userdata := build/datadisk.img
bootsector := build/mbr.bin
floppy_bootsector := build/floppy_mbr.bin
bootbin := build/boot.bin
kernel := build/kernel.bin
test_kernel := build/testkernel.bin
test_diskimage := build/testdisk.img
test_log := build/test.log
test_exit := build/test.exit
# Seconds before a test run that hasn't exited is treated as hung
test_timeout := 180

colordemo := target/i386-idos/release/colordemo
command := target/i386-idos/release/command
install_elf := target/i386-idos/release/install
diskchk := target/i386-idos/release/diskchk
doslayer := target/i386-idos/release/doslayer
elfload := target/i386-idos/release/elfload
fatdrv_elf := target/i386-idos/release/fatdriver
fatdrv := build/fatdrv.bin
gfx := target/i386-idos/release/gfx
e1000 := target/i386-idos/release/e1000
floppy := target/i386-idos/release/floppy
floppydrv := build/floppydrv.bin
sb16 := target/i386-idos/release/sb16
netcat := target/i386-idos/release/netcat
gopher := target/i386-idos/release/gopher
tonegen := target/i386-idos/release/tonegen
asynctest := target/i386-idos/release/asynctest
httpd := target/i386-idos/release/httpd
virtgpu := target/i386-idos/release/virtio-gpu

kernel_build_flags := --release -Zbuild-std=core,alloc -Zbuild-std-features=compiler-builtins-mem --target i386-kernel.json
idos_build_flags := -Zbuild-std=core,alloc -Zbuild-std-features=compiler-builtins-mem --target ../../i386-idos.json --release

# Per-crate source tracking — shared libs that most crates depend on
src_api := $(shell find api/src -name '*.rs') api/Cargo.toml
src_async := $(shell find async/src -name '*.rs') async/Cargo.toml
src_sdk := $(shell find sdk/src -name '*.rs') sdk/Cargo.toml $(src_async)
src_shared := $(src_api) $(src_sdk)

src_kernel := $(shell find kernel/src -name '*.rs') kernel/Cargo.toml $(src_api)
src_bootmbr := $(shell find bootloader/mbr/src -name '*.rs') bootloader/mbr/Cargo.toml
src_bootbin := $(shell find bootloader/bootbin/src -name '*.rs') bootloader/bootbin/Cargo.toml

src_command := $(shell find components/programs/command/src -name '*.rs') components/programs/command/Cargo.toml $(src_shared)
src_doslayer := $(shell find components/programs/doslayer/src -name '*.rs') components/programs/doslayer/Cargo.toml $(src_shared)
src_elfload := $(shell find components/programs/elfload/src -name '*.rs') components/programs/elfload/Cargo.toml $(src_api)
src_colordemo := $(shell find components/programs/colordemo/src -name '*.rs') components/programs/colordemo/Cargo.toml $(src_shared)
src_diskchk := $(shell find components/programs/diskchk/src -name '*.rs') components/programs/diskchk/Cargo.toml $(src_shared)
src_gfx := $(shell find components/programs/gfx/src -name '*.rs') components/programs/gfx/Cargo.toml $(src_shared)
src_tonegen := $(shell find components/programs/tonegen/src -name '*.rs') components/programs/tonegen/Cargo.toml $(src_shared)
src_asynctest := $(shell find components/programs/asynctest/src -name '*.rs') components/programs/asynctest/Cargo.toml $(src_shared)
src_netcat := $(shell find components/programs/netcat/src -name '*.rs') components/programs/netcat/Cargo.toml $(src_shared)
src_gopher := $(shell find components/programs/gopher/src -name '*.rs') components/programs/gopher/Cargo.toml $(src_shared)
src_httpd := $(shell find components/programs/httpd/src -name '*.rs') components/programs/httpd/Cargo.toml $(src_shared)
src_fatdrv := $(shell find components/drivers/fatdriver/src -name '*.rs') components/drivers/fatdriver/Cargo.toml $(src_api)
src_e1000 := $(shell find components/drivers/e1000/src -name '*.rs') components/drivers/e1000/Cargo.toml $(src_shared)
src_floppy := $(shell find components/drivers/floppy/src -name '*.rs') components/drivers/floppy/Cargo.toml $(src_shared)
src_sb16 := $(shell find components/drivers/sb16/src -name '*.rs') components/drivers/sb16/Cargo.toml $(src_shared)
src_virtgpu := $(shell find components/drivers/virtio-gpu/src -name '*.rs') components/drivers/virtio-gpu/Cargo.toml $(src_shared)
src_install := $(shell find components/programs/install/src -name '*.rs') components/programs/install/Cargo.toml $(src_shared)

qemu_flags := -m 64M -drive format=raw,file=$(diskimage) -serial stdio \
	-fda $(userdata) -device floppy,unit=1,drive= \
	-device isa-debug-exit,iobase=0xf4,iosize=4 \
	-audiodev sdl,id=snd0 -device sb16,audiodev=snd0,irq=5 \
	-display sdl \
	-smp cpus=2,cores=2

qemu_env := SDL_VIDEO_DRIVER=x11 SDL_RENDER_SCALE_QUALITY=linear

test_qemu_flags := -m 64M -drive format=raw,file=$(test_diskimage) -serial stdio \
	-fda $(userdata) -device floppy,unit=1,drive= \
	-device isa-debug-exit,iobase=0xf4,iosize=4 \
	-audiodev none,id=snd0 -device sb16,audiodev=snd0,irq=5 \
	-display none \
	-smp cpus=2,cores=2

installdisk := build/install.img
installhd := build/install_hd.img

.PHONY: all clean run rungpu runlogs libc install test testkernel

all: bootdisk

clean:
	@rm -r build

run: bootdisk
	@$(qemu_env) qemu-system-i386 $(qemu_flags); \
	EXIT_CODE=$$?; \
	exit $$(($$EXIT_CODE >> 1))

rungpu: bootdisk
	@$(qemu_env) qemu-system-i386 $(qemu_flags) -vga virtio; \
	EXIT_CODE=$$?; \
	exit $$(($$EXIT_CODE >> 1))

runlogs: bootdisk logview
	@$(qemu_env) qemu-system-i386 $(qemu_flags) 2>&1 | target/release/logview; \
	EXIT_CODE=$$?; \
	exit $$(($$EXIT_CODE >> 1))

$(diskimage):
	@mkdir -p $(shell dirname $@)
	@mkfs.msdos -F 12 -C $(diskimage) 16384

$(userdata): $(colordemo)
	@mkdir -p $(shell dirname $@)
	@mkdir -p userdata/disk
	@rm -f $(userdata)
	@mkfs.msdos -C $(userdata) 1440
	@cd userdata && make
	@mcopy -D o -i $(userdata) userdata/disk/*.* ::
	@mcopy -D o -i $(userdata) userdata/static/*.* ::
	@mcopy -D o -i $(userdata) $(colordemo) ::COLORS.ELF

bootdisk: $(asynctest) $(command) $(diskchk) $(doslayer) $(elfload) $(fatdrv) $(gfx) $(e1000) $(floppy) $(sb16) $(virtgpu) $(netcat) $(gopher) $(tonegen) $(httpd) $(diskimage) $(userdata) $(bootsector) $(bootbin) $(kernel)
	@dd if=$(bootsector) of=$(diskimage) bs=450 count=1 seek=62 skip=62 iflag=skip_bytes oflag=seek_bytes conv=notrunc
	@mcopy -D o -i $(diskimage) $(bootbin) ::BOOT.BIN
	@mcopy -D o -i $(diskimage) $(kernel) ::KERNEL.BIN
	@mcopy -D o -i $(diskimage) $(fatdrv) ::FATDRV.BIN
	@mcopy -D o -i $(diskimage) $(command) ::COMMAND.ELF
	@mcopy -D o -i $(diskimage) $(doslayer) ::DOSLAYER.ELF
	@mcopy -D o -i $(diskimage) $(elfload) ::ELFLOAD.ELF
	@mcopy -D o -i $(diskimage) $(diskchk) ::DISKCHK.ELF
	@mcopy -D o -i $(diskimage) $(gfx) ::GFX.ELF
	@mcopy -D o -i $(diskimage) $(e1000) ::E1000.ELF
	@mcopy -D o -i $(diskimage) $(floppy) ::FLOPPY.ELF
	@mcopy -D o -i $(diskimage) $(sb16) ::SB16.ELF
	@mcopy -D o -i $(diskimage) $(virtgpu) ::VIRTGPU.ELF
	@mcopy -D o -i $(diskimage) $(netcat) ::NETCAT.ELF
	@mcopy -D o -i $(diskimage) $(gopher) ::GOPHER.ELF
	@mcopy -D o -i $(diskimage) $(tonegen) ::TONEGEN.ELF
	@mcopy -D o -i $(diskimage) $(asynctest) ::ASYNCTST.ELF
	@mcopy -D o -i $(diskimage) $(httpd) ::HTTPD.ELF
	@mcopy -D o -i $(diskimage) resources/ter-i14n.psf ::TERM14.PSF
	@mcopy -D o -i $(diskimage) resources/DRIVERS.CFG ::DRIVERS.CFG

$(bootsector): $(src_bootmbr)
	@mkdir -p $(shell dirname $@)
	@cd bootloader/mbr && \
	cargo build --release -Zbuild-std=core -Zbuild-std-features=compiler-builtins-mem --target i386-mbr.json
	@objcopy -I elf32-i386 -O binary target/i386-mbr/release/idos-mbr $(bootsector)

$(floppy_bootsector): bootloader/floppy-mbr/floppy_mbr.s
	@mkdir -p $(shell dirname $@)
	@nasm -f bin -o $(floppy_bootsector) bootloader/floppy-mbr/floppy_mbr.s

$(bootbin): $(src_bootbin)
	@mkdir -p $(shell dirname $@)
	@cd bootloader/bootbin && \
	cargo build --release -Zbuild-std=core -Zbuild-std-features=compiler-builtins-mem --target i386-bootbin.json
	@objcopy -I elf32-i386 -O binary target/i386-bootbin/release/idos-bootbin $(bootbin)

$(kernel): $(src_kernel)
	@mkdir -p $(shell dirname $@)
	@cd kernel && \
	cargo build $(kernel_build_flags)
	@cp target/i386-kernel/release/idos_kernel $(kernel)

$(test_kernel): $(src_kernel)
	@mkdir -p $(shell dirname $@)
	@cd kernel && \
	cargo test --no-run $(kernel_build_flags) >../testkernel.log 2>&1 || \
	{ cat ../testkernel.log; exit 1; }
	@cp "$$(grep -Po 'Executable unittests src/main.rs \(\K[^\)]+' testkernel.log)" $(test_kernel)

testkernel: $(test_kernel)

# Shows one line per test, and everything from a kernel panic onwards. The
# full serial output goes to $(test_log).
test_progress := awk ' \
	/^TEST / { printf "%s ... ", $$2; fflush(); next } \
	/^PASS / { print "ok"; next } \
	/^Running [0-9]+ tests/ || /^All tests passed/ { print; next } \
	/Kernel Panic/ { panicked = 1; print "" } \
	panicked { print }'

# Runs the kernel test suite without a window. The test kernel exits QEMU
# through the debug-exit device, which turns exit code N into (N << 1) | 1,
# so 1 is a pass.
test: bootdisk $(test_kernel)
	@cp $(diskimage) $(test_diskimage)
	@mcopy -D o -i $(test_diskimage) $(test_kernel) ::KERNEL.BIN
	@{ timeout $(test_timeout) qemu-system-i386 $(test_qemu_flags) </dev/null 2>/dev/null; \
		echo $$? > $(test_exit); } | tee $(test_log) | $(test_progress); \
	EXIT_CODE=$$(cat $(test_exit)); \
	if [ $$EXIT_CODE -eq 1 ]; then \
		exit 0; \
	fi; \
	echo; \
	if [ $$EXIT_CODE -eq 124 ]; then \
		echo "Tests did not finish within $(test_timeout) seconds"; \
	else \
		echo "Tests failed (QEMU exit code $$EXIT_CODE)"; \
	fi; \
	echo "Full log: $(test_log)"; \
	exit 1

$(command): $(src_command)
	@cd components/programs/command && \
	cargo build $(idos_build_flags)

$(doslayer): $(src_doslayer)
	@cd components/programs/doslayer && \
	cargo build $(idos_build_flags)

$(elfload): $(src_elfload)
	@cd components/programs/elfload && \
	cargo build $(idos_build_flags)

$(colordemo): $(src_colordemo)
	@cd components/programs/colordemo && \
	cargo build $(idos_build_flags)

$(diskchk): $(src_diskchk)
	@cd components/programs/diskchk && \
	cargo build $(idos_build_flags)

$(fatdrv_elf): $(src_fatdrv)
	@cd components/drivers/fatdriver && \
	cargo build --features idos $(idos_build_flags)

$(fatdrv): $(fatdrv_elf)
	@mkdir -p $(shell dirname $@)
	@objcopy -I elf32-i386 -O binary $(fatdrv_elf) $(fatdrv)

$(gfx): $(src_gfx)
	@cd components/programs/gfx && \
	cargo build $(idos_build_flags)

$(e1000): $(src_e1000)
	@cd components/drivers/e1000 && \
	cargo build $(idos_build_flags)

floppy_flat_elf := target/i386-idos-flat/i386-idos/release/floppy

# Flat binary build uses a separate --target-dir to avoid contaminating the
# normal ELF output.
$(floppydrv): $(src_floppy) components/drivers/floppy/link-script.ld
	@cd components/drivers/floppy && \
	cargo build --features idos,flat $(idos_build_flags) --target-dir ../../../target/i386-idos-flat
	@mkdir -p $(shell dirname $@)
	@objcopy -I elf32-i386 -O binary $(floppy_flat_elf) $(floppydrv)

$(floppy): $(src_floppy)
	@cd components/drivers/floppy && \
	cargo build --features idos $(idos_build_flags)

$(sb16): $(src_sb16)
	@cd components/drivers/sb16 && \
	cargo build $(idos_build_flags)

$(virtgpu): $(src_virtgpu)
	@cd components/drivers/virtio-gpu && \
	cargo build $(idos_build_flags)

$(asynctest): $(src_asynctest)
	@cd components/programs/asynctest && \
	cargo build $(idos_build_flags)

$(tonegen): $(src_tonegen)
	@cd components/programs/tonegen && \
	cargo build $(idos_build_flags)

$(netcat): $(src_netcat)
	@cd components/programs/netcat && \
	cargo build $(idos_build_flags)

$(gopher): $(src_gopher)
	@cd components/programs/gopher && \
	cargo build $(idos_build_flags)

$(httpd): $(src_httpd)
	@cd components/programs/httpd && \
	cargo build $(idos_build_flags)

$(install_elf): $(src_install)
	@cd components/programs/install && \
	cargo build $(idos_build_flags)

# Install floppy: 1.44 MB FAT12 with kernel, all programs, and installer
$(installdisk): $(command) $(diskchk) $(doslayer) $(elfload) $(fatdrv) $(gfx) $(e1000) $(floppy) $(floppydrv) $(sb16) $(netcat) $(gopher) $(tonegen) $(httpd) $(install_elf) $(floppy_bootsector) $(bootsector) $(bootbin) $(kernel)
	@mkdir -p $(shell dirname $@)
	@mkfs.msdos -F 12 -C $(installdisk) 1440
	@dd if=$(floppy_bootsector) of=$(installdisk) bs=450 count=1 seek=62 skip=62 iflag=skip_bytes oflag=seek_bytes conv=notrunc 2>/dev/null
	@mcopy -D o -i $(installdisk) $(bootbin) ::BOOT.BIN
	@mcopy -D o -i $(installdisk) $(kernel) ::KERNEL.BIN
	@mcopy -D o -i $(installdisk) $(fatdrv) ::FATDRV.BIN
	@mcopy -D o -i $(installdisk) $(floppydrv) ::BLKDRV.BIN
	@mcopy -D o -i $(installdisk) resources/INSTALL.CFG ::DRIVERS.CFG
	@mcopy -D o -i $(installdisk) $(command) ::COMMAND.ELF
	@mcopy -D o -i $(installdisk) $(doslayer) ::DOSLAYER.ELF
	@mcopy -D o -i $(installdisk) $(elfload) ::ELFLOAD.ELF
	@mcopy -D o -i $(installdisk) $(diskchk) ::DISKCHK.ELF
	@mcopy -D o -i $(installdisk) $(gfx) ::GFX.ELF
	@mcopy -D o -i $(installdisk) $(e1000) ::E1000.ELF
	@mcopy -D o -i $(installdisk) $(floppy) ::FLOPPY.ELF
	@mcopy -D o -i $(installdisk) $(sb16) ::SB16.ELF
	@mcopy -D o -i $(installdisk) $(netcat) ::NETCAT.ELF
	@mcopy -D o -i $(installdisk) $(gopher) ::GOPHER.ELF
	@mcopy -D o -i $(installdisk) $(tonegen) ::TONEGEN.ELF
	@mcopy -D o -i $(installdisk) $(httpd) ::HTTPD.ELF
	@mcopy -D o -i $(installdisk) resources/ter-i14n.psf ::TERM14.PSF
	@mcopy -D o -i $(installdisk) $(bootsector) ::MBR.BIN
	@mcopy -D o -i $(installdisk) $(install_elf) ::INSTALL.ELF

# Empty 8 MB hard disk for install target
$(installhd):
	@mkdir -p $(shell dirname $@)
	@dd if=/dev/zero of=$(installhd) bs=512 count=16384 2>/dev/null

install: $(installdisk) $(installhd)
	@$(qemu_env) qemu-system-i386 -m 64M \
		-drive format=raw,file=$(installhd) \
		-fda $(installdisk) -boot a \
		-serial stdio \
		-device isa-debug-exit,iobase=0xf4,iosize=4 \
		-display sdl

logview:
	cargo build -p logview --release

libc:
	cargo build -p idos-libc --target components/i386-idos.json \
		-Zbuild-std=core,alloc -Zbuild-std-features=compiler-builtins-mem --release
	@cp target/i386-idos/release/libidos_libc.a sysroot/lib/libc.a
	@gcc -m32 -c sysroot/src/crt0.s -o sysroot/lib/crt0.o
