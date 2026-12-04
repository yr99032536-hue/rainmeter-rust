mod bars;

use crate::skin::{MeterKind, Skin};
use std::ptr::{NonNull, null, null_mut};

use windows_sys::Win32::Foundation::{HWND, POINT, RECT, SIZE};
use windows_sys::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, AlphaBlend, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    BitBlt, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush,
    HBITMAP, HDC, HGDIOBJ, RGBQUAD, SRCCOPY, SelectObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{ULW_ALPHA, UpdateLayeredWindow};

pub struct AlphaSurface {
    black: Dib,
    white: Dib,
    size: SIZE,
    rectangles: bars::Rectangles,
}

impl AlphaSurface {
    pub fn new(width: i32, height: i32) -> Result<Self, String> {
        if width <= 0 || height <= 0 {
            return Err("layered surface dimensions must be positive".into());
        }
        let pixels = (width as usize)
            .checked_mul(height as usize)
            .filter(|pixels| *pixels <= isize::MAX as usize / 4)
            .ok_or("layered surface is too large")?;
        let size = SIZE {
            cx: width,
            cy: height,
        };
        Ok(Self {
            black: Dib::new(size, pixels)?,
            white: Dib::new(size, pixels)?,
            size,
            rectangles: bars::Rectangles::default(),
        })
    }

    pub fn present(&mut self, window: HWND, opacity: u8, skin: &Skin) -> Result<(), String> {
        if window.is_null() {
            return Err("cannot present a layered surface without a window".into());
        }
        self.render_skin(skin);
        self.submit(window, opacity)
    }

    pub fn submit(&self, window: HWND, opacity: u8) -> Result<(), String> {
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: opacity,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let origin = POINT { x: 0, y: 0 };
        // SAFETY: The caller supplies a live layered window on this thread. All structures and
        // the source DC stay alive for this synchronous operation. No destination position is set.
        let success = unsafe {
            UpdateLayeredWindow(
                window,
                null_mut(),
                null(),
                &self.size,
                self.black.dc,
                &origin,
                0,
                &blend,
                ULW_ALPHA,
            )
        };
        if success == 0 {
            Err(win32_error("UpdateLayeredWindow"))
        } else {
            Ok(())
        }
    }

    fn render_skin(&mut self, skin: &Skin) {
        let bars_only = skin.background_image.is_none()
            && skin.meters.iter().filter(|m| m.visible).all(|m| {
                m.container.is_none()
                    && m.background_gradient.is_none()
                    && matches!(m.kind, MeterKind::Bar { .. } | MeterKind::Box { .. })
            });
        if bars_only {
            if self.rectangles.paint(skin, &mut self.black, self.size)
                || self.render(|dc| crate::shape::draw_bars(dc, skin).is_ok())
            {
                return;
            }
        } else {
            self.rectangles.invalidate();
        }
        let draw_list = crate::desktop::render::DrawList::new(skin);
        self.render(|dc| {
            draw_list.paint(dc);
            true
        });
    }

    fn render(&mut self, mut paint: impl FnMut(HDC) -> bool) -> bool {
        const BLACK: [u8; 4] = [0, 0, 0, 255];
        const WHITE: [u8; 4] = [255; 4];
        // SAFETY: Finish earlier GDI operations, including capture, before modifying DIB memory.
        unsafe { GdiFlush() };
        self.black.pixels().fill(BLACK);
        self.white.pixels().fill(WHITE);
        if !paint(self.black.dc) || !paint(self.white.dc) {
            return false;
        }
        // SAFETY: The two DCs are private to this thread. Flush their pending draws before
        // reading the memory and writing the alpha channel.
        unsafe { GdiFlush() };
        premultiply(self.black.pixels(), self.white.pixels());
        true
    }

