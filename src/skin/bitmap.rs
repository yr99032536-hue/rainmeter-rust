use super::{
    Color, Image, ImageEffects, Measure, Options, color_option, image_path, integer_option,
    measure_index, option,
};
use std::{collections::HashMap, path::Path};
use windows_sys::Win32::{Foundation::RECT, Graphics::Gdi::HDC};

pub struct Bitmap {
    image: Image,
    measure: usize,
    frames: i32,
    stride: i32,
    frame_width: i32,
    frame_height: i32,
    vertical: bool,
    zero: bool,
    extend: bool,
    digits: i32,
    spacing: i32,
    align: i32,
    indices: Vec<i32>,
    tint: Color,
    pub background: Color,
}
impl Bitmap {
    pub(super) fn parse(
        o: &Options,
        names: &HashMap<String, usize>,
        folder: &Path,
    ) -> Result<Self, String> {
        let name = option(o, "bitmapimage", "");
        let path = image_path(folder, name).ok_or("BitmapImage is empty")?;
        let image = Image::load_shared(&path)?;
        let (w, h) = image.size();
        let vertical = h > w;
        let frames = integer_option(o, "bitmapframes", 1)?;
        let stride = integer_option(o, "bitmaptransitionframes", 0)?.saturating_add(1);
        if frames < 1 || stride < 1 || stride > frames || frames > if vertical { h } else { w } {
            return Err("BitmapFrames or BitmapTransitionFrames outside image bounds".into());
        }
        let measure = measure_index(names, option(o, "measurename", ""))?;
        let align = match option(o, "bitmapalign", "left")
            .to_ascii_lowercase()
            .as_str()
        {
            "left" => 0,
            "center" => 1,
            "right" => 2,
            _ => return Err("invalid BitmapAlign".into()),
        };
        let digits = integer_option(o, "bitmapdigits", 0)?.max(0);
        if digits > 32768 {
            return Err("BitmapDigits exceeds drawable width".into());
        }
        Ok(Self {
            image,
            measure,
            frames,
            stride,
            vertical,
            frame_width: if vertical { w } else { w / frames },
            frame_height: if vertical { h / frames } else { h },
            zero: integer_option(o, "bitmapzeroframe", 0)? != 0,
            extend: integer_option(o, "bitmapextend", 0)? != 0,
            digits,
            spacing: integer_option(o, "bitmapseparation", 0)?,
            align,
            indices: vec![0],
            tint: color_option(o, "imagetint", [255; 4])?,
            background: color_option(o, "solidcolor", [0; 4])?,
        })
    }
    pub(super) fn size(&self) -> (i32, i32) {
        let mut w = self.frame_width;
        let mut h = self.frame_height;
        if self.extend {
            let digits = self.digits.max(1);
            let main = if self.vertical { &mut h } else { &mut w };
            *main = main
                .saturating_mul(digits)
                .saturating_add((digits - 1).saturating_mul(self.spacing).max(0));
        }
        (w, h)
    }
    pub(super) fn update(&mut self, m: &[Measure], tick: u64) -> bool {
        let value = &m[self.measure];
        let real = self.frames / self.stride;
        let mut next = Vec::new();
        if self.extend {
            let mut n = value.number(tick).max(0.) as u64;
            loop {
                next.push((n % real as u64) as i32 * self.stride);
                n /= real.max(2) as u64;
                if (self.digits == 0 && n == 0)
                    || (self.digits > 0 && next.len() >= self.digits as usize)
                {
                    break;
                }
            }
            next.reverse();
        } else {
            let f = value.fraction(tick);
            let index = if self.zero {
                (f * (real - 1) as f64) as i32
            } else {
                (f * real as f64) as i32
            };
            next.push(index.clamp(0, real - 1) * self.stride);
        }
        if next == self.indices {
            false
        } else {
            self.indices = next;
            true
        }
    }
    pub(super) fn snapshot(&self) -> String {
        format!("frames={:?}", self.indices)
    }
    pub(crate) fn draw(&self, dc: HDC, r: &RECT) {
        let step = self.frame_width.saturating_add(self.spacing);
        let span = step
            .saturating_mul(self.indices.len() as i32)
            .saturating_sub(self.spacing);
        let offset = if self.extend {
            match self.align {
                1 => -span / 2,
                2 => -span,
                _ => 0,
            }
        } else {
            0
        };
        for (i, &index) in self.indices.iter().enumerate() {
            let left = r
                .left
                .saturating_add(offset)
                .saturating_add((i as i32).saturating_mul(step));
            let top = r.top;
            let target = RECT {
                left,
                top,
                right: left.saturating_add(self.frame_width),
                bottom: top.saturating_add(self.frame_height),
            };
            let x = if self.vertical {
                0
            } else {
                index * self.frame_width
            };
            let y = if self.vertical {
                index * self.frame_height
            } else {
                0
            };
            let source = RECT {
                left: x,
                top: y,
                right: x + self.frame_width,
                bottom: y + self.frame_height,
            };
            self.image.draw_effects(
                dc,
                &target,
                Some(source),
                self.tint,
                ImageEffects::default(),
            );
        }
    }
}
