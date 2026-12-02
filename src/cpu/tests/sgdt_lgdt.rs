use super::{Cpu, CpuError, CpuModel, CpuStepResult, MemoryError};
use crate::registers::SegmentReg;

// 286 SGDT (0F 01 /0) and LGDT (0F 01 /2), in real mode.
// The six-byte operand is limit16, base24, and one extra byte. LGDT ignores
// that byte; SGDT writes FFh on a 286 (later processors differ).
// Intel 286 manual, B-65 and B-101:
// https://bitsavers.trailing-edge.com/components/intel/80286/210498-005_80286_and_80287_Programmers_Reference_Manual_1987.pdf
// Intel SDM Vol. 2B, SGDT, IA-32 Architecture Compatibility:
// https://www.intel.com/content/dam/www/public/us/en/documents/manuals/64-ia-32-architectures-software-developer-vol-2b-manual.pdf
// Segment-crossing operands and partial SGDT writes on a segment fault are
// deliberately untested until their real-mode behavior on a 286 is verified.

fn registers(cpu: &Cpu) -> [u16; 12] {
    [
        cpu.ax,
        cpu.cx,
        cpu.dx,
        cpu.bx,
        cpu.sp,
        cpu.bp,
        cpu.si,
        cpu.di,
        cpu.segment_reg(SegmentReg::Cs),
        cpu.segment_reg(SegmentReg::Ds),
        cpu.segment_reg(SegmentReg::Es),
        cpu.segment_reg(SegmentReg::Ss),
    ]
}

fn gdtr(cpu: &Cpu) -> (u32, u16) {
    (cpu.gdtr.base, cpu.gdtr.limit)
}

fn setup(instruction: &[u8]) -> (Cpu, Vec<u8>) {
    let mut cpu = Cpu::new(CpuModel::I80286, 0);
    [
        cpu.ax, cpu.cx, cpu.dx, cpu.bx, cpu.sp, cpu.bp, cpu.si, cpu.di,
    ] = [
        0xA55A, 0x2345, 0x3456, 0x0200, 0x0800, 0x0400, 0x0010, 0x0020,
    ];
    cpu.set_real_mode_segment(SegmentReg::Cs, 0x1000);
    cpu.set_real_mode_segment(SegmentReg::Ds, 0x2000);
    cpu.set_real_mode_segment(SegmentReg::Es, 0x4000);
    cpu.set_real_mode_segment(SegmentReg::Ss, 0x3000);
    cpu.ip = 0x0100;
    cpu.msw = 0xFFFE; // PE=0; MP, EM, and TS must be preserved.
    cpu.flags = 0x0FD7;
    cpu.gdtr.base = 0x123456;
    cpu.gdtr.limit = 0x007F;
    let mut memory = vec![0xCC; 0x60000];
    memory[0x10100..0x10100 + instruction.len()].copy_from_slice(instruction);
    (cpu, memory)
}

fn step(cpu: &mut Cpu, memory: &mut [u8]) {
    assert!(matches!(cpu.step(memory).unwrap(), CpuStepResult::Continue));
}

#[test]
fn i286_sgdt_stores_little_endian_limit_and_24_bit_base_with_ff_sixth_byte() {
    let cases = [
        (0x000000, 0x0000, [0x00, 0x00, 0x00, 0x00, 0x00, 0xFF]),
        (0x123456, 0x007F, [0x7F, 0x00, 0x56, 0x34, 0x12, 0xFF]),
        (0x100000, 0x8000, [0x00, 0x80, 0x00, 0x00, 0x10, 0xFF]),
        (0x800000, 0x0001, [0x01, 0x00, 0x00, 0x00, 0x80, 0xFF]),
        (0xFFFFFF, 0xFFFF, [0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]),
    ];
    for (base, limit, bytes) in cases {
        for flags in [0x0002, 0x0FD7] {
            let (mut cpu, mut memory) = setup(&[0x0F, 0x01, 0x06, 0x01, 0x02]);
            cpu.gdtr.base = base;
            cpu.gdtr.limit = limit;
            cpu.flags = flags;
            let saved = registers(&cpu);
            let mut expected_memory = memory.clone();
            expected_memory[0x20201..0x20207].copy_from_slice(&bytes);

            step(&mut cpu, &mut memory);

            assert_eq!(gdtr(&cpu), (base, limit));
            assert_eq!(registers(&cpu), saved);
            assert_eq!(cpu.ip, 0x0105);
            assert_eq!(cpu.flags, flags);
            assert_eq!(cpu.msw, 0xFFFE);
            assert!(memory == expected_memory, "store exactly six bytes");
        }
    }
}

