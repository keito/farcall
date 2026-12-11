use crate::memory::{read_buffer, validate_buffer, write_buffer};

use super::{Memory, MemoryBus, MemoryError, MemoryView, PhysAddr, PhysicalMemory, RealModeAddr};

#[test]
fn mixed_region_reads_preserve_rom_priority_and_ram_gaps() {
    let mut memory = PhysicalMemory::new(0x2000);
    memory.ram_mut().fill(0xCC);
    memory.install_rom(
        vec![0x11, 0x22, 0x33, 0x44],
        vec![PhysAddr::from_24bit(0x1000)],
    );
    memory.install_rom(
        vec![0xA1, 0xA2, 0xA3, 0xA4],
        vec![PhysAddr::from_24bit(0x1002)],
    );

    let mut bus = MemoryBus::new(&mut memory, None);

    // The first ROM wins where the images overlap. The second image extends
    // beyond it, and RAM remains readable on both sides in the same block.
    assert_eq!(
        read_buffer(&mut bus, PhysAddr::from_24bit(0x0FFF), 8).unwrap(),
        [0xCC, 0x11, 0x22, 0x33, 0x44, 0xA3, 0xA4, 0xCC]
    );
}

#[test]
fn rom_aliases_use_relative_offsets_and_ignore_writes() {
    // Leave a full RAM region after the region containing ROM. The high-RAM
    // shortcut must not include the preceding ROM or allow writes beneath it.
    let mut memory = PhysicalMemory::new(0x4000);
    memory.ram_mut().fill(0xCC);
    let bytes = [0x11, 0x22, 0x33, 0x44];
    let bases = [0x1000, 0xFF0000];
    memory.install_rom(
        bytes.to_vec(),
        bases.into_iter().map(PhysAddr::from_24bit).collect(),
    );

    let mut bus = MemoryBus::new(&mut memory, None);

    // The low alias overrides RAM; the high alias works beyond installed RAM.
    for base in bases {
        let address = PhysAddr::from_24bit(base);
        assert_eq!(
            read_buffer(&mut bus, address, bytes.len()).unwrap(),
            bytes,
            "ROM alias at {base:06X}"
        );
        bus.write_byte(address, 0x99).unwrap();
        let destination = validate_buffer(&mut bus, address, bytes.len()).unwrap();
        write_buffer(destination, &[0x55, 0x66, 0x77, 0x88]).unwrap();
    }
    for base in bases {
        assert_eq!(
            read_buffer(&mut bus, PhysAddr::from_24bit(base), bytes.len()).unwrap(),
            bytes,
            "writes through either alias must leave the shared ROM image unchanged"
        );
    }
    assert_eq!(
        read_buffer(&mut bus, PhysAddr::from_24bit(0x0FFF), 6).unwrap(),
        [0xCC, 0x11, 0x22, 0x33, 0x44, 0xCC]
    );
    for address in [0xFEFFFF, 0xFF0004] {
        assert!(matches!(
            bus.read_byte(PhysAddr::from_24bit(address)),
            Err(MemoryError::OutOfBoundsAccess(_))
        ));
        assert!(matches!(
            bus.validate_write(PhysAddr::from_24bit(address)),
            Err(MemoryError::OutOfBoundsAccess(_))
        ));
        assert!(matches!(
            bus.write_byte(PhysAddr::from_24bit(address), 0x99),
            Err(MemoryError::OutOfBoundsAccess(_))
        ));
    }
    assert!(memory.ram().iter().all(|&byte| byte == 0xCC));

    // A single buffer may contain writable RAM on both sides of the ROM.
    let mut bus = MemoryBus::new(&mut memory, None);
    let destination = validate_buffer(&mut bus, PhysAddr::from_24bit(0x0FFF), 6).unwrap();
    write_buffer(destination, &[0xA5; 6]).unwrap();
    assert_eq!(
        read_buffer(&mut bus, PhysAddr::from_24bit(0x0FFF), 6).unwrap(),
        [0xA5, 0x11, 0x22, 0x33, 0x44, 0xA5]
    );
    let mut expected_ram = vec![0xCC; 0x4000];
    expected_ram[0x0FFF] = 0xA5;
    expected_ram[0x1004] = 0xA5;
    assert_eq!(memory.ram(), expected_ram);
}

