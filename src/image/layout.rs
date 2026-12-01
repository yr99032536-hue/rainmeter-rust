use super::*;
use std::mem::zeroed;

enum Mode {
    Stretch,
    Fit,
    Crop,
    Tile,
}
struct MaskCache {
    source: Weak<Bitmap>,
    size: (i32, i32),
    image: Image,
}
pub struct ImageLayout {
    mode: Mode,
    mask: Option<Image>,
    cached: RefCell<Option<MaskCache>>,
    margins: [i32; 4],
}
fn rect(x: i32, y: i32, w: i32, h: i32) -> RECT {
    RECT {
        left: x,
        top: y,
        right: x.saturating_add(w),
        bottom: y.saturating_add(h),
    }
}
impl ImageLayout {
    pub fn new(
        tile: bool,
        aspect: i32,
        mask: Option<Image>,
        margins: &str,
    ) -> Result<Option<Self>, String> {
        if !tile && aspect == 0 && mask.is_none() && margins.trim().is_empty() {
            return Ok(None);
        }
        let mode = if tile {
            Mode::Tile
        } else {
            match aspect {
                0 => Mode::Stretch,
                2 => Mode::Crop,
                _ => Mode::Fit,
            }
        };
        let mut parsed = [0i32; 4];
        if !margins.is_empty() {
            let pieces = margins.split(',').map(str::trim).collect::<Vec<_>>();
            if pieces.len() != 4 {
                return Err("ScaleMargins requires four integers".into());
            }
            for (to, from) in parsed.iter_mut().zip(pieces) {
                *to = from
                    .parse::<i32>()
                    .map_err(|_| "invalid ScaleMargins")?
                    .max(0);
            }
        }
        Ok(Some(Self {
            mode,
            mask,
            cached: RefCell::new(None),
            margins: parsed,
        }))
    }
    pub fn draw(&self, image: &Image, dc: HDC, r: &RECT, tint: [u8; 4], fx: ImageEffects) {
        let (iw, ih) = image.size();
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        if w <= 0 || h <= 0 {
            return;
        }
        if let Some(mask) = &self.mask {
            let mut cache = self.cached.borrow_mut();
            let key = Rc::downgrade(&image.0);
            if cache
                .as_ref()
                .is_none_or(|entry| !entry.source.ptr_eq(&key) || entry.size != (w, h))
            {
                let Ok(composite) = masked(image, mask, (w, h)) else {
                    return;
                };
                *cache = Some(MaskCache {
                    source: key,
                    size: (w, h),
                    image: composite,
                });
            }
            if let Some(entry) = cache.as_ref() {
                entry.image.draw_effects(dc, r, None, tint, fx);
            }
            return;
        }
        let Ok(g) = Graphics::from_dc(dc) else { return };
        if !g.apply_flip(r, fx) {
            return;
        }
        let draw = |dst: &RECT, src: &RECT| {
            let _ = image.0.paint(&g, dst, src, tint, fx.greyscale);
        };
        match self.mode {
            Mode::Fit => {
                let scale = (w as f64 / iw as f64).min(h as f64 / ih as f64);
                let dw = (iw as f64 * scale).round() as i32;
                let dh = (ih as f64 * scale).round() as i32;
                draw(
                    &rect(r.left + (w - dw) / 2, r.top + (h - dh) / 2, dw, dh),
                    &image.0.bounds(),
                );
            }
            Mode::Crop => draw(r, &crop(iw, ih, w, h)),
            Mode::Tile => {
                for y in (0..h).step_by(ih as usize) {
                    for x in (0..w).step_by(iw as usize) {
                        let width = (w - x).min(iw);
                        let height = (h - y).min(ih);
                        draw(
                            &rect(r.left + x, r.top + y, width, height),
                            &rect(0, 0, width, height),
                        );
                    }
                }
            }
            Mode::Stretch => {
                let [l, t, rr, b] = self.margins;
                let stops = |n: i32, a: i32, b: i32| [0, a.min(n), (n - b).max(a.min(n)), n];
                let sx = stops(iw, l, rr);
                let sy = stops(ih, t, b);
                let dx = stops(w, l, rr);
                let dy = stops(h, t, b);
                for y in 0..3 {
                    for x in 0..3 {
                        draw(
                            &rect(
                                r.left + dx[x],
                                r.top + dy[y],
                                dx[x + 1] - dx[x],
                                dy[y + 1] - dy[y],
                            ),
                            &rect(sx[x], sy[y], sx[x + 1] - sx[x], sy[y + 1] - sy[y]),
                        );
                    }
                }
            }
        }
    }
    #[allow(clippy::too_many_arguments)]
    pub fn draw_bar(
        image: &Image,
        dc: HDC,
        r: &RECT,
        fraction: f64,
        horizontal: bool,
        flip: bool,
        border: i32,
        tint: [u8; 4],
    ) {
        let (w, h) = image.size();
        let len = if horizontal { w } else { h };
        let border = border.clamp(0, len / 2);
        let size = ((len - 2 * border) as f64 * fraction.clamp(0., 1.)).round() as i32;
        let reverse = horizontal == flip;
        let begin = if reverse { len - 2 * border - size } else { 0 };
        let middle = if reverse { len - border - size } else { border };
        let Ok(g) = Graphics::from_dc(dc) else { return };
        for (src, dst, n) in [
            (0, begin, border),
            (middle, begin + border, size),
            (len - border, begin + border + size, border),
        ] {
            if n == 0 {
                continue;
            }
            let from = if horizontal {
                rect(src, 0, n, h)
            } else {
                rect(0, src, w, n)
            };
            let to = if horizontal {
                rect(r.left + dst, r.top, n, h)
            } else {
                rect(r.left, r.top + dst, w, n)
            };
            let _ = image.0.paint(&g, &to, &from, tint, false);
        }
    }
}

