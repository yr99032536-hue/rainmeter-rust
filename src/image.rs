use std::cell::RefCell;
use std::collections::HashMap;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::{NonNull, null, null_mut};
use std::rc::{Rc, Weak};
use std::sync::OnceLock;
use std::time::SystemTime;

use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Graphics::{Gdi::HDC, GdiPlus as gdip};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, IMAGE_ICON, LR_LOADFROMFILE, LoadImageW,
};

// GDI+ PixelFormat32bppARGB: a 32-bit bitmap with straight alpha.
const ARGB_32: i32 = 0x0026_200A;

#[derive(Clone)]
pub struct Image(Rc<Bitmap>);

mod layout;
pub use layout::ImageLayout;

#[derive(Clone, Copy, Default)]
pub struct ImageEffects {
    pub greyscale: bool,
    pub flip_x: bool,
    pub flip_y: bool,
}

struct Bitmap {
    handle: NonNull<gdip::GpImage>,
    width: i32,
    height: i32,
}

#[derive(PartialEq, Eq)]
struct FileVersion {
    modified: SystemTime,
    len: u64,
}

thread_local! {
    static STATIC_IMAGES: RefCell<HashMap<PathBuf, (FileVersion, Weak<Bitmap>)>> =
        RefCell::default();
}

impl Image {
    pub fn load(path: &Path) -> Result<Self, String> {
        Bitmap::decode(path)
            .map(|bitmap| Self(Rc::new(bitmap)))
            .map_err(|error| format!("{}: {error}", path.display()))
    }

    pub fn load_shared(path: &Path) -> Result<Self, String> {
        let Ok(key) = std::path::absolute(path) else {
            return Self::load(path);
        };
        let version = std::fs::metadata(&key).and_then(|metadata| {
            Ok(FileVersion {
                modified: metadata.modified()?,
                len: metadata.len(),
            })
        });
        let Ok(version) = version else {
            return Self::load(path);
        };
        if let Some(bitmap) = STATIC_IMAGES.with(|cache| {
            cache
                .borrow()
                .get(&key)
                .filter(|(cached, _)| *cached == version)
                .and_then(|(_, bitmap)| bitmap.upgrade())
        }) {
            return Ok(Self(bitmap));
        }
        let image = Self::load(path)?;
        STATIC_IMAGES.with(|cache| {
            cache
                .borrow_mut()
                .insert(key, (version, Rc::downgrade(&image.0)));
        });
        Ok(image)
    }

    pub fn size(&self) -> (i32, i32) {
        (self.0.width, self.0.height)
    }

    pub fn draw_background(&self, dc: HDC, bounds: &RECT, margins: [i32; 4]) {
        let Ok(graphics) = Graphics::from_dc(dc) else {
            return;
        };
        let (w, h) = self.size();
        let source = self.0.bounds();
        if w == bounds.right && h == bounds.bottom {
            let _ = self.0.paint(&graphics, bounds, &source, [255; 4], false);
            return;
        }
        let stops = |extent: i32, low: i32, high: i32| {
            let first = low.clamp(0, extent);
            [0, first, (extent - high).max(first), extent]
        };
        let [l, t, r, b] = margins;
        let sx = stops(w, l, r);
        let sy = stops(h, t, b);
        let dx = stops(bounds.right, sx[1], w - sx[2]);
        let dy = stops(bounds.bottom, sy[1], h - sy[2]);
        for y in 0..3 {
            for x in 0..3 {
                let src = RECT {
                    left: sx[x],
                    top: sy[y],
                    right: sx[x + 1],
                    bottom: sy[y + 1],
                };
                let dst = RECT {
                    left: dx[x],
                    top: dy[y],
                    right: dx[x + 1],
                    bottom: dy[y + 1],
                };
                let _ = self.0.paint(&graphics, &dst, &src, [255; 4], false);
            }
        }
    }