    /// Copies the last frame against black for a caller-owned paint or print DC.
    pub fn capture(&self, target: HDC) -> Result<(), String> {
        // SAFETY: Both DCs remain live through the blit, and the receiver owns the source DIB.
        let success = unsafe {
            BitBlt(
                target,
                0,
                0,
                self.size.cx,
                self.size.cy,
                self.black.dc,
                0,
                0,
                SRCCOPY,
            )
        };
        if success == 0 {
            Err(win32_error("BitBlt"))
        } else {
            Ok(())
        }
    }
}

pub(crate) fn blend_text_mask(
    dc: HDC,
    bounds: &RECT,
    color: [u8; 4],
    paint: impl FnOnce(HDC, &mut RECT),
) {
    let width = bounds.right.saturating_sub(bounds.left);
    let height = bounds.bottom.saturating_sub(bounds.top);
    let size = SIZE {
        cx: width,
        cy: height,
    };
    let Some(pixels) = (width as usize)
        .checked_mul(height as usize)
        .filter(|size| *size <= isize::MAX as usize / 4)
    else {
        return;
    };
    let Ok(mut mask) = Dib::new(size, pixels) else {
        return;
    };
    mask.pixels().fill([0; 4]);
    paint(
        mask.dc,
        &mut RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        },
    );
    // SAFETY: Flush the paint to the private DIB before reading those pixels.
    unsafe { GdiFlush() };
    for pixel in mask.pixels() {
        let alpha = (u16::from(pixel[1]) * u16::from(color[3]) + 127) / 255;
        let value = |channel| ((u16::from(color[channel]) * alpha + 127) / 255) as u8;
        *pixel = [value(2), value(1), value(0), alpha as u8];
    }
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    // SAFETY: Both DCs and the premultiplied mask remain live throughout the blend.
    unsafe {
        AlphaBlend(
            dc,
            bounds.left,
            bounds.top,
            width,
            height,
            mask.dc,
            0,
            0,
            width,
            height,
            blend,
        )
    };
}

struct Dib {
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    first_pixel: NonNull<[u8; 4]>,
    pixel_count: usize,
}

