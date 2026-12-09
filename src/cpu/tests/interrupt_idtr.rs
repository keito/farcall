use super::{Cpu, CpuError, CpuFault, CpuModel, CpuStepResult, MemoryError};
use crate::cpu::tests::support::{registers, step};
use crate::registers::SegmentReg;

// In 286 real mode, IDTR.base locates the four-byte IP:CS vector entries.
// The 8088 always uses the IVT at physical zero, irrespective of the IDTR
// fields in this emulator's shared CPU state.
// AMD 286 data book, Protected Mode Initialization:
// https://bitsavers.trailing-edge.com/components/amd/x86/1992_AMD_Personal_Computer_Microprocessors_Data_Book.pdf
// The base-address tests use sufficient limits; the limit tests follow below.
// All addresses stay below 1 MiB; A20 and 24-bit bus behavior are out of scope.

fn setup(model: CpuModel) -> (Cpu, Vec<u8>) {
    let mut cpu = Cpu::new(model, 0);
    [cpu.ax, cpu.bx, cpu.cx, cpu.dx, cpu.bp, cpu.si, cpu.di] =
        [0x1111, 0x2222, 0x3333, 0x4444, 0x5555, 0x6666, 0x7777];
    cpu.set_real_mode_segment(SegmentReg::Cs, 0x1000);
    cpu.set_real_mode_segment(SegmentReg::Ds, 0x4000);
    cpu.set_real_mode_segment(SegmentReg::Es, 0x5000);
    cpu.set_real_mode_segment(SegmentReg::Ss, 0x3000);
    cpu.ip = 0x0100;
    cpu.sp = 0x0800;
    cpu.msw = 0xFFFE; // Real mode, with MP/EM/TS set to detect accidental changes.
    cpu.gdtr.base = 0xABCDEF;
    cpu.gdtr.limit = 0x1234;
    (cpu, vec![0xCC; 0x100000])
}

fn system_registers(cpu: &Cpu) -> (u16, u32, u16, u32, u16) {
    (
        cpu.msw,
        cpu.gdtr.base,
        cpu.gdtr.limit,
        cpu.idtr.base,
        cpu.idtr.limit,
    )
}

fn check_entry(
    model: CpuModel,
    base: u32,
    vector: u8,
    flags: u16,
    vector_address: usize,
    software: bool,
) {
    let (mut cpu, mut memory) = setup(model);
    cpu.idtr.base = base;
    cpu.idtr.limit = 0x03FF;
    cpu.ip = 0xABCD; // Normal delivery saves the current IP.
    cpu.flags = flags;
    cpu.halted = true;

    // Install different values at the fixed and relocated IVT addresses, so
    // selecting the wrong table cannot accidentally return the same handler.
    let fixed_address = usize::from(vector) * 4;
    memory[fixed_address..fixed_address + 4].copy_from_slice(&[0x11, 0x11, 0x22, 0x22]);
    let relocated_address = base as usize + usize::from(vector) * 4;
    if relocated_address + 4 <= memory.len() {
        memory[relocated_address..relocated_address + 4].copy_from_slice(&[0x33, 0x33, 0x44, 0x44]);
    }
    memory[vector_address..vector_address + 4].copy_from_slice(&[0x57, 0x13, 0xBC, 0x9A]);
    let mut expected_registers = registers(&cpu);
    expected_registers.cs = 0x9ABC;
    expected_registers.sp = 0x07FA;
    let saved_system = system_registers(&cpu);
    let mut expected_memory = memory.clone();
    let [flags_low, flags_high] = flags.to_le_bytes();
    expected_memory[0x307FA..0x30800]
        .copy_from_slice(&[0xCD, 0xAB, 0x00, 0x10, flags_low, flags_high]);

    cpu.enter_interrupt(memory.as_mut_slice(), vector, cpu.ip, software)
        .unwrap();

    assert_eq!(
        (cpu.segment_reg(SegmentReg::Cs), cpu.ip),
        (0x9ABC, 0x1357),
        "IDTR.base={base:06X}, vector={vector:02X}, expected address={vector_address:06X}"
    );
    assert_eq!(cpu.sp, 0x07FA, "push one six-byte real-mode frame");
    assert_eq!(cpu.flags, flags & !0x0300, "clear only IF and TF");
    assert!(!cpu.halted, "interrupt entry wakes the CPU");
    assert_eq!(registers(&cpu), expected_registers);
    assert_eq!(system_registers(&cpu), saved_system);
    assert!(memory == expected_memory, "only the stack frame is written");
}