    pub fn draw_rotated(
        &self,
        dc: HDC,
        bounds: &RECT,
        pivot: [f32; 2],
        radians: f32,
        tint: [u8; 4],
        effects: ImageEffects,
    ) {
        let Ok(graphics) = Graphics::from_dc(dc) else {
            return;
        };
        let cx = (bounds.left as f32 + bounds.right as f32) * 0.5;
        let cy = (bounds.top as f32 + bounds.bottom as f32) * 0.5;
        let (sin, cos) = radians.sin_cos();
        let [mut px, mut py] = pivot;
        let (w, h) = self.size();
        let mut sx = 1.0;
        let mut sy = 1.0;
        if effects.flip_x {
            px -= w as f32;
            sx = -1.0;
        }
        if effects.flip_y {
            py -= h as f32;
            sy = -1.0;
        }
        if graphics.set_transform([
            cos * sx,
            sin * sx,
            -sin * sy,
            cos * sy,
            cx - cos * px + sin * py,
            cy - sin * px - cos * py,
        ]) {
            let native = self.0.bounds();
            let _ = self
                .0
                .paint(&graphics, &native, &native, tint, effects.greyscale);
        }
    }

    pub fn draw_effects(
        &self,
        dc: HDC,
        bounds: &RECT,
        source: Option<RECT>,
        tint: [u8; 4],
        effects: ImageEffects,
    ) {
        if let Ok(graphics) = Graphics::from_dc(dc) {
            if !graphics.apply_flip(bounds, effects) {
                return;
            }
            let _ = self.0.paint(
                &graphics,
                bounds,
                &source.unwrap_or_else(|| self.0.bounds()),
                tint,
                effects.greyscale,
            );
        }
    }
}

impl Bitmap {
    fn decode(path: &Path) -> Result<Self, String> {
        start_gdiplus()?;
        let mut filename: Vec<u16> = path.as_os_str().encode_wide().collect();
        if filename.contains(&0) {
            return Err("image path contains a NUL character".into());
        }
        filename.push(0);

        // SAFETY: The terminated UTF-16 path outlives the API call. Each returned image is
        // released by `Image::drop` or `from_handle` if querying its properties fails.
        let source = unsafe {
            let handle = output("GdipLoadImageFromFile", |image| {
                gdip::GdipLoadImageFromFile(filename.as_ptr(), image)
            });
            let handle = match handle {
                Ok(image) => image,
                Err(_)
                    if path
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("ico")) =>
                {
                    let icon = LoadImageW(
                        null_mut(),
                        filename.as_ptr(),
                        IMAGE_ICON,
                        0,
                        0,
                        LR_LOADFROMFILE,
                    );
                    if icon.is_null() {
                        return Err(std::io::Error::last_os_error().to_string());
                    }
                    let bitmap = output("GdipCreateBitmapFromHICON", |bitmap| {
                        gdip::GdipCreateBitmapFromHICON(icon, bitmap)
                    });
                    DestroyIcon(icon);
                    bitmap?.cast()
                }
                Err(error) => return Err(error),
            };
            Self::from_handle(handle)?
        };

