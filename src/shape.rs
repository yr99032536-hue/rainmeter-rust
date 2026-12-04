use std::ptr::{NonNull, null_mut};
mod vector;
pub(crate) use vector::{VectorPath, vals as coordinates};

use crate::skin::{MeterKind, Skin, bar_extent};
use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Graphics::{Gdi as gdi, GdiPlus as gdip};

pub(crate) fn filled_bar(mut rect: RECT, fraction: f64, horizontal: bool, flip: bool) -> RECT {
    let (start, end) = if horizontal {
        (&mut rect.left, &mut rect.right)
    } else {
        (&mut rect.top, &mut rect.bottom)
    };
    let extent = bar_extent(end.saturating_sub(*start), fraction);
    if horizontal != flip {
        *end = start.saturating_add(extent);
    } else {
        *start = end.saturating_sub(extent);
    }
    rect
}

/// All visible meters are independent, integer-aligned rectangles. Keep one native
/// graphics context and brush for the pass, including when many FFT bands change.
pub(crate) fn draw_bars(dc: gdi::HDC, skin: &Skin) -> Result<(), String> {
    let panel = (
        RECT {
            left: 0,
            top: 0,
            right: skin.width,
            bottom: skin.height,
        },
        skin.background,
    );
    let meters = skin
        .meters
        .iter()
        .filter(|meter| meter.visible)
        .flat_map(|meter| {
            let bounds = meter.bounds();
            match &meter.kind {
                MeterKind::Box { color } => [Some((bounds, *color)), None],
                MeterKind::Bar {
                    fraction,
                    color,
                    background,
                    horizontal,
                    flip,
                } => [
                    Some((bounds, *background)),
                    Some((filled_bar(bounds, *fraction, *horizontal, *flip), *color)),
                ],
                _ => [None, None],
            }
        })
        .flatten();
    paint_rectangles(dc, std::iter::once(panel).chain(meters))
}