#[test]
fn installing_rom_inside_cached_ram_updates_reads_and_ignores_writes() {
    let mut memory = PhysicalMemory::new(0x6000);
    memory.ram_mut().fill(0xCC);
    memory.install_rom(vec![0x11], vec![PhysAddr::from_24bit(0x1000)]);

    // The first ROM leaves this address inside the cached high-RAM range.
    let address = PhysAddr::from_24bit(0x3000);
    let ram_bytes = [0x55, 0x66, 0x77, 0x88];
    let mut bus = MemoryBus::new(&mut memory, None);
    let destination = validate_buffer(&mut bus, address, ram_bytes.len()).unwrap();
    write_buffer(destination, &ram_bytes).unwrap();
    assert_eq!(
        read_buffer(&mut bus, address, ram_bytes.len()).unwrap(),
        ram_bytes
    );
    let expected_ram = memory.ram().to_vec();

    // Installing ROM must exclude its region from the previously cached range.
    let rom_bytes = [0xA1, 0xA2, 0xA3, 0xA4];
    memory.install_rom(rom_bytes.to_vec(), vec![address]);
    let mut bus = MemoryBus::new(&mut memory, None);
    assert_eq!(
        read_buffer(&mut bus, address, rom_bytes.len()).unwrap(),
        rom_bytes
    );

    let destination = validate_buffer(&mut bus, address, rom_bytes.len()).unwrap();
    write_buffer(destination, &[0x99; 4]).unwrap();
    assert_eq!(
        read_buffer(&mut bus, address, rom_bytes.len()).unwrap(),
        rom_bytes
    );
    assert_eq!(memory.ram(), expected_ram);
}

#[test]
fn physical_address_addition_crosses_64k_and_wraps_only_at_20_bits() {
    for (segment, offset, increment, expected) in [
        (0x1234, 0x0005, 0, 0x12345),
        (0x1234, 0x0005, 3, 0x12348),
        (0x0000, 0xFFFF, 1, 0x10000), // No 16-bit wrap.
        (0x2000, 0xFFFF, 1, 0x30000), // Do not wrap back to segment base.
        (0x2FFF, 0x000F, 1, 0x30000), // Same physical start, different spelling.
        (0xFFFF, 0x000E, 1, 0xFFFFF),
        (0xFFFF, 0x000F, 0, 0xFFFFF),
        (0xFFFF, 0x000F, 1, 0x00000), // Actual bus boundary.
        (0xFFFF, 0x000E, 4, 0x00002),
        (0xFFFF, 0x000F, 0xFFFF, 0x0FFFE), // Largest accepted increment.
        (0xFFFF, 0xFFFF, 1, 0x0FFF0),      // Constructor already wrapped the start.
    ] {
        let address = RealModeAddr::new(segment, offset).to_physical_20bit();
        let original = address.as_usize();
        assert_eq!(
            address.wrapping_add(increment).as_usize(),
            expected,
            "{segment:04X}:{offset:04X} + {increment:04X}"
        );
        assert_eq!(
            address.as_usize(),
            original,
            "addition leaves its input intact"
        );
    }

    let last = RealModeAddr::new(0xFFFF, 0x000F).to_physical_20bit();
    assert_eq!(last.wrapping_add(1).wrapping_add(1).as_usize(), 1);
}

#[test]
fn read_buffer_wraps_at_the_20_bit_boundary() {
    let mut memory = vec![0xCC; 0x100000];
    memory[0xFFFFE] = 0x11;
    memory[0xFFFFF] = 0x22;
    memory[0] = 0x33;
    memory[1] = 0x44;
    for (offset, length, expected) in [
        (0x000E, 4, &[0x11, 0x22, 0x33, 0x44][..]),
        (0x000F, 1, &[0x22][..]), // Last byte is valid without reading another.
        (0x000F, 2, &[0x22, 0x33][..]),
        (0x0010, 2, &[0x33, 0x44][..]), // Starting address itself wraps.
    ] {
        let bytes = read_buffer(
            memory.as_mut_slice(),
            RealModeAddr::new(0xFFFF, offset).to_physical_20bit(),
            length,
        )
        .expect("physical address wrapping should succeed");
        assert_eq!(bytes, expected);
    }
}