#[test]
fn i286_lgdt_loads_24_bit_base_and_limit_and_ignores_every_sixth_byte_value() {
    let cases = [
        ([0x00, 0x00, 0x00, 0x00, 0x00], 0x000000, 0x0000),
        ([0x7F, 0x00, 0x56, 0x34, 0x12], 0x123456, 0x007F),
        ([0x00, 0x80, 0x00, 0x00, 0x10], 0x100000, 0x8000),
        ([0x01, 0x00, 0x00, 0x00, 0x80], 0x800000, 0x0001),
        ([0xFF, 0xFF, 0xFF, 0xFF, 0xFF], 0xFFFFFF, 0xFFFF),
    ];
    for (bytes, base, limit) in cases {
        for ignored in 0..=255 {
            let (mut cpu, mut memory) = setup(&[0x0F, 0x01, 0x16, 0x01, 0x02]);
            // Start with different state, including a different high base byte.
            cpu.gdtr.base = 0xABCDEF;
            cpu.gdtr.limit = 0xABCD;
            cpu.flags = if ignored & 1 == 0 { 0x0002 } else { 0x0FD7 };
            let flags = cpu.flags;
            memory[0x20201..0x20206].copy_from_slice(&bytes);
            memory[0x20206] = ignored;
            let saved = registers(&cpu);
            let original_memory = memory.clone();

            step(&mut cpu, &mut memory);

            assert_eq!(gdtr(&cpu), (base, limit), "sixth byte={ignored:02X}");
            assert_eq!(registers(&cpu), saved);
            assert_eq!(cpu.ip, 0x0105);
            assert_eq!(cpu.flags, flags);
            assert_eq!(cpu.msw, 0xFFFE);
            assert!(memory == original_memory, "LGDT must not write its operand");
            // A base beyond allocated RAM is valid: LGDT loads the address,
            // without reading a descriptor from the table it points to.
        }
    }
}