#[test]
fn real_mode_interrupt_source_preserves_the_same_frame_flags_and_registers() {
    for software in [false, true] {
        check_entry(CpuModel::I8088, 0x23457, 0x60, 0xFFD7, 0x180, software);
        check_entry(CpuModel::I80286, 0x23457, 0x60, 0x0FD7, 0x235D7, software);
    }
}

#[test]
fn i286_interrupt_entry_reads_relocated_vectors_and_preserves_state() {
    for base in [0x20000, 0x23457, 0x80001, 0xF0000] {
        for vector in [0x00, 0x02, 0x03, 0x06, 0x08, 0x0D, 0x60, 0x80, 0xFF] {
            for flags in [0x0002, 0x0203, 0x0102, 0x0FD7] {
                check_entry(
                    CpuModel::I80286,
                    base,
                    vector,
                    flags,
                    base as usize + usize::from(vector) * 4,
                    false,
                );
            }
        }
    }
}

#[test]
fn i286_interrupt_entry_still_supports_a_table_at_physical_zero() {
    for vector in [0x00, 0x60, 0x80, 0xFF] {
        check_entry(
            CpuModel::I80286,
            0,
            vector,
            0x0FD7,
            usize::from(vector) * 4,
            false,
        );
    }
}

#[test]
fn i286_vector_addresses_and_words_do_not_wrap_at_a_physical_64k_boundary() {
    // All four bytes are valid physical memory, even when their addresses
    // cross 64 KiB. An IVT entry is not relative to a 16-bit segment offset.
    for (base, vector, address) in [
        (0x0FFFD, 0x00, 0x0FFFD), // CS word spans FFFFh..10000h.
        (0x0FFFB, 0x01, 0x0FFFF), // IP word spans FFFFh..10000h.
        (0x0FFFE, 0x00, 0x0FFFE), // CS starts above 64 KiB.
        (0x0FE81, 0x60, 0x10001), // Base + vector*4 carries into bit 16.
        (0x1FFFD, 0x00, 0x1FFFD),
        (0x2FFFB, 0x01, 0x2FFFF),
    ] {
        check_entry(CpuModel::I80286, base, vector, 0x0FD7, address, false);
    }
}

#[test]
fn i8088_interrupt_entry_uses_physical_zero_even_with_nonzero_idtr_base() {
    for base in [0x20000, 0x23457, 0x0FFFD, 0xFFFFFF] {
        for vector in [0x00, 0x02, 0x60, 0x80, 0xFF] {
            for flags in [0xF002, 0xF203, 0xF102, 0xFFD7] {
                // FFFFFFh is outside allocated RAM: the 8088 must not try to
                // validate or read the unused IDTR-based address at all.
                check_entry(
                    CpuModel::I8088,
                    base,
                    vector,
                    flags,
                    usize::from(vector) * 4,
                    false,
                );
            }
        }
    }
}

