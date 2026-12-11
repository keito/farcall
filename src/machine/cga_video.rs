use crate::memory::MemoryError;

#[cfg(test)]
mod tests;
#[cfg(feature = "terminal")]
pub(super) mod text_terminal;

const NUM_COLUMNS: usize = 80;
const NUM_ROWS: usize = 25;
const VIDEO_ADDR_BASE: usize = 0xB8000;
const GLYPH_WIDTH: usize = 8;
const GLYPH_HEIGHT: usize = 8;

pub(super) struct CgaVideo {
    /// BIOS emulation cursor position: column
    bios_cursor_column: usize,
    /// BIOS emulation cursor position: row
    bios_cursor_row: usize,
    /// Color Control Register
    color_control: u8,
    /// Hardware cursor address
    cursor_address: u16,
    /// Which register will be written to with port 0x3D4 writes
    cursor_write_selector: Option<CursorRegister>,
    /// Cursor start scan line
    cursor_start_reg: u8,
    /// Cursor end scan line
    cursor_end_reg: u8,
    /// Mode Control Register
    mode: u8,
    status: u8,
}

enum CursorRegister {
    CursorStartScanLine,
    CursorEndScanLine,
    CursorAddressHigh,
    CursorAddressLow,
}

const GLYPH_BYTES: &[u8; 2048] = include_bytes!("cga_8x8.dat");

pub(crate) fn palette_color_to_rgb(color: u8) -> [u8; 3] {
    PALETTE
        .get(color as usize)
        .copied()
        .unwrap_or([0x00, 0x00, 0x00])
}

// CGA colors, by attribute color, indexed from 0x00 to 0x0F
pub(crate) const PALETTE: [[u8; 3]; 16] = [
    [0x00, 0x00, 0x00], // black
    [0x00, 0x00, 0xAA], // blue
    [0x00, 0xAA, 0x00], // green
    [0x00, 0xAA, 0xAA], // cyan
    [0xAA, 0x00, 0x00], // red
    [0xAA, 0x00, 0xAA], // magenta
    [0xAA, 0x55, 0x00], // brown
    [0xAA, 0xAA, 0xAA], // light gray
    [0x55, 0x55, 0x55], // dark gray
    [0x55, 0x55, 0xFF], // light blue
    [0x55, 0xFF, 0x55], // light green
    [0x55, 0xFF, 0xFF], // light cyan
    [0xFF, 0x55, 0x55], // light red
    [0xFF, 0x55, 0xFF], // light magenta
    [0xFF, 0xFF, 0x55], // yellow
    [0xFF, 0xFF, 0xFF], // bright white (0x0F)
];

impl CgaVideo {
    pub(super) fn new() -> Self {
        Self {
            color_control: 0,
            cursor_address: 0,
            bios_cursor_column: 0,
            bios_cursor_row: 0,
            cursor_write_selector: None,
            cursor_end_reg: 7,
            mode: 0,
            cursor_start_reg: 6,
            status: 0,
        }
    }

    pub(super) fn dimensions(&self) -> (usize, usize) {
        (640, 200)
    }

    pub(super) fn write(&mut self, port: u16, value: u8) {
        match port {
            0x3D4 => match value {
                0x0A => self.cursor_write_selector = Some(CursorRegister::CursorStartScanLine),
                0x0B => self.cursor_write_selector = Some(CursorRegister::CursorEndScanLine),
                0x0E => self.cursor_write_selector = Some(CursorRegister::CursorAddressHigh),
                0x0F => self.cursor_write_selector = Some(CursorRegister::CursorAddressLow),
                _ => self.cursor_write_selector = None,
            },
            0x3D5 => match self.cursor_write_selector {
                Some(CursorRegister::CursorStartScanLine) => self.cursor_start_reg = value,
                Some(CursorRegister::CursorEndScanLine) => self.cursor_end_reg = value,
                Some(CursorRegister::CursorAddressHigh) => {
                    self.cursor_address = ((value as u16) << 8) | (self.cursor_address & 0x00FF);
                }
                Some(CursorRegister::CursorAddressLow) => {
                    self.cursor_address = (self.cursor_address & 0xFF00) | (value as u16);
                }
                None => (),
            },
            0x3D8 => self.mode = value,          // Mode Control Register
            0x3D9 => self.color_control = value, // Color Control Register
            _ => unreachable!("Unrecognized port {:X}h sent to CgaVideo", port),
        }
    }

