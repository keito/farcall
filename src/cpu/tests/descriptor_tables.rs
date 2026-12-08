use super::super::DescriptorTableRegister;
use super::support::{registers, step as cpu_step};
use super::{Cpu, CpuError, CpuFault, CpuModel, CpuStepResult, MemoryError};
use crate::registers::SegmentReg;

// 286 SGDT/LGDT and SIDT/LIDT use limit16, base24, then an extra byte.
// Loads ignore that byte; stores write FFh (later processors differ).
// Intel 286 manual, B-65 and B-101:
// https://bitsavers.trailing-edge.com/components/intel/80286/210498-005_80286_and_80287_Programmers_Reference_Manual_1987.pdf
// Segment-crossing operands and partial stores on a segment fault remain
// outside these real-mode tests until verified against 286 hardware.

#[derive(Clone, Copy, Debug)]
enum Table {
    Gdt,
    Idt,
}

impl Table {
    fn operation(self, load: bool) -> u8 {
        (match self {
            Self::Gdt => 0,
            Self::Idt => 8,
        }) | if load { 0x10 } else { 0 }
    }

    fn get(self, cpu: &Cpu) -> (u32, u16) {
        let register = match self {
            Self::Gdt => &cpu.gdtr,
            Self::Idt => &cpu.idtr,
        };
        (register.base, register.limit)
    }

    fn register_mut(self, cpu: &mut Cpu) -> &mut DescriptorTableRegister {
        match self {
            Self::Gdt => &mut cpu.gdtr,
            Self::Idt => &mut cpu.idtr,
        }
    }

    fn other(self) -> Self {
        match self {
            Self::Gdt => Self::Idt,
            Self::Idt => Self::Gdt,
        }
    }
}

#[track_caller]
fn step(table: Table, cpu: &mut Cpu, memory: &mut [u8]) {
    cpu_step(cpu, memory);
    assert_eq!(
        table.other().get(cpu),
        (0x654321, 0x4567),
        "unselected table"
    );
}

fn setup(table: Table, instruction: &[u8]) -> (Cpu, Vec<u8>) {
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
    // Distinct table contents catch accidentally modifying the other register.
    cpu.gdtr.base = 0x654321;
    cpu.gdtr.limit = 0x4567;
    cpu.idtr.base = 0x654321;
    cpu.idtr.limit = 0x4567;
    table.register_mut(&mut cpu).base = 0x123456;
    table.register_mut(&mut cpu).limit = 0x007F;
    let mut memory = vec![0xCC; 0x60000];
    memory[0x10100..0x10100 + instruction.len()].copy_from_slice(instruction);
    (cpu, memory)
}

fn check_stores_little_endian_limit_and_24_bit_base_with_ff_sixth_byte(table: Table) {
    let cases = [
        (0x000000, 0x0000, [0x00, 0x00, 0x00, 0x00, 0x00, 0xFF]),
        (0x123456, 0x007F, [0x7F, 0x00, 0x56, 0x34, 0x12, 0xFF]),
        (0x100000, 0x8000, [0x00, 0x80, 0x00, 0x00, 0x10, 0xFF]),
        (0x800000, 0x0001, [0x01, 0x00, 0x00, 0x00, 0x80, 0xFF]),
        (0xFFFFFF, 0xFFFF, [0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]),
    ];
    for (base, limit, bytes) in cases {
        for flags in [0x0002, 0x0FD7] {
            let (mut cpu, mut memory) = setup(
                table,
                &[0x0F, 0x01, 0x06 | table.operation(false), 0x01, 0x02],
            );
            table.register_mut(&mut cpu).base = base;
            table.register_mut(&mut cpu).limit = limit;
            cpu.flags = flags;
            let saved = registers(&cpu);
            let mut expected_memory = memory.clone();
            expected_memory[0x20201..0x20207].copy_from_slice(&bytes);

            step(table, &mut cpu, &mut memory);

            assert_eq!(table.get(&cpu), (base, limit));
            assert_eq!(registers(&cpu), saved);
            assert_eq!(cpu.ip, 0x0105);
            assert_eq!(cpu.flags, flags);
            assert_eq!(cpu.msw, 0xFFFE);
            assert!(memory == expected_memory, "store exactly six bytes");
        }
    }
}

