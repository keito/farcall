use super::string_input::{
    FIFO, INPUT_BYTES, check_input, check_rep_input, fifo_machine, machine_for,
};
use super::{Machine, step};
use crate::cpu::tests::support::registers;
use crate::cpu::{CpuFault, CpuStepResult};
use crate::machine::at_keyboard_controller::AtKeyboardController;
use crate::machine::tests::resize_memory;
use crate::memory::MemoryBus;
use crate::registers::SegmentReg;

// INSW writes a little-endian word to ES:DI, ignores segment overrides, moves DI
// by +/-2 and preserves FLAGS/AX. REP counts words; real-mode DI=FFFFh raises
// #GP(13) with restart IP, except when REP has CX=0 and does no input at all.
// https://bitsavers.trailing-edge.com/components/intel/80286/210498-005_80286_and_80287_Programmers_Reference_Manual_1987.pdf

fn pic_word(machine: &mut Machine, low: u8, high: u8) {
    // The PIC is an 8-bit device: a word input at 20h reads IRR at 20h and
    // IMR at 21h. This provides independent known low/high bytes without a
    // new device mock. Keep IF clear when requesting arbitrary IRQ bits.
    machine.cpu.dx = 0x20;
    for line in 0..8 {
        if low & (1 << line) != 0 {
            machine.pic.set_irq_line(line, true);
        }
    }
    machine.pic.write(0x21, high);
}

#[test]
fn i286_insw_without_rep_stores_words_and_moves_di_by_two_in_both_directions() {
    for (di, flags, cx, bytes, final_di) in [
        (0x0200, 0x0002, 0, [0x00, 0x00], 0x0202),
        (0x0200, 0x0DD7, 1, [0x34, 0xA5], 0x01FE),
        (0x0000, 0x0DD7, 0xFFFF, [0xFF, 0xFF], 0xFFFE),
        (0x0001, 0x0DD7, 0, [0x80, 0], 0xFFFF), // Unaligned word.
        (0xFFFD, 0x09D7, 0xFFFF, [0, 0x80], 0xFFFF),
        (0xFFFE, 0x09D7, 1, [0x34, 0xA5], 0x0000),
    ] {
        let mut machine = machine_for(&[0x6D], 0x20);
        machine.cpu.di = di;
        machine.cpu.cx = cx;
        machine.cpu.flags = flags;
        pic_word(&mut machine, bytes[0], bytes[1]);
        check_input(&mut machine, &bytes, final_di, cx, 0x0101);
    }
}

#[test]
fn i286_insw_applies_a20_per_byte_and_validates_mapped_destinations() {
    for (a20_enabled, memory_len, high_byte_address) in [
        // Without an AT controller, retain the full 24-bit destination.
        (None, 0x100001, 0x100000),
        (Some(true), 0x100001, 0x100000),
        // Disabled A20 maps the high byte to zero, preserving 100000h.
        (Some(false), 0x100001, 0),
        // Raw address 100000h is outside this RAM allocation, but its mapped
        // address is valid. Validation must accept the complete word.
        (Some(false), 0x100000, 0),
    ] {
        let mut machine = machine_for(&[0x6D], 0x20);
        resize_memory(&mut machine.memory, memory_len, 0xCC);
        machine.cpu.set_real_mode_segment(SegmentReg::Es, 0xFFFF);
        machine.cpu.di = 0x000F;
        machine.cpu.flags = 0x09D7; // IF and DF clear; other FLAGS preserved.
        if let Some(enabled) = a20_enabled {
            machine.at_keyboard_controller = Some(AtKeyboardController::new());
            machine.write_port8(0x64, 0xD1).unwrap();
            machine
                .write_port8(0x60, if enabled { 0x03 } else { 0x01 })
                .unwrap();
        }
        pic_word(&mut machine, 0x34, 0xA5);

        let mut expected_registers = registers(&machine.cpu);
        expected_registers.di = 0x0011;
        let mut expected_memory = machine.memory.ram().to_vec();
        expected_memory[0xFFFFF] = 0x34;
        expected_memory[high_byte_address] = 0xA5;

        step(&mut machine);

        assert_eq!(registers(&machine.cpu), expected_registers);
        assert_eq!(machine.cpu.ip, 0x0101);
        assert_eq!(machine.cpu.flags, 0x09D7);
        assert!(
            machine.memory.ram() == expected_memory,
            "A20={a20_enabled:?}, RAM length={memory_len:X}: write only the two mapped bytes"
        );
    }
}

#[test]
fn i286_insw_ignores_segment_overrides_and_writes_only_es_di() {
    for prefixes in [
        &[][..],
        &[0x26],
        &[0x2E],
        &[0x36],
        &[0x3E],
        &[0x26, 0x2E, 0x36, 0x3E],
    ] {
        let instruction: Vec<u8> = prefixes.iter().copied().chain([0x6D]).collect();
        for (flags, di) in [(0x09D7, 0x0202), (0x0DD7, 0x01FE)] {
            let mut machine = machine_for(&instruction, 0x20);
            machine.cpu.flags = flags;
            pic_word(&mut machine, 0x34, 0xA5);
            machine.memory.ram_mut()[0x10200..0x10202].fill(0x11);
            machine.memory.ram_mut()[0x20200..0x20202].fill(0x22);
            machine.memory.ram_mut()[0x40200..0x40202].fill(0x44);
            check_input(
                &mut machine,
                &[0x34, 0xA5],
                di,
                0x2345,
                0x0100 + instruction.len() as u16,
            );
        }
    }
}

