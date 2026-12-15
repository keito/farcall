use super::{
    InterruptResult, LoadMode, Machine, MachineModel, memory_with_fill, resize_memory, step,
    test_machine,
};
use crate::cpu::tests::support::registers;
use crate::machine::MachineError;
use crate::machine::bios::BiosError;
use crate::machine::disk::{DiskGeometry, DiskType, FloppyDisk};
use crate::memory::MemoryError;
use crate::registers::SegmentReg;

mod floppy;
mod floppy_read;
mod floppy_write;

fn disk_image(size: usize) -> Vec<u8> {
    // Distinct sectors and changing bytes expose wrong offsets and short reads.
    (0..size)
        .map(|i| ((i % 512) * 37 + (i / 512) * 91 + 17) as u8)
        .collect()
}

fn floppy_360kib(bytes: Vec<u8>) -> FloppyDisk {
    FloppyDisk {
        bytes,
        geometry: DiskGeometry {
            cylinders: 40,
            heads: 2,
            sectors_per_track: 9,
        },
        write_protected: false,
    }
}

#[derive(Clone, PartialEq)]
struct DiskSnapshot {
    bytes: Vec<u8>,
    geometry: [usize; 3],
    write_protected: bool,
}

fn disk_snapshot(machine: &Machine) -> [Option<DiskSnapshot>; 2] {
    machine.floppy_images.each_ref().map(|image| {
        image.as_ref().map(|disk| DiskSnapshot {
            bytes: disk.bytes.clone(),
            geometry: [
                disk.geometry.cylinders,
                disk.geometry.heads,
                disk.geometry.sectors_per_track,
            ],
            write_protected: disk.write_protected,
        })
    })
}

fn machine_with_image(image: Option<Vec<u8>>) -> Machine {
    let mut machine = test_machine(
        MachineModel::IbmPc,
        LoadMode::Boot,
        memory_with_fill(0x40000, 0xCC),
    );
    machine.floppy_images[0] = image.map(floppy_360kib);
    let cpu = &mut machine.cpu;
    cpu.ax = 0x0201; // Read one sector.
    cpu.cx = 0x0002; // Cylinder 0, sector 2.
    cpu.dx = 0x0000; // Head 0, drive 0.
    cpu.set_real_mode_segment(SegmentReg::Es, 0x1000);
    cpu.bx = 0x7E00;
    cpu.set_real_mode_segment(SegmentReg::Cs, 0x2000);
    cpu.ip = 0x0100;
    cpu.set_real_mode_segment(SegmentReg::Ds, 0x4000); // Distinct from ES: using DS:BX would be wrong.
    cpu.set_real_mode_segment(SegmentReg::Ss, 0x3000);
    cpu.sp = 0x0800;
    cpu.si = 0x1234;
    cpu.di = 0x5678;
    cpu.bp = 0x9ABC;
    cpu.flags = 0xFFD7;
    machine
}

fn machine_with_two_disks() -> Machine {
    let image = disk_image(360 * 1024);
    let other = image.iter().map(|byte| byte ^ 0xFF).collect();
    let mut machine = machine_with_image(Some(image));
    machine.floppy_images[1] = Some(floppy_360kib(other));
    machine
}

#[track_caller]
fn assert_int13(machine: &mut Machine, status: u8, expected_memory: &[u8], context: &str) {
    let mut expected = registers(&machine.cpu);
    let ip = machine.cpu.ip;
    let flags = machine.cpu.flags;
    let disks = disk_snapshot(machine);
    // The BIOS returns the status in AH and sets carry on error.
    expected.ax = (expected.ax & 0xFF) | (u16::from(status) << 8);
    let expected_flags = if status == 0 { flags & !1 } else { flags | 1 };

    assert!(
        matches!(
            machine.handle_interrupt(0x13, ip).expect(context),
            InterruptResult::ResumeExecution
        ),
        "{context}"
    );
    assert_eq!(
        registers(&machine.cpu),
        expected,
        "{context}: only AH changes"
    );
    assert_eq!(machine.cpu.ip, ip, "{context}");
    assert_eq!(
        machine.cpu.flags, expected_flags,
        "{context}: only CF changes"
    );
    assert!(
        disk_snapshot(machine) == disks,
        "{context}: disk contents changed"
    );
    if let Some(address) = machine
        .memory
        .ram()
        .iter()
        .zip(expected_memory)
        .position(|(a, b)| a != b)
    {
        panic!(
            "{context}: RAM at {address:05X} is {:02X}, expected {:02X}",
            machine.memory.ram()[address],
            expected_memory[address]
        );
    }
    assert_eq!(machine.memory.ram().len(), expected_memory.len());
}

