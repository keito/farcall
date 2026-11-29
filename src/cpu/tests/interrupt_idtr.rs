use super::{Cpu, CpuError, CpuModel, CpuStepResult, MemoryError};

// In 286 real mode, IDTR.base locates the four-byte IP:CS vector entries.
// The 8088 always uses the IVT at physical zero, irrespective of the IDTR
// fields in this emulator's shared CPU state.
// AMD 286 data book, Protected Mode Initialization:
// https://bitsavers.trailing-edge.com/components/amd/x86/1992_AMD_Personal_Computer_Microprocessors_Data_Book.pdf
// These tests use sufficient IDTR limits and addresses below 1 MiB. They do
// not specify limit-fault handling, A20, or 24-bit address-bus behavior.

fn setup(model: CpuModel) -> (Cpu, Vec<u8>) {
    let mut cpu = Cpu::new(model, 0);
    [cpu.ax, cpu.bx, cpu.cx, cpu.dx, cpu.bp, cpu.si, cpu.di] =
        [0x1111, 0x2222, 0x3333, 0x4444, 0x5555, 0x6666, 0x7777];
    [cpu.cs, cpu.ds, cpu.es, cpu.ss] = [0x1000, 0x4000, 0x5000, 0x3000];
    cpu.ip = 0x0100;
    cpu.sp = 0x0800;
    cpu.msw = 0xFFFE; // Real mode, with MP/EM/TS set to detect accidental changes.
    cpu.gdtr.base = 0xABCDEF;
    cpu.gdtr.limit = 0x1234;
    (cpu, vec![0xCC; 0x100000])
}

fn other_registers(cpu: &Cpu) -> [u16; 10] {
    [
        cpu.ax, cpu.bx, cpu.cx, cpu.dx, cpu.bp, cpu.si, cpu.di, cpu.ds, cpu.es, cpu.ss,
    ]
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

fn step(cpu: &mut Cpu, memory: &mut [u8]) {
    assert!(matches!(cpu.step(memory).unwrap(), CpuStepResult::Continue));
}

fn check_entry(model: CpuModel, base: u32, vector: u8, flags: u16, vector_address: usize) {
    let (mut cpu, mut memory) = setup(model);
    cpu.idtr.base = base;
    cpu.idtr.limit = 0x03FF;
    cpu.ip = 0xABCD; // The caller supplies the return IP to enter_interrupt().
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
    let saved = other_registers(&cpu);
    let saved_system = system_registers(&cpu);
    let mut expected_memory = memory.clone();
    let [flags_low, flags_high] = flags.to_le_bytes();
    expected_memory[0x307FA..0x30800]
        .copy_from_slice(&[0xCD, 0xAB, 0x00, 0x10, flags_low, flags_high]);

    cpu.enter_interrupt(&mut memory, vector).unwrap();

    assert_eq!(
        (cpu.cs, cpu.ip),
        (0x9ABC, 0x1357),
        "IDTR.base={base:06X}, vector={vector:02X}, expected address={vector_address:06X}"
    );
    assert_eq!(cpu.sp, 0x07FA, "push one six-byte real-mode frame");
    assert_eq!(cpu.flags, flags & !0x0300, "clear only IF and TF");
    assert!(!cpu.halted, "interrupt entry wakes the CPU");
    assert_eq!(other_registers(&cpu), saved);
    assert_eq!(system_registers(&cpu), saved_system);
    assert!(memory == expected_memory, "only the stack frame is written");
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
                );
            }
        }
    }
}

