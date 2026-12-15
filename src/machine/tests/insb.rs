use super::step;
use super::string_input::{check_input, check_rep_input, machine_for};
use crate::cpu::tests::support::registers;
use crate::machine::tests::resize_memory;
use crate::registers::SegmentReg;

// Test complete guest instructions through Machine: INSB's input value arrives
// after CPU decoding, so these tests do not prescribe a port-event API.
// INSB uses ES:DI even with segment prefixes, preserves FLAGS/AX, and advances
// DI by +/-1. REP counts bytes and can be interrupted between transfers.
// Intel 286 manual, B-47 and REP:
// https://bitsavers.trailing-edge.com/components/intel/80286/210498-005_80286_and_80287_Programmers_Reference_Manual_1987.pdf

#[test]
fn i286_insb_without_rep_updates_di_for_both_directions_including_wrap() {
    for (di, flags, cx, final_di) in [
        (0x0200, 0x0002, 0, 0x0201),
        (0x0200, 0x0FD7, 1, 0x01FF),
        (0xFFFE, 0x0BD7, 0xFFFF, 0xFFFF),
        (0xFFFF, 0x0BD7, 0, 0x0000),
        (0x0000, 0x0FD7, 0xFFFF, 0xFFFF),
    ] {
        let mut machine = machine_for(&[0x6C], 0x21);
        machine.cpu.di = di;
        machine.cpu.cx = cx;
        machine.cpu.flags = flags;
        machine.write_port8(0x21, 0xA5).unwrap();
        check_input(&mut machine, &[0xA5], final_di, cx, 0x0101);
    }
}

#[test]
fn i286_insb_stores_every_input_byte_without_loading_al() {
    for value in 0..=255u8 {
        let mut machine = machine_for(&[0x6C], 0x21);
        machine.cpu.ax = 0x5A00 | u16::from(!value);
        machine.write_port8(0x21, value).unwrap();
        check_input(&mut machine, &[value], 0x0201, 0x2345, 0x0101);
    }
}

#[test]
fn i286_insb_ignores_all_segment_overrides_and_always_writes_es_di() {
    for prefixes in [
        &[][..],
        &[0x26],
        &[0x2E],
        &[0x36],
        &[0x3E],
        &[0x26, 0x2E, 0x36, 0x3E],
    ] {
        let instruction: Vec<u8> = prefixes.iter().copied().chain([0x6C]).collect();
        for (flags, di) in [(0x0BD7, 0x0201), (0x0FD7, 0x01FF)] {
            let mut machine = machine_for(&instruction, 0x21);
            machine.cpu.flags = flags;
            machine.write_port8(0x21, 0xA5).unwrap();
            // Distinct non-ES bytes make wrong segment destinations observable.
            machine.memory.ram_mut()[0x10200] = 0x11;
            machine.memory.ram_mut()[0x20200] = 0x22;
            machine.memory.ram_mut()[0x40200] = 0x44;
            check_input(
                &mut machine,
                &[0xA5],
                di,
                0x2345,
                0x0100 + instruction.len() as u16,
            );
        }
    }
}

#[test]
fn i286_insb_uses_the_full_dx_port_address() {
    for (port, expected) in [
        (0x0021, 0xA5),
        (0x0121, 0xFF),
        (0x8000, 0xFF),
        (0xFFFF, 0xFF),
    ] {
        let mut machine = machine_for(&[0x6C], 0x21);
        machine.write_port8(0x21, 0xA5).unwrap();
        machine.cpu.dx = port;
        check_input(&mut machine, &[expected], 0x0201, 0x2345, 0x0101);
    }
}

#[test]
fn i286_insb_consumes_only_its_opcode_and_writes_only_one_destination_byte() {
    for prefixes in [&[][..], &[0x3E][..]] {
        let instruction: Vec<u8> = prefixes.iter().copied().chain([0x6C]).collect();
        let mut machine = machine_for(&[], 0x21);
        machine.cpu.ip = 0x4000 - instruction.len() as u16;
        machine.cpu.set_real_mode_segment(SegmentReg::Es, 0);
        resize_memory(&mut machine.memory, 0x14000, 0);
        machine.memory.ram_mut()[0x10000 + usize::from(machine.cpu.ip)..]
            .copy_from_slice(&instruction);
        machine.write_port8(0x21, 0x80).unwrap();
        // No ModR/M or immediate byte exists after the opcode.
        check_input(&mut machine, &[0x80], 0x0201, 0x2345, 0x4000);
    }

    let mut machine = machine_for(&[0x6C], 0x21);
    machine.cpu.set_real_mode_segment(SegmentReg::Es, 0);
    machine.cpu.di = 0x13FF;
    resize_memory(&mut machine.memory, 0x1400, 0); // Move code to CS=0; last byte is the destination.
    machine.cpu.set_real_mode_segment(SegmentReg::Cs, 0);
    machine.memory.ram_mut()[0x0100] = 0x6C;
    machine.write_port8(0x21, 0xA5).unwrap();
    check_input(&mut machine, &[0xA5], 0x1400, 0x2345, 0x0101);
}

#[test]
fn i286_rep_insb_consumes_one_fifo_byte_per_step_and_finishes_on_the_last_byte() {
    // Cover both prefix orders, both ZF values, either direction and wrap.
    check_rep_input(&[0xF3, 0x6C], 0x0002, &[0x0200, 0x0201], 1);
    check_rep_input(&[0xF3, 0x6C], 0x0FD7, &[0x0200, 0x01FF, 0x01FE, 0x01FD], 1);
    check_rep_input(&[0x3E, 0xF3, 0x6C], 0x0BD7, &[0xFFFF, 0, 1, 2], 1);
    check_rep_input(&[0xF3, 0x3E, 0x6C], 0x0402, &[0, 0xFFFF, 0xFFFE, 0xFFFD], 1);
}

#[test]
fn i286_in_al_and_insb_route_input_to_their_own_destinations() {
    let mut machine = machine_for(&[0xEC, 0x6C, 0xE4, 0x21], 0x21);
    machine.write_port8(0x21, 0xA5).unwrap();
    let mut expected = registers(&machine.cpu);
    let original_memory = machine.memory.ram().to_vec();
    step(&mut machine); // IN AL,DX.
    expected.ax = 0x5AA5;
    assert_eq!(registers(&machine.cpu), expected);
    assert_eq!(machine.cpu.ip, 0x0101);
    assert!(machine.memory.ram() == original_memory);
    machine.write_port8(0x21, 0xB6).unwrap();
    check_input(&mut machine, &[0xB6], 0x0201, 0x2345, 0x0102);
    expected.di = 0x0201;
    machine.write_port8(0x21, 0xC7).unwrap();
    let original_memory = machine.memory.ram().to_vec();
    step(&mut machine); // IN AL,21h.
    expected.ax = 0x5AC7;
    assert_eq!(registers(&machine.cpu), expected);
    assert_eq!(machine.cpu.ip, 0x0104);
    assert_eq!(machine.cpu.flags, 0x0002);
    assert!(machine.memory.ram() == original_memory);
}