fn check_loads_24_bit_base_and_limit_and_ignores_every_sixth_byte_value(table: Table) {
    let cases = [
        ([0x00, 0x00, 0x00, 0x00, 0x00], 0x000000, 0x0000),
        ([0x7F, 0x00, 0x56, 0x34, 0x12], 0x123456, 0x007F),
        ([0x00, 0x80, 0x00, 0x00, 0x10], 0x100000, 0x8000),
        ([0x01, 0x00, 0x00, 0x00, 0x80], 0x800000, 0x0001),
        ([0xFF, 0xFF, 0xFF, 0xFF, 0xFF], 0xFFFFFF, 0xFFFF),
    ];
    for (bytes, base, limit) in cases {
        for ignored in 0..=255 {
            let (mut cpu, mut memory) = setup(
                table,
                &[0x0F, 0x01, 0x06 | table.operation(true), 0x01, 0x02],
            );
            // Start with different state, including a different high base byte.
            table.register_mut(&mut cpu).base = 0xABCDEF;
            table.register_mut(&mut cpu).limit = 0xABCD;
            cpu.flags = if ignored & 1 == 0 { 0x0002 } else { 0x0FD7 };
            let flags = cpu.flags;
            memory[0x20201..0x20206].copy_from_slice(&bytes);
            memory[0x20206] = ignored;
            let saved = registers(&cpu);
            let original_memory = memory.clone();

            step(table, &mut cpu, &mut memory);

            assert_eq!(table.get(&cpu), (base, limit), "sixth byte={ignored:02X}");
            assert_eq!(registers(&cpu), saved);
            assert_eq!(cpu.ip, 0x0105);
            assert_eq!(cpu.flags, flags);
            assert_eq!(cpu.msw, 0xFFFE);
            assert!(
                memory == original_memory,
                "loads must not write their operand"
            );
            // A base beyond allocated RAM is valid: the instruction loads the address,
            // without reading a descriptor from the table it points to.
        }
    }
}

