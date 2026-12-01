use super::{
    Color, Image, ImageEffects, Measure, Options, color_option, image_path, integer_option,
    measure_index, option,
};
use std::{collections::HashMap, path::Path, time::Instant};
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
    value: f64,
    transition: Option<(Instant, f64)>,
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
            value: 0.0,
            transition: None,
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
        let now = Instant::now();
        let value = if self.extend {
            m[self.measure].number(tick).max(0.0)
        } else {
            m[self.measure].fraction(tick)
        };
        let real = self.frames / self.stride;
        self.transition = (self.stride > 1
            && (value * real as f64) as i64 != (self.value * real as f64) as i64)
            .then_some((now, self.value));
        self.value = value;
        self.set_frames(0.0)
    }
    pub(super) fn uses_transitions(&self) -> bool {
        self.stride > 1
    }
    pub(super) fn moving(&self) -> bool {
        self.transition.is_some()
    }
    pub(super) fn advance(&mut self, now: Instant, interval_ms: u32) -> bool {
        let Some((start, _)) = self.transition else {
            return false;
        };
        let progress = now.saturating_duration_since(start).as_secs_f64() * 1000.0
            / (f64::from(self.stride) * f64::from(interval_ms));
        if progress >= 1.0 {
            self.transition = None;
        }
        self.set_frames(progress)
    }
    fn set_frames(&mut self, progress: f64) -> bool {
        let real = self.frames / self.stride;
        let mut next = Vec::new();
        if self.extend {
            let mut n = self.value as u64;
            let mut old = self.transition.map_or(0, |(_, v)| v as u64);
            let mut digits = self.digits.max(1);
            if self.digits == 0 {
                let mut remaining = n;
                while {
                    remaining /= self.frames.max(2) as u64;
                    remaining > 0
                } {
                    digits += 1;
                }
            }
            for _ in 0..digits {
                let end = (n % real as u64) as i32 * self.stride;
                let start = (old % real as u64) as i32 * self.stride;
                let distance = (end - start).rem_euclid(self.frames);
                let frame = if self.transition.is_some() {
                    (i64::from(start) + (f64::from(distance) * progress) as i64)
                        % i64::from(self.frames)
                } else {
                    i64::from(end)
                };
                next.push(frame as i32);
                n /= real.max(2) as u64;
                old /= real.max(2) as u64;
            }
            next.reverse();
        } else {
            let target = (self.value
                * if self.zero {
                    (real - 1) as f64
                } else {
                    real as f64
                }) as i32;
            let frame = if let Some((_, old)) = self.transition {
                let start = (old * real as f64) as i64 * i64::from(self.stride);
                let adjustment = ((self.value - old) * progress * f64::from(self.frames)) as i64;
                ((start + adjustment) % i64::from(self.frames)).max(0) as i32
            } else {
                target.clamp(0, real - 1) * self.stride
            };
            next.push(frame);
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
