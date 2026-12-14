use super::{MachineModel, machine_for_program};
use crate::cpu::Flag;
use crate::cpu::tests::support::{segment, write_descriptor};
use crate::registers::SegmentReg;

// Raise IRQ3 between loading SS and SP. An early interrupt would push its
// frame into application data at the old SP in the new segment.
fn check_stack_switch(protected: bool, load_ss: &[u8]) {
    let mut program = Vec::new();
    if protected {
        program.extend_from_slice(&[0x0F, 0x01, 0x16, 0x00, 0x02]); // LGDT [0200h]
    }
    program.extend_from_slice(load_ss);
    program.extend_from_slice(&[0xBC, 0x00, 0x80]); // MOV SP,8000h
    let resume_ip = 0x100 + program.len() as u16;
    let mut machine = machine_for_program(MachineModel::IbmAt, &program);
    let ram = machine.memory.ram_mut();
    ram[0x10300] = 0x90; // Handler starts with NOP.
    let new_ss: u16 = if protected {
        ram[0x10200..0x10206].copy_from_slice(&[0x17, 0, 0, 0x08, 0, 0]);
        write_descriptor(ram, 0x808, 0x10000, 0xFFFF, 0x9B);
        write_descriptor(ram, 0x810, 0x20000, 0xFFFF, 0x93);
        // Vector 0Bh, interrupt gate to 0008:0300.
        ram[0x58..0x60].copy_from_slice(&[0, 3, 8, 0, 0, 0x86, 0, 0]);
        machine.step().unwrap();
        machine.cpu.msw |= 1;
        machine.cpu.cs = segment(8, 0x10000, 0xFFFF, 0x9B);
        0x10
    } else {
        ram[0x2C..0x30].copy_from_slice(&[0, 3, 0, 0x10]); // Vector 0Bh, 1000:0300.
        0x2000
    };
    machine.cpu.ax = new_ss;
    machine.cpu.sp = 0x2330;
    machine.memory.ram_mut()[0x12330..0x12332].copy_from_slice(&new_ss.to_le_bytes());
    machine.memory.ram_mut()[0x2232A..0x22332].fill(0xA5);
    machine.cpu.set_flag(Flag::InterruptEnable, true);
    machine.step().unwrap();
    assert_eq!(machine.cpu.segment_reg(SegmentReg::Ss), new_ss);
    assert!(machine.cpu.flag(Flag::InterruptEnable));

    machine.pic.set_irq_line(3, true);
    machine.step().unwrap();
    assert!(machine.pic.interrupt_pending(), "IRQ3 taken before MOV SP");
    assert_eq!((machine.cpu.ip, machine.cpu.sp), (resume_ip, 0x8000));

    machine.step().unwrap();
    assert!(!machine.pic.interrupt_pending());
    assert_eq!((machine.cpu.ip, machine.cpu.sp), (0x0301, 0x7FFA));
    let ram = machine.memory.ram();
    assert_eq!(&ram[0x27FFA..0x27FFC], &resume_ip.to_le_bytes());
    assert_eq!(&ram[0x2232A..0x22332], &[0xA5; 8]);
}

#[test]
fn protected_mode_mov_ss_and_pop_ss_defer_irq_through_mov_sp() {
    check_stack_switch(true, &[0x8E, 0xD0]); // MOV SS,AX
    check_stack_switch(true, &[0x17]); // POP SS
}

#[test]
fn real_mode_mov_ss_defers_irq_through_mov_sp() {
    check_stack_switch(false, &[0x8E, 0xD0]);
}
