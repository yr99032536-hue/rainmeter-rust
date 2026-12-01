use super::{
    Color, Measure, Options, color_option, integer_option, measure_index, option, parse_number,
};
use std::collections::{HashMap, VecDeque};
use windows_sys::Win32::{
    Foundation::RECT,
    Graphics::{Gdi::HDC, GdiPlus::PointF},
};

struct Series {
    measure: usize,
    scale: f64,
    color: Color,
    samples: VecDeque<f64>,
}
pub struct Line {
    series: Vec<Series>,
    last_tick: Option<u64>,
    range: [f64; 2],
    width: f32,
    auto: bool,
    horizontal: bool,
    left: bool,
    flip: bool,
    aa: bool,
    grid: Option<Color>,
    pub background: Color,
}
impl Line {
    pub(super) fn parse(o: &Options, names: &HashMap<String, usize>) -> Result<Self, String> {
        let mut series = Vec::new();
        let count = integer_option(o, "linecount", 1)?;
        for i in 1..=count {
            let suffix = if i == 1 { String::new() } else { i.to_string() };
            let Some(source) = o.get(&format!("measurename{suffix}")) else {
                break;
            };
            series.push(Series {
                measure: measure_index(names, source)?,
                scale: parse_number(option(o, &format!("scale{suffix}"), "1"))?,
                color: color_option(o, &format!("linecolor{suffix}"), [255; 4])?,
                samples: VecDeque::new(),
            });
        }
        if series.is_empty() {
            return Err("Line needs a measure".into());
        }
        let grid = if integer_option(o, "horizontallines", 0)? != 0 {
            Some(color_option(
                o,
                "horizontallinecolor",
                color_option(o, "horizontalcolor", [0, 0, 0, 255])?,
            )?)
        } else {
            None
        };
        Ok(Self {
            series,
            last_tick: None,
            range: [0.0, 1.0],
            width: (parse_number(option(o, "linewidth", "1"))? as f32).max(1.),
            auto: integer_option(o, "autoscale", 0)? != 0,
            horizontal: option(o, "graphorientation", "vertical")
                .eq_ignore_ascii_case("horizontal"),
            left: option(o, "graphstart", "right").eq_ignore_ascii_case("left"),
            flip: integer_option(o, "flip", 0)? != 0,
            aa: integer_option(o, "antialias", 0)? != 0,
            grid,
            background: color_option(o, "solidcolor", [0; 4])?,
        })
    }
    pub(super) fn update(&mut self, measures: &[Measure], tick: u64, w: i32, h: i32) -> bool {
        let len = if self.horizontal { h } else { w }.max(0) as usize;
        if tick == 0 || self.last_tick == Some(tick) || len == 0 {
            return false;
        }
        self.last_tick = Some(tick);
        let mut min = 0.0_f64;
        let mut max = 0.0_f64;
        for s in &mut self.series {
            let m = &measures[s.measure];
            min = min.min(m.min);
            if s.samples.len() >= len {
                s.samples.drain(..s.samples.len() + 1 - len);
            }
            s.samples.push_back(m.number(tick));
            max = max.max(if self.auto {
                s.samples.iter().copied().fold(0., f64::max) * s.scale
            } else {
                m.max
            });
        }
        self.range = [
            min,
            if self.auto {
                2.0_f64.powf(max.max(2.).log2().ceil()).min(f64::MAX)
            } else {
                max
            },
        ];
        true
    }
    pub(super) fn snapshot(&self) -> String {
        format!(
            "samples={} latest={}",
            self.series[0].samples.len(),
            self.series[0].samples.back().unwrap_or(&0.0)
        )
    }
    pub(crate) fn draw(&self, dc: HDC, r: &RECT) {
        let w = (r.right - r.left).max(0);
        let h = (r.bottom - r.top).max(0);
        if w < 1 || h < 1 {
            return;
        }
        let [min, max] = self.range;
        if let Some(grid) = self.grid {
            let power = (h as u32 / 4).max(2).next_power_of_two() as i64;
            let count = (max as i64 % power) + 1;
            for j in 1..=count {
                let y = r.bottom as f32 - (j * h as i64 / (count + 1)) as f32 - 0.5;
                let _ = crate::shape::draw_polyline(
                    dc,
                    &[
                        PointF {
                            X: r.left as f32,
                            Y: y,
                        },
                        PointF {
                            X: (r.right - 1) as f32,
                            Y: y,
                        },
                    ],
                    1.,
                    grid,
                    self.aa,
                );
            }
        }
        let count = if self.horizontal { h } else { w };
        for s in &self.series {
            let mut pts = Vec::with_capacity(count as usize);
            for i in 0..count {
                let sample = s
                    .samples
                    .len()
                    .checked_sub((count - i) as usize)
                    .and_then(|j| s.samples.get(j))
                    .copied()
                    .unwrap_or(0.);
                let frac = if max > min {
                    ((sample - min) * s.scale / (max - min)).clamp(0., 1.) as f32
                } else {
                    1.0
                };
                let (x, y) = if self.horizontal {
                    (
                        (if self.left { frac } else { 1. - frac }) * (w - 1) as f32,
                        (if self.flip { h - 1 - i } else { i }) as f32,
                    )
                } else {
                    (
                        (if self.left { w - 1 - i } else { i }) as f32,
                        (if self.flip { frac } else { 1. - frac }) * (h - 1) as f32,
                    )
                };
                pts.push(PointF {
                    X: r.left as f32 + x + 0.5,
                    Y: r.top as f32 + y + 0.5,
                });
            }
            let _ = crate::shape::draw_polyline(dc, &pts, self.width, s.color, self.aa);
        }
    }
}
