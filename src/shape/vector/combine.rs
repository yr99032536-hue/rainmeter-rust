use super::*;
use std::{
    cell::{OnceCell, RefCell},
    rc::Rc,
};
use windows::{
    Win32::Graphics::Direct2D::{self as d2, Common::*},
    core::implement,
};

#[derive(Default)]
struct Figures {
    points: Vec<gdip::PointF>,
    types: Vec<u8>,
    winding: bool,
}
impl Figures {
    fn push(&mut self, p: D2D_POINT_2F, kind: u8) {
        self.points.push(gdip::PointF { X: p.x, Y: p.y });
        self.types.push(kind);
    }
    fn vector(self) -> Result<VectorPath, String> {
        if self.points.is_empty() {
            return VectorPath::empty(self.winding);
        }
        let count =
            i32::try_from(self.points.len()).map_err(|_| "shape contains too many points")?;
        let mut result = VectorPath::empty(self.winding)?;
        result.path = RoundedPath(unsafe {
            output("GdipCreatePath2", |p| {
                gdip::GdipCreatePath2(
                    self.points.as_ptr(),
                    self.types.as_ptr(),
                    count,
                    if self.winding {
                        gdip::FillModeWinding
                    } else {
                        gdip::FillModeAlternate
                    },
                    p,
                )
            })?
        });
        result.measure()?;
        Ok(result)
    }
}

// Direct2D sends the actual boolean outline to the sink, including separate figures
// for holes. The common GDI+ painter can then apply the inherited fill and stroke.
#[implement(ID2D1SimplifiedGeometrySink)]
struct Collector(Rc<RefCell<Figures>>);
#[allow(non_snake_case)]
impl ID2D1SimplifiedGeometrySink_Impl for Collector_Impl {
    fn SetFillMode(&self, mode: D2D1_FILL_MODE) {
        self.0.borrow_mut().winding = mode == D2D1_FILL_MODE_WINDING;
    }
    fn SetSegmentFlags(&self, _: D2D1_PATH_SEGMENT) {}
    fn BeginFigure(&self, point: &D2D_POINT_2F, _: D2D1_FIGURE_BEGIN) {
        self.0.borrow_mut().push(*point, 0);
    }
    fn AddLines(&self, points: *const D2D_POINT_2F, count: u32) {
        if count == 0 {
            return;
        }
        let mut figures = self.0.borrow_mut();
        for &p in unsafe { std::slice::from_raw_parts(points, count as usize) } {
            figures.push(p, 1);
        }
    }
    fn AddBeziers(&self, curves: *const D2D1_BEZIER_SEGMENT, count: u32) {
        if count == 0 {
            return;
        }
        let mut figures = self.0.borrow_mut();
        for seg in unsafe { std::slice::from_raw_parts(curves, count as usize) } {
            for p in [seg.point1, seg.point2, seg.point3] {
                figures.push(p, 3);
            }
        }
    }
    fn EndFigure(&self, end: D2D1_FIGURE_END) {
        if end == D2D1_FIGURE_END_CLOSED
            && let Some(last) = self.0.borrow_mut().types.last_mut()
        {
            *last |= 0x80;
        }
    }
    fn Close(&self) -> windows::core::Result<()> {
        Ok(())
    }
}
impl VectorPath {
    pub(crate) fn duplicate(&self) -> Result<Self, String> {
        let path = RoundedPath(unsafe {
            output("GdipClonePath", |p| {
                gdip::GdipClonePath(self.path.0.as_ptr(), p)
            })?
        });
        Ok(Self {
            path,
            rect: self.rect,
        })
    }
    pub(crate) fn combine(
        &self,
        other: &Self,
        mode: d2::D2D1_COMBINE_MODE,
    ) -> Result<Self, String> {
        thread_local! {static FACTORY: OnceCell<d2::ID2D1Factory>=const{OnceCell::new()};}
        FACTORY.with(|cell| {
            if cell.get().is_none() {
                let factory =
                    unsafe { d2::D2D1CreateFactory(d2::D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }
                        .map_err(|e| e.to_string())?;
                let _ = cell.set(factory);
            }
            let factory = cell.get().unwrap();
            let left = self.to_geometry(factory)?;
            let right = other.to_geometry(factory)?;
            let figures = Rc::new(RefCell::new(Figures::default()));
            {
                let sink: ID2D1SimplifiedGeometrySink = Collector(figures.clone()).into();
                unsafe {
                    left.CombineWithGeometry(&right, mode, None, 0.25, &sink)
                        .and_then(|_| sink.Close())
                }
                .map_err(|e| e.to_string())?;
            }
            Rc::try_unwrap(figures)
                .map_err(|_| "shape sink still in use")?
                .into_inner()
                .vector()
        })
    }
    fn to_geometry(&self, factory: &d2::ID2D1Factory) -> Result<d2::ID2D1PathGeometry, String> {
        let mut count = 0;
        let raw = self.path.0.as_ptr();
        check("GdipGetPointCount", unsafe {
            gdip::GdipGetPointCount(raw, &mut count)
        })?;
        let mut points = vec![gdip::PointF { X: 0., Y: 0. }; count as usize];
        let mut types = vec![0u8; count as usize];
        let mut fill = gdip::FillModeAlternate;
        if count > 0 {
            check("GdipGetPathPoints", unsafe {
                gdip::GdipGetPathPoints(raw, points.as_mut_ptr(), count)
            })?;
            check("GdipGetPathTypes", unsafe {
                gdip::GdipGetPathTypes(raw, types.as_mut_ptr(), count)
            })?;
            check("GdipGetPathFillMode", unsafe {
                gdip::GdipGetPathFillMode(raw, &mut fill)
            })?;
        }
        let path = unsafe { factory.CreatePathGeometry() }.map_err(|e| e.to_string())?;
        let sink = unsafe { path.Open() }.map_err(|e| e.to_string())?;
        let point = |p: gdip::PointF| D2D_POINT_2F { x: p.X, y: p.Y };
        let mut open = false;
        let mut i = 0;
        unsafe {
            sink.SetFillMode(if fill == gdip::FillModeWinding {
                D2D1_FILL_MODE_WINDING
            } else {
                D2D1_FILL_MODE_ALTERNATE
            });
            while i < points.len() {
                match types[i] & 7 {
                    0 => {
                        if open {
                            sink.EndFigure(D2D1_FIGURE_END_OPEN);
                        }
                        sink.BeginFigure(point(points[i]), D2D1_FIGURE_BEGIN_FILLED);
                        open = true;
                    }
                    1 if open => sink.AddLine(point(points[i])),
                    3 if open && points.len() - i >= 3 => {
                        sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                            point1: point(points[i]),
                            point2: point(points[i + 1]),
                            point3: point(points[i + 2]),
                        });
                        i += 2;
                    }
                    _ => return Err("invalid shape path data".into()),
                }
                if types[i] & 0x80 != 0 {
                    sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                    open = false;
                }
                i += 1;
            }
            if open {
                sink.EndFigure(D2D1_FIGURE_END_OPEN);
            }
            sink.Close().map_err(|e| e.to_string())?;
        }
        Ok(path)
    }
}