fn check_addressing(table: Table, load: bool) {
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
                .chain([0x0F, 0x01, form | table.operation(load)])
                .chain(displacement.iter().copied())
                .collect();
            let (mut cpu, mut memory) = setup(table, &instruction);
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

            step(table, &mut cpu, &mut memory);

            assert_eq!(registers(&cpu), saved);
            assert_eq!(cpu.ip, 0x0100 + instruction.len() as u16);
            assert_eq!(cpu.flags, 0x0FD7);
            assert_eq!(cpu.msw, 0xFFFE);
            assert_eq!(
                table.get(&cpu),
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

fn check_store_addressing_modes_and_segment_overrides(table: Table) {
    check_addressing(table, false);
}

fn check_load_addressing_modes_and_segment_overrides(table: Table) {
    check_addressing(table, true);
}

fn check_valid_offsets(table: Table, load: bool) {
    for offset in [
        0x0000u16, 0x0001, 0x0FFF, 0x1000, 0xFFF7, 0xFFF8, 0xFFF9, 0xFFFA,
    ] {
        let [low, high] = offset.to_le_bytes();
        let (mut cpu, mut memory) = setup(
            table,
            &[0x0F, 0x01, 0x06 | table.operation(load), low, high],
        );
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

        step(table, &mut cpu, &mut memory);

        assert_eq!(registers(&cpu), saved);
        assert_eq!(cpu.ip, 0x0105);
        assert_eq!(cpu.flags, 0x0FD7);
        assert_eq!(cpu.msw, 0xFFFE);
        assert_eq!(
            table.get(&cpu),
            if load {
                (0xABCDEF, 0x89AB)
            } else {
                (0x123456, 0x007F)
            }
        );
        assert!(memory == expected_memory);
    }
}

fn check_store_accepts_unaligned_six_byte_operands_that_fit_in_the_segment(table: Table) {
    check_valid_offsets(table, false);
}

fn check_load_accepts_unaligned_six_byte_operands_that_fit_in_the_segment(table: Table) {
    check_valid_offsets(table, true);
}

fn check_instructions_reject_all_register_operands_with_restartable_ud(table: Table) {
    for operation in [table.operation(false), table.operation(true)] {
        for register in 0..8 {
            for prefixes in [&[][..], &[0x26], &[0x2E], &[0x36], &[0x3E], &[0x26, 0x3E]] {
                let instruction: Vec<u8> = prefixes
                    .iter()
                    .copied()
                    .chain([0x0F, 0x01, 0xC0 | operation | register])
                    .collect();
                let (mut cpu, mut memory) = setup(table, &instruction);
                // Neither an extra displacement nor an addressed data byte exists.
                memory.truncate(0x10100 + instruction.len());
                let saved = registers(&cpu);
                let original_memory = memory.clone();

                assert!(matches!(
                    cpu.step(memory.as_mut_slice()).unwrap(),
                    CpuStepResult::Fault {
                        fault: CpuFault::UndefinedOpcode,
                        restart_ip: 0x0100
                    }
                ));

                assert_eq!(cpu.ip, 0x0100);
                assert_eq!(registers(&cpu), saved);
                assert_eq!(cpu.flags, 0x0FD7);
                assert_eq!(cpu.msw, 0xFFFE);
                assert_eq!(table.other().get(&cpu), (0x654321, 0x4567));
                assert_eq!(table.get(&cpu), (0x123456, 0x007F));
                assert!(memory == original_memory);
            }
        }
    }
}

fn check_instructions_truncated_operands_report_host_memory_errors(table: Table) {
    for load in [false, true] {
        // Loads need the first five bytes; do not require access to the ignored
        // sixth byte. Stores must write all six bytes on success.
        let required = if load { 5 } else { 6 };
        for available in 0..required {
            let (mut cpu, _) = setup(table, &[]);
            cpu.set_real_mode_segment(SegmentReg::Cs, 0);
            cpu.set_real_mode_segment(SegmentReg::Ds, 0);
            cpu.set_real_mode_segment(SegmentReg::Es, 0);
            cpu.set_real_mode_segment(SegmentReg::Ss, 0);
            cpu.ip = 0;
            let mut memory = vec![0xCC; 0x0200 + available];
            memory[..5].copy_from_slice(&[0x0F, 0x01, 0x06 | table.operation(load), 0x00, 0x02]);
            let original_memory = memory.clone();

            assert!(matches!(
                cpu.step(memory.as_mut_slice()),
                Err(CpuError::MemoryError(MemoryError::OutOfBoundsAccess(_)))
            ));

            if load {
                assert!(memory == original_memory, "loads must not write memory");
            }
            // A short host RAM slice is not an architectural segment fault.
            // Do not require IP/table-register rollback or atomic stores on error.
        }
    }
}

fn check_instructions_consume_exact_opcode_modrm_and_displacement_bytes(table: Table) {
    for operation in [table.operation(false), table.operation(true)] {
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
                let (mut cpu, _) = setup(table, &[]);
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
                if operation == table.operation(false) {
                    expected_memory[0x0200..0x0206]
                        .copy_from_slice(&[0x7F, 0x00, 0x56, 0x34, 0x12, 0xFF]);
                }

                step(table, &mut cpu, &mut memory);

                assert_eq!(cpu.ip, 0x4000);
                assert_eq!(registers(&cpu), saved);
                assert_eq!(cpu.flags, 0x0FD7);
                assert_eq!(cpu.msw, 0xFFFE);
                assert_eq!(
                    table.get(&cpu),
                    if operation == table.operation(false) {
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

fn check_load_then_store_round_trip_replaces_the_ignored_byte_with_ff(table: Table) {
    let (mut cpu, mut memory) = setup(
        table,
        &[
            0x0F,
            0x01,
            0x06 | table.operation(true),
            0x00,
            0x02, // Load DS:[0200h].
            0x26,
            0x0F,
            0x01,
            0x06 | table.operation(false),
            0x01,
            0x03, // Store ES:[0301h].
            0x90,
        ],
    );
    memory[0x20200..0x20206].copy_from_slice(&[0xCD, 0xAB, 0x21, 0x43, 0xF5, 0x7E]);
    let saved = registers(&cpu);
    let mut expected_memory = memory.clone();

    step(table, &mut cpu, &mut memory);
    assert_eq!(cpu.ip, 0x0105);
    assert_eq!(table.get(&cpu), (0xF54321, 0xABCD));
    assert!(memory == expected_memory);

    step(table, &mut cpu, &mut memory);
    expected_memory[0x40301..0x40307].copy_from_slice(&[0xCD, 0xAB, 0x21, 0x43, 0xF5, 0xFF]);
    assert_eq!(cpu.ip, 0x010B);
    assert!(memory == expected_memory);

    step(table, &mut cpu, &mut memory); // No displacement or immediate swallowed NOP.
    assert_eq!(cpu.ip, 0x010C);
    assert_eq!(registers(&cpu), saved);
    assert_eq!(table.get(&cpu), (0xF54321, 0xABCD));
    assert_eq!(cpu.flags, 0x0FD7);
    assert_eq!(cpu.msw, 0xFFFE);
    assert!(memory == expected_memory);
}

fn check_instructions_register_operand_ud_entry_and_iret_preserve_the_restart_address(
    table: Table,
) {
    for operation in [table.operation(false), table.operation(true)] {
        let (mut cpu, mut memory) = setup(table, &[0x26, 0x3E, 0x0F, 0x01, 0xC0 | operation]);
        // Exception entry needs a backed IVT, even when the instruction under
        // test targets IDTR. Keep both table registers unchanged throughout.
        cpu.idtr.base = 0x20000;
        cpu.idtr.limit = 0x03FF;
        let tables = [Table::Gdt.get(&cpu), Table::Idt.get(&cpu)];
        let saved = registers(&cpu);
        memory[0x20018..0x2001C].copy_from_slice(&[0x00, 0x04, 0x00, 0x50]);
        memory[0x50400] = 0xCF; // IRET.
        let mut expected_memory = memory.clone();

        let CpuStepResult::Fault { fault, restart_ip } = cpu.step(memory.as_mut_slice()).unwrap()
        else {
            panic!("expected an undefined-opcode fault")
        };
        assert!(matches!(fault, CpuFault::UndefinedOpcode));
        assert_eq!(restart_ip, 0x0100);
        assert_eq!(cpu.ip, 0x0100);
        assert_eq!(registers(&cpu), saved);
        assert_eq!([Table::Gdt.get(&cpu), Table::Idt.get(&cpu)], tables);
        assert!(memory == expected_memory);

        cpu.enter_fault(memory.as_mut_slice(), fault, restart_ip)
            .unwrap();
        // Real-mode exception frame is IP, CS, FLAGS, with no error word.
        expected_memory[0x307FA..0x30800].copy_from_slice(&[0x00, 0x01, 0x00, 0x10, 0xD7, 0x0F]);
        assert_eq!(
            (cpu.segment_reg(SegmentReg::Cs), cpu.ip, cpu.sp),
            (0x5000, 0x0400, 0x07FA)
        );
        assert_eq!(cpu.flags, 0x0CD7);
        assert!(memory == expected_memory);

        cpu_step(&mut cpu, &mut memory);
        assert_eq!(registers(&cpu), saved);
        assert_eq!(cpu.ip, 0x0100);
        assert_eq!(cpu.flags, 0x0FD7);
        assert_eq!(cpu.msw, 0xFFFE);
        assert_eq!([Table::Gdt.get(&cpu), Table::Idt.get(&cpu)], tables);
        assert!(memory == expected_memory);
    }
}

#[test]
fn i286_sidt_reports_the_reset_interrupt_table_base_and_limit() {
    // Reset IDTR describes the 256-entry real-mode IVT at physical zero.
    // AMD 286 data book, Protected Mode Initialization:
    // https://bitsavers.trailing-edge.com/components/amd/x86/1992_AMD_Personal_Computer_Microprocessors_Data_Book.pdf
    let mut cpu = Cpu::new(CpuModel::I80286, 0);
    let mut memory = vec![0xCC; 0x0207];
    memory[..5].copy_from_slice(&[0x0F, 0x01, 0x0E, 0x01, 0x02]);
    let saved = registers(&cpu);
    let flags = cpu.flags;
    let original_gdtr = (cpu.gdtr.base, cpu.gdtr.limit);
    let mut expected_memory = memory.clone();
    expected_memory[0x0201..0x0207].copy_from_slice(&[0xFF, 0x03, 0x00, 0x00, 0x00, 0xFF]);

    cpu_step(&mut cpu, &mut memory);

    assert_eq!(Table::Idt.get(&cpu), (0, 0x03FF));
    assert_eq!((cpu.gdtr.base, cpu.gdtr.limit), original_gdtr);
    assert_eq!(registers(&cpu), saved);
    assert_eq!(cpu.ip, 5);
    assert_eq!(cpu.flags, flags);
    assert_eq!(cpu.msw, 0xFFF0);
    assert!(memory == expected_memory);
}

#[test]
fn i286_gdtr_and_idtr_loads_and_stores_keep_the_two_tables_independent() {
    let (mut cpu, mut memory) = setup(
        Table::Idt,
        &[
            0x0F, 0x01, 0x16, 0x00, 0x02, // LGDT DS:[0200h].
            0x0F, 0x01, 0x1E, 0x10, 0x02, // LIDT DS:[0210h].
            0x0F, 0x01, 0x06, 0x00, 0x03, // SGDT DS:[0300h].
            0x0F, 0x01, 0x0E, 0x10, 0x03, // SIDT DS:[0310h].
        ],
    );
    memory[0x20200..0x20206].copy_from_slice(&[0xAB, 0x89, 0xEF, 0xCD, 0xAB, 0x42]);
    memory[0x20210..0x20216].copy_from_slice(&[0x57, 0x13, 0xBA, 0xDC, 0xFE, 0x7E]);
    let saved = registers(&cpu);
    let mut expected_memory = memory.clone();

    for (index, expected_idtr) in [
        (0x123456, 0x007F),
        (0xFEDCBA, 0x1357),
        (0xFEDCBA, 0x1357),
        (0xFEDCBA, 0x1357),
    ]
    .into_iter()
    .enumerate()
    {
        cpu_step(&mut cpu, &mut memory);
        match index {
            2 => expected_memory[0x20300..0x20306]
                .copy_from_slice(&[0xAB, 0x89, 0xEF, 0xCD, 0xAB, 0xFF]),
            3 => expected_memory[0x20310..0x20316]
                .copy_from_slice(&[0x57, 0x13, 0xBA, 0xDC, 0xFE, 0xFF]),
            _ => {}
        }

        assert_eq!((cpu.gdtr.base, cpu.gdtr.limit), (0xABCDEF, 0x89AB));
        assert_eq!(Table::Idt.get(&cpu), expected_idtr);
        assert_eq!(registers(&cpu), saved);
        assert_eq!(cpu.ip, 0x0100 + (index as u16 + 1) * 5);
        assert_eq!(cpu.flags, 0x0FD7);
        assert_eq!(cpu.msw, 0xFFFE);
        assert!(memory == expected_memory, "after table instruction {index}");
    }
}

// Separate named tests preserve filtering and show which operation failed.
macro_rules! table_tests {
    ($module:ident, $table:expr) => {
        mod $module {
            use super::*;
            #[test]
            fn stores_little_endian_limit_and_24_bit_base_with_ff_sixth_byte() {
                super::check_stores_little_endian_limit_and_24_bit_base_with_ff_sixth_byte($table);
            }
            #[test]
            fn loads_24_bit_base_and_limit_and_ignores_every_sixth_byte_value() {
                super::check_loads_24_bit_base_and_limit_and_ignores_every_sixth_byte_value($table);
            }
            #[test]
            fn store_addressing_modes_and_segment_overrides() {
                super::check_store_addressing_modes_and_segment_overrides($table);
            }
            #[test]
            fn load_addressing_modes_and_segment_overrides() {
                super::check_load_addressing_modes_and_segment_overrides($table);
            }
            #[test]
            fn store_accepts_unaligned_six_byte_operands_that_fit_in_the_segment() {
                super::check_store_accepts_unaligned_six_byte_operands_that_fit_in_the_segment($table);
            }
            #[test]
            fn load_accepts_unaligned_six_byte_operands_that_fit_in_the_segment() {
                super::check_load_accepts_unaligned_six_byte_operands_that_fit_in_the_segment($table);
            }
            #[test]
            fn instructions_reject_all_register_operands_with_restartable_ud() {
                super::check_instructions_reject_all_register_operands_with_restartable_ud($table);
            }
            #[test]
            fn instructions_truncated_operands_report_host_memory_errors() {
                super::check_instructions_truncated_operands_report_host_memory_errors($table);
            }
            #[test]
            fn instructions_consume_exact_opcode_modrm_and_displacement_bytes() {
                super::check_instructions_consume_exact_opcode_modrm_and_displacement_bytes($table);
            }
            #[test]
            fn load_then_store_round_trip_replaces_the_ignored_byte_with_ff() {
                super::check_load_then_store_round_trip_replaces_the_ignored_byte_with_ff($table);
            }
            #[test]
            fn instructions_register_operand_ud_entry_and_iret_preserve_the_restart_address() {
                super::check_instructions_register_operand_ud_entry_and_iret_preserve_the_restart_address($table);
            }
        }
    };
}
table_tests!(gdt, Table::Gdt);
table_tests!(idt, Table::Idt);
