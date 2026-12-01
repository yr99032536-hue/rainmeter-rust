use crate::skin::{InlineRange, InlineStyle, TextAlign, VerticalAlign};
use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use windows::{
    Win32::{
        Foundation::{BOOL, RECT},
        Graphics::{
            Direct2D::{self as d2, Common as dc},
            DirectWrite as dw,
            Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
            Gdi::{HDC, LOGFONTW},
        },
    },
    core::{Interface, PCWSTR, Result, w},
};

thread_local! {
    static FACTORY: OnceCell<dw::IDWriteFactory5> = const { OnceCell::new() };
    static COLLECTIONS: RefCell<HashMap<PathBuf, dw::IDWriteFontCollection>> = RefCell::default();
    static TARGET: OnceCell<d2::ID2D1DCRenderTarget> = const { OnceCell::new() };
}

pub struct AccurateFont {
    format: dw::IDWriteTextFormat,
    line_gap: f32,
}

pub struct TextPaint {
    pub align: TextAlign,
    pub vertical: VerticalAlign,
    pub color: [u8; 4],
    pub antialias: bool,
    pub clip: bool,
}

impl AccurateFont {
    pub fn new(
        face: &str,
        size: f64,
        bold: bool,
        italic: bool,
        directory: Option<&Path>,
    ) -> Result<Self> {
        // SAFETY: Each native interface is owned on this UI thread. Windows copies the temporary
        // strings before returning, and the private collection retains the references it needs.
        unsafe {
            let factory = factory()?;
            let family = wide(face);
            let mut log = LOGFONTW {
                lfHeight: -12,
                lfCharSet: windows::Win32::Graphics::Gdi::DEFAULT_CHARSET,
                ..Default::default()
            };
            for (dst, src) in log.lfFaceName.iter_mut().take(31).zip(family.iter()) {
                *dst = *src;
            }
            let mut system = None;
            let from_gdi = factory.GetGdiInterop()?.CreateFontFromLOGFONT(&log).ok();
            dw::IDWriteFactory::GetSystemFontCollection(&factory, &mut system, false)?;
            let found_system = system
                .as_ref()
                .is_some_and(|c| family_index(c, &family).is_some());
            let collection = directory
                .filter(|_| from_gdi.is_none() && !found_system)
                .and_then(|folder| private_collection(&factory, folder).ok());
            let font = from_gdi.or_else(|| collection.as_ref().and_then(|c| private_font(c, face)));
            let (family, weight, style, stretch) = if let Some(font) = font {
                let weight = font.GetWeight().0;
                (
                    localized(&font.GetFontFamily()?.GetFamilyNames()?)?,
                    dw::DWRITE_FONT_WEIGHT(if bold && weight == 400 {
                        700
                    } else if bold && weight < 800 {
                        weight + 100
                    } else {
                        weight
                    }),
                    if italic {
                        dw::DWRITE_FONT_STYLE_ITALIC
                    } else {
                        font.GetStyle()
                    },
                    font.GetStretch(),
                )
            } else {
                (
                    family,
                    if bold {
                        dw::DWRITE_FONT_WEIGHT_BOLD
                    } else {
                        dw::DWRITE_FONT_WEIGHT_NORMAL
                    },
                    if italic {
                        dw::DWRITE_FONT_STYLE_ITALIC
                    } else {
                        dw::DWRITE_FONT_STYLE_NORMAL
                    },
                    dw::DWRITE_FONT_STRETCH_NORMAL,
                )
            };
            let size = (size as f32) * (4.0 / 3.0);
            let format = factory.CreateTextFormat(
                PCWSTR(family.as_ptr()),
                collection.as_ref(),
                weight,
                style,
                stretch,
                size,
                w!(""),
            )?;
            let mut unit = dw::DWRITE_FONT_METRICS::default();
            let metrics_collection = format.GetFontCollection()?;
            if let Some(index) = family_index(&metrics_collection, &family) {
                metrics_collection
                    .GetFontFamily(index)?
                    .GetFirstMatchingFont(weight, stretch, style)?
                    .GetMetrics(&mut unit);
            }
            let line_gap = if unit.designUnitsPerEm == 0 {
                0.0
            } else {
                f32::from(unit.lineGap) * size / f32::from(unit.designUnitsPerEm)
            };
            Ok(Self { format, line_gap })
        }
    }

