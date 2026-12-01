mod combine;
use super::*;
use std::ptr::null;
type Point = [f32; 2];

pub(crate) struct VectorPath {
    path: RoundedPath,
    rect: gdip::RectF,
}
impl VectorPath {
    fn empty(winding: bool) -> Result<Self, String> {
        crate::image::start_gdiplus()?;
        let path = RoundedPath(unsafe {
            output("GdipCreatePath", |p| {
                gdip::GdipCreatePath(
                    if winding {
                        gdip::FillModeWinding
                    } else {
                        gdip::FillModeAlternate
                    },
                    p,
                )
            })?
        });
        Ok(Self {
            path,
            rect: gdip::RectF {
                X: 0.,
                Y: 0.,
                Width: 0.,
                Height: 0.,
            },
        })
    }
    pub(crate) fn outline(rect: [i32; 4], kind: Outline) -> Result<Self, String> {
        crate::image::start_gdiplus()?;
        let [x, y, w, h] = rect;
        let rect = gdip::RectF {
            X: x as f32,
            Y: y as f32,
            Width: w as f32,
            Height: h as f32,
        };
        Ok(Self {
            path: RoundedPath::new(rect, kind)?,
            rect,
        })
    }
    pub(crate) fn parse(kind: &str, raw: &str) -> Result<(Self, bool), String> {
        let mut path = Self::empty(kind == "path1")?;
        let mut closed = false;
        if matches!(kind, "path" | "path1") {
            let mut parts = raw.split('|').map(str::trim);
            let start = vals(parts.next().unwrap_or_default())?;
            let mut current = point(&start, 0)?;
            for part in parts {
                let (verb, args) = part.split_once(char::is_whitespace).unwrap_or((part, ""));
                let args = vals(args)?;
                match verb.to_ascii_lowercase().as_str() {
                    "lineto" => {
                        let end = point(&args, 0)?;
                        path.line(current, end)?;
                        current = end;
                    }
                    "curveto" => {
                        let end = point(&args, 0)?;
                        path.curve(current, end, &args[2..])?;
                        current = end;
                    }
                    "arcto" => {
                        let end = point(&args, 0)?;
                        path.arc(current, end, &args[2..])?;
                        current = end;
                    }
                    "closepath" => closed = args.first().copied().unwrap_or(0.) != 0.,
                    name => return Err(format!("unsupported path segment {name}")),
                }
            }
        } else {
            let v = vals(raw)?;
            let a = point(&v, 0)?;
            let b = point(&v, 2)?;
            match kind {
                "line" => path.line(a, b)?,
                "curve" => {
                    let n = if v.len() >= 8 { 4 } else { 2 };
                    if v.len() < 4 + n {
                        return Err("Curve needs control coordinates".into());
                    }
                    path.curve(a, b, &v[4..4 + n])?;
                    closed = v.get(4 + n).copied().unwrap_or(0.) != 0.;
                }
                "arc" => {
                    path.arc(a, b, &v[4..])?;
                    closed = v.get(9).copied().unwrap_or(0.) != 0.;
                }
                _ => return Err(format!("unsupported geometry {kind}")),
            }
        }
        if closed {
            check("GdipClosePathFigure", unsafe {
                gdip::GdipClosePathFigure(path.path.0.as_ptr())
            })?;
        }
        path.measure()?;
        Ok((path, closed))
    }
    fn measure(&mut self) -> Result<(), String> {
        check("GdipGetPathWorldBounds", unsafe {
            gdip::GdipGetPathWorldBounds(self.path.0.as_ptr(), &mut self.rect, null(), null())
        })
    }
    pub(crate) fn bounds(&self) -> [i32; 4] {
        let l = self.rect.X.floor() as i32;
        let t = self.rect.Y.floor() as i32;
        [
            l,
            t,
            ((self.rect.X + self.rect.Width).ceil() as i32).saturating_sub(l),
            ((self.rect.Y + self.rect.Height).ceil() as i32).saturating_sub(t),
        ]
    }
    pub(crate) fn draw(
        &self,
        dc: gdi::HDC,
        x: i32,
        y: i32,
        fill: &Paint,
        stroke: Option<(&Paint, f32)>,
    ) {
        let _ = paint_path(dc, &self.path, self.rect, fill, stroke, x, y);
    }
    pub(crate) fn transform(
        &mut self,
        steps: &[(String, Vec<f32>)],
        order: &[String],
    ) -> Result<(), String> {
        let rect = self.rect;
        let mut names: Vec<&str> = order.iter().map(String::as_str).collect();
        for name in ["rotate", "scale", "skew", "offset"] {
            if !names.contains(&name) {
                names.push(name);
            }
        }
        for name in names {
            let Some((_, v)) = steps.iter().rev().find(|(s, _)| s == name) else {
                continue;
            };
            let f = *v.first().ok_or("missing transform argument")?;
            let idx = if name == "rotate" { 1 } else { 2 };
            let px = rect.X + v.get(idx).copied().unwrap_or(rect.Width / 2.);
            let py = rect.Y + v.get(idx + 1).copied().unwrap_or(rect.Height / 2.);
            let g = v.get(1).copied().unwrap_or(0.);
            let (a, b, c, d, dx, dy) = match name {
                "offset" => (1., 0., 0., 1., f, g),
                "rotate" => {
                    let (s, c) = f.to_radians().sin_cos();
                    (c, s, -s, c, px * (1. - c) + py * s, py * (1. - c) - px * s)
                }
                "scale" => (f, 0., 0., g, px * (1. - f), py * (1. - g)),
                "skew" => {
                    let x = f.to_radians().tan();
                    let y = g.to_radians().tan();
                    (1., y, x, 1., -py * x, -px * y)
                }
                _ => return Err(format!("unknown shape transform {name}")),
            };
            unsafe {
                let matrix = output("GdipCreateMatrix2", |m| {
                    gdip::GdipCreateMatrix2(a, b, c, d, dx, dy, m)
                })?;
                let result = gdip::GdipTransformPath(self.path.0.as_ptr(), matrix.as_ptr());
                gdip::GdipDeleteMatrix(matrix.as_ptr());
                check("GdipTransformPath", result)?;
            }
        }
        self.measure()
    }
    fn line(&self, a: Point, b: Point) -> Result<(), String> {
        check("GdipAddPathLine", unsafe {
            gdip::GdipAddPathLine(self.path.0.as_ptr(), a[0], a[1], b[0], b[1])
        })
    }
    fn cubic(&self, a: Point, c: Point, d: Point, b: Point) -> Result<(), String> {
        check("GdipAddPathBezier", unsafe {
            gdip::GdipAddPathBezier(
                self.path.0.as_ptr(),
                a[0],
                a[1],
                c[0],
                c[1],
                d[0],
                d[1],
                b[0],
                b[1],
            )
        })
    }
    fn curve(&self, a: Point, b: Point, v: &[f32]) -> Result<(), String> {
        let c = point(v, 0)?;
        if v.len() >= 4 {
            return self.cubic(a, c, point(v, 2)?, b);
        }
        let near = |p: Point| {
            [
                p[0] + (c[0] - p[0]) * 2. / 3.,
                p[1] + (c[1] - p[1]) * 2. / 3.,
            ]
        };
        self.cubic(a, near(a), near(b), b)
    }
    fn arc(&self, a: Point, b: Point, v: &[f32]) -> Result<(), String> {
        // Convert endpoint/radius notation into cubic segments no larger than a quarter turn.
        let (dx, dy) = ((a[0] - b[0]) / 2., (a[1] - b[1]) / 2.);
        let mut rx = v.first().copied().unwrap_or(dx.hypot(dy)).abs();
        let mut ry = v.get(1).copied().unwrap_or(rx).abs();
        if a == b {
            return Ok(());
        }
        if rx == 0. || ry == 0. {
            return self.line(a, b);
        }
        let (sin, cos) = v.get(2).copied().unwrap_or(0.).to_radians().sin_cos();
        let cw = v.get(3).copied().unwrap_or(1.) != 0.;
        let small = v.get(4).copied().unwrap_or(1.) != 0.;
        let x = cos * dx + sin * dy;
        let y = -sin * dx + cos * dy;
        let norm = (x / rx).hypot(y / ry);
        if norm > 1. {
            rx *= norm;
            ry *= norm;
        }
        let denom = (x / rx).powi(2) + (y / ry).powi(2);
        let coef = if cw == small { 1. } else { -1. } * ((1. - denom).max(0.) / denom).sqrt();
        let px = coef * rx * y / ry;
        let py = -coef * ry * x / rx;
        let cx = cos * px - sin * py + (a[0] + b[0]) / 2.;
        let cy = sin * px + cos * py + (a[1] + b[1]) / 2.;
        let start = ((y - py) / ry).atan2((x - px) / rx);
        let end = ((-y - py) / ry).atan2((-x - px) / rx);
        let mut sweep = end - start;
        if cw && sweep < 0. {
            sweep += std::f32::consts::TAU;
        } else if !cw && sweep > 0. {
            sweep -= std::f32::consts::TAU;
        }
        let count = (sweep.abs() / std::f32::consts::FRAC_PI_2)
            .ceil()
            .clamp(1., 4.) as usize;
        let step = sweep / count as f32;
        let k = (step / 4.).tan() * 4. / 3.;
        let eval = |t: f32| {
            let (s, c) = t.sin_cos();
            (
                [
                    cx + cos * rx * c - sin * ry * s,
                    cy + sin * rx * c + cos * ry * s,
                ],
                [-cos * rx * s - sin * ry * c, -sin * rx * s + cos * ry * c],
            )
        };
        let mut from = a;
        for i in 0..count {
            let (orig, der) = eval(start + i as f32 * step);
            let (to, next) = eval(start + (i + 1) as f32 * step);
            let end = if i + 1 == count { b } else { to };
            self.cubic(
                from,
                [orig[0] + k * der[0], orig[1] + k * der[1]],
                [to[0] - k * next[0], to[1] - k * next[1]],
                end,
            )?;
            from = end;
        }
        Ok(())
    }
}
pub(crate) fn vals(raw: &str) -> Result<Vec<f32>, String> {
    if raw.trim().is_empty() {
        return Ok(vec![]);
    }
    raw.split(',')
        .map(|v| crate::skin::parse_number(v.trim()).map(|n| n as f32))
        .collect()
}
fn point(values: &[f32], i: usize) -> Result<Point, String> {
    values
        .get(i..i + 2)
        .map(|p| [p[0], p[1]])
        .ok_or_else(|| "missing shape coordinates".into())
}