#[test]
fn i286_lidt_int_handler_and_iret_round_trip_uses_the_new_table() {
    for (base, base_bytes, vector_address) in [
        (0x20000, [0x00, 0x00, 0x02], 0x20180),
        (0x23457, [0x57, 0x34, 0x02], 0x235D7),
    ] {
        for flags in [0x0002u16, 0x0203, 0x0ED7] {
            let (mut cpu, mut memory) = setup(CpuModel::I80286);
            cpu.flags = flags;
            assert_eq!((cpu.idtr.base, cpu.idtr.limit), (0, 0x03FF));
            memory[0x10100..0x10109].copy_from_slice(&[
                0x3E, 0x0F, 0x01, 0x1E, 0x00, 0x02, // LIDT DS:[0200h].
                0xCD, 0x60, // INT 60h.
                0x90, // NOP after returning.
            ]);
            memory[0x40200..0x40206].copy_from_slice(&[
                0xFF,
                0x03,
                base_bytes[0],
                base_bytes[1],
                base_bytes[2],
                0x7E,
            ]);
            memory[0x00180..0x00184].copy_from_slice(&[0x00, 0x03, 0x00, 0x50]);
            memory[0x50300..0x50304].copy_from_slice(&[0xB8, 0xAD, 0x0B, 0xCF]);
            memory[vector_address..vector_address + 4].copy_from_slice(&[0x00, 0x04, 0x00, 0x60]);
            memory[0x60400..0x60404].copy_from_slice(&[
                0xB8, 0xEF, 0xBE, // Handler: MOV AX,BEEFh.
                0xCF, // IRET.
            ]);
            let mut expected_registers = registers(&cpu);
            let mut expected_memory = memory.clone();

            step(&mut cpu, &mut memory); // LIDT.
            assert_eq!(
                (cpu.segment_reg(SegmentReg::Cs), cpu.ip, cpu.sp),
                (0x1000, 0x0106, 0x0800)
            );
            assert_eq!(
                system_registers(&cpu),
                (0xFFFE, 0xABCDEF, 0x1234, base, 0x03FF)
            );
            assert_eq!(cpu.flags, flags);
            assert_eq!(registers(&cpu), expected_registers);
            assert!(memory == expected_memory);

            // CPU decoding reports an interrupt event; Machine normally calls
            // enter_interrupt to deliver it. Do both explicitly in this test.
            assert!(matches!(
                cpu.step(memory.as_mut_slice()).unwrap(),
                CpuStepResult::Interrupt { vector: 0x60, .. }
            ));
            assert_eq!(
                (cpu.segment_reg(SegmentReg::Cs), cpu.ip, cpu.sp),
                (0x1000, 0x0108, 0x0800)
            );
            assert_eq!(cpu.flags, flags);
            assert!(memory == expected_memory, "decoding does not push a frame");

            cpu.enter_interrupt(memory.as_mut_slice(), 0x60, cpu.ip, true)
                .unwrap();
            let [flags_low, flags_high] = flags.to_le_bytes();
            expected_memory[0x307FA..0x30800]
                .copy_from_slice(&[0x08, 0x01, 0x00, 0x10, flags_low, flags_high]);
            assert_eq!(
                (cpu.segment_reg(SegmentReg::Cs), cpu.ip, cpu.sp),
                (0x6000, 0x0400, 0x07FA)
            );
            assert_eq!(cpu.flags, flags & !0x0300);
            expected_registers.cs = 0x6000;
            expected_registers.sp = 0x07FA;
            assert_eq!(registers(&cpu), expected_registers);
            assert!(memory == expected_memory);

            step(&mut cpu, &mut memory); // MOV AX,BEEFh.
            expected_registers[0] = 0xBEEF;
            assert_eq!(
                (cpu.segment_reg(SegmentReg::Cs), cpu.ip, cpu.sp),
                (0x6000, 0x0403, 0x07FA)
            );
            assert_eq!(cpu.flags, flags & !0x0300);
            assert_eq!(registers(&cpu), expected_registers);
            assert!(memory == expected_memory);

            step(&mut cpu, &mut memory); // IRET.
            expected_registers.cs = 0x1000;
            expected_registers.sp = 0x0800;
            assert_eq!(
                (cpu.segment_reg(SegmentReg::Cs), cpu.ip, cpu.sp),
                (0x1000, 0x0108, 0x0800)
            );
            assert_eq!(cpu.flags, flags);
            assert_eq!(registers(&cpu), expected_registers);
            assert!(
                memory == expected_memory,
                "IRET leaves the saved frame in RAM"
            );

            step(&mut cpu, &mut memory); // Resume the caller's NOP.
            assert_eq!(
                (cpu.segment_reg(SegmentReg::Cs), cpu.ip, cpu.sp),
                (0x1000, 0x0109, 0x0800)
            );
            assert_eq!(cpu.flags, flags);
            assert_eq!(registers(&cpu), expected_registers);
            assert_eq!(
                system_registers(&cpu),
                (0xFFFE, 0xABCDEF, 0x1234, base, 0x03FF)
            );
            assert!(memory == expected_memory);
        }
    }
}

