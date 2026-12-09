use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

use crate::machine::{BootMode, DiskImageConfig, DiskType, Machine, MachineConfig, MachineModel};
use crate::memory::{Memory, PhysAddr, read_buffer};

struct TestFiles(PathBuf);

impl Drop for TestFiles {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn rom_boot_loads_the_complete_image_at_the_model_specific_address() {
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
        let bytes: Vec<u8> = (0..size).map(|offset| offset as u8 ^ 0xA5).collect();
        let rom = files.0.join("bios.rom");
        let floppy = files.0.join("floppy.img");
        fs::write(&rom, &bytes).unwrap();
        fs::write(&floppy, [0u8; 512]).unwrap();

        // Exercise Machine::new so this also checks model forwarding. The
        // synthetic BIOS is loaded but never executed.
        let machine = Machine::new(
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
            },
            0,
        )
        .unwrap();

        assert_eq!(
            read_buffer(&machine.memory, PhysAddr::from_20bit(base as u32), size).unwrap(),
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
                read_buffer(&machine.memory, PhysAddr::from_24bit(0xFF0000), size).unwrap(),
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
            machine
                .memory
                .read_byte(PhysAddr::from_20bit((base - 1) as u32))
                .unwrap(),
            0
        );
        if base + size < machine.memory.ram().len() {
            assert_eq!(
                machine
                    .memory
                    .read_byte(PhysAddr::from_24bit((base + size) as u32))
                    .unwrap(),
                0
            );
        }
    }
}