pub(crate) fn paint_rectangles(
    dc: gdi::HDC,
    rectangles: impl IntoIterator<Item = (RECT, [u8; 4])>,
) -> Result<(), String> {
    crate::image::start_gdiplus()?;
    // SAFETY: The graphics context borrows the private DIB DC only for this pass.
    unsafe {
        let graphics = Graphics(output("GdipCreateFromHDC", |out| {
            gdip::GdipCreateFromHDC(dc, out)
        })?);
        let brush = Brush::solid([0; 4])?;
        let fill = |rect: RECT, color: [u8; 4]| -> Result<(), String> {
            if color[3] == 0 || rect.left >= rect.right || rect.top >= rect.bottom {
                return Ok(());
            }
            check(
                "GdipSetSolidFillColor",
                gdip::GdipSetSolidFillColor(brush.0.as_ptr().cast(), argb(color)),
            )?;
            check(
                "GdipFillRectangleI",
                gdip::GdipFillRectangleI(
                    graphics.0.as_ptr(),
                    brush.0.as_ptr(),
                    rect.left,
                    rect.top,
                    rect.right.saturating_sub(rect.left),
                    rect.bottom.saturating_sub(rect.top),
                ),
            )
        };
        for (bounds, color) in rectangles {
            fill(bounds, color)?;
        }
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub enum Paint {
    Solid([u8; 4]),
    Radial {
        center: [f32; 2],
        offset: [f32; 2],
        radius: Option<[f32; 2]>,
        stops: Vec<(f32, [u8; 4])>,
    },
    Linear {
        angle: f32,
        stops: Vec<(f32, [u8; 4])>,
    },
}

#[derive(Clone, Copy)]
pub enum Outline {
    Rectangle(f32),
    Ellipse,
}

pub struct RoundLine {
    pub width: f32,
    pub length: f32,
    pub start: f32,
    pub angle: f32,
    pub sweep: f32,
    pub start_shift: f32,
    pub length_shift: f32,
    pub control_angle: bool,
    pub solid: bool,
    pub antialias: bool,
    pub color: [u8; 4],
}

pub(crate) fn draw_polyline(
    dc: gdi::HDC,
    points: &[gdip::PointF],
    width: f32,
    color: [u8; 4],
    antialias: bool,
) -> Result<(), String> {
    if points.len() < 2 || width <= 0.0 || color[3] == 0 {
        return Ok(());
    }
    crate::image::start_gdiplus()?;
    unsafe {
        let graphics = Graphics(output("GdipCreateFromHDC", |out| {
            gdip::GdipCreateFromHDC(dc, out)
        })?);
        if antialias {
            gdip::GdipSetSmoothingMode(graphics.0.as_ptr(), gdip::SmoothingModeAntiAlias);
        }
        let pen = Pen(output("GdipCreatePen1", |out| {
            gdip::GdipCreatePen1(argb(color), width, gdip::UnitPixel, out)
        })?);
        check(
            "GdipDrawLines",
            gdip::GdipDrawLines(
                graphics.0.as_ptr(),
                pen.0.as_ptr(),
                points.as_ptr(),
                points.len() as i32,
            ),
        )
    }
}

impl RoundLine {
    pub fn draw(&self, dc: gdi::HDC, bounds: &RECT, value: f32) -> Result<(), String> {
        let cx = (bounds.left as f32 + bounds.right as f32) * 0.5;
        let cy = (bounds.top as f32 + bounds.bottom as f32) * 0.5;
        let start = self.start + self.start_shift * value;
        let end = self.length + self.length_shift * value;
        let sweep = self.sweep * if self.control_angle { value } else { 1.0 };
        let width = if self.solid {
            (end.max(0.0) - start.max(0.0)).abs()
        } else {
            self.width
        };
        if self.color[3] == 0 || width <= 0.0 || (self.solid && sweep == 0.0) {
            return Ok(());
        }
        crate::image::start_gdiplus()?;
        unsafe {
            let graphics = Graphics(output("GdipCreateFromHDC", |out| {
                gdip::GdipCreateFromHDC(dc, out)
            })?);
            if self.antialias {
                check(
                    "GdipSetSmoothingMode",
                    gdip::GdipSetSmoothingMode(graphics.0.as_ptr(), gdip::SmoothingModeAntiAlias),
                )?;
            }
            let pen = Pen(output("GdipCreatePen1", |out| {
                gdip::GdipCreatePen1(argb(self.color), width, gdip::UnitPixel, out)
            })?);
            let graphics = graphics.0.as_ptr();
            let pen = pen.0.as_ptr();
            if self.solid {
                // A flat-capped circular stroke has the same inner and outer radii as an annular sector.
                let diameter = start.max(0.0) + end.max(0.0);
                let x = cx - diameter * 0.5;
                let y = cy - diameter * 0.5;
                let degrees = sweep.to_degrees().clamp(-360.0, 360.0);
                if degrees.abs() >= 359.999 {
                    check(
                        "GdipDrawEllipse",
                        gdip::GdipDrawEllipse(graphics, pen, x, y, diameter, diameter),
                    )
                } else {
                    check(
                        "GdipDrawArc",
                        gdip::GdipDrawArc(
                            graphics,
                            pen,
                            x,
                            y,
                            diameter,
                            diameter,
                            self.angle.to_degrees(),
                            degrees,
                        ),
                    )
                }
            } else {
                let (sin, cos) = (self.angle + sweep).sin_cos();
                check(
                    "GdipDrawLine",
                    gdip::GdipDrawLine(
                        graphics,
                        pen,
                        cx + cos * start,
                        cy + sin * start,
                        cx + cos * end,
                        cy + sin * end,
                    ),
                )
            }
        }
    }
}

pub fn draw(
    dc: gdi::HDC,
    bounds: &RECT,
    outline: Outline,
    fill: &Paint,
    stroke: Option<(&Paint, f32)>,
) {
    let _ = draw_shape(dc, bounds, outline, fill, stroke);
}

fn draw_shape(
    dc: gdi::HDC,
    bounds: &RECT,
    outline: Outline,
    fill: &Paint,
    stroke: Option<(&Paint, f32)>,
) -> Result<(), String> {
    let rect = gdip::RectF {
        X: bounds.left as f32,
        Y: bounds.top as f32,
        Width: bounds.right.saturating_sub(bounds.left) as f32,
        Height: bounds.bottom.saturating_sub(bounds.top) as f32,
    };
    if rect.Width <= 0.0 || rect.Height <= 0.0 {
        return Ok(());
    }
    crate::image::start_gdiplus()?;
    let path = RoundedPath::new(rect, outline)?;
    paint_path(dc, &path, rect, fill, stroke, 0, 0)
}
fn paint_path(
    dc: gdi::HDC,
    path: &RoundedPath,
    rect: gdip::RectF,
    fill: &Paint,
    stroke: Option<(&Paint, f32)>,
    x: i32,
    y: i32,
) -> Result<(), String> {
    // SAFETY: The painter owns the DC throughout the call and no native handles escape it.
    unsafe {
        let graphics = Graphics(output("GdipCreateFromHDC", |graphics| {
            gdip::GdipCreateFromHDC(dc, graphics)
        })?);
        if x != 0 || y != 0 {
            check(
                "GdipTranslateWorldTransform",
                gdip::GdipTranslateWorldTransform(
                    graphics.0.as_ptr(),
                    x as f32,
                    y as f32,
                    gdip::MatrixOrderAppend,
                ),
            )?;
        }
        check(
            "GdipSetSmoothingMode",
            gdip::GdipSetSmoothingMode(graphics.0.as_ptr(), gdip::SmoothingModeAntiAlias),
        )?;
        check(
            "GdipSetPixelOffsetMode",
            gdip::GdipSetPixelOffsetMode(graphics.0.as_ptr(), gdip::PixelOffsetModeHalf),
        )?;
        if !matches!(fill, Paint::Solid([_, _, _, 0])) {
            let brush = Brush::new(fill, rect)?;
            check(
                "GdipFillPath",
                gdip::GdipFillPath(graphics.0.as_ptr(), brush.0.as_ptr(), path.0.as_ptr()),
            )?;
        }
        if let Some((paint, width)) = stroke
            && width.is_finite()
            && width > 0.0
            && !matches!(paint, Paint::Solid([_, _, _, 0]))
        {
            let brush = Brush::new(paint, rect)?;
            let pen = Pen(output("GdipCreatePen2", |pen| {
                gdip::GdipCreatePen2(brush.0.as_ptr(), width, gdip::UnitPixel, pen)
            })?);
            check(
                "GdipDrawPath",
                gdip::GdipDrawPath(graphics.0.as_ptr(), pen.0.as_ptr(), path.0.as_ptr()),
            )?;
        }
    }
    Ok(())
}

struct RoundedPath(NonNull<gdip::GpPath>);

impl RoundedPath {
    fn new(rect: gdip::RectF, outline: Outline) -> Result<Self, String> {
        // SAFETY: `path` is owned for the duration of every GDI+ call.
        unsafe {
            let path = Self(output("GdipCreatePath", |path| {
                gdip::GdipCreatePath(gdip::FillModeAlternate, path)
            })?);
            let Outline::Rectangle(radius) = outline else {
                check(
                    "GdipAddPathEllipse",
                    gdip::GdipAddPathEllipse(
                        path.0.as_ptr(),
                        rect.X,
                        rect.Y,
                        rect.Width,
                        rect.Height,
                    ),
                )?;
                return Ok(path);
            };
            let diameter = (radius * 2.0).min(rect.Width).min(rect.Height).max(0.0);
            if diameter <= 0.0 {
                check(
                    "GdipAddPathRectangle",
                    gdip::GdipAddPathRectangle(
                        path.0.as_ptr(),
                        rect.X,
                        rect.Y,
                        rect.Width,
                        rect.Height,
                    ),
                )?;
                return Ok(path);
            }
            let left = rect.X;
            let top = rect.Y;
            let right = rect.X + rect.Width - diameter;
            let bottom = rect.Y + rect.Height - diameter;
            for (x, y, start) in [
                (right, top, 270.0),
                (right, bottom, 0.0),
                (left, bottom, 90.0),
                (left, top, 180.0),
            ] {
                check(
                    "GdipAddPathArc",
                    gdip::GdipAddPathArc(path.0.as_ptr(), x, y, diameter, diameter, start, 90.0),
                )?;
            }
            check(
                "GdipClosePathFigure",
                gdip::GdipClosePathFigure(path.0.as_ptr()),
            )?;
            Ok(path)
        }
    }
}

impl Drop for RoundedPath {
    fn drop(&mut self) {
        // SAFETY: This is the unique live path handle returned by GDI+.
        unsafe { gdip::GdipDeletePath(self.0.as_ptr()) };
    }
}

struct Graphics(NonNull<gdip::GpGraphics>);

impl Drop for Graphics {
    fn drop(&mut self) {
        // SAFETY: This is the unique live graphics handle returned by GDI+.
        unsafe { gdip::GdipDeleteGraphics(self.0.as_ptr()) };
    }
}

struct Pen(NonNull<gdip::GpPen>);

impl Drop for Pen {
    fn drop(&mut self) {
        // SAFETY: This is the unique live pen handle returned by GDI+.
        unsafe { gdip::GdipDeletePen(self.0.as_ptr()) };
    }
}

struct Brush(NonNull<gdip::GpBrush>);

impl Brush {
    fn new(paint: &Paint, rect: gdip::RectF) -> Result<Self, String> {
        match paint {
            Paint::Solid(color) => Self::solid(*color),
            Paint::Linear { angle, stops } => Self::linear(rect, *angle, stops),
            Paint::Radial {
                center,
                offset,
                radius,
                stops,
            } => Self::radial(rect, *center, *offset, *radius, stops),
        }
    }

    fn solid(color: [u8; 4]) -> Result<Self, String> {
        // SAFETY: The returned brush is owned by this wrapper and freed once.
        let brush = unsafe {
            output("GdipCreateSolidFill", |brush| {
                gdip::GdipCreateSolidFill(argb(color), brush)
            })?
        };
        Ok(Self(brush.cast()))
    }

    fn radial(
        rect: gdip::RectF,
        center: [f32; 2],
        offset: [f32; 2],
        radius: Option<[f32; 2]>,
        stops: &[(f32, [u8; 4])],
    ) -> Result<Self, String> {
        let stops = clamped_stops(stops);
        let Some((_, edge)) = stops.last() else {
            return Self::solid([0; 4]);
        };
        let cx = rect.X + rect.Width * 0.5 + center[0];
        let cy = rect.Y + rect.Height * 0.5 + center[1];
        let [rx, ry] = radius.unwrap_or([rect.Width * 0.5, rect.Height * 0.5]);
        if rx <= 0.0 || ry <= 0.0 {
            return Self::solid(*edge);
        }
        let path = RoundedPath::new(
            gdip::RectF {
                X: cx - rx,
                Y: cy - ry,
                Width: rx * 2.,
                Height: ry * 2.,
            },
            Outline::Ellipse,
        )?;
        unsafe {
            let gradient = output("GdipCreatePathGradientFromPath", |p| {
                gdip::GdipCreatePathGradientFromPath(path.0.as_ptr(), p)
            })?;
            let brush = Self(gradient.cast());
            check(
                "GdipSetPathGradientCenterPoint",
                gdip::GdipSetPathGradientCenterPoint(
                    gradient.as_ptr(),
                    &gdip::PointF {
                        X: cx + offset[0],
                        Y: cy + offset[1],
                    },
                ),
            )?;
            let colors: Vec<_> = stops.iter().rev().map(|(_, c)| argb(*c)).collect();
            let pos: Vec<_> = stops.iter().rev().map(|(t, _)| 1. - t).collect();
            check(
                "GdipSetPathGradientPresetBlend",
                gdip::GdipSetPathGradientPresetBlend(
                    gradient.as_ptr(),
                    colors.as_ptr(),
                    pos.as_ptr(),
                    colors.len() as i32,
                ),
            )?;
            Ok(brush)
        }
    }
    fn linear(rect: gdip::RectF, angle: f32, stops: &[(f32, [u8; 4])]) -> Result<Self, String> {
        if let [(0.0, first), (1.0, last)] = stops {
            return Self::gradient(rect, angle, *first, *last, &[]);
        }
        let stops = clamped_stops(stops);
        match stops.as_slice() {
            [] => Self::solid([0; 4]),
            [(_, color)] => Self::solid(*color),
            [(_, first), .., (_, last)] => Self::gradient(rect, angle, *first, *last, &stops),
        }
    }

    fn gradient(
        rect: gdip::RectF,
        angle: f32,
        first: [u8; 4],
        last: [u8; 4],
        stops: &[(f32, [u8; 4])],
    ) -> Result<Self, String> {
        let (sine, cosine) = (angle.rem_euclid(360.0)).to_radians().sin_cos();
        let extent = (cosine.abs() * rect.Width + sine.abs() * rect.Height) / 2.0;
        let center_x = rect.X + rect.Width / 2.0;
        let center_y = rect.Y + rect.Height / 2.0;
        let offset_x = cosine * extent;
        let offset_y = sine * extent;
        let start = gdip::PointF {
            X: center_x + offset_x,
            Y: center_y + offset_y,
        };
        let end = gdip::PointF {
            X: center_x - offset_x,
            Y: center_y - offset_y,
        };
        // SAFETY: The point and stop arrays live until GDI+ has created/copied their values.
        unsafe {
            let gradient = output("GdipCreateLineBrush", |gradient| {
                gdip::GdipCreateLineBrush(
                    &start,
                    &end,
                    argb(first),
                    argb(last),
                    gdip::WrapModeTileFlipXY,
                    gradient,
                )
            })?;
            let brush = Self(gradient.cast());
            if stops.len() > 2 {
                let positions: Vec<_> = stops.iter().map(|(position, _)| *position).collect();
                let colors: Vec<_> = stops.iter().map(|(_, color)| argb(*color)).collect();
                let count = i32::try_from(stops.len()).map_err(|_| "too many gradient stops")?;
                check(
                    "GdipSetLinePresetBlend",
                    gdip::GdipSetLinePresetBlend(
                        gradient.as_ptr(),
                        colors.as_ptr(),
                        positions.as_ptr(),
                        count,
                    ),
                )?;
            }
            Ok(brush)
        }
    }
}

impl Drop for Brush {
    fn drop(&mut self) {
        // SAFETY: This is the unique live brush handle returned by GDI+.
        unsafe { gdip::GdipDeleteBrush(self.0.as_ptr()) };
    }
}

fn clamped_stops(stops: &[(f32, [u8; 4])]) -> Vec<(f32, [u8; 4])> {
    let mut sorted: Vec<_> = stops
        .iter()
        .filter(|(position, _)| position.is_finite())
        .copied()
        .collect();
    if sorted.len() < 2 {
        return sorted;
    }
    sorted.sort_by(|(left, _), (right, _)| left.total_cmp(right));
    let sample = |position: f32| {
        let upper = sorted.partition_point(|(stop, _)| *stop <= position);
        match (upper.checked_sub(1), sorted.get(upper)) {
            (None, _) => sorted[0].1,
            (Some(index), None) => sorted[index].1,
            (Some(index), Some(&(right, right_color))) => {
                let (left, left_color) = sorted[index];
                let t = (position - left) / (right - left);
                std::array::from_fn(|i| {
                    let start = f32::from(left_color[i]);
                    (start + t * (f32::from(right_color[i]) - start)).round() as u8
                })
            }
        }
    };
    let first = sample(0.0);
    let last = sample(1.0);
    sorted.retain(|(position, _)| (0.0..1.0).contains(position) && *position > 0.0);
    sorted.insert(0, (0.0, first));
    sorted.push((1.0, last));
    sorted
}

fn argb([red, green, blue, alpha]: [u8; 4]) -> u32 {
    u32::from_be_bytes([alpha, red, green, blue])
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

pub struct Clip {
    dc: gdi::HDC,
    saved: i32,
}

impl Clip {
    /// Limits drawing to the rounded geometry while this object is in scope.
    pub fn for_outline(dc: gdi::HDC, bounds: &RECT, outline: Outline) -> Option<Self> {
        let radius = match outline {
            Outline::Rectangle(radius) => radius,
            Outline::Ellipse => 0.0,
        };
        let diameter = ((radius * 2.0).round() as i32)
            .min(bounds.right.saturating_sub(bounds.left))
            .min(bounds.bottom.saturating_sub(bounds.top));
        // SAFETY: The caller retains the DC for the life of `Clip`. GDI copies the temporary
        // region into the saved DC before the original region is deleted.
        unsafe {
            let saved = gdi::SaveDC(dc);
            let clip = (saved != 0).then(|| Self { dc, saved })?;
            let region = if matches!(outline, Outline::Ellipse) {
                gdi::CreateEllipticRgn(bounds.left, bounds.top, bounds.right, bounds.bottom)
            } else if diameter > 0 {
                gdi::CreateRoundRectRgn(
                    bounds.left,
                    bounds.top,
                    bounds.right,
                    bounds.bottom,
                    diameter,
                    diameter,
                )
            } else {
                gdi::CreateRectRgn(bounds.left, bounds.top, bounds.right, bounds.bottom)
            };
            if region.is_null() {
                return None;
            }
            let result = gdi::ExtSelectClipRgn(dc, region, gdi::RGN_AND);
            gdi::DeleteObject(region);
            (result != 0).then_some(clip)
        }
    }
}

impl Drop for Clip {
    fn drop(&mut self) {
        // SAFETY: Restore the DC state saved when this clip was constructed.
        unsafe { gdi::RestoreDC(self.dc, self.saved) };
    }
}