#[test]
fn i286_int_int3_and_into_deliver_through_the_relocated_table() {
    for (instruction, vector, return_ip) in [
        (&[0xCD, 0x60][..], 0x60, 0x0102),
        (&[0xCC][..], 0x03, 0x0101),
        (&[0xCE][..], 0x04, 0x0101),
        (&[0x26, 0x3E, 0xCD, 0x80][..], 0x80, 0x0104),
    ] {
        let (mut cpu, mut memory) = setup(CpuModel::I80286);
        cpu.idtr.base = 0x23457;
        cpu.flags = 0x0ED7; // OF=1 so INTO takes the interrupt.
        memory[0x10100..0x10100 + instruction.len()].copy_from_slice(instruction);
        let offset = usize::from(vector) * 4;
        memory[offset..offset + 4].copy_from_slice(&[0x11, 0x11, 0x22, 0x22]);
        memory[0x23457 + offset..0x2345B + offset].copy_from_slice(&[0x00, 0x04, 0x00, 0x60]);
        let mut expected_registers = registers(&cpu);
        expected_registers.cs = 0x6000;
        expected_registers.sp = 0x07FA;
        let saved_system = system_registers(&cpu);
        let mut expected_memory = memory.clone();

        assert!(
            matches!(cpu.step(memory.as_mut_slice()).unwrap(), CpuStepResult::Interrupt { vector: v, .. } if v == vector)
        );
        assert_eq!(cpu.ip, return_ip);
        assert_eq!(cpu.sp, 0x0800);
        assert!(memory == expected_memory);
        cpu.enter_interrupt(memory.as_mut_slice(), vector, cpu.ip, true)
            .unwrap();
        let [ip_low, ip_high] = return_ip.to_le_bytes();
        expected_memory[0x307FA..0x30800]
            .copy_from_slice(&[ip_low, ip_high, 0x00, 0x10, 0xD7, 0x0E]);

        assert_eq!(
            (cpu.segment_reg(SegmentReg::Cs), cpu.ip, cpu.sp),
            (0x6000, 0x0400, 0x07FA)
        );
        assert_eq!(cpu.flags, 0x0CD7);
        assert_eq!(registers(&cpu), expected_registers);
        assert_eq!(system_registers(&cpu), saved_system);
        assert!(memory == expected_memory);
    }
}

#[test]
fn i286_ud_exception_and_iret_use_the_relocated_table_and_restart_before_prefixes() {
    let (mut cpu, mut memory) = setup(CpuModel::I80286);
    cpu.idtr.base = 0x20000;
    cpu.flags = 0x0ED7;
    memory[0x10100..0x10105].copy_from_slice(&[
        0x26, 0x3E, 0x0F, 0x01, 0xD8, // Invalid LIDT AX, with two prefixes.
    ]);
    memory[0x00018..0x0001C].copy_from_slice(&[0x11, 0x11, 0x22, 0x22]);
    memory[0x20018..0x2001C].copy_from_slice(&[0x00, 0x04, 0x00, 0x60]);
    memory[0x60400] = 0xCF; // Handler: IRET.
    let saved = registers(&cpu);
    let saved_system = system_registers(&cpu);
    let mut expected_memory = memory.clone();

    let CpuStepResult::Fault { fault, restart_ip } = cpu.step(memory.as_mut_slice()).unwrap()
    else {
        panic!("expected an undefined-opcode fault")
    };
    assert!(matches!(fault, CpuFault::UndefinedOpcode));
    assert_eq!(restart_ip, 0x0100);
    assert_eq!(
        (cpu.segment_reg(SegmentReg::Cs), cpu.ip, cpu.sp),
        (0x1000, 0x0100, 0x0800)
    );
    assert_eq!(cpu.flags, 0x0ED7);
    assert!(memory == expected_memory);
    cpu.enter_fault(memory.as_mut_slice(), fault, restart_ip)
        .unwrap();
    expected_memory[0x307FA..0x30800].copy_from_slice(&[0x00, 0x01, 0x00, 0x10, 0xD7, 0x0E]);
    assert_eq!(
        (cpu.segment_reg(SegmentReg::Cs), cpu.ip, cpu.sp),
        (0x6000, 0x0400, 0x07FA)
    );
    assert_eq!(cpu.flags, 0x0CD7);
    assert!(memory == expected_memory);

    step(&mut cpu, &mut memory);

    assert_eq!(
        (cpu.segment_reg(SegmentReg::Cs), cpu.ip, cpu.sp),
        (0x1000, 0x0100, 0x0800)
    );
    assert_eq!(cpu.flags, 0x0ED7);
    assert_eq!(registers(&cpu), saved);
    assert_eq!(system_registers(&cpu), saved_system);
    assert!(memory == expected_memory);
}