#[track_caller]
fn assert_guest_error(machine: &mut Machine, status: u8, context: &str) {
    let original = machine.memory.ram().to_vec();
    assert_int13(machine, status, &original, context);
}

#[track_caller]
fn assert_read(
    machine: &mut Machine,
    drive: usize,
    offset: usize,
    destination: usize,
    length: usize,
) {
    let mut expected = machine.memory.ram().to_vec();
    let disk = machine.floppy_images[drive].as_ref().unwrap();
    expected[destination..destination + length]
        .copy_from_slice(&disk.bytes[offset..offset + length]);
    let cpu = &machine.cpu;
    let context = format!(
        "AX={:04X} CX={:04X} DX={:04X} ES:BX={:04X}:{:04X}",
        cpu.ax,
        cpu.cx,
        cpu.dx,
        cpu.segment_reg(SegmentReg::Es),
        cpu.bx
    );
    assert_int13(machine, 0, &expected, &context);
}

#[test]
fn int13_read_uses_physical_contiguity_when_the_buffer_offset_crosses_ffff() {
    // These spellings all name physical 20000h. A 512-byte transfer stays
    // inside one DMA page, even when the supplied BX crosses FFFFh.
    // IBM PC BIOS DMA_SETUP translates ES:BX before programming the DMA:
    // https://github.com/philspil66/IBM-PC-BIOS/blob/main/PCBIOS.ASM#L2631-L2673
    for (es, bx) in [(0x2000, 0x0000), (0x1001, 0xFFF0), (0x1010, 0xFF00)] {
        let mut machine = machine_with_image(Some(disk_image(1024)));
        machine.cpu.set_real_mode_segment(SegmentReg::Es, es);
        machine.cpu.bx = bx;
        assert_read(&mut machine, 0, 512, 0x20000, 512);
    }
}

#[test]
fn int13_reads_exactly_one_sector_and_sets_success_status() {
    // An exact fit catches overreads. Extra bytes catch oversized copies.
    for (sector, offset, image_len, flags) in [
        (1, 0, 512, 0xF002),
        (1, 0, 1024, 0xFFD7),
        (2, 512, 1024, 0xFFD7),
        (2, 512, 1025, 0xF002),
    ] {
        let mut machine = machine_with_image(Some(disk_image(image_len)));
        machine.cpu.cx = sector;
        machine.cpu.flags = flags;
        assert_read(&mut machine, 0, offset, 0x17E00, 512);
    }
}

#[test]
fn int13_selects_each_drives_contents_and_geometry() {
    for drive in [0usize, 1] {
        // Cylinder 1 starts at 4608 on a single-sided disk, 9216 on two-sided.
        for (heads, offset) in [(1, 4608), (2, 9216)] {
            let mut machine = machine_with_two_disks();
            machine.floppy_images[drive]
                .as_mut()
                .unwrap()
                .geometry
                .heads = heads;
            machine.floppy_images[1 - drive]
                .as_mut()
                .unwrap()
                .geometry
                .heads = 3 - heads;
            machine.cpu.cx = 0x0101; // Cylinder 1, head 0, sector 1.
            machine.cpu.dx = drive as u16;
            assert_read(&mut machine, drive, offset, 0x17E00, 512);
        }
    }
}

#[test]
fn int13_rejects_a_head_missing_from_the_selected_drive() {
    for drive in [0usize, 1] {
        let mut machine = machine_with_two_disks();
        machine.floppy_images[drive]
            .as_mut()
            .unwrap()
            .geometry
            .heads = 1;
        machine.cpu.dx = 0x0100 | drive as u16; // Head 1 exists only on the other disk.
        assert_guest_error(&mut machine, 0x04, "selected disk has only one head");
    }
}

#[test]
fn int13_reads_multiple_sectors_within_a_track() {
    // Explicit offsets keep expectations independent of the CHS helper.
    for (cx, dx, count, offset) in [
        (0x0001, 0x0000, 2u16, 0),
        (0x0002, 0x0000, 2, 512),
        (0x0003, 0x0000, 3, 1024),
        (0x0008, 0x0000, 2, 3584),   // Ends exactly at sector 9.
        (0x0001, 0x0100, 9, 4608),   // Entire track on head 1.
        (0x2708, 0x0100, 2, 367616), // Ends at the end of the disk.
    ] {
        let length = usize::from(count) * 512;
        // Include trailing data on interior reads and an exact fit at disk end.
        let image_len = (offset + length + 1).min(360 * 1024);
        let mut machine = machine_with_image(Some(disk_image(image_len)));
        machine.cpu.ax = 0x0200 | count;
        machine.cpu.cx = cx;
        machine.cpu.dx = dx;
        assert_read(&mut machine, 0, offset, 0x17E00, length);
    }
}

