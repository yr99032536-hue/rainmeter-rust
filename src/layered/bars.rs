use super::{Dib, premultiply};
use crate::{
    shape,
    skin::{MeterKind, Skin},
};
use windows_sys::Win32::{
    Foundation::{RECT, SIZE},
    Graphics::Gdi::GdiFlush,
};

type Pixel = [u8; 4];

#[derive(Clone, Copy, PartialEq, Eq)]
struct Bounds {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

impl Bounds {
    fn clipped(rect: RECT, size: SIZE) -> Option<Self> {
        let result = Self {
            left: rect.left.clamp(0, size.cx),
            top: rect.top.clamp(0, size.cy),
            right: rect.right.clamp(0, size.cx),
            bottom: rect.bottom.clamp(0, size.cy),
        };
        (result.left < result.right && result.top < result.bottom).then_some(result)
    }

    fn intersects(self, other: Self) -> bool {
        self.left < other.right
            && other.left < self.right
            && self.top < other.bottom
            && other.top < self.bottom
    }

    fn fill(self, pixels: &mut [Pixel], stride: usize, color: Pixel) {
        for y in self.top as usize..self.bottom as usize {
            let start = y * stride;
            pixels[start + self.left as usize..start + self.right as usize].fill(color);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Rectangle {
    bounds: Bounds,
    background: Pixel,
    foreground: Pixel,
    horizontal: bool,
    reversed: bool,
}

impl Rectangle {
    fn edge(self, bounds: Bounds) -> i32 {
        match (self.horizontal, self.reversed) {
            (true, false) => bounds.right,
            (true, true) => bounds.left,
            (false, false) => bounds.bottom,
            (false, true) => bounds.top,
        }
    }

    fn empty_edge(self) -> i32 {
        Self {
            reversed: !self.reversed,
            ..self
        }
        .edge(self.bounds)
    }

    fn repaint(self, pixels: &mut [Pixel], stride: usize, old: i32, next: i32, colors: [Pixel; 2]) {
        if old == next {
            return;
        }
        let mut changed = self.bounds;
        let (start, end) = (old.min(next), old.max(next));
        if self.horizontal {
            (changed.left, changed.right) = (start, end);
        } else {
            (changed.top, changed.bottom) = (start, end);
        }
        let growing = (next > old) != self.reversed;
        changed.fill(pixels, stride, colors[usize::from(growing)]);
    }
}

struct Sample {
    paint: Rectangle,
    edge: i32,
}

struct Frame {
    background: Pixel,
    layout: Vec<Rectangle>,
    raster: Option<Raster>,
}

struct Raster {
    clear: Pixel,
    swatches: Vec<[Pixel; 2]>,
    edges: Vec<i32>,
}

#[derive(Default)]
pub(super) struct Rectangles {
    samples: Vec<Sample>,
    frame: Option<Frame>,
}

impl Rectangles {
    pub(super) fn invalidate(&mut self) {
        self.frame = None;
    }

    pub(super) fn paint(&mut self, skin: &Skin, surface: &mut Dib, size: SIZE) -> bool {
        self.samples.clear();
        for meter in skin.meters.iter().filter(|meter| meter.visible) {
            let (fraction, background, foreground, horizontal, flip) = match &meter.kind {
                MeterKind::Box { color } => (0.0, *color, [0; 4], true, false),
                MeterKind::Bar {
                    fraction,
                    background,
                    color,
                    horizontal,
                    flip,
                } => (*fraction, *background, *color, *horizontal, *flip),
                _ => {
                    self.invalidate();
                    return false;
                }
            };
            if background[3] == 0 && foreground[3] == 0 {
                continue;
            }
            let original = meter.bounds();
            let Some(bounds) = Bounds::clipped(original, size) else {
                continue;
            };
            let fill = shape::filled_bar(original, fraction, horizontal, flip);
            let paint = Rectangle {
                bounds,
                background,
                foreground,
                horizontal,
                reversed: horizontal == flip,
            };
            let edge = match (horizontal, paint.reversed) {
                (true, false) => fill.right.clamp(bounds.left, bounds.right),
                (true, true) => fill.left.clamp(bounds.left, bounds.right),
                (false, false) => fill.bottom.clamp(bounds.top, bounds.bottom),
                (false, true) => fill.top.clamp(bounds.top, bounds.bottom),
            };
            self.samples.push(Sample { paint, edge });
        }
        let changed = self.frame.as_ref().is_none_or(|frame| {
            frame.background != skin.background
                || !frame
                    .layout
                    .iter()
                    .copied()
                    .eq(self.samples.iter().map(|sample| sample.paint))
        });
        if changed {
            let layout: Vec<_> = self.samples.iter().map(|sample| sample.paint).collect();
            let raster = Raster::new(&layout, skin.background).ok();
            self.frame = Some(Frame {
                background: skin.background,
                layout,
                raster,
            });
        }
        let Some(raster) = self.frame.as_mut().and_then(|frame| frame.raster.as_mut()) else {
            return false;
        };
        if !changed
            && raster
                .edges
                .iter()
                .copied()
                .eq(self.samples.iter().map(|sample| sample.edge))
        {
            return true;
        }
        // Finish prior GDI reads before changing the layered window's DIB directly.
        unsafe { GdiFlush() };
        let pixels = surface.pixels();
        let stride = size.cx as usize;
        if changed {
            pixels.fill(raster.clear);
            for (sample, colors) in self.samples.iter().zip(&raster.swatches) {
                sample.paint.bounds.fill(pixels, stride, colors[0]);
            }
        }
        for ((sample, colors), previous) in self
            .samples
            .iter()
            .zip(&raster.swatches)
            .zip(&mut raster.edges)
        {
            sample
                .paint
                .repaint(pixels, stride, *previous, sample.edge, *colors);
            *previous = sample.edge;
        }
        true
    }
}

impl Raster {
    fn new(layout: &[Rectangle], background: Pixel) -> Result<Self, String> {
        for (index, meter) in layout.iter().enumerate() {
            if layout[..index]
                .iter()
                .any(|other| meter.bounds.intersects(other.bounds))
            {
                return Err("overlapping rectangles require compositing in draw order".into());
            }
        }
        let count = i32::try_from(layout.len())
            .ok()
            .and_then(|n| n.checked_mul(2))
            .and_then(|n| n.checked_add(1))
            .ok_or("rectangle palette is too large")?;
        let size = SIZE { cx: count, cy: 1 };
        let mut black = Dib::new(size, count as usize)?;
        let mut white = Dib::new(size, count as usize)?;
        black.pixels().fill([0, 0, 0, 255]);
        white.pixels().fill([255; 4]);
        let boxes = || {
            let full = RECT {
                left: 0,
                top: 0,
                right: count,
                bottom: 1,
            };
            std::iter::once((full, background)).chain(layout.iter().enumerate().flat_map(
                |(i, meter)| {
                    let left = 1 + 2 * i as i32;
                    let both = RECT {
                        left,
                        top: 0,
                        right: left + 2,
                        bottom: 1,
                    };
                    let filled = RECT {
                        left: left + 1,
                        ..both
                    };
                    [(both, meter.background), (filled, meter.foreground)]
                },
            ))
        };
        // Ask the existing GDI+ renderer for both colors so translucent bars keep its rounding.
        shape::paint_rectangles(black.dc, boxes())?;
        shape::paint_rectangles(white.dc, boxes())?;
        unsafe { GdiFlush() };
        premultiply(black.pixels(), white.pixels());
        let colors = black.pixels();
        Ok(Self {
            clear: colors[0],
            swatches: colors[1..].as_chunks::<2>().0.to_vec(),
            edges: layout.iter().map(|meter| meter.empty_edge()).collect(),
        })
    }
}
