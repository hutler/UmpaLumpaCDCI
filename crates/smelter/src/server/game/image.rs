use anyhow::{Context, Result, ensure};
use png::{BitDepth, ColorType, Decoder, Limits};
use serde::Serialize;

pub(super) struct Image {
    pub width: u32,
    pub height: u32,
    rgba: Vec<u8>,
}

#[derive(Serialize)]
pub(super) struct Diff {
    changed_pixels: usize,
    total_pixels: usize,
    pub diff: f64,
    // Start the web comparison at the horizontal centre of the changed pixels.
    focus_x: Option<f64>,
}

impl Image {
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let mut decoder = Decoder::new(std::io::Cursor::new(bytes));
        decoder.set_limits(Limits {
            bytes: 64 * 1024 * 1024,
        });
        decoder.set_ignore_text_chunk(true);
        decoder.set_ignore_iccp_chunk(true);
        let mut reader = decoder.read_info()?;
        let info = reader.info();
        let (width, height) = info.size();
        ensure!(
            width <= 8192
                && height <= 8192
                && width * height <= 4096 * 2160
                && info.animation_control.is_none()
                && info.bit_depth == BitDepth::Eight
                && matches!(info.color_type, ColorType::Rgb | ColorType::Rgba)
                && info.trns.is_none(),
            "expected a single 8-bit RGB or RGBA image"
        );
        let mut pixels = vec![0; reader.output_buffer_size().context("image too large")?];
        let frame = reader.next_frame(&mut pixels)?;
        reader.finish()?;
        let rgba = if frame.color_type == ColorType::Rgb {
            pixels
                .as_chunks::<3>()
                .0
                .iter()
                .flat_map(|rgb| [rgb[0], rgb[1], rgb[2], 255])
                .collect()
        } else {
            pixels
        };
        Ok(Self {
            width,
            height,
            rgba,
        })
    }

    pub fn compare(&self, other: &Self) -> Option<Diff> {
        if self.width != other.width || self.height != other.height {
            return None;
        }
        let total_pixels = self.rgba.len() / 4;
        let mut changed_pixels = 0;
        let mut sum_x = 0u64;
        for (i, (a, b)) in self
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .zip(other.rgba.as_chunks::<4>().0)
            .enumerate()
        {
            if a.iter().zip(b.iter()).any(|(x, y)| x.abs_diff(*y) > 3) {
                changed_pixels += 1;
                sum_x += (i % self.width as usize) as u64;
            }
        }
        Some(Diff {
            changed_pixels,
            total_pixels,
            diff: changed_pixels as f64 / total_pixels as f64,
            focus_x: if changed_pixels == 0 {
                None
            } else {
                Some((sum_x as f64 / changed_pixels as f64 + 0.5) / self.width as f64)
            },
        })
    }
}