    pub(super) fn set_cursor_shape(&mut self, cursor_start_reg: u8, cursor_end_reg: u8) {
        self.cursor_start_reg = cursor_start_reg;
        self.cursor_end_reg = cursor_end_reg;
    }

    pub(super) fn get_cursor_shape(&self) -> (u8, u8) {
        (self.cursor_start_reg, self.cursor_end_reg)
    }

    pub(super) fn get_bios_cursor(&self) -> (usize, usize) {
        (self.bios_cursor_column, self.bios_cursor_row)
    }

    /// Call to sync cursor_address with cursor column/row
    fn sync_bios_cursor_address(&mut self) {
        self.cursor_address = (self.bios_cursor_row * NUM_COLUMNS + self.bios_cursor_column) as u16;
    }

    /// Used by BIOS emulation to clear video memory in text mode
    pub(super) fn clear_text(&mut self, memory: &mut [u8]) -> Result<(), MemoryError> {
        // fill all 2000 cells with a space and attribute 0x07 (light grey on black)
        for i in 0..NUM_COLUMNS * NUM_ROWS {
            memory[VIDEO_ADDR_BASE + 2 * i] = 0x20;
            memory[VIDEO_ADDR_BASE + 2 * i + 1] = 0x07;
        }

        // reset the cursor
        self.bios_cursor_column = 0;
        self.bios_cursor_row = 0;
        self.sync_bios_cursor_address();
        Ok(())
    }

    /// Used by BIOS emulation to clear video memory in graphics mode
    pub(super) fn clear_graphics(&mut self, memory: &mut [u8]) -> Result<(), MemoryError> {
        // fill all of video memory with 0s
        for i in 0..16384 {
            memory[VIDEO_ADDR_BASE + i] = 0;
        }

        // reset the cursor
        self.bios_cursor_column = 0;
        self.bios_cursor_row = 0;
        self.sync_bios_cursor_address();
        Ok(())
    }

    /// Used by BIOS emulation to write a charcater to video memory
    pub(super) fn write_char(&mut self, memory: &mut [u8], byte: u8) -> Result<(), MemoryError> {
        if byte == b'\r' {
            self.bios_cursor_column = 0;
            self.sync_bios_cursor_address();
            return Ok(());
        } else if byte == b'\n' {
            self.bios_cursor_row = self.bios_cursor_row + 1;
        } else if byte.is_ascii_graphic() || byte == b' ' {
            let addr = VIDEO_ADDR_BASE
                + 2 * (self.bios_cursor_row * NUM_COLUMNS + self.bios_cursor_column);
            memory[addr] = byte;
            memory[addr + 1] = 0x07;
            self.bios_cursor_column += 1;
        } else if byte == 0x08 {
            // Backspace
            self.bios_cursor_column = self.bios_cursor_column.saturating_sub(1);
        }

        if self.bios_cursor_column == NUM_COLUMNS {
            self.bios_cursor_column = 0;
            self.bios_cursor_row = self.bios_cursor_row + 1;
        }

        if self.bios_cursor_row == NUM_ROWS {
            // scroll up by one row
            for r in 0..NUM_ROWS - 1 {
                for c in 0..NUM_COLUMNS {
                    memory[VIDEO_ADDR_BASE + 2 * (r * NUM_COLUMNS + c)] =
                        memory[VIDEO_ADDR_BASE + 2 * ((r + 1) * NUM_COLUMNS + c)];
                    memory[VIDEO_ADDR_BASE + 2 * (r * NUM_COLUMNS + c) + 1] =
                        memory[VIDEO_ADDR_BASE + 2 * ((r + 1) * NUM_COLUMNS + c) + 1];
                }
            }
            // clear the last row
            for c in 0..NUM_COLUMNS {
                memory[VIDEO_ADDR_BASE + 2 * ((NUM_ROWS - 1) * NUM_COLUMNS + c)] = 0x20;
                memory[VIDEO_ADDR_BASE + 2 * ((NUM_ROWS - 1) * NUM_COLUMNS + c) + 1] = 0x07;
            }
            self.bios_cursor_row = NUM_ROWS - 1;
        }

        self.sync_bios_cursor_address();
        Ok(())
    }