#[test]
fn i286_truncated_relocated_vectors_report_host_memory_errors() {
    for available in 0..4 {
        let (mut cpu, mut memory) = setup(CpuModel::I80286);
        cpu.idtr.base = 0x20000;
        cpu.set_real_mode_segment(SegmentReg::Ss, 0x1000); // The entire stack frame fits below the truncated IVT.
        cpu.flags = 0x0ED7;
        memory[0x00180..0x00184].copy_from_slice(&[0x00, 0x04, 0x00, 0x60]);
        memory.truncate(0x20180 + available);

        assert!(matches!(
            cpu.enter_interrupt(memory.as_mut_slice(), 0x60, cpu.ip, false),
            Err(CpuError::MemoryError(MemoryError::OutOfBoundsAccess(_)))
        ));
        // Host RAM failures impose no atomic rollback or partial-frame contract.
    }
}

// Intel 80286/80287 Programmer's Reference Manual (1987), section 5.2:
// an interrupt vector outside IDTR.limit causes exception 8 in real mode,
// without an error code. The saved IP identifies the instruction to restart.
// https://bitsavers.trailing-edge.com/components/intel/80286/210498-005_80286_and_80287_Programmers_Reference_Manual_1987.pdf
// Keep limits >= 0023h here so exception 8's own entry fits. Shutdown when
// that entry does not fit is a separate, not yet implemented milestone.

fn check_limit_entry(
    base: u32,
    vector: u8,
    limit: u16,
    fault: bool,
    restart_ip: u16,
    software: bool,
) {
    let (mut cpu, mut memory) = setup(CpuModel::I80286);
    cpu.idtr.base = base;
    cpu.idtr.limit = limit;
    cpu.ip = 0xABCD;
    cpu.flags = 0x0FD7;
    cpu.halted = true;
    let requested_address = base as usize + usize::from(vector) * 4;
    memory[requested_address..requested_address + 4].copy_from_slice(&[0x00, 0x05, 0x00, 0x70]);
    // Distinguish exception 8 from both the requested vector and physical IVT.
    memory[0x20..0x24].copy_from_slice(&[0x11, 0x11, 0x22, 0x22]);
    memory[base as usize + 0x20..base as usize + 0x24].copy_from_slice(&[0x00, 0x04, 0x00, 0x60]);
    let mut expected_registers = registers(&cpu);
    expected_registers.cs = if fault || vector == 8 { 0x6000 } else { 0x7000 };
    expected_registers.sp = 0x07FA;
    let saved_system = system_registers(&cpu);
    let mut expected_memory = memory.clone();
    let saved_ip = if fault { restart_ip } else { 0xABCD };
    let [lo, hi] = saved_ip.to_le_bytes();
    expected_memory[0x307FA..0x30800].copy_from_slice(&[lo, hi, 0x00, 0x10, 0xD7, 0x0F]);

    cpu.enter_interrupt(memory.as_mut_slice(), vector, restart_ip, software)
        .unwrap();

    let handler = if fault || vector == 8 {
        (0x6000, 0x0400)
    } else {
        (0x7000, 0x0500)
    };
    assert_eq!(
        (cpu.segment_reg(SegmentReg::Cs), cpu.ip),
        handler,
        "base={base:X}, vector={vector:X}, limit={limit:X}"
    );
    assert_eq!(
        cpu.sp, 0x07FA,
        "one frame, with no error code or extra failed-delivery frame"
    );
    assert_eq!(
        cpu.flags, 0x0CD7,
        "save original FLAGS, then clear IF and TF"
    );
    assert!(!cpu.halted);
    assert_eq!(registers(&cpu), expected_registers);
    assert_eq!(system_registers(&cpu), saved_system);
    assert!(
        memory == expected_memory,
        "only the final six-byte frame is written"
    );
}

#[test]
fn idtr_limit_includes_the_last_byte_of_each_vector() {
    for base in [0x20000, 0x23457] {
        for vector in 0..=255u8 {
            let last_byte = u16::from(vector) * 4 + 3;
            // Also exercise limits larger than the 1 KiB real-mode IVT.
            for limit in [last_byte.max(0x23), 0xFFFF] {
                check_limit_entry(base, vector, limit, false, 0x1234, true);
            }
        }
    }
}

#[test]
fn idtr_limit_missing_any_vector_byte_delivers_exception_8_with_restart_ip() {
    for base in [0x20000, 0x23457] {
        for vector in 9..=255u8 {
            let last_byte = u16::from(vector) * 4 + 3;
            for limit in [last_byte - 1, last_byte - 2, last_byte - 3, 0x23] {
                check_limit_entry(base, vector, limit, true, 0x1234, true);
            }
        }
    }
}

