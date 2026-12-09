use super::super::SegmentState;
use super::{Cpu, CpuModel, CpuStepResult};
use crate::registers::SegmentReg;

fn segment_state(cpu: &Cpu, reg: SegmentReg) -> &SegmentState {
    match reg {
        SegmentReg::Cs => &cpu.cs,
        SegmentReg::Ds => &cpu.ds,
        SegmentReg::Es => &cpu.es,
        SegmentReg::Ss => &cpu.ss,
    }
}

fn assert_real_mode_segment(cpu: &Cpu, reg: SegmentReg, value: u16, base: u32) {
    let state = segment_state(cpu, reg);
    assert_eq!(cpu.segment_reg(reg), value);
    assert_eq!(state.value, value);
    let cache = state.cache.as_ref().expect("segment must be usable");
    assert_eq!(cache.base, base);
    assert_eq!(cache.limit, 0xFFFF);
    assert!(cache.is_present());
    assert!(cache.is_writable_data());
    assert_eq!(cache.access & 0x04, 0, "segment must expand up");
}

#[test]
fn real_mode_mov_pop_lds_and_les_refresh_the_destination_segment_cache() {
    let cases: &[(&[u8], SegmentReg)] = &[
        (&[0x8E, 0xC0], SegmentReg::Es),             // MOV ES, AX
        (&[0x8E, 0xD0], SegmentReg::Ss),             // MOV SS, AX
        (&[0x8E, 0xD8], SegmentReg::Ds),             // MOV DS, AX
        (&[0x8E, 0x06, 0x02, 0x02], SegmentReg::Es), // MOV ES, [0202h]
        (&[0x8E, 0x16, 0x02, 0x02], SegmentReg::Ss), // MOV SS, [0202h]
        (&[0x8E, 0x1E, 0x02, 0x02], SegmentReg::Ds), // MOV DS, [0202h]
        (&[0x07], SegmentReg::Es),                   // POP ES
        (&[0x17], SegmentReg::Ss),                   // POP SS
        (&[0x1F], SegmentReg::Ds),                   // POP DS
        (&[0xC4, 0x06, 0x00, 0x02], SegmentReg::Es), // LES AX, [0200h]
        (&[0xC5, 0x06, 0x00, 0x02], SegmentReg::Ds), // LDS AX, [0200h]
    ];
    for &(instruction, destination) in cases {
        for model in [CpuModel::I8088, CpuModel::I80286] {
            let mut cpu = Cpu::new(model, 0);
            cpu.ax = 0x1234;
            cpu.sp = 0x0800;
            let flags = cpu.flags;
            let mut memory = vec![0; 0x1000];
            memory[..instruction.len()].copy_from_slice(instruction);
            memory[0x0200..0x0204].copy_from_slice(&[0x78, 0x56, 0x34, 0x12]);
            memory[0x0800..0x0802].copy_from_slice(&[0x34, 0x12]);

            assert!(matches!(
                cpu.step(memory.as_mut_slice()).unwrap(),
                CpuStepResult::Continue
            ));

            assert_real_mode_segment(&cpu, destination, 0x1234, 0x12340);
            assert_eq!(cpu.ip, instruction.len() as u16);
            assert_eq!(cpu.flags, flags);
        }
    }
}

#[test]
fn real_mode_far_calls_jumps_and_returns_refresh_the_cs_cache() {
    let cases: &[&[u8]] = &[
        &[0x9A, 0x78, 0x56, 0x34, 0x12], // CALL FAR 1234h:5678h
        &[0xEA, 0x78, 0x56, 0x34, 0x12], // JMP FAR 1234h:5678h
        &[0xFF, 0x1E, 0x00, 0x02],       // CALL FAR [0200h]
        &[0xFF, 0x2E, 0x00, 0x02],       // JMP FAR [0200h]
        &[0xCA, 0x02, 0x00],             // RETF 2
        &[0xCB],                         // RETF
        &[0xCF],                         // IRET
    ];
    for &instruction in cases {
        for model in [CpuModel::I8088, CpuModel::I80286] {
            let mut cpu = Cpu::new(model, 0);
            cpu.sp = 0x0800;
            let flags = cpu.flags;
            let mut memory = vec![0; 0x1000];
            memory[..instruction.len()].copy_from_slice(instruction);
            memory[0x0200..0x0204].copy_from_slice(&[0x78, 0x56, 0x34, 0x12]);
            memory[0x0800..0x0804].copy_from_slice(&[0x78, 0x56, 0x34, 0x12]);
            memory[0x0804..0x0806].copy_from_slice(&flags.to_le_bytes());

            assert!(matches!(
                cpu.step(memory.as_mut_slice()).unwrap(),
                CpuStepResult::Continue
            ));

            assert_real_mode_segment(&cpu, SegmentReg::Cs, 0x1234, 0x12340);
            assert_eq!(cpu.ip, 0x5678);
            assert_eq!(cpu.flags, flags);
        }
    }
}

#[test]
fn real_mode_interrupt_delivery_and_iret_refresh_cs_in_both_directions() {
    for model in [CpuModel::I8088, CpuModel::I80286] {
        let mut cpu = Cpu::new(model, 0);
        cpu.set_real_mode_segment(SegmentReg::Cs, 0x1000);
        cpu.ip = 0x0100;
        cpu.sp = 0x0800;
        cpu.flags = cpu.normalize_flags(0x0FD7);
        let flags = cpu.flags;
        let mut memory = vec![0; 0x20000];
        memory[0x0084..0x0088].copy_from_slice(&[0x00, 0x02, 0x34, 0x12]);
        memory[0x12540] = 0xCF; // IRET at 1234h:0200h

        cpu.enter_interrupt(memory.as_mut_slice(), 0x21, 0x0100, true)
            .unwrap();

        assert_real_mode_segment(&cpu, SegmentReg::Cs, 0x1234, 0x12340);
        assert_eq!((cpu.ip, cpu.sp), (0x0200, 0x07FA));

        assert!(matches!(
            cpu.step(memory.as_mut_slice()).unwrap(),
            CpuStepResult::Continue
        ));

        assert_real_mode_segment(&cpu, SegmentReg::Cs, 0x1000, 0x10000);
        assert_eq!((cpu.ip, cpu.sp, cpu.flags), (0x0100, 0x0800, flags));
    }
}