    /// Used by DOS emulation to emulate a backspace
    pub(super) fn backspace(&mut self, memory: &mut [u8]) -> Result<(), MemoryError> {
        if self.bios_cursor_column == 0 {
            // Go back one row, to the end unless we're at the top
            if self.bios_cursor_row > 0 {
                self.bios_cursor_row -= 1;
                self.bios_cursor_column = NUM_COLUMNS - 1;
            }
        } else {
            self.bios_cursor_column -= 1;
        }

        // Delete the character that was there
        let addr =
            VIDEO_ADDR_BASE + 2 * (self.bios_cursor_row * NUM_COLUMNS + self.bios_cursor_column);
        memory[addr] = b' ';
        memory[addr + 1] = 0x07;
        self.sync_bios_cursor_address();
        Ok(())
    }

    /// Are we in graphics mode
    fn is_graphics(&self) -> bool {
        self.mode & 0x2 != 0
    }

    /// Is the VIDEO bit set
    fn is_video(&self) -> bool {
        self.mode & 0x8 != 0
    }

    /// Renders video memory to the framebuffer
    /// frame: 640x200 bytes, one byte (representing a color index) per pixel
    pub(super) fn render(&self, memory: &[u8], frame: &mut [u8]) {
        let is_graphics = self.is_graphics();

        // Blank the display if the VIDEO bit is not set
        if !self.is_video() {
            let color = if is_graphics && self.mode & 0x10 == 0 {
                // For medium-resolution graphics
                self.color_control & 0xF // Overscan color
            } else {
                // For text mode or high-resolution graphics
                0
            };
            frame.fill(color);
            return;
        }

        if is_graphics {
            if self.mode & 0x10 != 0 {
                self.render_high_resolution_graphics(memory, frame);
            } else {
                self.render_graphics_mode(memory, frame);
            }
        } else {
            self.render_text_mode(memory, frame);
        }
    }

    fn render_text_mode(&self, memory: &[u8], frame: &mut [u8]) {
        for row in 0..NUM_ROWS {
            for column in 0..NUM_COLUMNS {
                let text_byte = memory[VIDEO_ADDR_BASE + 2 * (row * NUM_COLUMNS + column)];
                let attributes = memory[VIDEO_ADDR_BASE + 2 * (row * NUM_COLUMNS + column) + 1];
                let offset = usize::from(text_byte) * 8;
                let glyph = GLYPH_BYTES.get(offset..offset + 8).unwrap_or(&[0; 8]);

                let foreground = attributes & 0x0F;
                // TODO: Support blinking, change to 0x0F for blink disabled
                let background = (attributes >> 4) & 0x07;

                // Maybe draw cursor
                let cursor_cell = row * NUM_COLUMNS + column == self.cursor_address as usize;
                let cursor_enabled = (self.cursor_start_reg & 0x60) != 0x20;
                let cursor_start = usize::from(self.cursor_start_reg & 0x1F);
                let cursor_end = usize::from(self.cursor_end_reg & 0x1F);

                for gy in 0..GLYPH_HEIGHT {
                    // Is this a cursor line?
                    let cursor_line =
                        cursor_cell && cursor_enabled && gy >= cursor_start && gy <= cursor_end;

                    for gx in 0..GLYPH_WIDTH {
                        let glyph_pixel = glyph[gy] & (0x80u8 >> gx) != 0;
                        let lit = glyph_pixel || cursor_line;
                        let x = column * GLYPH_WIDTH + gx;
                        let y = row * GLYPH_HEIGHT + gy;
                        let offset = y * NUM_COLUMNS * GLYPH_WIDTH + x;
                        frame[offset] = if lit { foreground } else { background };
                    }
                }
            }
        }
    }