#[test]
fn idtr_limit_external_interrupt_failure_saves_current_ip() {
    // At an external interrupt boundary, the caller supplies the IP of the
    // instruction ready to execute. There is no decoded INT to rewind.
    for vector in [0x09, 0x20, 0xFF] {
        check_limit_entry(0x23457, vector, 0x23, true, 0xABCD, false);
    }
}

#[test]
fn idtr_limit_fault_does_not_read_the_rejected_vector_from_host_memory() {
    let (mut cpu, mut memory) = setup(CpuModel::I80286);
    cpu.idtr.base = 0x40000;
    cpu.idtr.limit = 0x23;
    memory[0x40020..0x40024].copy_from_slice(&[0x00, 0x04, 0x00, 0x60]);
    memory.truncate(0x40024); // Stack and #8 fit; requested vector FFh does not.

    cpu.enter_interrupt(memory.as_mut_slice(), 0xFF, 0x1234, true)
        .unwrap();

    assert_eq!(
        (cpu.segment_reg(SegmentReg::Cs), cpu.ip, cpu.sp),
        (0x6000, 0x0400, 0x07FA)
    );
    assert_eq!(&memory[0x307FA..0x307FE], &[0x34, 0x12, 0x00, 0x10]);
}

#[test]
fn idtr_limit_8088_ignores_limit_and_saves_normal_return_ip() {
    for limit in [0, 1, 0x22, 0x23, 0x03FF, 0xFFFF] {
        for vector in [0, 8, 0x60, 0xFF] {
            let (mut cpu, mut memory) = setup(CpuModel::I8088);
            cpu.idtr.base = 0xFFFFFF; // Neither this base nor the limit applies.
            cpu.idtr.limit = limit;
            cpu.ip = 0xABCD;
            cpu.flags = 0xFFD7;
            let address = usize::from(vector) * 4;
            memory[address..address + 4].copy_from_slice(&[0x00, 0x05, 0x00, 0x70]);
            let mut expected_memory = memory.clone();
            expected_memory[0x307FA..0x30800]
                .copy_from_slice(&[0xCD, 0xAB, 0x00, 0x10, 0xD7, 0xFF]);

            cpu.enter_interrupt(memory.as_mut_slice(), vector, 0x1234, true)
                .unwrap();

            assert_eq!(
                (cpu.segment_reg(SegmentReg::Cs), cpu.ip, cpu.sp),
                (0x7000, 0x0500, 0x07FA)
            );
            assert_eq!(cpu.flags, 0xFCD7);
            assert_eq!((cpu.idtr.base, cpu.idtr.limit), (0xFFFFFF, limit));
            assert!(
                memory == expected_memory,
                "8088 uses current IP, even if restart IP differs"
            );
        }
    }
}

#[test]
fn idtr_limit_software_int_fault_restarts_at_first_prefix_at_segment_end() {
    for instruction in [&[0xCD, 0x60][..], &[0x26, 0x3E, 0xCD, 0xFF][..]] {
        // End at FFFFh without crossing it, allowing the 286 to execute INT
        // and reach the IDTR-limit check rather than fault during decoding.
        let boundary = 0u16.wrapping_sub(instruction.len() as u16);
        for start_ip in [0x0100u16, boundary] {
            for fault in [false, true] {
                let (mut cpu, mut memory) = setup(CpuModel::I80286);
                cpu.ip = start_ip;
                cpu.idtr.base = 0x23457;
                cpu.idtr.limit = if fault { 0x23 } else { 0x3FF };
                cpu.flags = 0x0ED7;
                for (i, byte) in instruction.iter().enumerate() {
                    memory[0x10000 + usize::from(start_ip.wrapping_add(i as u16))] = *byte;
                }
                let vector = *instruction.last().unwrap();
                let address = 0x23457 + usize::from(vector) * 4;
                memory[address..address + 4].copy_from_slice(&[0x00, 0x05, 0x00, 0x70]);
                memory[0x23477..0x2347B].copy_from_slice(&[0x00, 0x04, 0x00, 0x60]);
                memory[0x60400] = 0xCF; // IRET from #8.
                memory[0x70500] = 0xCF; // IRET from the original INT.
                let after_int = start_ip.wrapping_add(instruction.len() as u16);
                let saved_ip = if fault { start_ip } else { after_int };

                let CpuStepResult::Interrupt {
                    vector: actual,
                    restart_ip,
                } = cpu.step(memory.as_mut_slice()).unwrap()
                else {
                    panic!("expected INT event")
                };
                assert_eq!((actual, restart_ip), (vector, start_ip));
                assert_eq!((cpu.ip, cpu.sp), (after_int, 0x0800));
                cpu.enter_interrupt(memory.as_mut_slice(), actual, restart_ip, true)
                    .unwrap();
                assert_eq!(
                    (cpu.segment_reg(SegmentReg::Cs), cpu.ip),
                    if fault {
                        (0x6000, 0x0400)
                    } else {
                        (0x7000, 0x0500)
                    }
                );
                assert_eq!(cpu.sp, 0x07FA);
                assert_eq!(&memory[0x307FA..0x307FC], &saved_ip.to_le_bytes());
                step(&mut cpu, &mut memory); // IRET proves there is no error word.
                assert_eq!(
                    (cpu.segment_reg(SegmentReg::Cs), cpu.ip, cpu.sp, cpu.flags),
                    (0x1000, saved_ip, 0x0800, 0x0ED7)
                );
            }
        }
    }
}

