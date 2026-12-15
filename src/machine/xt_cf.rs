use std::{
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
};

use super::{DiskGeometry, MachineError};

enum TransferDirection {
    Read,
    Write,
}

struct Transfer {
    buffer: [u8; 512],
    cursor: usize,
    direction: TransferDirection,
    next_offset: u64,
    sectors_remaining: u16,
}

struct AtaDisk {
    file: File,
    geometry: DiskGeometry,
    identify: [u8; 512],
    error: u8,
    transfer: Option<Transfer>,
}

impl AtaDisk {
    fn new(image: File, geometry: Option<DiskGeometry>) -> Result<Self, MachineError> {
        let geometry = match geometry {
            Some(geometry) => geometry,
            None => Self::detect_geometry(&image)?,
        };

        let mut identify = [0u8; 512];
        // Validate geometry
        let expected_len = geometry.cylinders as u64
            * geometry.heads as u64
            * geometry.sectors_per_track as u64
            * 512;
        if expected_len != image.metadata()?.len() || !(1..=16383).contains(&geometry.cylinders) {
            return Err(MachineError::DiskError(
                "Invalid disk geometry for the hard disk image.".to_string(),
            ));
        }

        identify[2..4].copy_from_slice(&(geometry.cylinders as u16).to_le_bytes()); // Word 1: cylinders
        identify[6..8].copy_from_slice(&(geometry.heads as u16).to_le_bytes()); // Word 3: heads
        identify[12..14].copy_from_slice(&(geometry.sectors_per_track as u16).to_le_bytes()); // Word 6: sectors per track

        Ok(Self {
            file: image,
            geometry,
            identify,
            error: 0,
            transfer: None,
        })
    }

    /// Autodetects geometry given the file
    fn detect_geometry(image: &File) -> Result<DiskGeometry, MachineError> {
        let image_len = image.metadata()?.len();
        let bytes_per_cylinder = 16 * 63 * 512;
        let cylinders = image_len / bytes_per_cylinder;
        Ok(DiskGeometry {
            cylinders: cylinders as usize,
            heads: 16,
            sectors_per_track: 63,
        })
    }

    fn fill_read_buffer(&mut self) {
        let Some(transfer) = self.transfer.as_mut() else {
            return;
        };
        let result = (|| -> Result<(), std::io::Error> {
            self.file.seek(SeekFrom::Start(transfer.next_offset))?;
            self.file.read_exact(&mut transfer.buffer)?;
            Ok(())
        })();
        if result.is_err() {
            self.error = 0x10; // IDNF
            self.transfer = None;
            return;
        }
        transfer.next_offset += 512;
        transfer.cursor = 0;
    }
}

pub(super) struct XtCf {
    disks: [Option<AtaDisk>; 2],
    drive_head: u8,
    sector_count: u8,
    sector_number: u8,
    cylinder_low: u8,
    cylinder_high: u8,
}

pub(super) struct ImageGeometry {
    pub(super) image: File,
    pub(super) geometry: Option<DiskGeometry>,
}

impl XtCf {
    /// Creates a new XtCf adapter, optionally with an image attached.
    /// Geometry is autodetected if none is provided, and ignored if no image is attached.
    pub(super) fn new(image_geometries: [Option<ImageGeometry>; 2]) -> Result<Self, MachineError> {
        let [first, second] = image_geometries.map(|slot| {
            slot.map(|ig| AtaDisk::new(ig.image, ig.geometry))
                .transpose()
        });
        Ok(XtCf {
            disks: [first?, second?],
            drive_head: 0,
            cylinder_low: 0,
            cylinder_high: 0,
            sector_count: 0,
            sector_number: 0,
        })
    }