        // Decode into independent pixels so overwriting the original file (for example,
        // album art supplied by a plugin) is possible while the meter displays the image.
        let image = Self::empty(source.width, source.height)?;
        {
            // SAFETY: The image is live and remains untouched until its graphics is dropped.
            let graphics = Graphics(unsafe {
                output("GdipGetImageGraphicsContext", |graphics| {
                    gdip::GdipGetImageGraphicsContext(image.handle.as_ptr(), graphics)
                })?
            });
            // SAFETY: The graphics is live and only used on the caller's thread.
            check("GdipSetCompositingMode", unsafe {
                gdip::GdipSetCompositingMode(graphics.0.as_ptr(), gdip::CompositingModeSourceCopy)
            })?;
            let bounds = source.bounds();
            source.paint(&graphics, &bounds, &bounds, [255; 4], false)?;
        }
        Ok(image)
    }

    unsafe fn from_handle(handle: NonNull<gdip::GpImage>) -> Result<Self, String> {
        let mut image = Self {
            handle,
            width: 0,
            height: 0,
        };
        let mut width = 0;
        let mut height = 0;
        // SAFETY: The function takes ownership of a live GDI+ image. The out-pointers are valid.
        unsafe {
            check(
                "GdipGetImageWidth",
                gdip::GdipGetImageWidth(handle.as_ptr(), &mut width),
            )?;
            check(
                "GdipGetImageHeight",
                gdip::GdipGetImageHeight(handle.as_ptr(), &mut height),
            )?;
        }
        image.width =
            i32::try_from(width).map_err(|_| "image width does not fit in a Win32 rectangle")?;
        image.height =
            i32::try_from(height).map_err(|_| "image height does not fit in a Win32 rectangle")?;
        if image.width == 0 || image.height == 0 {
            return Err("image has no pixels".into());
        }
        Ok(image)
    }

    fn empty(width: i32, height: i32) -> Result<Self, String> {
        // SAFETY: With a null scan pointer, GDI+ owns the new image's backing memory.
        let handle = unsafe {
            output("GdipCreateBitmapFromScan0", |bitmap| {
                gdip::GdipCreateBitmapFromScan0(width, height, 0, ARGB_32, null(), bitmap)
            })?
        };
        Ok(Self {
            handle: handle.cast(),
            width,
            height,
        })
    }

    fn bounds(&self) -> RECT {
        RECT {
            left: 0,
            top: 0,
            right: self.width,
            bottom: self.height,
        }
    }

    fn paint(
        &self,
        graphics: &Graphics,
        bounds: &RECT,
        source: &RECT,
        tint: [u8; 4],
        greyscale: bool,
    ) -> Result<(), String> {
        let width = bounds.right.saturating_sub(bounds.left);
        let height = bounds.bottom.saturating_sub(bounds.top);
        let source_width = source.right.saturating_sub(source.left);
        let source_height = source.bottom.saturating_sub(source.top);
        if width <= 0 || height <= 0 || source_width <= 0 || source_height <= 0 || tint[3] == 0 {
            return Ok(());
        }
        let same_size = (width, height) == (source_width, source_height);
        let attributes = if !greyscale && tint == [255; 4] && same_size {
            None
        } else {
            Some(Attributes::new(tint, greyscale)?)
        };

        // SAFETY: Graphics, image, and optional attributes remain live throughout the draw.
        unsafe {
            if !same_size {
                check(
                    "GdipSetInterpolationMode",
                    gdip::GdipSetInterpolationMode(
                        graphics.0.as_ptr(),
                        gdip::InterpolationModeHighQualityBicubic,
                    ),
                )?;
                check(
                    "GdipSetPixelOffsetMode",
                    gdip::GdipSetPixelOffsetMode(graphics.0.as_ptr(), gdip::PixelOffsetModeHalf),
                )?;
            }
            check(
                "GdipDrawImageRectRectI",
                gdip::GdipDrawImageRectRectI(
                    graphics.0.as_ptr(),
                    self.handle.as_ptr(),
                    bounds.left,
                    bounds.top,
                    width,
                    height,
                    source.left,
                    source.top,
                    source_width,
                    source_height,
                    gdip::UnitPixel,
                    attributes
                        .as_ref()
                        .map_or(null(), |attributes| attributes.0.as_ptr()),
                    0,
                    null_mut(),
                ),
            )
        }
    }
}

impl Drop for Bitmap {
    fn drop(&mut self) {
        // SAFETY: The handle uniquely belongs to this image.
        unsafe { gdip::GdipDisposeImage(self.handle.as_ptr()) };
    }
}

struct Graphics(NonNull<gdip::GpGraphics>);