#[test]
fn idtr_limit_lidt_int_exception_8_iret_retries_after_handler_repairs_limit() {
    let (mut cpu, mut memory) = setup(CpuModel::I80286);
    cpu.flags = 0x0ED7;
    memory[0x10100..0x1010B].copy_from_slice(&[
        0x3E, 0x0F, 0x01, 0x1E, 0x00, 0x02, // LIDT DS:[0200h], limit 23h.
        0x26, 0x3E, 0xCD, 0x60, // INT 60h, including two prefixes to retry.
        0x90,
    ]);
    memory[0x40200..0x40206].copy_from_slice(&[0x23, 0x00, 0x57, 0x34, 0x02, 0xFF]);
    memory[0x40206..0x4020C].copy_from_slice(&[0xFF, 0x03, 0x57, 0x34, 0x02, 0xFF]);
    memory[0x23477..0x2347B].copy_from_slice(&[0x00, 0x04, 0x00, 0x60]);
    memory[0x235D7..0x235DB].copy_from_slice(&[0x00, 0x05, 0x00, 0x70]);
    memory[0x60400..0x60407].copy_from_slice(&[
        0x3E, 0x0F, 0x01, 0x1E, 0x06, 0x02, // #8: LIDT DS:[0206h], limit 3FFh.
        0xCF,
    ]);
    memory[0x70500..0x70504].copy_from_slice(&[0xB8, 0xEF, 0xBE, 0xCF]);
    step(&mut cpu, &mut memory);
    assert_eq!((cpu.idtr.base, cpu.idtr.limit), (0x23457, 0x23));

    for (expected_limit, handler, saved_ip) in [
        (0x23, (0x6000, 0x0400), 0x0106u16),
        (0x3FF, (0x7000, 0x0500), 0x010A),
    ] {
        assert_eq!((cpu.segment_reg(SegmentReg::Cs), cpu.ip), (0x1000, 0x0106));
        assert_eq!(cpu.idtr.limit, expected_limit);
        let CpuStepResult::Interrupt { vector, restart_ip } =
            cpu.step(memory.as_mut_slice()).unwrap()
        else {
            panic!("expected INT 60h")
        };
        assert_eq!((vector, restart_ip, cpu.ip), (0x60, 0x0106, 0x010A));
        cpu.enter_interrupt(memory.as_mut_slice(), vector, restart_ip, true)
            .unwrap();
        assert_eq!((cpu.segment_reg(SegmentReg::Cs), cpu.ip), handler);
        assert_eq!(cpu.sp, 0x07FA);
        assert_eq!(
            &memory[0x307FA..0x30800],
            &[saved_ip as u8, 0x01, 0x00, 0x10, 0xD7, 0x0E]
        );
        step(&mut cpu, &mut memory); // Repair limit, or MOV AX,BEEFh.
        step(&mut cpu, &mut memory); // IRET.
        assert_eq!(
            (cpu.segment_reg(SegmentReg::Cs), cpu.ip, cpu.sp, cpu.flags),
            (0x1000, saved_ip, 0x0800, 0x0ED7)
        );
    }
    assert_eq!(
        (cpu.ax, cpu.idtr.base, cpu.idtr.limit),
        (0xBEEF, 0x23457, 0x3FF)
    );
    step(&mut cpu, &mut memory);
    assert_eq!(cpu.ip, 0x010B);
}
