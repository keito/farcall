use super::{Cpu, CpuModel, CpuStepResult};
use crate::registers::SegmentReg;

#[test]
fn daa_high_digit_adjustment_at_9f_depends_on_cpu_model() {
    for (model, expected_ax, expected_flags) in [
        (CpuModel::I8088, 0x05A5, 0x0094),
        (CpuModel::I80286, 0x0505, 0x0015),
    ] {
        let mut cpu = Cpu::new(model, 0);
        cpu.ax = 0x059F;
        cpu.flags = 0x0012; // AF set, CF clear.
        let mut memory = [0x27]; // DAA.

        assert!(matches!(
            cpu.step(&mut memory).unwrap(),
            CpuStepResult::Continue
        ));
        assert_eq!(cpu.ax, expected_ax, "DAA must preserve AH");
        assert_eq!(cpu.ip, 1);
        assert_eq!(
            cpu.flags & 0x00D5,
            expected_flags,
            "DAA arithmetic flags"
        );
    }
}

#[test]
fn daa_sets_decimal_carry_when_addition_did_not_set_binary_carry() {
    let mut cpu = Cpu::new(CpuModel::I8088, 0);
    cpu.ax = 0xA599; // AH sentinel; AL holds packed BCD 99.
    cpu.flags = 0xF702; // Set TF/IF/DF to check their preservation.
    [cpu.cx, cpu.dx, cpu.bx, cpu.sp, cpu.bp, cpu.si, cpu.di] =
        [0x1234, 0x2345, 0x3456, 0x4567, 0x5678, 0x6789, 0x789A];
    cpu.set_real_mode_segment(SegmentReg::Ds, 0x2000);
    cpu.set_real_mode_segment(SegmentReg::Ss, 0x3000);
    cpu.set_real_mode_segment(SegmentReg::Es, 0x4000);
    let other_registers = [
        cpu.cx,
        cpu.dx,
        cpu.bx,
        cpu.sp,
        cpu.bp,
        cpu.si,
        cpu.di,
        cpu.segment_reg(SegmentReg::Cs),
        cpu.segment_reg(SegmentReg::Ds),
        cpu.segment_reg(SegmentReg::Ss),
        cpu.segment_reg(SegmentReg::Es),
    ];
    let mut memory = [0x04, 0x01, 0x27]; // ADD AL, 1; DAA.

    assert!(matches!(
        cpu.step(&mut memory).unwrap(),
        CpuStepResult::Continue
    ));
    assert_eq!(cpu.ax, 0xA59A);
    assert_eq!(cpu.ip, 2);
    assert_eq!(cpu.flags & 0x0001, 0, "99h + 01h has no binary carry");
    assert_eq!(cpu.flags & 0x0010, 0, "9h + 1h has no nibble carry");

    assert!(matches!(
        cpu.step(&mut memory).unwrap(),
        CpuStepResult::Continue
    ));
    assert_eq!(cpu.ax, 0xA500, "DAA must write AL and preserve AH");
    assert_eq!(cpu.ip, 3, "DAA consumes only its opcode byte");
    assert_eq!(cpu.flags & 0x0001, 1, "decimal 99 + 1 must set carry");
    assert_eq!(
        cpu.flags & 0x00D4,
        0x0054,
        "AF, ZF and PF must be set; SF must be clear"
    );
    // OF is undefined after DAA; assert only control and reserved bits here.
    assert_eq!(cpu.flags & 0xF72A, 0xF702);
    assert_eq!(
        [
            cpu.cx,
            cpu.dx,
            cpu.bx,
            cpu.sp,
            cpu.bp,
            cpu.si,
            cpu.di,
            cpu.segment_reg(SegmentReg::Cs),
            cpu.segment_reg(SegmentReg::Ds),
            cpu.segment_reg(SegmentReg::Ss),
            cpu.segment_reg(SegmentReg::Es),
        ],
        other_registers
    );
    assert_eq!(memory, [0x04, 0x01, 0x27]);
}