#[test]
fn buffers_preserve_physical_wrapping_and_apply_a20_per_byte() {
    for (address, a20_enabled, positions) in [
        (
            PhysAddr::from_20bit(0xFFFFE),
            true,
            [0xFFFFE, 0xFFFFF, 0, 1],
        ),
        (
            PhysAddr::from_24bit(0xFFFFE),
            true,
            [0xFFFFE, 0xFFFFF, 0x100000, 0x100001],
        ),
        (
            PhysAddr::from_24bit(0x100000),
            true,
            [0x100000, 0x100001, 0x100002, 0x100003],
        ),
        (
            PhysAddr::from_24bit(0xFFFFFE),
            true,
            [0xFFFFFE, 0xFFFFFF, 0, 1],
        ),
        // The 1 MiB boundary aliases to zero with A20 disabled.
        (
            PhysAddr::from_24bit(0xFFFFE),
            false,
            [0xFFFFE, 0xFFFFF, 0, 1],
        ),
        // Increment the CPU address before mapping each byte. Incrementing
        // the mapped FFFFFh address would incorrectly reach 100000h next.
        (
            PhysAddr::from_24bit(0x1FFFFF),
            false,
            [0xFFFFF, 0x200000, 0x200001, 0x200002],
        ),
        // Clearing A20 preserves A21 and all higher address bits.
        (
            PhysAddr::from_24bit(0x300000),
            false,
            [0x200000, 0x200001, 0x200002, 0x200003],
        ),
    ] {
        let mut memory = PhysicalMemory::new(0x1000000);
        memory.ram_mut().fill(0xCC);
        for (position, value) in positions.into_iter().zip([0x11, 0x22, 0x33, 0x44]) {
            memory.ram_mut()[position] = value;
        }
        let mut expected = memory.ram().to_vec();
        for (position, value) in positions.into_iter().zip([0x55, 0x66, 0x77, 0x88]) {
            expected[position] = value;
        }
        let mut view = MemoryView::new(&mut memory, a20_enabled, None);
        assert_eq!(
            read_buffer(&mut view, address, 4).unwrap(),
            [0x11, 0x22, 0x33, 0x44],
            "A20 enabled={a20_enabled}, address={address:X}"
        );
        let destination = validate_buffer(&mut view, address, 4).unwrap();
        write_buffer(destination, &[0x55, 0x66, 0x77, 0x88]).unwrap();
        assert!(
            memory.ram() == expected,
            "buffer writes must use the same A20 mapping and physical wrapping as reads"
        );
    }

    // A host slice ending above 1 MiB is not a physical wrap boundary.
    let mut memory = vec![0xCC; 0x100001];
    assert!(matches!(
        validate_buffer(memory.as_mut_slice(), PhysAddr::from_24bit(0x100000), 2),
        Err(MemoryError::OutOfBoundsAccess(_))
    ));
}

#[test]
fn buffer_write_validation_uses_a20_mapping_before_checking_ram_bounds() {
    for a20_enabled in [false, true] {
        let mut memory = PhysicalMemory::new(0x100000);
        memory.ram_mut().fill(0xCC);
        let mut view = MemoryView::new(&mut memory, a20_enabled, None);
        let address = PhysAddr::from_24bit(0xFFFFF);
        if a20_enabled {
            assert!(matches!(
                validate_buffer(&mut view, address, 2),
                Err(MemoryError::OutOfBoundsAccess(_))
            ));
            assert!(memory.ram().iter().all(|&byte| byte == 0xCC));
        } else {
            // The second CPU address is outside RAM, but its mapped address
            // is zero and must be accepted by both validation and writing.
            let destination = validate_buffer(&mut view, address, 2).unwrap();
            write_buffer(destination, &[0x12, 0x34]).unwrap();
            assert_eq!(memory.ram()[0xFFFFF], 0x12);
            assert_eq!(memory.ram()[0], 0x34);
            assert!(memory.ram()[1..0xFFFFF].iter().all(|&byte| byte == 0xCC));
        }
    }
}

#[test]
fn read_buffer_with_zero_length_does_not_access_memory() {
    for memory in [&mut [][..], &mut [0xAA][..]] {
        for address in [RealModeAddr::new(0, 0), RealModeAddr::new(0xFFFF, 0x000F)] {
            assert!(
                read_buffer(memory, address.to_physical_20bit(), 0)
                    .unwrap()
                    .is_empty()
            );
        }
    }
}

#[test]
fn read_buffer_returns_a_bounds_error_instead_of_wrapping_at_the_slice_end() {
    for (memory, segment, offset, length) in [
        (&mut [][..], 0, 0, 1),
        (&mut [0xAA, 0xBB][..], 0, 2, 1), // First byte is already outside memory.
        (&mut [0xAA, 0xBB][..], 0, 1, 2), // Failure after reading one valid byte.
        (&mut [0xAA, 0xBB][..], 0, 0, 3),
        (&mut [0xAA, 0xBB][..], 0x1000, 0, 1), // Offset fits, physical address doesn't.
    ] {
        let result = read_buffer(
            memory,
            RealModeAddr::new(segment, offset).to_physical_20bit(),
            length,
        );
        assert!(
            matches!(result, Err(MemoryError::OutOfBoundsAccess(_))),
            "memory length={}, segment={segment:04X}, offset={offset:04X}, length={length}",
            memory.len()
        );
    }
}