impl Graphics {
    fn from_dc(dc: HDC) -> Result<Self, String> {
        // SAFETY: The desktop painter owns the HDC and holds it for the duration of the draw.
        unsafe {
            output("GdipCreateFromHDC", |graphics| {
                gdip::GdipCreateFromHDC(dc, graphics)
            })
            .map(Self)
        }
    }
    fn apply_flip(&self, bounds: &RECT, effects: ImageEffects) -> bool {
        if !effects.flip_x && !effects.flip_y {
            return true;
        }
        let (sx, dx) = if effects.flip_x {
            (-1.0, bounds.left.saturating_add(bounds.right) as f32)
        } else {
            (1.0, 0.0)
        };
        let (sy, dy) = if effects.flip_y {
            (-1.0, bounds.top.saturating_add(bounds.bottom) as f32)
        } else {
            (1.0, 0.0)
        };
        self.set_transform([sx, 0.0, 0.0, sy, dx, dy])
    }

    fn set_transform(&self, [a, b, c, d, x, y]: [f32; 6]) -> bool {
        // SAFETY: Drawing owns this graphics context and the temporary native transform.
        unsafe {
            let Ok(matrix) = output("GdipCreateMatrix2", |out| {
                gdip::GdipCreateMatrix2(a, b, c, d, x, y, out)
            }) else {
                return false;
            };
            let applied = gdip::GdipSetWorldTransform(self.0.as_ptr(), matrix.as_ptr()) == gdip::Ok;
            gdip::GdipDeleteMatrix(matrix.as_ptr());
            applied
        }
    }
}

impl Drop for Graphics {
    fn drop(&mut self) {
        // SAFETY: The handle uniquely belongs to this graphics object.
        unsafe { gdip::GdipDeleteGraphics(self.0.as_ptr()) };
    }
}

struct Attributes(NonNull<gdip::GpImageAttributes>);

impl Attributes {
    fn new(tint: [u8; 4], greyscale: bool) -> Result<Self, String> {
        // SAFETY: The attributes and color matrix remain valid throughout each call.
        unsafe {
            let attributes = Self(output("GdipCreateImageAttributes", |attributes| {
                gdip::GdipCreateImageAttributes(attributes)
            })?);
            check(
                "GdipSetImageAttributesWrapMode",
                gdip::GdipSetImageAttributesWrapMode(
                    attributes.0.as_ptr(),
                    gdip::WrapModeTileFlipXY,
                    0,
                    0,
                ),
            )?;
            if greyscale || tint != [255; 4] {
                let mut matrix = gdip::ColorMatrix { m: [0.0; 25] };
                for (index, channel) in tint.into_iter().enumerate() {
                    matrix.m[index * 6] = f32::from(channel) / 255.0;
                }
                if greyscale {
                    for (input, weight) in [0.299, 0.587, 0.114].into_iter().enumerate() {
                        for (output, &color) in tint[..3].iter().enumerate() {
                            matrix.m[input * 5 + output] = weight * f32::from(color) / 255.0;
                        }
                    }
                }
                matrix.m[24] = 1.0;
                check(
                    "GdipSetImageAttributesColorMatrix",
                    gdip::GdipSetImageAttributesColorMatrix(
                        attributes.0.as_ptr(),
                        gdip::ColorAdjustTypeBitmap,
                        1,
                        &matrix,
                        null(),
                        gdip::ColorMatrixFlagsDefault,
                    ),
                )?;
            }
            Ok(attributes)
        }
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: The handle uniquely belongs to this image attributes object.
        unsafe { gdip::GdipDisposeImageAttributes(self.0.as_ptr()) };
    }
}