fn check_addressing(load: bool) {
    // ModR/M without the operation field, displacement, offset, default SS.
    // Literal offsets correspond to the registers in setup().
    let forms: &[(u8, &[u8], u16, bool)] = &[
        (0x00, &[], 0x0210, false),
        (0x01, &[], 0x0220, false),
        (0x02, &[], 0x0410, true),
        (0x03, &[], 0x0420, true),
        (0x04, &[], 0x0010, false),
        (0x05, &[], 0x0020, false),
        (0x06, &[0x00, 0x03], 0x0300, false),
        (0x07, &[], 0x0200, false),
        (0x40, &[0xF0], 0x0200, false),
        (0x41, &[0xF0], 0x0210, false),
        (0x42, &[0xF0], 0x0400, true),
        (0x43, &[0xF0], 0x0410, true),
        (0x44, &[0xF0], 0x0000, false),
        (0x45, &[0xF0], 0x0010, false),
        (0x46, &[0xF0], 0x03F0, true),
        (0x47, &[0xF0], 0x01F0, false),
        (0x80, &[0x34, 0x12], 0x1444, false),
        (0x81, &[0x34, 0x12], 0x1454, false),
        (0x82, &[0x34, 0x12], 0x1644, true),
        (0x83, &[0x34, 0x12], 0x1654, true),
        (0x84, &[0x34, 0x12], 0x1244, false),
        (0x85, &[0x34, 0x12], 0x1254, false),
        (0x86, &[0x34, 0x12], 0x1634, true),
        (0x87, &[0x34, 0x12], 0x1434, false),
        (0x86, &[0x00, 0xFC], 0x0000, true), // Effective address wraps to zero.
    ];
    let prefixes: &[(&[u8], Option<usize>)] = &[
        (&[], None),
        (&[0x26], Some(0x40000)),
        (&[0x2E], Some(0x10000)),
        (&[0x36], Some(0x30000)),
        (&[0x3E], Some(0x20000)),
        (&[0x26, 0x2E, 0x36, 0x3E], Some(0x20000)),
        (&[0x3E, 0x36, 0x2E, 0x26], Some(0x40000)),
    ];
    for &(form, displacement, offset, default_ss) in forms {
        for &(prefix, segment_base) in prefixes {
            let instruction: Vec<u8> = prefix
                .iter()
                .copied()
                .chain([0x0F, 0x01, form | if load { 0x10 } else { 0 }])
                .chain(displacement.iter().copied())
                .collect();
            let (mut cpu, mut memory) = setup(&instruction);
            let address = segment_base.unwrap_or(if default_ss { 0x30000 } else { 0x20000 })
                + usize::from(offset);
            if load {
                memory[address..address + 6].copy_from_slice(&[0xAB, 0x89, 0xEF, 0xCD, 0xAB, 0x42]);
            }
            let saved = registers(&cpu);
            let mut expected_memory = memory.clone();
            if !load {
                expected_memory[address..address + 6]
                    .copy_from_slice(&[0x7F, 0x00, 0x56, 0x34, 0x12, 0xFF]);
            }

            step(&mut cpu, &mut memory);

            assert_eq!(registers(&cpu), saved);
            assert_eq!(cpu.ip, 0x0100 + instruction.len() as u16);
            assert_eq!(cpu.flags, 0x0FD7);
            assert_eq!(cpu.msw, 0xFFFE);
            assert_eq!(
                gdtr(&cpu),
                if load {
                    (0xABCDEF, 0x89AB)
                } else {
                    (0x123456, 0x007F)
                }
            );
            assert!(
                memory == expected_memory,
                "form={form:02X}, prefixes={prefix:02X?}"
            );
        }
    }
}

#[test]
fn i286_sgdt_addressing_modes_and_segment_overrides() {
    check_addressing(false);
}

#[test]
fn i286_lgdt_addressing_modes_and_segment_overrides() {
    check_addressing(true);
}

fn check_valid_offsets(load: bool) {
    for offset in [
        0x0000u16, 0x0001, 0x0FFF, 0x1000, 0xFFF7, 0xFFF8, 0xFFF9, 0xFFFA,
    ] {
        let [low, high] = offset.to_le_bytes();
        let (mut cpu, mut memory) = setup(&[0x0F, 0x01, if load { 0x16 } else { 0x06 }, low, high]);
        let address = 0x20000 + usize::from(offset);
        if load {
            memory[address..address + 6].copy_from_slice(&[0xAB, 0x89, 0xEF, 0xCD, 0xAB, 0x42]);
        }
        let saved = registers(&cpu);
        let mut expected_memory = memory.clone();
        if !load {
            expected_memory[address..address + 6]
                .copy_from_slice(&[0x7F, 0x00, 0x56, 0x34, 0x12, 0xFF]);
        }

        assert!(
            matches!(cpu.step(&mut memory).unwrap(), CpuStepResult::Continue),
            "valid offset {offset:04X}"
        );

        assert_eq!(registers(&cpu), saved);
        assert_eq!(cpu.ip, 0x0105);
        assert_eq!(cpu.flags, 0x0FD7);
        assert_eq!(cpu.msw, 0xFFFE);
        assert_eq!(
            gdtr(&cpu),
            if load {
                (0xABCDEF, 0x89AB)
            } else {
                (0x123456, 0x007F)
            }
        );
        assert!(memory == expected_memory);
    }
}

#[test]
fn i286_sgdt_accepts_unaligned_six_byte_operands_that_fit_in_the_segment() {
    check_valid_offsets(false);
}

#[test]
fn i286_lgdt_accepts_unaligned_six_byte_operands_that_fit_in_the_segment() {
    check_valid_offsets(true);
}

