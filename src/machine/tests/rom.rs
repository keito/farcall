use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

use crate::machine::{
    BootMode, DiskImageConfig, DiskType, Machine, MachineConfig, MachineModel, MachineStepResult,
};
use crate::memory::{Memory, MemoryBus, PhysAddr, read_buffer};
use crate::registers::SegmentReg;

struct TestFiles(PathBuf);

impl Drop for TestFiles {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn rom_boot_maps_the_complete_image_and_executes_the_model_specific_reset_vector() {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    for (model, size, base) in [
        (MachineModel::IbmPc, 0x2000, 0xFE000),
        (MachineModel::IbmAt, 0x10000, 0xF0000),
    ] {
        let directory = std::env::temp_dir().join(format!(
            "farcall-rom-test-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&directory).unwrap();
        let files = TestFiles(directory);
        let mut bytes: Vec<u8> = (0..size).map(|offset| offset as u8 ^ 0xA5).collect();
        // Both reset vectors address the last 16 bytes of their ROM image.
        // JMP FAR FE00:0100 reloads CS to use the lower ROM mapping.
        bytes[size - 16..size - 11].copy_from_slice(&[0xEA, 0x00, 0x01, 0x00, 0xFE]);
        let target = 0xFE100 - base;
        bytes[target..target + 3].copy_from_slice(&[0xB8, 0x34, 0x12]); // MOV AX,1234h.
        let rom = files.0.join("bios.rom");
        let floppy = files.0.join("floppy.img");
        fs::write(&rom, &bytes).unwrap();
        fs::write(&floppy, [0u8; 512]).unwrap();

        // Exercise Machine::new so model forwarding, initial A20 and reset
        // state are checked together with the installed ROM mappings.
        let mut machine = Machine::new(
            MachineConfig { model },
            BootMode::Floppy {
                drive_a: DiskImageConfig {
                    path: floppy,
                    disk_type: DiskType::Floppy360,
                    write_protected: true,
                },
                drive_b: None,
                hdd: None,
                hdd_geometry: None,
                rom: Some(rom),
                rom_fixed_disk: None,
                rom_vga: None,
            },
            0,
        )
        .unwrap();

        assert_eq!(
            read_buffer(
                &mut MemoryBus::new(&mut machine.memory, machine.vga_video.as_mut()),
                PhysAddr::from_20bit(base as u32),
                size,
            )
            .unwrap(),
            bytes
        );
        assert!(
            machine.memory.ram()[base..base + size]
                .iter()
                .all(|&byte| byte == 0),
            "installing a BIOS must not copy its bytes into backing RAM"
        );
        if model == MachineModel::IbmAt {
            assert_eq!(
                read_buffer(
                    &mut MemoryBus::new(&mut machine.memory, machine.vga_video.as_mut()),
                    PhysAddr::from_24bit(0xFF0000),
                    size,
                )
                .unwrap(),
                bytes,
                "the AT BIOS must also be mapped at FF0000h"
            );
            assert!(
                machine.memory.ram()[0xFF0000..0x1000000]
                    .iter()
                    .all(|&byte| byte == 0),
                "the upper alias must also leave backing RAM unchanged"
            );
        }
        assert_eq!(
            MemoryBus::new(&mut machine.memory, machine.vga_video.as_mut())
                .read_byte(PhysAddr::from_20bit((base - 1) as u32))
                .unwrap(),
            0
        );
        if base + size < machine.memory.ram().len() {
            assert_eq!(
                MemoryBus::new(&mut machine.memory, machine.vga_video.as_mut())
                    .read_byte(PhysAddr::from_24bit((base + size) as u32))
                    .unwrap(),
                0
            );
        }

        match model {
            MachineModel::IbmPc => {
                assert_eq!(machine.cpu.segment_reg(SegmentReg::Cs), 0xFFFF);
                assert_eq!(machine.cpu.ip, 0);
            }
            MachineModel::IbmAt => {
                assert!(
                    machine.a20_enabled(),
                    "AT ROM startup must keep A20 enabled"
                );
                assert_eq!(machine.cpu.segment_reg(SegmentReg::Cs), 0xF000);
                assert_eq!(machine.cpu.ip, 0xFFF0);
                assert_eq!(machine.cpu.msw, 0xFFF0);
                assert_eq!(machine.cpu.flags, 0x0002);
            }
        }
        assert!(matches!(
            machine.step().unwrap(),
            MachineStepResult::Continue
        ));
        assert_eq!(machine.cpu.segment_reg(SegmentReg::Cs), 0xFE00);
        assert_eq!(machine.cpu.ip, 0x0100);
        machine.cpu.ax = 0xA55A;
        assert!(matches!(
            machine.step().unwrap(),
            MachineStepResult::Continue
        ));
        assert_eq!(machine.cpu.ax, 0x1234);
        assert_eq!(machine.cpu.ip, 0x0103);
    }
}