pub(crate) fn start_gdiplus() -> Result<(), String> {
    // Keep the startup token for the process lifetime. Images and graphics still release
    // their native handles individually, so loading or replacing meters does not retain them.
    static TOKEN: OnceLock<Result<usize, gdip::Status>> = OnceLock::new();
    let token = TOKEN.get_or_init(|| {
        let input = gdip::GdiplusStartupInput {
            GdiplusVersion: 1,
            DebugEventCallback: 0,
            SuppressBackgroundThread: 0,
            SuppressExternalCodecs: 1,
        };
        let mut token = 0;
        // SAFETY: The pointers refer to local initialized storage and the output is optional.
        match unsafe { gdip::GdiplusStartup(&mut token, &input, null_mut()) } {
            gdip::Ok => Ok(token),
            status => Err(status),
        }
    });
    token
        .map(|_| ())
        .map_err(|status| format!("GdiplusStartup failed ({status})"))
}

fn output<T>(
    operation: &str,
    call: impl FnOnce(*mut *mut T) -> gdip::Status,
) -> Result<NonNull<T>, String> {
    let mut handle = null_mut();
    check(operation, call(&mut handle))?;
    NonNull::new(handle).ok_or_else(|| format!("{operation} returned no handle"))
}

fn check(operation: &str, status: gdip::Status) -> Result<(), String> {
    if status == gdip::Ok {
        Ok(())
    } else {
        Err(format!("{operation} failed ({status})"))
    }
}

#[cfg(test)]
pub(crate) fn test_pixel_bitmap(path: &Path) {
    let bmp = [
        66, 77, 58, 0, 0, 0, 0, 0, 0, 0, 54, 0, 0, 0, 40, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1, 0,
        24, 0, 0, 0, 0, 0, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 12, 34, 230,
        0,
    ];
    std::fs::write(path, bmp).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_static_bitmap_has_identical_pixels_and_does_not_keep_sources_alive() {
        let path =
            std::env::temp_dir().join(format!("rainmeter-rust-image-{}.bmp", std::process::id()));
        test_pixel_bitmap(&path);
        let first = Image::load_shared(&path).unwrap();
        let second = Image::load_shared(&path).unwrap();
        let separate = Image::load(&path).unwrap();
        let weak = Rc::downgrade(&first.0);
        std::fs::remove_file(path).unwrap();
        assert!(Rc::ptr_eq(&first.0, &second.0));
        assert!(!Rc::ptr_eq(&first.0, &separate.0));
        for (width, height, tint) in [(1, 1, [255; 4]), (17, 19, [200, 255, 80, 150])] {
            let canonical = render_pixels(&separate, width, height, tint);
            assert_ne!(canonical[0], 0xff10_2030);
            assert_eq!(render_pixels(&second, width, height, tint), canonical);
        }
        drop(first);
        drop(second);
        assert!(weak.upgrade().is_none());
    }

    fn render_pixels(image: &Image, width: i32, height: i32, tint: [u8; 4]) -> Vec<u32> {
        let rendered = Bitmap::empty(width, height).unwrap();
        // SAFETY: The destination bitmap remains live through graphics creation and pixel reads.
        unsafe {
            let graphics = Graphics(
                output("GdipGetImageGraphicsContext", |graphics| {
                    gdip::GdipGetImageGraphicsContext(rendered.handle.as_ptr(), graphics)
                })
                .unwrap(),
            );
            check(
                "GdipGraphicsClear",
                gdip::GdipGraphicsClear(graphics.0.as_ptr(), 0xff10_2030),
            )
            .unwrap();
            image
                .0
                .paint(
                    &graphics,
                    &rendered.bounds(),
                    &image.0.bounds(),
                    tint,
                    false,
                )
                .unwrap();
            drop(graphics);
            let mut pixels = Vec::new();
            for y in 0..height {
                for x in 0..width {
                    let mut color = 0;
                    check(
                        "GdipBitmapGetPixel",
                        gdip::GdipBitmapGetPixel(rendered.handle.as_ptr().cast(), x, y, &mut color),
                    )
                    .unwrap();
                    pixels.push(color);
                }
            }
            pixels
        }
    }
}