#[test]
fn i286_sgdt_and_lgdt_reject_all_register_operands_with_restartable_ud() {
    for operation in [0x00, 0x10] {
        for register in 0..8 {
            for prefixes in [&[][..], &[0x26], &[0x2E], &[0x36], &[0x3E], &[0x26, 0x3E]] {
                let instruction: Vec<u8> = prefixes
                    .iter()
                    .copied()
                    .chain([0x0F, 0x01, 0xC0 | operation | register])
                    .collect();
                let (mut cpu, mut memory) = setup(&instruction);
                // Neither an extra displacement nor an addressed data byte exists.
                memory.truncate(0x10100 + instruction.len());
                let saved = registers(&cpu);
                let original_memory = memory.clone();

                assert!(matches!(
                    cpu.step(&mut memory).unwrap(),
                    CpuStepResult::Interrupt { vector: 6, .. }
                ));

                assert_eq!(cpu.ip, 0x0100);
                assert_eq!(registers(&cpu), saved);
                assert_eq!(cpu.flags, 0x0FD7);
                assert_eq!(cpu.msw, 0xFFFE);
                assert_eq!(gdtr(&cpu), (0x123456, 0x007F));
                assert!(memory == original_memory);
            }
        }
    }
}

#[test]
fn i286_sgdt_and_lgdt_truncated_operands_report_host_memory_errors() {
    for load in [false, true] {
        // LGDT needs the first five bytes; do not require it to access the
        // ignored sixth byte. SGDT must store all six bytes on success.
        let required = if load { 5 } else { 6 };
        for available in 0..required {
            let (mut cpu, _) = setup(&[]);
            cpu.set_real_mode_segment(SegmentReg::Cs, 0);
            cpu.set_real_mode_segment(SegmentReg::Ds, 0);
            cpu.set_real_mode_segment(SegmentReg::Es, 0);
            cpu.set_real_mode_segment(SegmentReg::Ss, 0);
            cpu.ip = 0;
            let mut memory = vec![0xCC; 0x0200 + available];
            memory[..5].copy_from_slice(&[0x0F, 0x01, if load { 0x16 } else { 0x06 }, 0x00, 0x02]);
            let original_memory = memory.clone();

            assert!(matches!(
                cpu.step(&mut memory),
                Err(CpuError::MemoryError(MemoryError::OutOfBoundsAccess(_)))
            ));

            if load {
                assert!(memory == original_memory, "LGDT must not write memory");
            }
            // A short host RAM slice is not an architectural segment fault.
            // Do not require IP/GDTR rollback or atomic SGDT stores on error.
        }
    }
}

#[test]
fn i286_sgdt_and_lgdt_consume_exact_opcode_modrm_and_displacement_bytes() {
    for operation in [0x00, 0x10] {
        for operand in [
            &[0x04][..],
            &[0x06, 0x00, 0x02],
            &[0x46, 0xF0],
            &[0x86, 0xF0, 0xFF],
        ] {
            for prefix in [None, Some(0x3E)] {
                let instruction: Vec<u8> = prefix
                    .into_iter()
                    .chain([0x0F, 0x01, operand[0] | operation])
                    .chain(operand[1..].iter().copied())
                    .collect();
                let (mut cpu, _) = setup(&[]);
                cpu.set_real_mode_segment(SegmentReg::Cs, 0);
                cpu.set_real_mode_segment(SegmentReg::Ds, 0);
                cpu.set_real_mode_segment(SegmentReg::Es, 0);
                cpu.set_real_mode_segment(SegmentReg::Ss, 0);
                cpu.si = 0x0200;
                cpu.bp = 0x0210;
                cpu.ip = 0x4000 - instruction.len() as u16;
                let mut memory = vec![0xCC; 0x4000];
                memory[usize::from(cpu.ip)..].copy_from_slice(&instruction);
                memory[0x0200..0x0206].copy_from_slice(&[0xAB, 0x89, 0xEF, 0xCD, 0xAB, 0x42]);
                let saved = registers(&cpu);
                let mut expected_memory = memory.clone();
                if operation == 0 {
                    expected_memory[0x0200..0x0206]
                        .copy_from_slice(&[0x7F, 0x00, 0x56, 0x34, 0x12, 0xFF]);
                }

                step(&mut cpu, &mut memory);

                assert_eq!(cpu.ip, 0x4000);
                assert_eq!(registers(&cpu), saved);
                assert_eq!(cpu.flags, 0x0FD7);
                assert_eq!(cpu.msw, 0xFFFE);
                assert_eq!(
                    gdtr(&cpu),
                    if operation == 0 {
                        (0x123456, 0x007F)
                    } else {
                        (0xABCDEF, 0x89AB)
                    }
                );
                assert!(memory == expected_memory);
            }
        }
    }
}

