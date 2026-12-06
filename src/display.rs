//! Output devices. Rendering draws into a [`Frame`]; a [`Screen`] shows it, either on the Omega's
//! OLED Expansion (SSD1306, 128x64, I2C) or, for development, in a terminal.

use std::{convert::Infallible, io::Write};

use embedded_graphics::{
    Pixel,
    pixelcolor::BinaryColor,
    prelude::{DrawTarget, OriginDimensions, Size},
};

pub const WIDTH: u32 = 128;
pub const HEIGHT: u32 = 64;
const BYTES: usize = (WIDTH * HEIGHT / 8) as usize;

/// A 128x64 monochrome frame buffer, one bit per pixel, row-major.
#[derive(Clone, PartialEq, Eq)]
pub struct Frame {
    bits: [u8; BYTES],
}

impl Default for Frame {
    fn default() -> Self {
        Self { bits: [0; BYTES] }
    }
}

impl Frame {
    fn index(x: u32, y: u32) -> Option<(usize, u8)> {
        (x < WIDTH && y < HEIGHT).then(|| {
            let i = (y * WIDTH + x) as usize;
            (i / 8, 1 << (i % 8))
        })
    }

    pub fn get(&self, x: u32, y: u32) -> bool {
        Self::index(x, y).is_some_and(|(i, m)| self.bits.get(i).is_some_and(|b| b & m != 0))
    }

    pub fn set(&mut self, x: u32, y: u32, on: bool) {
        if let Some((i, m)) = Self::index(x, y)
            && let Some(b) = self.bits.get_mut(i)
        {
            if on {
                *b |= m;
            } else {
                *b &= !m;
            }
        }
    }

    /// Number of lit pixels (used by tests).
    #[cfg(test)]
    pub fn lit(&self) -> u32 {
        self.bits.iter().map(|b| b.count_ones()).sum()
    }
}

impl OriginDimensions for Frame {
    fn size(&self) -> Size {
        Size::new(WIDTH, HEIGHT)
    }
}

impl DrawTarget for Frame {
    type Color = BinaryColor;
    type Error = Infallible;

    fn draw_iter<I: IntoIterator<Item = Pixel<BinaryColor>>>(&mut self, pixels: I) -> Result<(), Infallible> {
        for Pixel(p, c) in pixels {
            if let (Ok(x), Ok(y)) = (u32::try_from(p.x), u32::try_from(p.y)) {
                self.set(x, y, c.is_on());
            }
        }
        Ok(())
    }
}

pub trait Screen: Send {
    fn show(&mut self, frame: &Frame) -> Result<(), String>;
    /// Blank the panel (on shutdown).
    fn off(&mut self);
}

/// Draws frames in the terminal with half-block characters (two pixel rows per text row).
pub struct Terminal {
    started: bool,
}

impl Terminal {
    pub fn new() -> Self {
        Self { started: false }
    }
}

impl Screen for Terminal {
    fn show(&mut self, frame: &Frame) -> Result<(), String> {
        let mut out = String::with_capacity((WIDTH as usize + 8) * (HEIGHT as usize / 2 + 2) * 3);
        if !self.started {
            out.push_str("\x1b[2J");
            self.started = true;
        }
        out.push_str("\x1b[H┌");
        out.push_str(&"─".repeat(WIDTH as usize));
        out.push_str("┐\n");
        for row in 0..HEIGHT / 2 {
            out.push('│');
            for x in 0..WIDTH {
                out.push(match (frame.get(x, row * 2), frame.get(x, row * 2 + 1)) {
                    (true, true) => '█',
                    (true, false) => '▀',
                    (false, true) => '▄',
                    (false, false) => ' ',
                });
            }
            out.push_str("│\n");
        }
        out.push('└');
        out.push_str(&"─".repeat(WIDTH as usize));
        out.push_str("┘\n");
        let mut stdout = std::io::stdout().lock();
        stdout.write_all(out.as_bytes()).map_err(|e| e.to_string())?;
        stdout.flush().map_err(|e| e.to_string())
    }

    fn off(&mut self) {}
}

#[cfg(target_os = "linux")]
pub use oled::Oled;

#[cfg(target_os = "linux")]
mod oled {
    use linux_embedded_hal::I2cdev;
    use ssd1306::{
        I2CDisplayInterface, Ssd1306,
        mode::{BufferedGraphicsMode, DisplayConfig as _},
        prelude::*,
    };

    use super::{Frame, HEIGHT, Screen, WIDTH};
    use crate::config::DisplayConfig;

    type Driver = Ssd1306<I2CInterface<I2cdev>, DisplaySize128x64, BufferedGraphicsMode<DisplaySize128x64>>;

    /// The Onion OLED Expansion: an SSD1306 on the Omega2's I2C bus.
    pub struct Oled {
        driver: Driver,
        /// What's on the panel now, so each update only sends the region that changed. At the
        /// Omega2's 100 kHz I2C a full frame takes ~100 ms; a changing digit is a few ms.
        shown: Option<Frame>,
    }

    impl Oled {
        pub fn open(cfg: &DisplayConfig) -> Result<Self, String> {
            let path = format!("/dev/i2c-{}", cfg.i2c_bus);
            let i2c = I2cdev::new(&path).map_err(|e| format!("{path}: {e}"))?;
            let interface = I2CDisplayInterface::new_custom_address(i2c, cfg.i2c_address);
            let rotation = if cfg.rotate_180 {
                DisplayRotation::Rotate180
            } else {
                DisplayRotation::Rotate0
            };
            let mut driver = Ssd1306::new(interface, DisplaySize128x64, rotation).into_buffered_graphics_mode();
            driver
                .init()
                .map_err(|e| format!("initializing SSD1306 at {path} address {:#04x}: {e:?}", cfg.i2c_address))?;
            driver
                .set_brightness(Brightness::custom(2, cfg.contrast))
                .map_err(|e| format!("setting brightness: {e:?}"))?;
            Ok(Self { driver, shown: None })
        }
    }

    impl Screen for Oled {
        fn show(&mut self, frame: &Frame) -> Result<(), String> {
            for y in 0..HEIGHT {
                for x in 0..WIDTH {
                    let on = frame.get(x, y);
                    if self.shown.as_ref().is_none_or(|s| s.get(x, y) != on) {
                        self.driver.set_pixel(x, y, on);
                    }
                }
            }
            // On failure, forget what's shown so the next frame is sent in full.
            self.shown = None;
            self.driver.flush().map_err(|e| format!("I2C write: {e:?}"))?;
            self.shown = Some(frame.clone());
            Ok(())
        }

        fn off(&mut self) {
            self.driver.clear_buffer();
            let _ = self.driver.flush();
            let _ = self.driver.set_display_on(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_get_and_bounds() {
        let mut f = Frame::default();
        f.set(0, 0, true);
        f.set(127, 63, true);
        f.set(128, 0, true); // out of bounds: ignored
        assert!(f.get(0, 0) && f.get(127, 63));
        assert!(!f.get(1, 0) && !f.get(128, 0));
        assert_eq!(f.lit(), 2);
        f.set(0, 0, false);
        assert_eq!(f.lit(), 1);
    }
}
