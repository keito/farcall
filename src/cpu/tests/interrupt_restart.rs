use super::{Cpu, CpuFault, CpuModel, CpuStepResult};
use crate::registers::SegmentReg;

// restart_ip is the emulator's event contract: it identifies the first byte,
// including prefixes, independently of the IP used for normal delivery.
// In particular, the 8088 saves the IP after DIV/IDIV on normal #DE delivery,
// whereas the 286 saves the failing instruction's IP. INT3/INTO save the next
// IP on normal delivery on both models.
// Intel 80286/80287 PRM (1987), section 5.2, and Intel SDM Vol. 2, AAM:
// https://bitsavers.trailing-edge.com/components/intel/80286/210498-005_80286_and_80287_Programmers_Reference_Manual_1987.pdf
// https://www.intel.co.uk/content/dam/www/public/us/en/documents/manuals/64-ia-32-architectures-software-developer-vol-2a-manual.pdf

fn setup(is_286: bool, start_ip: u16, instruction: &[u8], prefix: &[u8]) -> (Cpu, Vec<u8>, u16) {
    let mut cpu = Cpu::new(
        if is_286 {
            CpuModel::I80286
        } else {
            CpuModel::I8088
        },
        0,
    );
    cpu.set_real_mode_segment(SegmentReg::Cs, 0x1000);
    cpu.set_real_mode_segment(SegmentReg::Ss, 0x3000);
    cpu.sp = 0x0800;
    cpu.ip = start_ip;
    cpu.flags = if !is_286 { 0xFAD7 } else { 0x0AD7 }; // OF/IF set, TF clear.
    let mut memory = vec![0xCC; 0x40000];
    for (i, byte) in prefix.iter().chain(instruction).enumerate() {
        let offset = start_ip.wrapping_add(i as u16);
        memory[0x10000 + usize::from(offset)] = *byte;
    }
    let after_ip = start_ip.wrapping_add((prefix.len() + instruction.len()) as u16);
    (cpu, memory, after_ip)
}

fn interrupt_event(cpu: &mut Cpu, memory: &mut [u8]) -> (u8, u16) {
    match cpu.step(memory).unwrap() {
        CpuStepResult::Interrupt { vector, restart_ip } => (vector, restart_ip),
        _ => panic!("expected an interrupt event"),
    }
}

fn divide_error_event(cpu: &mut Cpu, memory: &mut [u8]) -> (CpuFault, u16) {
    match cpu.step(memory).unwrap() {
        CpuStepResult::Fault {
            fault: CpuFault::DivideError,
            restart_ip,
        } => (CpuFault::DivideError, restart_ip),
        _ => panic!("expected a divide-error fault event"),
    }
}

fn boundary_start_ip(is_286: bool, length: usize) -> u16 {
    // The 8088 may fetch one instruction across FFFFh -> 0000h. On the
    // 286, keep the whole instruction in the segment, ending at FFFFh.
    if is_286 {
        0u16.wrapping_sub(length as u16)
    } else {
        0xFFFF
    }
}

fn check_restart_event(instruction: &[u8], vector: u8, ax: u16, dx: u16, bx: u16) {
    for is_286 in [false, true] {
        for prefix in [&[][..], &[0x26, 0x3E][..]] {
            let boundary = boundary_start_ip(is_286, prefix.len() + instruction.len());
            for start_ip in [0x0100, boundary] {
                let (mut cpu, mut memory, after_ip) = setup(is_286, start_ip, instruction, prefix);
                (cpu.ax, cpu.dx, cpu.bx) = (ax, dx, bx);
                let before = memory.clone();

                let event = if vector == 0 {
                    let (fault, restart_ip) = divide_error_event(&mut cpu, &mut memory);
                    (fault.vector(), restart_ip)
                } else {
                    interrupt_event(&mut cpu, &mut memory)
                };
                assert_eq!(
                    event,
                    (vector, start_ip),
                    "286={is_286}, start={start_ip:04X}, prefix={prefix:02X?}, instruction={instruction:02X?}"
                );

                if vector != 0 || !is_286 {
                    assert_eq!(
                        cpu.ip, after_ip,
                        "normal trap/8088 return IP stays advanced"
                    );
                }
                // For 286 #DE, allow either rewinding IP in the decoder or
                // selecting restart_ip during delivery; test the frame below.
                assert_eq!((cpu.segment_reg(SegmentReg::Cs), cpu.sp), (0x1000, 0x0800));
                assert!(memory == before, "reporting an event does not push a frame");
            }
        }
    }
}

#[test]
fn int3_event_restart_ip_includes_prefixes_and_wrap() {
    check_restart_event(&[0xCC], 3, 0, 0, 0);
}

#[test]
fn taken_into_event_restart_ip_includes_prefixes_and_wrap() {
    check_restart_event(&[0xCE], 4, 0, 0, 0);
}

#[test]
fn aam_zero_event_restart_ip_includes_prefixes_and_wrap() {
    check_restart_event(&[0xD4, 0x00], 0, 0x1234, 0, 0);
}

#[test]
fn div_byte_zero_event_restart_ip_includes_prefixes_and_wrap() {
    check_restart_event(&[0xF6, 0xF3], 0, 0x1234, 0, 0); // DIV BL, divisor zero.
}

#[test]
fn div_byte_overflow_event_restart_ip_includes_prefixes_and_wrap() {
    check_restart_event(&[0xF6, 0xF3], 0, 0x0100, 0, 1); // 256 / 1 will not fit AL.
}

#[test]
fn div_word_zero_event_restart_ip_includes_prefixes_and_wrap() {
    check_restart_event(&[0xF7, 0xF3], 0, 0x1234, 0, 0); // DIV BX, divisor zero.
}