#[test]
fn i286_lgdt_then_sgdt_round_trip_replaces_the_ignored_byte_with_ff() {
    let (mut cpu, mut memory) = setup(&[
        0x0F, 0x01, 0x16, 0x00, 0x02, // LGDT DS:[0200h].
        0x26, 0x0F, 0x01, 0x06, 0x01, 0x03, // SGDT ES:[0301h].
        0x90,
    ]);
    memory[0x20200..0x20206].copy_from_slice(&[0xCD, 0xAB, 0x21, 0x43, 0xF5, 0x7E]);
    let saved = registers(&cpu);
    let mut expected_memory = memory.clone();

    step(&mut cpu, &mut memory);
    assert_eq!(cpu.ip, 0x0105);
    assert_eq!(gdtr(&cpu), (0xF54321, 0xABCD));
    assert!(memory == expected_memory);

    step(&mut cpu, &mut memory);
    expected_memory[0x40301..0x40307].copy_from_slice(&[0xCD, 0xAB, 0x21, 0x43, 0xF5, 0xFF]);
    assert_eq!(cpu.ip, 0x010B);
    assert!(memory == expected_memory);

    step(&mut cpu, &mut memory); // No displacement or immediate swallowed NOP.
    assert_eq!(cpu.ip, 0x010C);
    assert_eq!(registers(&cpu), saved);
    assert_eq!(gdtr(&cpu), (0xF54321, 0xABCD));
    assert_eq!(cpu.flags, 0x0FD7);
    assert_eq!(cpu.msw, 0xFFFE);
    assert!(memory == expected_memory);
}

#[test]
fn i286_sgdt_and_lgdt_register_operand_ud_entry_and_iret_preserve_the_restart_address() {
    for operation in [0x00, 0x10] {
        let (mut cpu, mut memory) = setup(&[0x26, 0x3E, 0x0F, 0x01, 0xC0 | operation]);
        let saved = registers(&cpu);
        memory[6 * 4..6 * 4 + 4].copy_from_slice(&[0x00, 0x04, 0x00, 0x50]);
        memory[0x50400] = 0xCF; // IRET.
        let mut expected_memory = memory.clone();

        assert!(matches!(
            cpu.step(&mut memory).unwrap(),
            CpuStepResult::Interrupt { vector: 6, .. }
        ));
        assert_eq!(cpu.ip, 0x0100);
        assert_eq!(registers(&cpu), saved);
        assert_eq!(gdtr(&cpu), (0x123456, 0x007F));
        assert!(memory == expected_memory);

        cpu.enter_interrupt(&mut memory, 6, cpu.ip).unwrap();
        // Real-mode exception frame is IP, CS, FLAGS, with no error word.
        expected_memory[0x307FA..0x30800].copy_from_slice(&[0x00, 0x01, 0x00, 0x10, 0xD7, 0x0F]);
        assert_eq!(
            (cpu.segment_reg(SegmentReg::Cs), cpu.ip, cpu.sp),
            (0x5000, 0x0400, 0x07FA)
        );
        assert_eq!(cpu.flags, 0x0CD7);
        assert!(memory == expected_memory);

        step(&mut cpu, &mut memory);
        assert_eq!(registers(&cpu), saved);
        assert_eq!(cpu.ip, 0x0100);
        assert_eq!(cpu.flags, 0x0FD7);
        assert_eq!(cpu.msw, 0xFFFE);
        assert_eq!(gdtr(&cpu), (0x123456, 0x007F));
        assert!(memory == expected_memory);
    }
}