#[test]
fn int13_rejects_reads_crossing_a_track_without_copying() {
    // This is our current conservative service policy. Bytes on the next track
    // exist, so the rejection must not depend on reaching the image's end.
    for (heads, head, sector, count) in [(2, 0, 1, 10), (2, 1, 5, 6), (2, 0, 8, 3), (1, 0, 9, 2)] {
        let mut machine = machine_with_image(Some(disk_image(360 * 1024)));
        machine.floppy_images[0].as_mut().unwrap().geometry.heads = heads;
        machine.cpu.ax = 0x0200 | count;
        machine.cpu.cx = sector;
        machine.cpu.dx = head << 8;
        machine.cpu.flags = 0xF002;
        assert_guest_error(
            &mut machine,
            0x01,
            &format!("head={head}, sector={sector}, count={count}"),
        );
    }
}

#[test]
fn int13_uses_es_bx_including_nonzero_and_aliasing_segments() {
    for (es, bx, physical, memory_len) in [
        (0x0000, 0x7E00, 0x07E00, 0x40000),
        (0x1000, 0x2345, 0x12345, 0x40000),
        (0x1234, 0x0005, 0x12345, 0x40000), // Same physical destination.
        (0x0000, 0x0200, 0x00200, 0x00400), // Exactly enough destination RAM.
    ] {
        let mut machine = machine_with_image(Some(disk_image(1024)));
        machine.cpu.set_real_mode_segment(SegmentReg::Es, es);
        machine.cpu.bx = bx;
        resize_memory(&mut machine.memory, memory_len, 0xCC);
        assert_read(&mut machine, 0, 512, physical, 512);
    }
}

#[test]
fn int13_rejects_parameters_outside_the_current_supported_subset() {
    // This intentionally documents today's limited service. Expand these
    // expectations when more operations, counts, or drives are supported.
    for (name, ax, cx, dx) in [
        ("writes not supported", 0x0301, 0x0002, 0x0000),
        ("unknown operation", 0xFF01, 0x0002, 0x0000),
        ("zero sectors", 0x0200, 0x0002, 0x0000),
        ("large count", 0x02FF, 0x0002, 0x0000),
        ("third floppy", 0x0201, 0x0002, 0x0002),
        ("invalid drive", 0x0201, 0x0002, 0x00FF),
        ("hard disk", 0x0201, 0x0002, 0x0080),
    ] {
        for flags in [0xF002, 0xFFD7] {
            let mut machine = machine_with_image(Some(disk_image(1536)));
            machine.cpu.ax = ax;
            machine.cpu.cx = cx;
            machine.cpu.dx = dx;
            machine.cpu.flags = flags;
            assert_guest_error(&mut machine, 0x01, name);
        }
    }
}

#[test]
fn int13_reset_succeeds_without_read_parameters_and_preserves_state() {
    // Reset ignores AL, CHS and the data buffer, even without a disk.
    for (image, flags, al, cx, dx) in [
        (None, 0xF003, 0, 0, 0),
        (None, 0xFFD6, 0xFF, 0xFFFF, 0xFF01),
        (Some(disk_image(1024)), 0xFFD7, 0xFF, 0xFFFF, 0xFF00),
        (Some(disk_image(1024)), 0xF002, 1, 2, 1),
    ] {
        let mut machine = machine_with_image(image.clone());
        machine.floppy_images[1] = image.map(floppy_360kib);
        machine.cpu.ax = al; // AH=00h: reset.
        machine.cpu.cx = cx;
        machine.cpu.dx = dx;
        machine.cpu.flags = flags;
        machine.cpu.set_real_mode_segment(SegmentReg::Es, 0x8000); // Outside RAM.
        machine.cpu.bx = 0x1234;
        let original = machine.memory.ram().to_vec();
        assert_int13(&mut machine, 0, &original, "reset");
    }
}

