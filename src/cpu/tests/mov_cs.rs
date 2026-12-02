use super::{Cpu, CpuModel, CpuStepResult};
use crate::registers::{Reg16, SegmentReg};

// MOV CS,r/m16 (8E /1) is invalid on the 286, including in real mode.
// MOV r/m16,CS (8C /1) remains valid.
// Intel 80286/80287 PRM (1987), PDF page 220, printed B-12 (#UD):
// https://bitsavers.trailing-edge.com/components/intel/80286/210498-005_80286_and_80287_Programmers_Reference_Manual_1987.pdf#page=220
// These tests exercise real-mode fault reporting and delivery only.

fn registers(cpu: &Cpu) -> [u16; 8] {
    [
        cpu.ax, cpu.cx, cpu.dx, cpu.bx, cpu.sp, cpu.bp, cpu.si, cpu.di,
    ]
}

fn segments(cpu: &Cpu) -> [(u16, Option<(u32, u16, u8)>); 4] {
    [&cpu.cs, &cpu.ds, &cpu.es, &cpu.ss].map(|state| {
        (
            state.value,
            state
                .cache
                .as_ref()
                .map(|cache| (cache.base, cache.limit, cache.access)),
        )
    })
}

fn setup(instruction: &[u8], start_ip: u16) -> (Cpu, Vec<u8>) {
    let mut cpu = Cpu::new(CpuModel::I80286, 0);
    [
        cpu.ax, cpu.cx, cpu.dx, cpu.bx, cpu.sp, cpu.bp, cpu.si, cpu.di,
    ] = [
        0xA55A, 0x2345, 0xF000, 0x0200, 0x0800, 0x0400, 0x0010, 0x0020,
    ];
    cpu.set_real_mode_segment(SegmentReg::Cs, 0x1000);
    cpu.set_real_mode_segment(SegmentReg::Ds, 0x2000);
    cpu.set_real_mode_segment(SegmentReg::Ss, 0x3000);
    cpu.set_real_mode_segment(SegmentReg::Es, 0x4000);
    cpu.ip = start_ip;
    cpu.flags = 0x0FD7;
    cpu.msw = 0xFFFE; // PE clear; MP, EM and TS set.
    let mut memory = vec![0xCC; 0x50000];
    let start = 0x10000 + usize::from(start_ip);
    memory[start..start + instruction.len()].copy_from_slice(instruction);
    (cpu, memory)
}

fn expect_ud(cpu: &mut Cpu, memory: &mut [u8]) -> u16 {
    let start_ip = cpu.ip;
    let saved_registers = registers(cpu);
    let saved_segments = segments(cpu);
    let flags = cpu.flags;
    let msw = cpu.msw;
    let original_memory = memory.to_vec();

    let result = cpu.step(memory).expect("MOV CS must report a guest fault");
    let restart_ip = match result {
        CpuStepResult::Interrupt { vector, restart_ip } => {
            assert_eq!(vector, 6, "MOV CS raises #UD, not a protection fault");
            restart_ip
        }
        _ => panic!("MOV CS must raise exception 6 instead of executing"),
    };

    assert_eq!(restart_ip, start_ip, "restart before any prefixes");
    assert_eq!(cpu.ip, start_ip, "rewind before interrupt delivery");
    assert_eq!(registers(cpu), saved_registers);
    assert_eq!(
        segments(cpu),
        saved_segments,
        "preserve visible values and caches"
    );
    assert_eq!(cpu.flags, flags);
    assert_eq!(cpu.msw, msw);
    assert!(!cpu.halted);
    assert!(
        memory == original_memory,
        "reporting a fault must not push a frame"
    );
    restart_ip
}

#[test]
fn i286_mov_cs_from_every_register_raises_ud_without_changing_state() {
    for source in 0..8u8 {
        for flags in [0x0002, 0x0FD7] {
            // Includes 8E CA (MOV CS,DX), the test286 POST 03 regression.
            let instruction = [0x8E, 0xC8 | source];
            let (mut cpu, mut memory) = setup(&instruction, 0x0100);
            cpu.flags = flags;
            expect_ud(&mut cpu, &mut memory);
        }
    }
}