#[test]
fn i286_interrupt_entry_still_supports_a_table_at_physical_zero() {
    for vector in [0x00, 0x60, 0x80, 0xFF] {
        check_entry(CpuModel::I80286, 0, vector, 0x0FD7, usize::from(vector) * 4);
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
        check_entry(CpuModel::I80286, base, vector, 0x0FD7, address);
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
            let mut expected_registers = other_registers(&cpu);
            let mut expected_memory = memory.clone();

            step(&mut cpu, &mut memory); // LIDT.
            assert_eq!((cpu.cs, cpu.ip, cpu.sp), (0x1000, 0x0106, 0x0800));
            assert_eq!(
                system_registers(&cpu),
                (0xFFFE, 0xABCDEF, 0x1234, base, 0x03FF)
            );
            assert_eq!(cpu.flags, flags);
            assert_eq!(other_registers(&cpu), expected_registers);
            assert!(memory == expected_memory);

            // CPU decoding reports an interrupt event; Machine normally calls
            // enter_interrupt to deliver it. Do both explicitly in this test.
            assert!(matches!(
                cpu.step(&mut memory).unwrap(),
                CpuStepResult::Interrupt(0x60)
            ));
            assert_eq!((cpu.cs, cpu.ip, cpu.sp), (0x1000, 0x0108, 0x0800));
            assert_eq!(cpu.flags, flags);
            assert!(memory == expected_memory, "decoding does not push a frame");

            cpu.enter_interrupt(&mut memory, 0x60).unwrap();
            let [flags_low, flags_high] = flags.to_le_bytes();
            expected_memory[0x307FA..0x30800]
                .copy_from_slice(&[0x08, 0x01, 0x00, 0x10, flags_low, flags_high]);
            assert_eq!((cpu.cs, cpu.ip, cpu.sp), (0x6000, 0x0400, 0x07FA));
            assert_eq!(cpu.flags, flags & !0x0300);
            assert_eq!(other_registers(&cpu), expected_registers);
            assert!(memory == expected_memory);

            step(&mut cpu, &mut memory); // MOV AX,BEEFh.
            expected_registers[0] = 0xBEEF;
            assert_eq!((cpu.cs, cpu.ip, cpu.sp), (0x6000, 0x0403, 0x07FA));
            assert_eq!(cpu.flags, flags & !0x0300);
            assert_eq!(other_registers(&cpu), expected_registers);
            assert!(memory == expected_memory);

            step(&mut cpu, &mut memory); // IRET.
            assert_eq!((cpu.cs, cpu.ip, cpu.sp), (0x1000, 0x0108, 0x0800));
            assert_eq!(cpu.flags, flags);
            assert_eq!(other_registers(&cpu), expected_registers);
            assert!(
                memory == expected_memory,
                "IRET leaves the saved frame in RAM"
            );

            step(&mut cpu, &mut memory); // Resume the caller's NOP.
            assert_eq!((cpu.cs, cpu.ip, cpu.sp), (0x1000, 0x0109, 0x0800));
            assert_eq!(cpu.flags, flags);
            assert_eq!(other_registers(&cpu), expected_registers);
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
        let saved = other_registers(&cpu);
        let saved_system = system_registers(&cpu);
        let mut expected_memory = memory.clone();

        assert!(
            matches!(cpu.step(&mut memory).unwrap(), CpuStepResult::Interrupt(v) if v == vector)
        );
        assert_eq!(cpu.ip, return_ip);
        assert_eq!(cpu.sp, 0x0800);
        assert!(memory == expected_memory);
        cpu.enter_interrupt(&mut memory, vector).unwrap();
        let [ip_low, ip_high] = return_ip.to_le_bytes();
        expected_memory[0x307FA..0x30800]
            .copy_from_slice(&[ip_low, ip_high, 0x00, 0x10, 0xD7, 0x0E]);

        assert_eq!((cpu.cs, cpu.ip, cpu.sp), (0x6000, 0x0400, 0x07FA));
        assert_eq!(cpu.flags, 0x0CD7);
        assert_eq!(other_registers(&cpu), saved);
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
    let saved = other_registers(&cpu);
    let saved_system = system_registers(&cpu);
    let mut expected_memory = memory.clone();

    assert!(matches!(
        cpu.step(&mut memory).unwrap(),
        CpuStepResult::Interrupt(6)
    ));
    assert_eq!((cpu.cs, cpu.ip, cpu.sp), (0x1000, 0x0100, 0x0800));
    assert_eq!(cpu.flags, 0x0ED7);
    assert!(memory == expected_memory);
    cpu.enter_interrupt(&mut memory, 6).unwrap();
    expected_memory[0x307FA..0x30800].copy_from_slice(&[0x00, 0x01, 0x00, 0x10, 0xD7, 0x0E]);
    assert_eq!((cpu.cs, cpu.ip, cpu.sp), (0x6000, 0x0400, 0x07FA));
    assert_eq!(cpu.flags, 0x0CD7);
    assert!(memory == expected_memory);

    step(&mut cpu, &mut memory);

    assert_eq!((cpu.cs, cpu.ip, cpu.sp), (0x1000, 0x0100, 0x0800));
    assert_eq!(cpu.flags, 0x0ED7);
    assert_eq!(other_registers(&cpu), saved);
    assert_eq!(system_registers(&cpu), saved_system);
    assert!(memory == expected_memory);
}

#[test]
fn i286_truncated_relocated_vectors_report_host_memory_errors() {
    for available in 0..4 {
        let (mut cpu, mut memory) = setup(CpuModel::I80286);
        cpu.idtr.base = 0x20000;
        cpu.ss = 0x1000; // The entire stack frame fits below the truncated IVT.
        cpu.flags = 0x0ED7;
        memory[0x00180..0x00184].copy_from_slice(&[0x00, 0x04, 0x00, 0x60]);
        memory.truncate(0x20180 + available);

        assert!(matches!(
            cpu.enter_interrupt(&mut memory, 0x60),
            Err(CpuError::MemoryError(MemoryError::OutOfBoundsAccess(_)))
        ));
        // Host RAM failures impose no atomic rollback or partial-frame contract.
    }
}