fn crop(w: i32, h: i32, out_w: i32, out_h: i32) -> RECT {
    let k = (w as f64 / out_w as f64).min(h as f64 / out_h as f64);
    let cw = ((out_w as f64 * k).round() as i32).clamp(1, w);
    let ch = ((out_h as f64 * k).round() as i32).clamp(1, h);
    rect((w - cw) / 2, (h - ch) / 2, cw, ch)
}

struct Pixels<'a> {
    bitmap: &'a Bitmap,
    data: gdip::BitmapData,
}
impl<'a> Pixels<'a> {
    fn lock(bitmap: &'a Bitmap, writable: bool) -> Result<Self, String> {
        let mut data = unsafe { zeroed() };
        let mut mode = gdip::ImageLockModeRead;
        if writable {
            mode |= gdip::ImageLockModeWrite;
        }
        let r = gdip::Rect {
            X: 0,
            Y: 0,
            Width: bitmap.width,
            Height: bitmap.height,
        };
        check("GdipBitmapLockBits", unsafe {
            gdip::GdipBitmapLockBits(
                bitmap.handle.as_ptr().cast(),
                &r,
                mode as u32,
                ARGB_32,
                &mut data,
            )
        })?;
        Ok(Self { bitmap, data })
    }
    unsafe fn row(&self, y: i32) -> *mut u8 {
        unsafe {
            self.data
                .Scan0
                .cast::<u8>()
                .offset(y as isize * self.data.Stride as isize)
        }
    }
}
impl Drop for Pixels<'_> {
    fn drop(&mut self) {
        unsafe { gdip::GdipBitmapUnlockBits(self.bitmap.handle.as_ptr().cast(), &mut self.data) };
    }
}
fn masked(image: &Image, mask: &Image, view: (i32, i32)) -> Result<Image, String> {
    let (w, h) = mask.size();
    let out = Bitmap::empty(w, h)?;
    {
        let g = Graphics(unsafe {
            output("GdipGetImageGraphicsContext", |p| {
                gdip::GdipGetImageGraphicsContext(out.handle.as_ptr(), p)
            })?
        });
        let (iw, ih) = image.size();
        image.0.paint(
            &g,
            &out.bounds(),
            &crop(iw, ih, view.0, view.1),
            [255; 4],
            false,
        )?;
    }
    {
        let pixels = Pixels::lock(&out, true)?;
        let alpha = Pixels::lock(&mask.0, false)?;
        for y in 0..h {
            unsafe {
                let row = std::slice::from_raw_parts_mut(pixels.row(y), w as usize * 4);
                let mask_row = std::slice::from_raw_parts(alpha.row(y), w as usize * 4);
                for (p, m) in row
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(mask_row.as_chunks::<4>().0)
                {
                    p[3] = ((p[3] as u16 * m[3] as u16 + 127) / 255) as u8;
                }
            }
        }
    }
    Ok(Image(Rc::new(out)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mask_uses_the_alpha_of_each_pixel_and_preserves_source_color() {
        start_gdiplus().unwrap();
        let img = Image(Rc::new(Bitmap::empty(2, 1).unwrap()));
        let mask = Image(Rc::new(Bitmap::empty(2, 1).unwrap()));
        unsafe {
            for x in 0..2 {
                gdip::GdipBitmapSetPixel(img.0.handle.as_ptr().cast(), x, 0, 0xff00ff00);
                gdip::GdipBitmapSetPixel(
                    mask.0.handle.as_ptr().cast(),
                    x,
                    0,
                    if x == 0 { 0x80000000 } else { 0x00000000 },
                );
            }
        }
        let composed = masked(&img, &mask, (2, 1)).unwrap();
        let mut a = 0;
        let mut b = 0;
        unsafe {
            gdip::GdipBitmapGetPixel(composed.0.handle.as_ptr().cast(), 0, 0, &mut a);
            gdip::GdipBitmapGetPixel(composed.0.handle.as_ptr().cast(), 1, 0, &mut b);
        }
        assert_eq!(a, 0x8000ff00);
        assert_eq!(b >> 24, 0);
    }
}
