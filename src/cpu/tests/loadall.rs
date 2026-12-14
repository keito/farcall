use super::support::{CpuSnapshot, instruction_privilege_fixture, step};
use super::{Cpu, CpuFault, CpuModel, CpuStepResult, SegmentReg};

// Intel, Undocumented iAPX 286 Test Instruction, "LOADALL Memory Area Format":
// https://www.pcjs.org/documents/manuals/intel/80286/loadall/
fn fixture(cpl: Option<u8>) -> (Cpu, Vec<u8>) {
    let (cpu, mut memory) =
        instruction_privilege_fixture(CpuModel::I80286, cpl, 0x0002, 0x100, &[0x0F, 0x05]);
    memory[0x800..0x866].fill(0);
    (cpu, memory)
}

#[test]
fn loadall_real_mode_uses_independent_cached_bases_for_fetch_and_extended_memory_copy() {
    let (mut cpu, mut memory) = fixture(None);
    cpu.set_real_mode_segment(SegmentReg::Ds, 0x0100);
    memory.resize(0x100002, 0xCC);

    // Like DOS 6.22 HIMEM.SYS, give DS and ES the same visible value but
    // point ES at 1 MiB. CS=1 also has a base independent of its value.
    memory[0x806..0x808].copy_from_slice(&0xFFF0u16.to_le_bytes());
    memory[0x81A..0x81C].copy_from_slice(&0xA749u16.to_le_bytes());
    memory[0x81E..0x826].copy_from_slice(&[0, 0x80, 0x80, 0, 1, 0, 0, 0x80]); // DS SS CS ES
    memory[0x836..0x83C].copy_from_slice(&[0, 0, 0x10, 0x92, 0xFF, 0xFF]); // ES
    memory[0x83C..0x842].copy_from_slice(&[0, 0, 0, 0x92, 0xFF, 0xFF]); // CS
    memory[0x842..0x848].copy_from_slice(&[0, 8, 0, 0x92, 0xFF, 0xFF]); // SS
    memory[0x848..0x84E].copy_from_slice(&[0x82, 0x40, 0, 0x92, 0xFF, 0xFF]); // DS
    memory[0xA749] = 0xA5; // MOVSW
    memory[0x4082..0x4084].copy_from_slice(&[0xAD, 0xDE]);

    step(&mut cpu, &mut memory);
    assert!(!cpu.is_protected_mode());
    assert_eq!((cpu.cs.value, cpu.ip), (1, 0xA749));
    assert_eq!((cpu.ds.value, cpu.es.value), (0x8000, 0x8000));
    step(&mut cpu, &mut memory);
    assert_eq!(&memory[0x100000..0x100002], &[0xAD, 0xDE]);
    assert_eq!(&memory[0x80000..0x80002], &[0xCC, 0xCC]);
}

#[test]
fn loadall_enters_protected_mode_and_restores_state_without_descriptor_lookups() {
    let (mut cpu, mut memory) = fixture(None);
    memory[0x806..0x808].copy_from_slice(&0xFFF5u16.to_le_bytes());
    // The new protected-mode FLAGS include IOPL and NT. The selectors' low
    // bits differ from the cached CS and SS privilege level (ring 2).
    for (dst, word) in memory[0x816..0x836].chunks_exact_mut(2).zip([
        0x28u16, 0x6003, 0x1234, 0x30, // TR, FLAGS, IP, LDTR
        0x18, 0x10, 0x08, 0x20, // DS, SS, CS, ES
        0xD101, 0x5102, 0xB103, 0x5104, // DI, SI, BP, SP
        0xB005, 0xD006, 0xC007, 0xA008, // BX, DX, CX, AX
    ]) {
        dst.copy_from_slice(&word.to_le_bytes());
    }
    // Six-byte cache records. The GDT and LDT are outside the test memory.
    for (dst, record) in memory[0x836..0x866].chunks_exact_mut(6).zip([
        [0x11, 0x22, 0x33, 0xF3, 0x34, 0x12], // ES
        [0x22, 0x33, 0x44, 0xDB, 0x45, 0x23], // CS
        [0x33, 0x44, 0x55, 0xD3, 0xFF, 0xFF], // SS
        [0x44, 0x55, 0x66, 0xF1, 0x67, 0x45], // DS
        [0x55, 0x66, 0x77, 0, 0xFF, 0x01],    // GDTR
        [0x66, 0x77, 0x88, 0x82, 0xFF, 0x02], // LDTR
        [0x77, 0x88, 0x99, 0, 0xFF, 0x03],    // IDTR
        [0x88, 0x99, 0xAA, 0x83, 0x2B, 0],    // TR
    ]) {
        dst.copy_from_slice(&record);
    }
    let before = memory.clone();
    step(&mut cpu, &mut memory);
    assert_eq!(
        CpuSnapshot::new(&cpu),
        CpuSnapshot {
            general: [
                0xA008, 0xC007, 0xD006, 0xB005, 0x5104, 0xB103, 0x5102, 0xD101
            ],
            segments: [
                (0x08, Some((0x443322, 0x2345, 0xDB))),
                (0x18, Some((0x665544, 0x4567, 0xF1))),
                (0x20, Some((0x332211, 0x1234, 0xF3))),
                (0x10, Some((0x554433, 0xFFFF, 0xD3))),
                (0x30, Some((0x887766, 0x02FF, 0x82))),
                (0x28, Some((0xAA9988, 0x002B, 0x83))),
            ],
            tables: [(0x776655, 0x01FF), (0x998877, 0x03FF)],
            ip: 0x1234,
            flags: 0x6003,
            msw: 0xFFF5,
            cpl: 2,
            halted: false,
        }
    );
    assert!(memory == before);
}

#[test]
fn loadall_at_ring_zero_cannot_clear_protection_enable() {
    let (mut cpu, mut memory) = fixture(Some(0));
    memory[0x806..0x808].copy_from_slice(&0xFFF8u16.to_le_bytes());
    memory[0x83C..0x842].copy_from_slice(&[0, 0, 0, 0x9B, 0xFF, 0xFF]); // CS
    memory[0x842..0x848].copy_from_slice(&[0, 0, 0, 0x93, 0xFF, 0xFF]); // SS
    step(&mut cpu, &mut memory);
    assert_eq!(cpu.msw, 0xFFF9);
}

#[test]
fn loadall_outside_ring_zero_faults_before_reading_the_state_block() {
    for cpl in 1..=3 {
        let (mut cpu, mut memory) = fixture(Some(cpl));
        memory.truncate(0x800); // Any attempt to read the block would fail.
        let before = CpuSnapshot::new(&cpu);
        let result = cpu.step(memory.as_mut_slice()).unwrap();
        assert!(matches!(
            result,
            CpuStepResult::Fault {
                fault: CpuFault::GeneralProtection(0),
                restart_ip: 0x100,
            }
        ));
        assert_eq!(CpuSnapshot::new(&cpu), before);
    }
}
