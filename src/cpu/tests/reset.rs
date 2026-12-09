use super::super::{DescriptorTableRegister, SegmentState, protected_mode::SegmentDescriptor};
use super::{Cpu, CpuModel, CpuStepResult};
use crate::registers::SegmentReg;

// Intel 80286/80287 PRM (1987), PDF page 184 (printed 10-6): reset values
// and usable DS/ES/SS covering the first 64 KiB. PDF page 329 (printed C-3):
// CS-relative accesses retain base FF0000h until a far JMP or CALL reloads CS.
// https://bitsavers.trailing-edge.com/components/intel/80286/210498-005_80286_and_80287_Programmers_Reference_Manual_1987.pdf

#[test]
fn i286_reset_restores_documented_state_after_protected_mode_execution() {
    let mut cpu = Cpu::new(CpuModel::I80286, 2);
    cpu.msw = 0xFFFF;
    cpu.flags = 0x7FD7;
    cpu.ip = 0x1234;
    cpu.cpl = 3;
    cpu.cs = SegmentState::from_descriptor(
        0x0033,
        SegmentDescriptor {
            base: 0x300000,
            limit: 0x1234,
            access: 0xFB,
        },
    );
    for segment in [SegmentReg::Ds, SegmentReg::Es, SegmentReg::Ss] {
        cpu.set_segment_state(
            segment,
            SegmentState::from_descriptor(
                0x002B,
                SegmentDescriptor {
                    base: 0x200000,
                    limit: 0x001F,
                    access: 0xF3,
                },
            ),
        );
    }
    cpu.idtr = DescriptorTableRegister {
        base: 0x120000,
        limit: 0x0127,
    };
    cpu.halted = true;
    cpu.instruction_fetch_wrapped = true;
    cpu.instruction_bytes = vec![0x26, 0x90];

    cpu.reset();

    assert_eq!(cpu.flags, 0x0002);
    assert_eq!(cpu.msw, 0xFFF0);
    assert_eq!(cpu.ip, 0xFFF0);
    assert_eq!(cpu.cs.value, 0xF000);
    let cs = cpu.cs.cache.as_ref().unwrap();
    assert_eq!((cs.base, cs.limit), (0xFF0000, 0xFFFF));
    for state in [&cpu.ds, &cpu.es, &cpu.ss] {
        assert_eq!(state.value, 0);
        let cache = state.cache.as_ref().expect("reset segments are usable");
        assert_eq!((cache.base, cache.limit), (0, 0xFFFF));
        assert!(cache.is_writable_data());
        assert!(!cache.is_expand_down_data());
    }
    assert_eq!((cpu.idtr.base, cpu.idtr.limit), (0, 0x03FF));
    assert_eq!(cpu.cpl, 0);
    assert!(!cpu.halted);
    assert!(!cpu.instruction_fetch_wrapped);
    assert!(cpu.instruction_bytes.is_empty());
    assert!(cpu.model == CpuModel::I80286);
    assert_eq!(cpu.verbosity, 2);
}

#[test]
fn i286_reset_fetches_from_high_cs_base_and_allows_cs_relative_data_reads() {
    let mut cpu = Cpu::new(CpuModel::I80286, 0);
    let mut memory = vec![0xCC; 0x1000000];
    // MOV AL,CS:[0100h] at the CPU's reset address. Distinct low-memory
    // bytes catch an incorrect 20-bit truncation or a paragraph-derived base.
    memory[0xFFFFF0..0xFFFFF4].copy_from_slice(&[0x2E, 0xA0, 0x00, 0x01]);
    memory[0xFF0100] = 0x5A;
    memory[0xF0100] = 0x11;
    memory[0xFFFF0..0xFFFF4].fill(0xF4);

    cpu.reset();
    // General registers have no asserted reset value; set AX after resetting.
    cpu.ax = 0xA599;

    assert!(matches!(
        cpu.step(memory.as_mut_slice()).unwrap(),
        CpuStepResult::Continue
    ));
    assert_eq!(cpu.ax, 0xA55A);
    assert_eq!(cpu.ip, 0xFFF4);
    assert_eq!(cpu.flags, 0x0002);
    assert_eq!(cpu.cs.value, 0xF000);
    assert_eq!(cpu.cs.cache.as_ref().unwrap().base, 0xFF0000);
}