#[test]
fn i286_mov_cs_from_memory_raises_ud_with_addressing_modes_and_overrides() {
    // /1 selects CS. All sources are valid, backed words, so a missing #UD
    // cannot be hidden by a segment-limit or host-memory error.
    let forms: &[&[u8]] = &[
        &[0x0E, 0x00, 0x06], // [0600h], default DS
        &[0x08],             // [BX+SI], default DS
        &[0x0A],             // [BP+SI], default SS
        &[0x4E, 0xF0],       // [BP-10h], signed disp8, default SS
        &[0x8B, 0x34, 0x12], // [BP+DI+1234h], disp16, default SS
    ];
    for &form in forms {
        for prefix in [&[][..], &[0x26], &[0x2E], &[0x36], &[0x3E], &[0x26, 0x3E]] {
            let instruction: Vec<u8> = prefix
                .iter()
                .copied()
                .chain([0x8E])
                .chain(form.iter().copied())
                .collect();
            let (mut cpu, mut memory) = setup(&instruction, 0x0100);
            expect_ud(&mut cpu, &mut memory);
        }
    }
}

#[test]
fn i286_mov_cs_ud_frame_and_iret_preserve_the_prefixed_instruction_start() {
    for instruction in [&[0x8E, 0xCA][..], &[0x26, 0x3E, 0x8E, 0xCA]] {
        // A complete instruction may end at FFFFh; its next IP would wrap.
        let boundary = 0u16.wrapping_sub(instruction.len() as u16);
        for start_ip in [0x0100, boundary] {
            let (mut cpu, mut memory) = setup(instruction, start_ip);
            let saved_registers = registers(&cpu);
            let saved_segments = segments(&cpu);
            let flags = cpu.flags;
            memory[0x18..0x1C].copy_from_slice(&[0x00, 0x04, 0x00, 0x40]); // Vector 6.
            memory[0x40400] = 0xCF; // IRET.
            let restart_ip = expect_ud(&mut cpu, &mut memory);
            let mut expected_memory = memory.clone();
            let [lo, hi] = start_ip.to_le_bytes();
            let [fl, fh] = flags.to_le_bytes();
            expected_memory[0x307FA..0x30800].copy_from_slice(&[lo, hi, 0x00, 0x10, fl, fh]);

            cpu.enter_interrupt(&mut memory, 6, restart_ip).unwrap();

            assert_eq!(
                (cpu.segment_reg(SegmentReg::Cs), cpu.ip, cpu.sp),
                (0x4000, 0x0400, 0x07FA)
            );
            assert_eq!(cpu.flags, flags & !0x0300, "clear IF and TF on entry");
            assert!(
                memory == expected_memory,
                "#UD has a six-byte frame, no error code"
            );

            assert!(matches!(
                cpu.step(&mut memory).unwrap(),
                CpuStepResult::Continue
            ));
            assert_eq!(
                cpu.ip, start_ip,
                "IRET returns to MOV CS, including prefixes"
            );
            assert_eq!(registers(&cpu), saved_registers);
            assert_eq!(segments(&cpu), saved_segments);
            assert_eq!(cpu.flags, flags);
            assert_eq!(cpu.msw, 0xFFFE);
            assert!(memory == expected_memory);
        }
    }
}

#[test]
fn i286_mov_from_cs_to_a_register_remains_valid() {
    for destination in 0..8u8 {
        let (mut cpu, mut memory) = setup(&[0x8C, 0xC8 | destination], 0x0100);
        let saved_segments = segments(&cpu);
        let mut expected_registers = registers(&cpu);
        expected_registers[usize::from(destination)] = 0x1000;
        let original_memory = memory.clone();

        assert!(matches!(
            cpu.step(&mut memory).unwrap(),
            CpuStepResult::Continue
        ));

        assert_eq!(cpu.reg16(Reg16::try_from(destination).unwrap()), 0x1000);
        assert_eq!(registers(&cpu), expected_registers);
        assert_eq!(segments(&cpu), saved_segments);
        assert_eq!(cpu.ip, 0x0102);
        assert_eq!(cpu.flags, 0x0FD7);
        assert!(memory == original_memory);
    }
}