    pub(super) fn write(&mut self, port: u16, value: u8) {
        let index = ((self.drive_head >> 4) & 1) as usize;
        match (port, &mut self.disks[index]) {
            (0x300, Some(disk)) => {
                // Write data
                let Some(transfer) = disk.transfer.as_mut() else {
                    return;
                };
                if !matches!(transfer.direction, TransferDirection::Write) {
                    return;
                }

                let file = &mut disk.file;

                let cursor = transfer.cursor;
                transfer.buffer[cursor] = value;

                if cursor == transfer.buffer.len() - 1 {
                    transfer.cursor = 0;
                    let result = (|| -> Result<(), std::io::Error> {
                        // TODO: When we support any sized images, get and store the size once
                        let capacity = file.metadata()?.len();
                        let end = transfer.next_offset + transfer.buffer.len() as u64;
                        if end > capacity {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::InvalidInput,
                                "Transfer exceeds file capacity",
                            ));
                        }
                        file.seek(SeekFrom::Start(transfer.next_offset))?;
                        file.write_all(&transfer.buffer)?;
                        Ok(())
                    })();
                    if result.is_err() {
                        disk.error = 0x10; // IDNF
                        disk.transfer = None;
                        return;
                    }

                    transfer.sectors_remaining = transfer.sectors_remaining.saturating_sub(1);
                    if transfer.sectors_remaining == 0 {
                        disk.transfer = None;
                    } else {
                        transfer.next_offset += 512;
                        transfer.cursor = 0;
                    }
                } else {
                    transfer.cursor = cursor.wrapping_add(1);
                }
            }
            (0x304, _) => self.sector_count = value,
            (0x306, _) => self.sector_number = value,
            (0x308, _) => self.cylinder_low = value,
            (0x30A, _) => self.cylinder_high = value,
            (0x30C, _) => self.drive_head = value,
            (0x30E, Some(disk)) => {
                // Command
                // Reset previous command state
                disk.error = 0;
                disk.transfer = None;

                let cylinder = u16::from_le_bytes([self.cylinder_low, self.cylinder_high]) as usize;
                let head = (self.drive_head & 0x0F) as usize;
                let sector = self.sector_number as usize;

                match value {
                    0xC4 => {
                        // Execute READ MULTIPLE

                        // Calculate offset to read from
                        let Some(offset) = disk.geometry.byte_offset(cylinder, head, sector) else {
                            disk.error = 0x10; // IDNF: Invalid CHS address
                            return;
                        };
                        disk.transfer = Some(Transfer {
                            buffer: [0u8; 512],
                            cursor: 0,
                            direction: TransferDirection::Read,
                            next_offset: offset,
                            sectors_remaining: match self.sector_count {
                                0 => 256, // 0 means 256
                                count => u16::from(count),
                            },
                        });
                        disk.fill_read_buffer();
                    }
                    0xC5 => {
                        // Execute WRITE MULTIPLE

                        // Calculate offset to write to
                        let Some(offset) = disk.geometry.byte_offset(cylinder, head, sector) else {
                            disk.error = 0x10; // IDNF: Invalid CHS address
                            return;
                        };
                        disk.transfer = Some(Transfer {
                            buffer: [0u8; 512],
                            cursor: 0,
                            direction: TransferDirection::Write,
                            next_offset: offset,
                            sectors_remaining: match self.sector_count {
                                0 => 256, // 0 means 256
                                count => u16::from(count),
                            },
                        });
                    }
                    0xEC => {
                        // Execute IDENTIFY DEVICE
                        disk.transfer = Some(Transfer {
                            buffer: disk.identify,
                            cursor: 0,
                            direction: TransferDirection::Read,
                            next_offset: 0,
                            sectors_remaining: 1,
                        });
                    }
                    0xEF => {
                        // Execute SET FEATURES
                        // TODO: Ignore
                    }
                    _ => (),
                }
            }
            _ => (),
        }
    }

    pub(super) fn read(&mut self, port: u16) -> u8 {
        let index = ((self.drive_head >> 4) & 1) as usize;
        let Some(disk) = &mut self.disks[index] else {
            return 0;
        };

        match port {
            0x300 => {
                // Read data
                let Some(transfer) = disk.transfer.as_mut() else {
                    return 0;
                };
                if !matches!(transfer.direction, TransferDirection::Read) {
                    return 0;
                }

                let cursor = transfer.cursor;
                let byte = transfer.buffer[cursor as usize];

                // Reset cursor to None if done, or increment
                if cursor == transfer.buffer.len() - 1 {
                    transfer.sectors_remaining = transfer.sectors_remaining.saturating_sub(1);
                    if transfer.sectors_remaining == 0 {
                        disk.transfer = None;
                    } else {
                        // Fill transfer buffer with next sector
                        disk.fill_read_buffer();
                    }
                } else {
                    transfer.cursor = cursor.wrapping_add(1);
                }

                byte
            }
            0x302 => disk.error,
            // Status
            0x30E => match disk.transfer {
                Some(_) => 0x48, // DRDY=0x40 | DRQ=0x08
                None => 0x40 | (if disk.error != 0 { 0x01 } else { 0 }),
            },
            _ => 0,
        }
    }
}