#[test]
fn int13_reset_rejects_unsupported_drives_without_changing_memory() {
    for drive in [2, 3, 0x80, 0xFF] {
        let mut machine = machine_with_image(Some(disk_image(1024)));
        machine.cpu.ax = 0x00A5; // Reset, with an unrelated AL to preserve.
        machine.cpu.dx = drive;
        machine.cpu.flags = 0xF002;
        assert_guest_error(&mut machine, 0x01, &format!("reset drive {drive:02X}"));
    }
}

#[test]
fn int13_reads_across_heads_and_cylinders_through_the_last_sector() {
    for (cx, dx, offset) in [
        (0x0003, 0x0000, 1024),
        (0x0009, 0x0000, 4096),
        (0x0001, 0x0100, 4608),
        (0x0009, 0x0100, 8704),
        (0x0101, 0x0000, 9216),
        (0x2709, 0x0100, 368128),
    ] {
        let mut machine = machine_with_image(Some(disk_image(360 * 1024)));
        machine.cpu.cx = cx;
        machine.cpu.dx = dx;
        assert_read(&mut machine, 0, offset, 0x17E00, 512);
    }
}

#[test]
fn int13_invalid_chs_returns_sector_not_found_without_copying() {
    for (name, cx, dx) in [
        ("sector numbers start at one", 0x0000, 0x0000),
        ("sector past end of track", 0x000A, 0x0000),
        ("head past end", 0x0001, 0x0200),
        ("cylinder past end", 0x2801, 0x0000),
        ("high cylinder bits exceed floppy geometry", 0x0041, 0x0000),
    ] {
        for (heads, flags) in [(1, 0xFFD7), (2, 0xF002)] {
            // Provide extra bytes so file length alone cannot reject the address.
            let mut machine = machine_with_image(Some(disk_image(400 * 1024)));
            machine.floppy_images[0].as_mut().unwrap().geometry.heads = heads;
            machine.cpu.cx = cx;
            machine.cpu.dx = dx;
            machine.cpu.flags = flags;
            assert_guest_error(&mut machine, 0x04, name);
        }
    }
}

#[test]
fn int13_without_an_inserted_floppy_returns_not_ready() {
    for drive in [0usize, 1] {
        for other_image in [None, Some(disk_image(1024))] {
            let mut machine = machine_with_image(None);
            machine.floppy_images[1 - drive] = other_image.map(floppy_360kib);
            machine.cpu.dx = drive as u16;
            machine.cpu.flags = 0xF002;
            assert_guest_error(&mut machine, 0x80, "selected drive has no floppy image");
        }
    }
}

#[test]
fn int13_missing_or_partial_sector_returns_sector_not_found_without_copying() {
    for (sector, count, image_len) in [
        (1, 1, 0),
        (1, 1, 511),
        (2, 1, 512),
        (2, 1, 513),
        (2, 1, 1023),
        (2, 2, 1024), // First requested sector exists; second is absent.
        (2, 2, 1535), // Second sector is one byte short.
        (1, 9, 4607), // Whole-track read is one byte short.
    ] {
        for flags in [0xF002, 0xFFD7] {
            let mut machine = machine_with_image(Some(disk_image(image_len)));
            machine.cpu.ax = 0x0200 | count;
            machine.cpu.cx = sector;
            machine.cpu.flags = flags;
            assert_guest_error(
                &mut machine,
                0x04,
                &format!("sector={sector}, count={count}, image_len={image_len}"),
            );
        }
    }
}

#[test]
fn int13_validates_the_entire_destination_before_writing_to_undersized_memory() {
    // An undersized host memory allocation is an emulator MemoryError. This
    // is separate from BIOS disk statuses and does not emulate DMA boundaries.
    for (count, memory_len) in [(1, 0x200), (1, 0x201), (1, 0x3FF), (2, 0x400), (2, 0x5FF)] {
        let image = disk_image(1536);
        let mut machine = machine_with_image(Some(image.clone()));
        machine.cpu.ax = 0x0200 | count;
        machine.cpu.set_real_mode_segment(SegmentReg::Es, 0);
        machine.cpu.bx = 0x0200;
        resize_memory(&mut machine.memory, memory_len, 0xCC);
        let original_registers = (registers(&machine.cpu), machine.cpu.ip);
        let original_memory = machine.memory.ram().to_vec();

        assert!(matches!(
            machine.handle_interrupt(0x13, machine.cpu.ip),
            Err(MachineError::Bios(BiosError::Memory(
                MemoryError::OutOfBoundsAccess(_)
            )))
        ));

        assert_eq!(
            (registers(&machine.cpu), machine.cpu.ip),
            original_registers
        );
        assert_eq!(machine.cpu.flags, 0xFFD7);
        assert!(machine.memory.ram() == original_memory);
        assert_eq!(&machine.floppy_images[0].as_ref().unwrap().bytes, &image);
    }
}