#[test]
fn div_word_overflow_event_restart_ip_includes_prefixes_and_wrap() {
    check_restart_event(&[0xF7, 0xF3], 0, 0, 1, 1); // 65536 / 1 will not fit AX.
}

#[test]
fn idiv_byte_zero_event_restart_ip_includes_prefixes_and_wrap() {
    check_restart_event(&[0xF6, 0xFB], 0, 0x1234, 0, 0); // IDIV BL, divisor zero.
}

#[test]
fn idiv_byte_overflow_event_restart_ip_includes_prefixes_and_wrap() {
    check_restart_event(&[0xF6, 0xFB], 0, 0x0100, 0, 1); // +256 / +1.
}

#[test]
fn idiv_word_zero_event_restart_ip_includes_prefixes_and_wrap() {
    check_restart_event(&[0xF7, 0xFB], 0, 0x1234, 0, 0); // IDIV BX, divisor zero.
}

#[test]
fn idiv_word_overflow_event_restart_ip_includes_prefixes_and_wrap() {
    check_restart_event(&[0xF7, 0xFB], 0, 0, 1, 1); // +65536 / +1.
}

fn check_divide_error_delivery(instruction: &[u8], ax: u16, dx: u16, bx: u16) {
    // Check the guest-visible frame separately: correct event metadata alone
    // must not hide delivery incorrectly using the advanced IP on a 286.
    for is_286 in [false, true] {
        let boundary = boundary_start_ip(is_286, instruction.len() + 2);
        for start_ip in [0x0100, boundary] {
            let (mut cpu, mut memory, after_ip) =
                setup(is_286, start_ip, instruction, &[0x26, 0x3E]);
            (cpu.ax, cpu.dx, cpu.bx) = (ax, dx, bx);
            let flags = cpu.flags;
            memory[0..4].copy_from_slice(&[0x00, 0x04, 0x00, 0x20]);
            memory[0x20400] = 0xCF; // IRET.
            let (fault, restart_ip) = divide_error_event(&mut cpu, &mut memory);
            cpu.enter_fault(memory.as_mut_slice(), fault, restart_ip)
                .unwrap();
            let expected_ip = if is_286 { start_ip } else { after_ip };
            let [lo, hi] = expected_ip.to_le_bytes();
            let [fl, fh] = flags.to_le_bytes();
            assert_eq!(
                (cpu.segment_reg(SegmentReg::Cs), cpu.ip, cpu.sp),
                (0x2000, 0x0400, 0x07FA)
            );
            assert_eq!(
                &memory[0x307FA..0x30800],
                &[lo, hi, 0x00, 0x10, fl, fh],
                "286={is_286}: #DE has no error code; 286 retries, 8088 resumes after instruction"
            );
            assert_eq!(cpu.flags, flags & !0x0300);
            assert!(matches!(
                cpu.step(memory.as_mut_slice()).unwrap(),
                CpuStepResult::Continue
            ));
            assert_eq!(
                (cpu.segment_reg(SegmentReg::Cs), cpu.ip, cpu.sp, cpu.flags),
                (0x1000, expected_ip, 0x0800, flags)
            );
        }
    }
}

#[test]
fn div_error_delivery_saves_model_specific_return_ip() {
    for (instruction, ax, dx, bx) in [
        ([0xF6, 0xF3], 0x1234, 0, 0),
        ([0xF6, 0xF3], 0x0100, 0, 1),
        ([0xF7, 0xF3], 0x1234, 0, 0),
        ([0xF7, 0xF3], 0, 1, 1),
    ] {
        check_divide_error_delivery(&instruction, ax, dx, bx);
    }
}

#[test]
fn idiv_error_delivery_saves_model_specific_return_ip() {
    for (instruction, ax, dx, bx) in [
        ([0xF6, 0xFB], 0x1234, 0, 0),
        ([0xF6, 0xFB], 0x0100, 0, 1),
        ([0xF7, 0xFB], 0x1234, 0, 0),
        ([0xF7, 0xFB], 0, 1, 1),
    ] {
        check_divide_error_delivery(&instruction, ax, dx, bx);
    }
}

#[test]
fn aam_zero_error_delivery_saves_model_specific_return_ip() {
    check_divide_error_delivery(&[0xD4, 0x00], 0x1234, 0, 0);
}

#[test]
fn into_without_overflow_does_not_report_an_interrupt() {
    for is_286 in [false, true] {
        let start_ip = boundary_start_ip(is_286, 3);
        let (mut cpu, mut memory, after_ip) = setup(is_286, start_ip, &[0xCE], &[0x26, 0x3E]);
        cpu.flags &= !0x0800;
        let flags = cpu.flags;
        assert!(matches!(
            cpu.step(memory.as_mut_slice()).unwrap(),
            CpuStepResult::Continue
        ));
        assert_eq!((cpu.ip, cpu.sp, cpu.flags), (after_ip, 0x0800, flags));
    }
}

#[test]
fn aam_nonzero_base_completes_without_an_interrupt() {
    for is_286 in [false, true] {
        for (base, expected_ax) in [(10, 0x0402), (16, 0x020A)] {
            let start_ip = boundary_start_ip(is_286, 4);
            let (mut cpu, mut memory, after_ip) =
                setup(is_286, start_ip, &[0xD4, base], &[0x26, 0x3E]);
            cpu.ax = 42;
            assert!(matches!(
                cpu.step(memory.as_mut_slice()).unwrap(),
                CpuStepResult::Continue
            ));
            assert_eq!((cpu.ax, cpu.ip, cpu.sp), (expected_ax, after_ip, 0x0800));
        }
    }
}