    pub fn extent(&self, text: &str, inline: &[InlineRange]) -> Result<(i32, i32)> {
        // SAFETY: The layout and its Source UTF-16 buffer are owned during the call.
        unsafe {
            let trailing_line = text.ends_with('\n');
            let text = text
                .strip_suffix("\r\n")
                .or_else(|| text.strip_suffix('\n'))
                .unwrap_or(text);
            let layout = self.layout(text, inline, 10_000.0, 10_000.0)?;
            let mut metrics = dw::DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut metrics)?;
            if metrics.width <= 0.0 {
                return Ok((0, 0));
            }
            let gap = if trailing_line || text.contains('\n') {
                0.0
            } else {
                self.line_gap
            };
            Ok((
                metrics.width.ceil() as i32,
                (metrics.height.ceil() - gap) as i32,
            ))
        }
    }

    pub fn draw(
        &self,
        hdc: windows_sys::Win32::Graphics::Gdi::HDC,
        rect: &windows_sys::Win32::Foundation::RECT,
        text: &str,
        inline: &[InlineRange],
        paint: TextPaint,
    ) -> Result<()> {
        // SAFETY: HDC is the current thread's drawing surface, and BindDC receives the matching bounds.
        // All brushes and layout stay live through EndDraw.
        unsafe {
            let width = (rect.right - rect.left).max(1);
            let height = (rect.bottom - rect.top).max(1);
            let surface = RECT {
                left: rect.left,
                top: rect.top,
                right: rect.left + width,
                bottom: rect.top + height + if paint.clip { 0 } else { 2 },
            };
            let target = target()?;
            target.BindDC(HDC(hdc), &surface)?;
            let layout = self.layout(text, inline, width as f32, height as f32)?;
            layout.SetTextAlignment(match paint.align {
                TextAlign::Left => dw::DWRITE_TEXT_ALIGNMENT_LEADING,
                TextAlign::Center => dw::DWRITE_TEXT_ALIGNMENT_CENTER,
                TextAlign::Right => dw::DWRITE_TEXT_ALIGNMENT_TRAILING,
            })?;
            layout.SetParagraphAlignment(match paint.vertical {
                VerticalAlign::Top => dw::DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
                VerticalAlign::Center => dw::DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                VerticalAlign::Bottom => dw::DWRITE_PARAGRAPH_ALIGNMENT_FAR,
            })?;
            let brush = target.CreateSolidColorBrush(&rgba(paint.color), None)?;
            for item in inline {
                if let InlineStyle::Color(color) = item.style {
                    let brush = target.CreateSolidColorBrush(&rgba(color), None)?;
                    layout.SetDrawingEffect(&brush, text_range(text, item))?;
                }
            }
            target.SetTextAntialiasMode(if paint.antialias {
                d2::D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE
            } else {
                d2::D2D1_TEXT_ANTIALIAS_MODE_ALIASED
            });
            target.BeginDraw();
            target.DrawTextLayout(
                dc::D2D_POINT_2F {
                    x: 0.0,
                    y: -self.line_gap,
                },
                &layout,
                &brush,
                d2::D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
            target.EndDraw(None, None)
        }
    }

    unsafe fn layout(
        &self,
        text: &str,
        inline: &[InlineRange],
        width: f32,
        height: f32,
    ) -> Result<dw::IDWriteTextLayout> {
        let utf16: Vec<_> = text.encode_utf16().collect();
        let layout = unsafe { factory()?.CreateTextLayout(&utf16, &self.format, width, height)? };
        for item in inline {
            if let InlineStyle::Size(size) = item.style {
                unsafe { layout.SetFontSize((size as f32) * (4.0 / 3.0), text_range(text, item))? };
            }
        }
        Ok(layout)
    }
}

fn text_range(text: &str, inline: &InlineRange) -> dw::DWRITE_TEXT_RANGE {
    let start = inline.range.start.min(text.len());
    let end = inline.range.end.min(text.len());
    dw::DWRITE_TEXT_RANGE {
        startPosition: text[..start].encode_utf16().count() as u32,
        length: text[start..end].encode_utf16().count() as u32,
    }
}

