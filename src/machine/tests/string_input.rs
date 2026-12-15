//! Shared setup and repetition checks for INSB and INSW.

use super::{Machine, MachineModel, bare_at, memory_with_fill, resize_memory, step, test_cpu};
use crate::cpu::tests::support::{registers, step as cpu_step};
use crate::registers::SegmentReg;

pub(super) fn machine_for(instruction: &[u8], port: u16) -> Machine {
    let mut machine = bare_at(memory_with_fill(0x60000, 0xCC));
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

pub(super) const FIFO: u16 = 0x3F5;
pub(super) const INPUT_BYTES: [u8; 7] = [0xA5, 0xB6, 0xC7, 0xD8, 0xE9, 0xFA, 0x0B];

pub(super) fn fifo_machine(instruction: &[u8]) -> Machine {
    let mut machine = machine_for(instruction, FIFO);
    // The floppy controller supplies one byte per input. INSW gets its high
    // byte from unmapped port 3F6h. Leave the controller IRQ disabled.
    machine.fdc.complete_transfer(INPUT_BYTES);
    machine
}

#[track_caller]
pub(super) fn check_rep_input(instruction: &[u8], flags: u16, offsets: &[u16], width: usize) {
    // Each pair of offsets gives DI before and after one transfer.
    let mut machine = fifo_machine(instruction);
    let count = offsets.len() - 1;
    machine.cpu.cx = count as u16;
    machine.cpu.di = offsets[0];
    machine.cpu.flags = flags;
    let next_ip = 0x0100 + instruction.len() as u16;
    machine.memory.ram_mut()[0x10000 + usize::from(next_ip)] = 0x90;
    for (index, &di) in offsets[1..].iter().enumerate() {
        let remaining = count - index - 1;
        let bytes = [INPUT_BYTES[index], 0xFF];
        let ip = if remaining == 0 { next_ip } else { 0x0100 };
        check_input(&mut machine, &bytes[..width], di, remaining as u16, ip);
    }
    let saved = registers(&machine.cpu);
    let original_memory = machine.memory.ram().to_vec();
    step(&mut machine); // The NOP must run without an extra empty REP step.
    assert_eq!(machine.cpu.ip, next_ip + 1);
    assert_eq!(registers(&machine.cpu), saved);
    assert_eq!(machine.cpu.flags, flags);
    assert!(machine.memory.ram() == original_memory);
    assert_eq!(
        machine.fdc.read(FIFO),
        INPUT_BYTES[count],
        "one FIFO read per transfer"
    );
}

#[test]
fn zero_count_rep_insb_and_insw_skip_input_and_destination_checks() {
    for opcode in [0x6C, 0x6D] {
        for (instruction, flags) in [
            (&[0xF3, opcode][..], 0x0002),
            (&[0x26, 0xF3, opcode], 0x0BD7),
            (&[0xF3, 0x3E, opcode], 0x0FD7),
        ] {
            let mut machine = fifo_machine(instruction);
            machine.cpu.cx = 0;
            machine.cpu.di = 0xFFFF;
            machine.cpu.flags = flags;
            let next_ip = 0x0100 + instruction.len() as u16;
            machine.memory.ram_mut()[0x10000 + usize::from(next_ip)] = 0x90;
            // ES:FFFF is outside RAM and would also fault for a nonempty INSW.
            resize_memory(&mut machine.memory, 0x10000 + usize::from(next_ip) + 1, 0);
            let saved = registers(&machine.cpu);
            let original_memory = machine.memory.ram().to_vec();
            for ip in [next_ip, next_ip + 1] {
                step(&mut machine);
                assert_eq!(machine.cpu.ip, ip);
                assert_eq!(registers(&machine.cpu), saved);
                assert_eq!(machine.cpu.flags, flags);
                assert!(machine.memory.ram() == original_memory);
            }
            assert_eq!(
                machine.fdc.read(FIFO),
                INPUT_BYTES[0],
                "zero count consumed input"
            );
        }
    }
}

#[test]
fn rep_insb_and_insw_resume_remaining_transfers_after_irq_and_iret() {
    for (opcode, width, offsets) in [
        (0x6C, 1, [0x0201, 0x0202, 0x0203]),
        (0x6D, 2, [0x0202, 0x0204, 0x0206]),
    ] {
        let mut machine = fifo_machine(&[0xF3, 0x3E, opcode, 0x90]);
        machine.cpu.cx = 3;
        machine.cpu.flags = 0x0AD7; // IF set, DF clear.
        // IRQ3 uses vector 0Bh. Its handler consists of IRET.
        machine.memory.ram_mut()[0x002C..0x0030].copy_from_slice(&[0x00, 0x04, 0x00, 0x50]);
        machine.memory.ram_mut()[0x50400] = 0xCF;
        check_input(&mut machine, &[0xA5, 0xFF][..width], offsets[0], 2, 0x0100);
        let saved = registers(&machine.cpu);
        let mut expected_memory = machine.memory.ram().to_vec();
        expected_memory[0x407FA..0x40800].copy_from_slice(&[
            0x00, 0x01, 0x00, 0x10, 0xD7, 0x0A, // First prefix IP, CS, FLAGS.
        ]);

        machine.pic.set_irq_line(3, true);
        step(&mut machine); // Enter IRQ and execute IRET before the next transfer.
        assert_eq!(registers(&machine.cpu), saved);
        assert_eq!(machine.cpu.ip, 0x0100);
        assert_eq!(machine.cpu.flags, 0x0AD7);
        assert!(machine.memory.ram() == expected_memory);
        check_input(&mut machine, &[0xB6, 0xFF][..width], offsets[1], 1, 0x0100);
        check_input(&mut machine, &[0xC7, 0xFF][..width], offsets[2], 0, 0x0103);
        step(&mut machine);
        assert_eq!(machine.cpu.ip, 0x0104);
        assert_eq!(
            machine.fdc.read(FIFO),
            0xD8,
            "interrupt duplicated or lost input"
        );
    }
}

// On the 8088, 6Ch and 6Dh are alternate encodings of JL and JGE.
// https://www.righto.com/2023/07/undocumented-8086-instructions.html
#[track_caller]
fn check_jump(
    model: MachineModel,
    opcode: u8,
    flags: u16,
    ip: u16,
    displacement: u8,
    expected_ip: u16,
) {
    let mut cpu = test_cpu(model);
    cpu.ip = ip;
    cpu.si = 0x1234;
    cpu.di = 0xFFFF;
    cpu.dx = FIFO;
    cpu.flags |= flags;
    let saved = registers(&cpu);
    let flags = cpu.flags;
    let mut memory = vec![0xCC; 0x10000];
    memory[usize::from(ip)] = opcode;
    memory[usize::from(ip.wrapping_add(1))] = displacement;
    let original_memory = memory.clone();

    cpu_step(&mut cpu, &mut memory);

    assert_eq!(
        cpu.ip, expected_ip,
        "opcode={opcode:02X}, flags={flags:04X}, IP={ip:04X}"
    );
    assert_eq!(registers(&cpu), saved);
    assert_eq!(cpu.flags, flags);
    assert!(memory == original_memory);
}

#[test]
fn ins_opcodes_alias_jl_and_jge_only_on_8088() {
    for (model, jl, jge) in [
        (MachineModel::IbmPc, 0x6C, 0x6D),
        (MachineModel::IbmPc, 0x7C, 0x7D),
        (MachineModel::IbmAt, 0x7C, 0x7D),
    ] {
        // SF and OF determine the result. ZF and the other flags are irrelevant.
        for (flags, less) in [(0, false), (0x0080, true), (0x0800, true), (0x0880, false)] {
            for other in [0, 0x0755] {
                check_jump(
                    model,
                    jl,
                    flags | other,
                    0x0100,
                    0x7F,
                    if less { 0x0181 } else { 0x0102 },
                );
                check_jump(
                    model,
                    jge,
                    flags | other,
                    0x0100,
                    0x80,
                    if less { 0x0102 } else { 0x0082 },
                );
            }
        }
        check_jump(model, jl, 0x0080, 0x0100, 0x80, 0x0082);
        check_jump(model, jge, 0, 0x0100, 0x7F, 0x0181);
        for (opcode, flags) in [(jl, 0x0080), (jge, 0)] {
            check_jump(model, opcode, flags, 0x7FFD, 1, 0x8000);
            if model == MachineModel::IbmPc {
                check_jump(model, opcode, flags, 0, 0xFD, 0xFFFF);
                check_jump(model, opcode, flags, 0xFFFC, 2, 0);
                check_jump(model, opcode, flags, 0xFFFF, 0xFE, 0xFFFF);
                check_jump(model, opcode, flags ^ 0x0080, 0xFFFF, 0xFE, 1);
            }
        }
    }
}

#[test]
fn i8088_6d_alias_consumes_one_displacement_without_accessing_destination() {
    let mut cpu = test_cpu(MachineModel::IbmPc);
    cpu.ip = 0x3FFE;
    cpu.set_real_mode_segment(SegmentReg::Es, 0x3000);
    cpu.di = 0xFFFF; // Invalid word destination is irrelevant to an 8088 jump.
    let saved = registers(&cpu);
    let flags = cpu.flags;
    let mut memory = vec![0xCC; 0x4000];
    memory[0x3FFE..].copy_from_slice(&[0x6D, 0x80]);
    let original_memory = memory.clone();
    cpu_step(&mut cpu, &mut memory);
    assert_eq!(cpu.ip, 0x3F80);
    assert_eq!(registers(&cpu), saved);
    assert_eq!(cpu.flags, flags);
    assert!(memory == original_memory);
}
