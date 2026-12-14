//! Shared byte/word string-input fixtures; guest expectations remain in each suite.

use super::{
    BiosKeyboard, CgaVideo, Cpu, CpuModel, Dma, Fdc, KeyboardInputMode, LoadMode, Machine,
    MachineStepResult, PcKeyboard, Pic, Pit, Ppi,
};
use crate::cpu::tests::support::registers;
use crate::machine::tests::memory_with_fill;
use crate::registers::SegmentReg;

pub(super) fn machine_for(instruction: &[u8], port: u16) -> Machine {
    let mut machine = Machine {
        model: super::MachineModel::IbmAt,
        at_keyboard_controller: None,
        vga_video: None,
        rtc_cmos: None,
        bios: None,
        bios_keyboard: BiosKeyboard::new(),
        cga_video: CgaVideo::new(),
        cpu: Cpu::new(CpuModel::I80286, 0),
        dma: Dma::new(),
        dos: None,
        dosbox_integration: None,
        fdc: Fdc::new(),
        floppy_images: [None, None],
        keyboard_input_mode: KeyboardInputMode::BiosKeystrokes,
        load_mode: LoadMode::Rom,
        memory: memory_with_fill(0x60000, 0xCC),
        pc_keyboard: PcKeyboard::new(),
        pic: Pic::new(super::MachineModel::IbmAt),
        pit: Pit::new(),
        pit_cycle_remainder: 0,
        post_code: 0xFF,
        ppi: Ppi::new(),
        synthetic_int09_pending: false,
        xt_cf: None,
        total_elapsed_cycles: 0,
        verbosity: 0,
    };
    [
        machine.cpu.ax,
        machine.cpu.cx,
        machine.cpu.dx,
        machine.cpu.bx,
        machine.cpu.sp,
        machine.cpu.bp,
        machine.cpu.si,
        machine.cpu.di,
    ] = [0x5A3C, 0x2345, port, 0x3456, 0x0800, 0x4567, 0x6789, 0x0200];
    machine.cpu.set_real_mode_segment(SegmentReg::Cs, 0x1000);
    machine.cpu.set_real_mode_segment(SegmentReg::Ds, 0x2000);
    machine.cpu.set_real_mode_segment(SegmentReg::Es, 0x3000);
    machine.cpu.set_real_mode_segment(SegmentReg::Ss, 0x4000);
    machine.cpu.ip = 0x0100;
    machine.memory.ram_mut()[0x10100..0x10100 + instruction.len()].copy_from_slice(instruction);
    machine
}

#[track_caller]
pub(super) fn step(machine: &mut Machine) {
    assert!(matches!(
        machine.step().unwrap(),
        MachineStepResult::Continue
    ));
}

#[track_caller]
pub(super) fn check_input(machine: &mut Machine, bytes: &[u8], di: u16, cx: u16, ip: u16) {
    let mut expected_registers = registers(&machine.cpu);
    expected_registers.cx = cx;
    expected_registers.di = di;
    let flags = machine.cpu.flags;
    let mut expected_memory = machine.memory.ram().to_vec();
    let address =
        usize::from(machine.cpu.segment_reg(SegmentReg::Es)) * 16 + usize::from(machine.cpu.di);
    expected_memory[address..address + bytes.len()].copy_from_slice(bytes);

    step(machine);

    assert_eq!(
        registers(&machine.cpu),
        expected_registers,
        "INS preserves AX, DX, SI, segments and other registers"
    );
    assert_eq!(machine.cpu.ip, ip);
    assert_eq!(machine.cpu.flags, flags, "INS preserves all FLAGS");
    assert!(
        machine.memory.ram() == expected_memory,
        "write exactly the input bytes at old ES:DI in little-endian order"
    );
}