impl Dib {
    fn new(size: SIZE, pixel_count: usize) -> Result<Self, String> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size.cx,
                biHeight: -size.cy,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [RGBQUAD {
                rgbBlue: 0,
                rgbGreen: 0,
                rgbRed: 0,
                rgbReserved: 0,
            }],
        };
        // SAFETY: The DIB header describes a top-down 32-bit surface. Each successful handle
        // transfer is paired with cleanup on error or in `Drop`.
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            if dc.is_null() {
                return Err(win32_error("CreateCompatibleDC"));
            }
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            let first_pixel = match NonNull::new(bits.cast()).filter(|_| !bitmap.is_null()) {
                Some(pixels) => pixels,
                None => {
                    let error = win32_error("CreateDIBSection");
                    if !bitmap.is_null() {
                        DeleteObject(bitmap);
                    }
                    DeleteDC(dc);
                    return Err(error);
                }
            };
            let previous = SelectObject(dc, bitmap);
            if previous.is_null() || previous as isize == -1 {
                let error = win32_error("SelectObject");
                DeleteObject(bitmap);
                DeleteDC(dc);
                return Err(error);
            }
            Ok(Self {
                dc,
                bitmap,
                previous,
                first_pixel,
                pixel_count,
            })
        }
    }

    fn pixels(&mut self) -> &mut [[u8; 4]] {
        // SAFETY: This DIB uniquely owns width * height BGRA pixels. The 32bpp stride is width * 4
        // bytes, already DWORD aligned. The caller synchronizes GDI before CPU access.
        unsafe { std::slice::from_raw_parts_mut(self.first_pixel.as_ptr(), self.pixel_count) }
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        // SAFETY: Restore the original bitmap before releasing the selected DIB and its DC.
        unsafe {
            SelectObject(self.dc, self.previous);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

fn premultiply(black: &mut [[u8; 4]], white: &[[u8; 4]]) {
    for (pixel, other) in black.iter_mut().zip(white) {
        // Compositing with black supplies premultiplied RGB. With white, each channel gains
        // 255 - alpha. Use the median to tolerate channel-specific antialiasing and rounding.
        let blue_delta = other[0].saturating_sub(pixel[0]);
        let green_delta = other[1].saturating_sub(pixel[1]);
        let red_delta = other[2].saturating_sub(pixel[2]);
        let lowest = blue_delta.min(green_delta);
        let highest = blue_delta.max(green_delta);
        let alpha = 255 - red_delta.clamp(lowest, highest);
        *pixel = [
            pixel[0].min(alpha),
            pixel[1].min(alpha),
            pixel[2].min(alpha),
            alpha,
        ];
    }
}

fn win32_error(operation: &str) -> String {
    format!("{operation} failed: {}", std::io::Error::last_os_error())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundline_fills_an_annular_sector_and_keeps_the_unbound_track() {
        let mut skin = Skin::from_ini("[Invalid]\nMeasure=RAM\n[Count]\nMeasure=Calc\nFormula=Counter\nMaxValue=4\n\
            [Track]\nMeter=Roundline\nMeasureName=Invalid\nW=32\nH=32\nSolid=1\nLineLength=14\nLineStart=8\nLineColor=0,0,255\n\
            [Usage]\nMeter=Roundline\nMeasureName=Count\nW=32\nH=32\nSolid=1\nLineLength=14\nLineStart=8\nLineColor=255,0,0").unwrap();
        let mut surface = AlphaSurface::new(32, 32).unwrap();
        let time = unsafe { std::mem::zeroed() };
        for tick in [1, 2] {
            skin.update(tick, &time);
            surface.render_skin(&skin);
            let pix = surface.black.pixels();
            assert_eq!(pix[16 * 32 + 16][3], 0);
            assert_eq!(pix[23 * 32 + 23], [0, 0, 255, 255]);
            assert_eq!(pix[8 * 32 + 8], [255, 0, 0, 255]);
            assert_eq!(
                pix[23 * 32 + 8],
                if tick == 1 {
                    [255, 0, 0, 255]
                } else {
                    [0, 0, 255, 255]
                }
            );
        }
    }

    #[test]
    fn changing_roundline_color_updates_the_rendered_pixels() {
        let mut skin = Skin::from_ini(
            "[Gauge]\nMeter=Roundline\nW=20\nH=20\nSolid=1\nLineLength=9\nLineStart=4",
        )
        .unwrap();
        let changes = skin.apply_actions("[!SetOption Gauge LineColor 33, 220, 99]", 1);
        assert!(changes.drawing_changed);
        let mut surface = AlphaSurface::new(20, 20).unwrap();
        surface.render_skin(&skin);
        assert_eq!(surface.black.pixels()[10 * 20 + 17], [99, 220, 33, 255]);
    }

    #[test]
    fn histogram_preserves_history_as_new_samples_arrive() {
        let mut skin = Skin::from_ini(
            "[Count]\nMeasure=Calc\nFormula=Counter\nMaxValue=4\n\
            [History]\nMeter=Histogram\nMeasureName=Count\nW=4\nH=4\nPrimaryColor=255,0,0",
        )
        .unwrap();
        let mut surface = AlphaSurface::new(4, 4).unwrap();
        let time = unsafe { std::mem::zeroed() };
        for tick in 1..=4 {
            skin.update(tick, &time);
        }
        surface.render_skin(&skin);
        for (idx, pixel) in surface.black.pixels().iter().enumerate() {
            assert_eq!(pixel[2] == 255, idx / 4 + idx % 4 >= 3, "pixel {idx}");
        }
    }

    #[test]
    fn sprite_strip_renders_the_current_measured_frame() {
        let path = std::env::temp_dir().join(format!("rr-bitmap-{}.bmp", std::process::id()));
        crate::image::test_pixel_bitmap(&path);
        let mut bmp = std::fs::read(&path).unwrap();
        bmp[2] = 62;
        bmp[18] = 2;
        bmp[34] = 8;
        bmp.truncate(54);
        bmp.extend_from_slice(&[0, 0, 255, 255, 0, 0, 0, 0]);
        std::fs::write(&path, bmp).unwrap();
        let mut skin=Skin::from_ini(&format!("[Value]\nMeasure=Calc\nFormula=Counter % 2\nMaxValue=1\n[Sprite]\nMeter=Bitmap\nMeasureName=Value\nBitmapFrames=2\nBitmapImage={}",path.display())).unwrap();
        std::fs::remove_file(path).unwrap();
        let mut surface = AlphaSurface::new(1, 1).unwrap();
        let time = unsafe { std::mem::zeroed() };
        for (tick, want) in [
            (1, [255, 0, 0, 255]),
            (2, [0, 0, 255, 255]),
            (3, [255, 0, 0, 255]),
        ] {
            skin.update(tick, &time);
            surface.render_skin(&skin);
            assert_eq!(surface.black.pixels()[0], want);
        }
    }

    #[test]
    fn sprite_transition_draws_in_between_frames_without_updating_measures() {
        let path = std::env::temp_dir().join(format!("rr-bitmap-timed-{}.bmp", std::process::id()));
        crate::image::test_pixel_bitmap(&path);
        let mut bmp = std::fs::read(&path).unwrap();
        bmp[2] = 66;
        bmp[18] = 4;
        bmp[34] = 12;
        bmp.truncate(54);
        bmp.extend_from_slice(&[0, 0, 255, 0, 255, 0, 255, 0, 0, 0, 255, 255]);
        std::fs::write(&path, bmp).unwrap();
        let mut skin=Skin::from_ini(&format!("[Rainmeter]\nTransitionUpdate=100\n[Value]\nMeasure=Calc\nFormula=Counter\nMaxValue=2\n[Sprite]\nMeter=Bitmap\nMeasureName=Value\nBitmapFrames=4\nBitmapTransitionFrames=1\nBitmapImage={}",path.display())).unwrap();
        std::fs::remove_file(path).unwrap();
        let mut surface = AlphaSurface::new(1, 1).unwrap();
        let time = unsafe { std::mem::zeroed() };
        skin.update(1, &time);
        let start = std::time::Instant::now();
        assert!(skin.has_active_transitions());
        surface.render_skin(&skin);
        assert_eq!(surface.black.pixels()[0], [0, 0, 255, 255]);
        for (elapsed, want) in [(125, [0, 255, 0, 255]), (225, [255, 0, 0, 255])] {
            assert!(skin.advance_transitions(start + std::time::Duration::from_millis(elapsed)));
            surface.render_skin(&skin);
            assert_eq!(surface.black.pixels()[0], want);
        }
        assert!(!skin.has_active_transitions());
    }

    #[test]
    fn filled_path_uses_local_coordinates_and_applies_generic_shape_transform() {
        let skin=Skin::from_ini("[Layer]\nMeter=Shape\nShape=Path Boundary | Fill Color 255,0,0 | StrokeWidth 0 | Offset 10,4\nBoundary=0,0 | LineTo 12,0 | LineTo 12,12 | LineTo 0,12 | ClosePath 1").unwrap();
        assert_eq!((skin.width, skin.height), (22, 16));
        let mut surface = AlphaSurface::new(skin.width, skin.height).unwrap();
        surface.render_skin(&skin);
        let pixels = surface.black.pixels();
        assert!(pixels[8 * 22 + 15][2] > 200);
        assert!(pixels[8 * 22 + 3][2] < 20);
    }

    #[test]
    fn shape_boolean_operations_draw_the_result_in_the_parent_style() {
        for (operator, expected) in [
            ("Union", [true, true, true]),
            ("Intersect", [false, true, false]),
            ("Xor", [true, false, true]),
            ("Exclude", [true, false, false]),
        ] {
            let skin=Skin::from_ini(&format!("[Layer]\nMeter=Shape\nW=22\nH=15\nShape=Rectangle 1,1,12,12 | Fill Color 255,0,0 | StrokeWidth 0\nShape2=Rectangle 8,1,12,12 | Fill Color 0,0,255 | StrokeWidth 0\nShape3=Combine Shape | {operator} Shape2")).unwrap();
            let mut surface = AlphaSurface::new(skin.width, skin.height).unwrap();
            surface.render_skin(&skin);
            let pixels = surface.black.pixels();
            for (x, filled) in [4, 10, 17].into_iter().zip(expected) {
                assert_eq!(
                    pixels[6 * 22 + x],
                    if filled { [0, 0, 255, 255] } else { [0; 4] },
                    "{operator} at {x}"
                );
            }
        }
    }
    #[test]
    fn combined_curves_support_forward_shape_references_and_a_second_combination() {
        let skin=Skin::from_ini("[Layer]\nMeter=Shape\nW=26\nH=22\nShape=Combine Shape2 | Exclude Shape3\nShape2=Ellipse 10,10,9 | Fill Color 255,0,0 | StrokeWidth 0\nShape3=Ellipse 10,10,3\nShape4=Combine Shape | Union Shape5 | Offset 2,0\nShape5=Rectangle 17,9,6,2").unwrap();
        let mut surface = AlphaSurface::new(26, 22).unwrap();
        surface.render_skin(&skin);
        let p = surface.black.pixels();
        for (x, y, color) in [
            (12, 10, [0; 4]),
            (7, 10, [0, 0, 255, 255]),
            (22, 10, [0, 0, 255, 255]),
            (1, 1, [0; 4]),
        ] {
            assert_eq!(p[y * 26 + x], color, "({x},{y})");
        }
    }

    #[test]
    fn clock_hand_rotates_about_meter_center_and_keeps_its_image_offset() {
        let path = std::env::temp_dir().join(format!("rr-rotator-{}.bmp", std::process::id()));
        crate::image::test_pixel_bitmap(&path);
        let mut skin = Skin::from_ini(&format!(
            "[Minute]\nMeasure=Time\nFormat=%M\n\
            [Hand]\nMeter=Rotator\nW=12\nH=12\nImageName={}\nMeasureName=Minute\n\
            ValueRemainder=60\nOffsetX=-4\nOffsetY=0",
            path.display()
        ))
        .unwrap();
        std::fs::remove_file(path).unwrap();
        let mut surface = AlphaSurface::new(12, 12).unwrap();
        let mut time: windows_sys::Win32::Foundation::SYSTEMTIME = unsafe { std::mem::zeroed() };
        for (minute, x, y) in [(0, 10, 6), (15, 5, 10), (30, 1, 5), (45, 6, 1)] {
            time.wMinute = minute;
            skin.update(1, &time);
            surface.render_skin(&skin);
            let pixels = surface.black.pixels();
            let brightest = pixels
                .iter()
                .enumerate()
                .max_by_key(|(_, p)| p[2])
                .unwrap()
                .0;
            assert!(pixels[brightest][2] > 100);
            assert_eq!((brightest % 12, brightest / 12), (x, y), "minute {minute}");
        }
    }

    #[test]
    fn container_draws_visible_children_in_order_and_clips_them() {
        let skin = Skin::from_ini(
            "[Clip]\nMeter=Image\nX=2\nY=2\nW=4\nH=4\nSolidColor=255,255,255\n\
             [Base]\nMeter=Image\nContainer=Clip\nW=5\nH=5\nSolidColor=255,0,0\n\
             [Upper]\nMeter=Image\nContainer=Clip\nX=1\nY=1\nW=2\nH=2\nSolidColor=0,255,0\n\
             [Hidden]\nMeter=Image\nContainer=Clip\nW=4\nH=4\nHidden=1\nSolidColor=0,0,255\n\
             [Size]\nMeter=Image\nW=8\nH=8",
        )
        .unwrap();
        let mut surface = AlphaSurface::new(skin.width, skin.height).unwrap();
        surface.render_skin(&skin);
        let pixels = surface.black.pixels();
        for (x, y, expected) in [
            (1, 1, [0; 4]),
            (2, 2, [0, 0, 255, 255]),
            (3, 3, [0, 255, 0, 255]),
            (5, 5, [0, 0, 255, 255]),
            (6, 6, [0; 4]),
        ] {
            assert_eq!(pixels[y * skin.width as usize + x], expected, "({x},{y})");
        }
    }

    #[test]
    fn independent_rectangles_match_the_two_pass_pixels_across_updates() {
        let mut skin = Skin::from_ini(
            r#"
[Rainmeter]
Update=50
BackgroundMode=2
SolidColor=87,15,79,38
[Audio]
Measure=Calc
Formula=(Counter % 9) / 8
MinValue=0
MaxValue=1
[Left]
Meter=Bar
MeasureName=Audio
X=-2
Y=1
W=7
H=18
SolidColor=29,97,153,73
BarColor=219,181,73,50
[Right]
Meter=Bar
MeasureName=Audio
X=8
Y=2
W=13
H=8
BarOrientation=Horizontal
Flip=1
SolidColor=120,81,109,215
BarColor=42,98,44,255
[Box]
Meter=Image
X=8
Y=11
W=7
H=7
SolidColor=0,33,196,35
"#,
        )
        .unwrap();
        let mut actual = AlphaSurface::new(skin.width, skin.height).unwrap();
        let mut reference = AlphaSurface::new(skin.width, skin.height).unwrap();
        let time = unsafe { std::mem::zeroed() };
        for tick in 0..30 {
            match tick {
                10 => {
                    skin.apply_actions("!HideMeter Right", tick);
                }
                11 => {
                    skin.apply_actions("!ShowMeter Right", tick);
                }
                12 => {
                    skin.apply_actions("!SetOption Left BarColor 10,40,35,138", tick);
                }
                _ => {}
            }
            skin.update(tick, &time);
            assert!(
                actual
                    .rectangles
                    .paint(&skin, &mut actual.black, actual.size)
            );
            assert!(reference.render(|dc| crate::shape::draw_bars(dc, &skin).is_ok()));
            assert_eq!(
                actual.black.pixels(),
                reference.black.pixels(),
                "tick {tick}"
            );
        }
    }

    #[test]
    fn batched_bars_match_reference_bgra_at_every_pixel() {
        let mut skin = Skin::from_ini(
            r#"
[Rainmeter]
Update=50
BackgroundMode=2
SolidColor=87,15,79,38
[Level]
Measure=Calc
Formula=Counter
MaxValue=16
[Base]
Meter=Image
X=-2
Y=-1
W=9
H=8
SolidColor=43,22,11,255
[Left]
Meter=Bar
MeasureName=Level
X=1
Y=1
W=15
H=18
SolidColor=0,0,0,1
BarColor=219,181,73,50
[Right]
Meter=Bar
MeasureName=Level
X=10
Y=12
W=14
H=14
BarOrientation=Horizontal
Flip=1
SolidColor=120,81,109,215
BarColor=42,98,44,255
"#,
        )
        .unwrap();
        let mut batched = AlphaSurface::new(skin.width, skin.height).unwrap();
        let mut reference = AlphaSurface::new(skin.width, skin.height).unwrap();
        // SAFETY: SYSTEMTIME contains eight integer fields. This fixture uses only Counter.
        let time = unsafe { std::mem::zeroed() };
        for tick in 0..=17 {
            skin.update(tick, &time);
            assert!(batched.render(|dc| crate::shape::draw_bars(dc, &skin).is_ok()));
            let draw_list = crate::desktop::render::DrawList::new(&skin);
            reference.render(|dc| {
                draw_list.paint(dc);
                true
            });
            for (i, (got, want)) in batched
                .black
                .pixels()
                .iter()
                .zip(reference.black.pixels())
                .enumerate()
            {
                assert_eq!(got, want, "tick {tick} at pixel {i}");
            }
        }
    }
}
