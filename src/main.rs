use clap::ArgAction;
use clap::Parser;
use std::path::PathBuf;
use std::process;
#[cfg(feature = "terminal")]
use std::time::Duration;

#[cfg(feature = "terminal")]
use crate::frontend::terminal;
#[cfg(feature = "window")]
use crate::frontend::window;
use crate::machine::MachineConfig;
use crate::machine::{
    BootMode, DiskGeometry, DiskImageConfig, DiskType, HardDiskConfig, Machine, MachineModel,
    parse_disk_geometry,
};

mod cpu;
mod frontend;
mod machine;
mod memory;
mod registers;

#[cfg(not(any(feature = "window", feature = "terminal")))]
compile_error!("Enable at least one frontend feature: window or terminal");

#[derive(Clone, clap::ValueEnum)]
enum FrontendChoice {
    #[cfg(feature = "terminal")]
    TerminalGraphics,
    #[cfg(feature = "terminal")]
    TerminalText,
    #[cfg(feature = "window")]
    Window,
}

#[derive(Parser)]
#[command(group(
    clap::ArgGroup::new("input")
        .required(true)
        .multiple(true)
        .args(["com", "floppy_a", "rom"])
))]
struct Cli {
    /// COM file to run with DOS + BIOS emulation
    #[arg(long)]
    com: Option<PathBuf>,

    /// Image for floppy drive A to boot from; turns off DOS emulation
    #[arg(long, conflicts_with = "com")]
    floppy_a: Option<PathBuf>,

    /// Floppy A image type; defaults to 180k
    #[arg(long, value_enum, requires = "floppy_a", conflicts_with = "com")]
    floppy_a_type: Option<DiskType>,

    /// Write-protect floppy drive A
    #[arg(long, requires = "floppy_a", conflicts_with = "com")]
    floppy_a_read_only: bool,

    /// Image for floppy drive B
    #[arg(long, conflicts_with = "com")]
    floppy_b: Option<PathBuf>,

    /// Floppy B image type; defaults to 180k
    #[arg(long, value_enum, requires = "floppy_b", conflicts_with = "com")]
    floppy_b_type: Option<DiskType>,

    /// Image for a hard disk drive
    #[arg(long, requires = "rom_fixed_disk", conflicts_with = "com")]
    hdd: Option<PathBuf>,

    /// Cylinders/Heads/Sectors per track for hard disk image (e.g. 100,4,25)
    #[arg(long, requires = "hdd", value_name = "C,H,S", value_parser = parse_disk_geometry)]
    hdd_geometry: Option<DiskGeometry>,

    /// Image for a second hard disk drive
    #[arg(long, requires = "hdd")]
    hdd2: Option<PathBuf>,

    /// Cylinders/Heads/Sectors per track for second hard disk image (e.g. 100,4,25)
    #[arg(long, requires = "hdd2", value_name = "C,H,S", value_parser = parse_disk_geometry)]
    hdd2_geometry: Option<DiskGeometry>,

    /// Machine hardware profile (AT requires BIOS ROM)
    #[arg(long, value_enum, default_value_t, requires_if("at", "rom"))]
    machine: MachineModel,

    /// Load a BIOS ROM image; turns off BIOS emulation
    #[arg(long, conflicts_with = "com")]
    rom: Option<PathBuf>,

    /// Load a fixed-disk option ROM. Requires --rom
    #[arg(long, requires = "rom", conflicts_with = "com")]
    rom_fixed_disk: Option<PathBuf>,

    /// Load a VGA option ROM. Requires --rom
    #[arg(long, requires = "rom", conflicts_with = "com")]
    rom_vga: Option<PathBuf>,

    /// Which frontend to use
    #[arg(long, value_enum)]
    frontend: Option<FrontendChoice>,

    /// Write floppy drive B's resulting image to this path on exit
    #[arg(long, requires = "floppy_b", conflicts_with = "com")]
    write_floppy_b: Option<PathBuf>,

    /// Terminate emulator after IDLE_TIMEOUT seconds with no keyboard input (terminal frontend only)
    #[arg(long)]
    #[cfg(feature = "terminal")]
    idle_timeout: Option<u64>,

    /// How much verbose debug output to print
    #[arg(short, long, default_value = "0", action = ArgAction::Count)]
    verbose: u8,
}

fn main() -> anyhow::Result<process::ExitCode> {
    let cli = Cli::parse();

    let drive_a = cli.floppy_a.map(|path| DiskImageConfig {
        path,
        disk_type: cli.floppy_a_type.unwrap_or(DiskType::Floppy180),
        write_protected: cli.floppy_a_read_only,
    });
    let drive_b = cli.floppy_b.map(|path| DiskImageConfig {
        path,
        disk_type: cli.floppy_b_type.unwrap_or(DiskType::Floppy180),
        write_protected: false,
    });

    let hdds = [
        cli.hdd.map(|hdd| HardDiskConfig {
            path: hdd,
            geometry: cli.hdd_geometry,
        }),
        cli.hdd2.map(|hdd| HardDiskConfig {
            path: hdd,
            geometry: cli.hdd2_geometry,
        }),
    ];

    let boot_mode = if let Some(rom) = cli.rom {
        BootMode::Rom {
            drive_a,
            drive_b,
            hdds,
            rom,
            rom_fixed_disk: cli.rom_fixed_disk,
            rom_vga: cli.rom_vga,
        }
    } else if let Some(drive_a) = drive_a {
        BootMode::Floppy { drive_a, drive_b }
    } else {
        BootMode::Com {
            program: cli.com.expect("clap requires --com or --floppy-a"),
        }
    };

    #[cfg(feature = "terminal")]
    let idle_timeout = cli.idle_timeout.map(|s| Duration::from_secs(s));

    let config = MachineConfig { model: cli.machine };
    let mut machine = Machine::new(config, boot_mode, cli.verbose)?;

    let result = match &cli.frontend {
        #[cfg(feature = "terminal")]
        Some(FrontendChoice::TerminalGraphics) => terminal::run(&mut machine, true, idle_timeout),

        #[cfg(feature = "terminal")]
        Some(FrontendChoice::TerminalText) => terminal::run(&mut machine, false, idle_timeout),

        #[cfg(feature = "window")]
        Some(FrontendChoice::Window) => window::run(&mut machine),

        // Prioritize window if compiled in and not specified
        #[cfg(feature = "window")]
        None => window::run(&mut machine),

        // Fall back to terminal if window is not compiled in
        #[cfg(all(feature = "terminal", not(feature = "window")))]
        None => terminal::run(&mut machine, true, idle_timeout),
    };

    if let Some(write_floppy_b_path) = cli.write_floppy_b
        && let Some(floppy_b_image) = machine.floppy_image(1)
    {
        std::fs::write(write_floppy_b_path, floppy_b_image)?;
    }

    let exit_code = result?;
    Ok(exit_code.into())
}