    /// Implements medium-resolution graphics mode (320x200)
    fn render_graphics_mode(&self, memory: &[u8], frame: &mut [u8]) {
        for x in 0..320 {
            for y in 0..200 {
                // Each pixel is 2 bits (red / green)
                // Video memory stores odd scanlines at 8 Kib offset.
                // y=0:    [P0_0][P0_1]...[Px_1][Px_2]
                // ...
                // y=8192: [P0_0][P0_1]...[Px_1][Px_2]
                let phys_row = (y % 2) * 8192;

                // Each byte holds 4 pixels. Each row is 320 / 4 = 80 bytes.
                let byte = memory[VIDEO_ADDR_BASE + phys_row + (y / 2) * 80 + (x / 4)];

                // Where is our specific pixel in this byte?
                // [P0][P0][P1][P1][P2][P2][P3][P3]
                // (x % 4) is the offset within the byte
                let shift = 6 - 2 * (x % 4);
                let pixel = (byte >> shift) & 0b11;
                let color = self.pixel_to_color(pixel);
                let offset = y * 640 + x * 2;
                frame[offset] = color;
                // We render 320x200 into a 640x200 buffer to match text mode
                frame[offset + 1] = color;
            }
        }
    }

    /// Implements high-resolution graphics mode (640x200)
    fn render_high_resolution_graphics(&self, memory: &[u8], frame: &mut [u8]) {
        for x in 0..640 {
            for y in 0..200 {
                // Each pixel is 1 bit
                // Video memory stores odd scanlines at 8 Kib offset.
                // y=0:    [P0][P1]...[Px]
                // ...
                // y=8192: [P0][P1]...[Px]
                let phys_row = (y % 2) * 8192;

                // Each byte holds 8 pixels. Each row is 640 / 8 = 80 bytes.
                let byte = memory[VIDEO_ADDR_BASE + phys_row + (y / 2) * 80 + (x / 8)];

                let lit = byte & (0x80u8 >> (x % 8)) != 0;
                let foreground = self.color_control & 0x0F;
                frame[y * 640 + x] = if lit { foreground } else { 0 };
            }
        }
    }

    fn pixel_to_color(&self, pixel: u8) -> u8 {
        // Blue and Intensity signal
        let pal_b = (self.color_control >> 5) & 1;
        let pal_i = (self.color_control >> 4) & 1;
        // B/W bit of the mode register selects the red/cyan/white palette
        let b_w = (self.mode & 0x4) != 0;

        if pixel == 0b00 {
            // Overscan
            return self.color_control & 0x0F;
        }

        let base_color = match (b_w, pixel, pal_b) {
            // Primary Palette
            (false, 0b01, 0) => 0x02, // green
            (false, 0b10, 0) => 0x04, // red
            (false, 0b11, 0) => 0x06, // brown

            // Secondary Palette
            (false, 0b01, 1) => 0x03, // cyan
            (false, 0b10, 1) => 0x05, // magenta
            (false, 0b11, 1) => 0x07, // grey

            // Alternate Palette
            (true, 0b01, _) => 0x03, // cyan
            (true, 0b10, _) => 0x04, // red
            (true, 0b11, _) => 0x07, // grey

            _ => unreachable!("Cases above should be exhaustive"),
        };

        return base_color + (if pal_i != 0 { 8 } else { 0 });
    }

    pub(super) fn read_status(&mut self) -> u8 {
        // TODO: Do proper status
        self.status = !self.status;
        self.status
    }
}