fn factory() -> Result<dw::IDWriteFactory5> {
    FACTORY.with(|factory| {
        if let Some(current) = factory.get() {
            return Ok(current.clone());
        }
        // SAFETY: The DirectWrite factory is obtained through its registered COM identifier.
        let current: dw::IDWriteFactory5 =
            unsafe { dw::DWriteCreateFactory(dw::DWRITE_FACTORY_TYPE_SHARED)? };
        let _ = factory.set(current.clone());
        Ok(current)
    })
}

fn target() -> Result<d2::ID2D1DCRenderTarget> {
    TARGET.with(|target| {
        if let Some(current) = target.get() {
            return Ok(current.clone());
        }
        // SAFETY: Factory and render target are used only on the creating thread.
        let current = unsafe {
            let factory: d2::ID2D1Factory =
                d2::D2D1CreateFactory(d2::D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            factory.CreateDCRenderTarget(&d2::D2D1_RENDER_TARGET_PROPERTIES {
                r#type: d2::D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: dc::D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: dc::D2D1_ALPHA_MODE_IGNORE,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                ..Default::default()
            })?
        };
        let _ = target.set(current.clone());
        Ok(current)
    })
}

fn private_collection(
    factory: &dw::IDWriteFactory5,
    folder: &Path,
) -> Result<dw::IDWriteFontCollection> {
    COLLECTIONS.with(|collections| {
        if let Some(existing) = collections.borrow().get(folder) {
            return Ok(existing.clone());
        }
        // SAFETY: All path buffers are NUL-terminated and live through the DirectWrite calls.
        unsafe {
            let builder = factory.CreateFontSetBuilder()?;
            if let Ok(entries) = std::fs::read_dir(folder) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.extension().is_some_and(|ext| {
                        ext.eq_ignore_ascii_case("ttf") || ext.eq_ignore_ascii_case("otf")
                    }) {
                        let name: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
                        if let Ok(file) =
                            factory.CreateFontFileReference(PCWSTR(name.as_ptr()), None)
                        {
                            let _ = builder.AddFontFile(&file);
                        }
                    }
                }
            }
            let collection: dw::IDWriteFontCollection =
                dw::IDWriteFactory3::CreateFontCollectionFromFontSet(
                    factory,
                    &builder.CreateFontSet()?,
                )?
                .cast()?;
            collections
                .borrow_mut()
                .insert(folder.to_owned(), collection.clone());
            Ok(collection)
        }
    })
}

unsafe fn private_font(
    collection: &dw::IDWriteFontCollection,
    face: &str,
) -> Option<dw::IDWriteFont> {
    for i in 0..unsafe { collection.GetFontFamilyCount() } {
        let Ok(family) = (unsafe { collection.GetFontFamily(i) }) else {
            continue;
        };
        for j in 0..unsafe { family.GetFontCount() } {
            let Ok(font) = (unsafe { family.GetFont(j) }) else {
                continue;
            };
            let mut names = None;
            let mut exists = BOOL::default();
            let _ = unsafe {
                font.GetInformationalStrings(
                    dw::DWRITE_INFORMATIONAL_STRING_WIN32_FAMILY_NAMES,
                    &mut names,
                    &mut exists,
                )
            };
            if let Some(names) = names
                && let Ok(mut name) = unsafe { localized(&names) }
            {
                name.pop();
                if String::from_utf16_lossy(&name).eq_ignore_ascii_case(face) {
                    return Some(font);
                }
            }
        }
    }
    None
}

unsafe fn family_index(collection: &dw::IDWriteFontCollection, family: &[u16]) -> Option<u32> {
    let mut index = 0;
    let mut exists = BOOL::default();
    unsafe { collection.FindFamilyName(PCWSTR(family.as_ptr()), &mut index, &mut exists) }.ok()?;
    exists.as_bool().then_some(index)
}

unsafe fn localized(names: &dw::IDWriteLocalizedStrings) -> Result<Vec<u16>> {
    let mut buffer = vec![0; unsafe { names.GetStringLength(0)? } as usize + 1];
    unsafe { names.GetString(0, &mut buffer)? };
    Ok(buffer)
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn rgba([r, g, b, a]: [u8; 4]) -> dc::D2D1_COLOR_F {
    dc::D2D1_COLOR_F {
        r: f32::from(r) / 255.0,
        g: f32::from(g) / 255.0,
        b: f32::from(b) / 255.0,
        a: f32::from(a) / 255.0,
    }
}