#[test]
fn int13_success_clears_previous_error_status_and_carry() {
    let mut machine = machine_with_image(Some(disk_image(512)));
    machine.cpu.flags = 0xF002;
    assert_guest_error(&mut machine, 0x04, "sector 2 is missing");

    let image = disk_image(1024);
    machine.floppy_images[0] = Some(floppy_360kib(image.clone()));
    machine.cpu.ax = 0x0201; // Retry the request, preserving the previous CF.
    assert!(matches!(
        machine.handle_interrupt(0x13, machine.cpu.ip).unwrap(),
        InterruptResult::ResumeExecution
    ));
    assert_eq!(machine.cpu.ax, 1);
    assert_eq!(machine.cpu.flags, 0xF002);
    assert_eq!(&machine.memory.ram()[0x17E00..0x18000], &image[512..1024]);

    // A later failure must set carry again after success cleared it.
    machine.cpu.ax = 0x0201;
    machine.floppy_images[0] = None;
    assert_guest_error(&mut machine, 0x80, "disk removed after successful read");
}

#[test]
fn boot_code_reads_a_sector_through_int13_then_executes_it() {
    // Explicit offsets distinguish one-head and two-head layouts at cylinder 1.
    for (image_type, image_len, cx, dx, sector_offset) in [
        (DiskType::Floppy180, 180 * 1024, 0x0101, 0x0000, 4608),
        (DiskType::Floppy360, 360 * 1024, 0x0001, 0x0100, 4608),
        (DiskType::Floppy360, 360 * 1024, 0x0101, 0x0000, 9216),
    ] {
        let mut image = vec![0; image_len];
        // MOV AX,0; MOV ES,AX; MOV BX,7E00h; MOV AX,0201h;
        // MOV CX,cylinder/sector; MOV DX,head/drive; INT 13h; JMP near 7E00h.
        let stage1 = [
            0xB8,
            0x00,
            0x00,
            0x8E,
            0xC0,
            0xBB,
            0x00,
            0x7E,
            0xB8,
            0x01,
            0x02,
            0xB9,
            cx as u8,
            (cx >> 8) as u8,
            0xBA,
            dx as u8,
            (dx >> 8) as u8,
            0xCD,
            0x13,
            0xE9,
            0xEA,
            0x01,
        ];
        image[..stage1.len()].copy_from_slice(&stage1);
        image[510..512].copy_from_slice(&[0x55, 0xAA]);
        image[sector_offset..sector_offset + 5].copy_from_slice(&[0xB8, 0xEF, 0xBE, 0xEB, 0xFE]); // MOV AX,BEEFh; spin.
        let expected_sector = image[sector_offset..sector_offset + 512].to_vec();
        let mut machine = machine_with_image(None);
        machine.cpu.flags = 0xF003; // Ensure the successful read clears stale CF.
        machine.load_boot_sector(&image).unwrap();
        machine.load_floppy_image(0, image.clone(), image_type, false);
        assert!(
            machine.memory.ram()[0x7E00..0x8000]
                .iter()
                .all(|&byte| byte == 0xCC),
            "the boot loader must not preload the requested sector"
        );

        // Fixed instruction counts keep the test bounded even if guest jumps break.
        for _ in 0..7 {
            step(&mut machine);
        }
        assert_eq!(
            (machine.cpu.segment_reg(SegmentReg::Cs), machine.cpu.ip),
            (0, 0x7C13)
        );
        assert_eq!(machine.cpu.ax, 1);
        assert_eq!(machine.cpu.flags, 0xF002);
        assert_eq!(&machine.memory.ram()[0x7E00..0x8000], &expected_sector);
        assert_eq!(&machine.memory.ram()[0x7C00..0x7E00], &image[..512]);
        assert_eq!(
            machine.cpu.sp, 0x0800,
            "hosted BIOS call does not enter a guest handler"
        );

        step(&mut machine);
        assert_eq!(
            (machine.cpu.segment_reg(SegmentReg::Cs), machine.cpu.ip),
            (0, 0x7E00)
        );
        step(&mut machine);
        assert_eq!(machine.cpu.ax, 0xBEEF);
        assert_eq!(machine.cpu.ip, 0x7E03);
        assert_eq!(&machine.floppy_images[0].as_ref().unwrap().bytes, &image);
    }
}
