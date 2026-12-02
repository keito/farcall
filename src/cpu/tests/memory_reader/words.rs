use super::{
    Cpu, CpuError, CpuModel, MemoryAccess, MemoryError, SegmentReg, SegmentState,
    assert_access_fault, install,
};

// Intel 80286/80287 PRM (1987), PDF page 215 (printed B-7): a word at
// FFFFh has its second byte at 10000h, exceeding the segment limit.
// PDF page 139 (printed 7-13): expand-down offsets range from limit+1 to FFFFh.
// https://bitsavers.trailing-edge.com/components/intel/80286/210498-005_80286_and_80287_Programmers_Reference_Manual_1987.pdf
// These exercise the reader's internal fault contract, independently of guest
// exception delivery. All 286 physical addresses remain below 1 MiB.

#[test]
fn word_reads_use_each_cached_base_and_decode_both_bytes_little_endian() {
    let mut cpu = Cpu::new(CpuModel::I80286, 0);
    cpu.ax = 0xA55A;
    cpu.ip = 0x1357;
    cpu.sp = 0x0800;
    cpu.flags = 0x0FD7;
    let mut memory = vec![0xCC; 0x60000];
    for (segment, base) in [
        (SegmentReg::Cs, 0x10000),
        (SegmentReg::Ds, 0x20003),
        (SegmentReg::Es, 0x30007),
        (SegmentReg::Ss, 0x4000F),
    ] {
        install(&mut cpu, segment, base, 0xFFFF, 0x93);
        for offset in [0x0000u16, 0x0001, 0x000F, 0x00FF, 0xFFFE] {
            for (bytes, expected) in [
                ([0x00, 0x00], 0x0000),
                ([0xFF, 0x00], 0x00FF),
                ([0x00, 0xFF], 0xFF00),
                ([0x34, 0x12], 0x1234),
                ([0x01, 0x80], 0x8001),
                ([0xFF, 0xFF], 0xFFFF),
            ] {
                let address = base as usize + usize::from(offset);
                memory[address..address + 2].copy_from_slice(&bytes);

                assert_eq!(
                    cpu.read_memory::<u16>(&memory, MemoryAccess::Read, segment, offset)
                        .unwrap(),
                    expected,
                    "cached base={base:06X}, offset={offset:04X}, bytes={bytes:02X?}"
                );
                assert_eq!(cpu.segment_reg(segment), 0x0028);
                assert_eq!(memory[address..address + 2], bytes);
            }
        }
    }
    assert_eq!(
        (cpu.ax, cpu.ip, cpu.sp, cpu.flags),
        (0xA55A, 0x1357, 0x0800, 0x0FD7)
    );
}

#[test]
fn i8088_word_reads_wrap_segment_offsets_and_the_physical_bus_independently() {
    // Addresses are literal expectations, independent of the address helpers.
    // CC at every other byte distinguishes offset wrapping from simply
    // incrementing the first physical address.
    for (segment, offset, low_address, high_address) in [
        (0x0000, 0xFFFF, 0x0FFFF, 0x00000), // Offset wrap at base zero.
        (0x1000, 0xFFFF, 0x1FFFF, 0x10000), // Return to this segment's base.
        (0x1000, 0xFFFE, 0x1FFFE, 0x1FFFF), // Last word that needs no offset wrap.
        (0xFFFF, 0x000F, 0xFFFFF, 0x00000), // Bus wrap between the two bytes.
        (0xFFFF, 0x0010, 0x00000, 0x00001), // Both bytes after bus wrap.
        (0xFFFF, 0xFFFF, 0x0FFEF, 0xFFFF0), // Bus and offset wrapping together.
    ] {
        let mut cpu = Cpu::new(CpuModel::I8088, 0);
        cpu.set_real_mode_segment(SegmentReg::Ds, segment);
        let mut memory = vec![0xCC; 0x100000];
        memory[low_address] = 0x34;
        memory[high_address] = 0x12;

        assert_eq!(
            cpu.read_memory::<u16>(&memory, MemoryAccess::Read, SegmentReg::Ds, offset)
                .unwrap(),
            0x1234,
            "DS={segment:04X}, offset={offset:04X}"
        );
        assert_eq!(cpu.segment_reg(SegmentReg::Ds), segment);
    }
}