#[test]
fn i286_insw_uses_full_dx_without_truncating_the_port() {
    for (port, bytes) in [
        (0x0020, [0x34, 0xA5]),
        (0x0120, [0xFF, 0xFF]),
        (0x8000, [0xFF, 0xFF]),
        (0xFFFF, [0xFF, 0xFF]),
    ] {
        let mut machine = machine_for(&[0x6D], 0x20);
        pic_word(&mut machine, 0x34, 0xA5);
        machine.cpu.dx = port;
        check_input(&mut machine, &bytes, 0x0202, 0x2345, 0x0101);
    }
}

#[test]
fn i286_rep_insw_counts_words_and_reads_one_word_per_step() {
    check_rep_input(&[0xF3, 0x6D], 0x0002, &[0x0200, 0x0202], 2);
    check_rep_input(&[0xF3, 0x6D], 0x0FD7, &[0x0200, 0x01FE, 0x01FC, 0x01FA], 2);
    check_rep_input(&[0x3E, 0xF3, 0x6D], 0x0BD7, &[0xFFFE, 0, 2, 4], 2);
    check_rep_input(&[0xF3, 0x3E, 0x6D], 0x0402, &[0, 0xFFFE, 0xFFFC, 0xFFFA], 2);
}

#[track_caller]
fn expect_insw_fault(machine: &mut Machine, next_byte: u8) {
    let saved = registers(&machine.cpu);
    let flags = machine.cpu.flags;
    let original_memory = machine.memory.ram().to_vec();
    let mut bus = MemoryBus::new(&mut machine.memory, machine.vga_video.as_mut());
    assert!(
        matches!(
            machine.cpu.step(&mut bus).unwrap(),
            CpuStepResult::Fault {
                fault: CpuFault::GeneralProtection(0),
                restart_ip: 0x0100,
            }
        ),
        "INSW at ES:FFFF must fault at the first prefix"
    );

    assert_eq!(machine.cpu.ip, 0x0100);
    assert_eq!(registers(&machine.cpu), saved);
    assert_eq!(machine.cpu.flags, flags);
    assert!(
        machine.memory.ram() == original_memory,
        "no partial word store"
    );
    assert_eq!(machine.fdc.read(FIFO), next_byte, "fault consumed input");
}

#[test]
fn i286_insw_ffff_destination_raises_gp_before_input_or_register_updates() {
    for (instruction, count) in [
        (&[0x6D][..], 0), // Without REP, even CX=0 must attempt the transfer.
        (&[0x36, 0x6D], 1),
        (&[0x3E, 0xF3, 0x6D], 3),
        (&[0xF3, 0x26, 0x6D], 1),
    ] {
        let mut machine = fifo_machine(instruction);
        machine.cpu.di = 0xFFFF;
        machine.cpu.cx = count;
        machine.cpu.flags = 0x0FD7;
        expect_insw_fault(&mut machine, INPUT_BYTES[0]);
    }
}

#[test]
fn i286_rep_insw_fault_after_one_word_preserves_progress_and_remaining_input() {
    let mut machine = fifo_machine(&[0x3E, 0xF3, 0x6D]);
    machine.cpu.di = 0xFFFD;
    machine.cpu.cx = 2;
    machine.cpu.flags = 0x0BD7;
    check_input(&mut machine, &[0xA5, 0xFF], 0xFFFF, 1, 0x0100);
    expect_insw_fault(&mut machine, INPUT_BYTES[1]);
}

#[test]
fn i286_insw_decodes_one_opcode_byte_and_writes_exactly_two_bytes() {
    let mut machine = machine_for(&[], 0x20);
    machine.cpu.ip = 0x3FFF;
    machine.cpu.set_real_mode_segment(SegmentReg::Es, 0);
    resize_memory(&mut machine.memory, 0x14000, 0);
    machine.memory.ram_mut()[0x13FFF] = 0x6D; // No ModR/M or immediate follows.
    pic_word(&mut machine, 0x34, 0xA5);
    check_input(&mut machine, &[0x34, 0xA5], 0x0202, 0x2345, 0x4000);

    let mut machine = machine_for(&[0x6D], 0x20);
    machine.cpu.set_real_mode_segment(SegmentReg::Cs, 0);
    machine.cpu.set_real_mode_segment(SegmentReg::Es, 0);
    machine.cpu.di = 0x13FE;
    resize_memory(&mut machine.memory, 0x1400, 0);
    machine.memory.ram_mut()[0x0100] = 0x6D;
    pic_word(&mut machine, 0x34, 0xA5);
    check_input(&mut machine, &[0x34, 0xA5], 0x1400, 0x2345, 0x0101);
}

#[test]
fn i286_in_ax_and_insw_route_word_input_to_different_destinations() {
    let mut machine = machine_for(&[0xED, 0x6D, 0xE5, 0x20], 0x20);
    pic_word(&mut machine, 0x34, 0xA5);
    let mut expected = registers(&machine.cpu);
    let original_memory = machine.memory.ram().to_vec();
    step(&mut machine); // IN AX,DX.
    expected.ax = 0xA534;
    assert_eq!(registers(&machine.cpu), expected);
    assert_eq!(machine.cpu.ip, 0x0101);
    assert!(machine.memory.ram() == original_memory);
    machine.pic.write(0x21, 0xB6);
    check_input(&mut machine, &[0x34, 0xB6], 0x0202, 0x2345, 0x0102);
    expected.di = 0x0202;
    machine.pic.write(0x21, 0xC7);
    let original_memory = machine.memory.ram().to_vec();
    step(&mut machine); // IN AX,20h.
    expected.ax = 0xC734;
    assert_eq!(registers(&machine.cpu), expected);
    assert_eq!(machine.cpu.ip, 0x0104);
    assert_eq!(machine.cpu.flags, 0x0002);
    assert!(machine.memory.ram() == original_memory);
}