#[test]
fn i286_expand_up_word_reads_require_both_bytes_within_the_inclusive_limit() {
    let memory = vec![0xA5; 0x20000];
    for (segment, access) in [
        (SegmentReg::Ds, 0x90), // Read-only data permits reads.
        (SegmentReg::Ss, 0x92),
        (SegmentReg::Cs, 0x9A),
        (SegmentReg::Cs, 0x9E), // Conforming code must not use expand-down rules.
    ] {
        for (limit, offset, allowed) in [
            (0x0000, 0x0000, false),
            (0x0001, 0x0000, true),
            (0x0001, 0x0001, false),
            (0x7FFF, 0x7FFE, true),
            (0x7FFF, 0x7FFF, false),
            (0xFFFE, 0xFFFD, true),
            (0xFFFE, 0xFFFE, false),
            (0xFFFF, 0xFFFE, true),
            (0xFFFF, 0xFFFF, false),
        ] {
            let mut cpu = Cpu::new(CpuModel::I80286, 0);
            install(&mut cpu, segment, 0x10000, limit, access);
            let result = cpu.read_memory::<u16>(&memory, MemoryAccess::Read, segment, offset);

            if allowed {
                assert_eq!(
                    result.unwrap(),
                    0xA5A5,
                    "limit={limit:04X}, offset={offset:04X}"
                );
            } else {
                assert_access_fault(result);
            }
        }
    }
}

#[test]
fn i286_expand_down_word_reads_stay_above_the_limit_and_below_10000() {
    let memory = vec![0xA5; 0x20000];
    for (segment, access) in [
        (SegmentReg::Ds, 0x94),
        (SegmentReg::Es, 0x95),
        (SegmentReg::Ds, 0x96),
        (SegmentReg::Ss, 0x96),
        (SegmentReg::Ss, 0x97),
    ] {
        for (limit, offset, allowed) in [
            (0x0000, 0x0000, false),
            (0x0000, 0x0001, true),
            (0x7FFF, 0x7FFF, false),
            (0x7FFF, 0x8000, true),
            (0x7FFF, 0xFFFE, true),
            (0x7FFF, 0xFFFF, false),
            (0xFFFD, 0xFFFD, false),
            (0xFFFD, 0xFFFE, true),
            (0xFFFD, 0xFFFF, false),
            (0xFFFE, 0xFFFE, false),
            (0xFFFE, 0xFFFF, false), // One valid byte cannot hold a word.
            (0xFFFF, 0xFFFE, false),
            (0xFFFF, 0xFFFF, false), // No valid offsets at all.
        ] {
            let mut cpu = Cpu::new(CpuModel::I80286, 0);
            install(&mut cpu, segment, 0x10000, limit, access);
            let result = cpu.read_memory::<u16>(&memory, MemoryAccess::Read, segment, offset);

            if allowed {
                assert_eq!(
                    result.unwrap(),
                    0xA5A5,
                    "limit={limit:04X}, offset={offset:04X}"
                );
            } else {
                assert_access_fault(result);
            }
        }
    }
}

#[test]
fn i286_word_reads_validate_the_entire_operand_before_touching_backing_memory() {
    for (limit, offset, access) in [
        (0x0001, 0x0001, 0x92), // Only the second byte exceeds this limit.
        (0xFFFF, 0xFFFF, 0x92), // Expand-up word crosses the segment end.
        (0x7FFF, 0xFFFF, 0x96), // Expand-down word crosses the segment end.
        (0xFFFE, 0xFFFF, 0x96), // Expand-down segment holds only one byte.
        (0x7FFF, 0x7FFF, 0x96), // First byte invalid, second byte above the limit.
        (0xFFFF, 0x0010, 0x98), // Execute-only code cannot be read as data.
    ] {
        let mut cpu = Cpu::new(CpuModel::I80286, 0);
        install(&mut cpu, SegmentReg::Ds, 0x10000, limit, access);

        // Empty RAM distinguishes a segment fault from a backing-memory error,
        // even when the first byte's offset is inside the segment.
        assert_access_fault(cpu.read_memory::<u16>(
            &[],
            MemoryAccess::Read,
            SegmentReg::Ds,
            offset,
        ));
    }
    for selector in 0..=3 {
        let mut cpu = Cpu::new(CpuModel::I80286, 0);
        cpu.ds = SegmentState::from_null_segment(selector);
        cpu.es = SegmentState::from_null_segment(selector);
        for segment in [SegmentReg::Ds, SegmentReg::Es] {
            assert_access_fault(cpu.read_memory::<u16>(&[], MemoryAccess::Read, segment, 0));
        }
    }
}

#[test]
fn word_reads_require_two_backing_bytes_but_do_not_read_a_third() {
    for model in [CpuModel::I8088, CpuModel::I80286] {
        let mut cpu = Cpu::new(model, 0);
        cpu.set_real_mode_segment(SegmentReg::Ds, 0x0001); // Base 0010h.
        let mut memory = vec![0xCC; 0x22];
        memory[0x20..0x22].copy_from_slice(&[0x34, 0x12]);
        for available in [0x20, 0x21] {
            assert!(matches!(
                cpu.read_memory::<u16>(
                    &memory[..available],
                    MemoryAccess::Read,
                    SegmentReg::Ds,
                    0x10
                ),
                Err(CpuError::MemoryError(MemoryError::OutOfBoundsAccess(_)))
            ));
        }

        assert_eq!(
            cpu.read_memory::<u16>(&memory, MemoryAccess::Read, SegmentReg::Ds, 0x10)
                .unwrap(),
            0x1234,
            "the high byte is the last available byte in RAM"
        );
    }
}
