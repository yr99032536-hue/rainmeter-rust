use super::{Color, Measure, Options, color_option, integer_option, measure_index, option};
use std::collections::{HashMap, VecDeque};
use windows_sys::Win32::Foundation::RECT;

pub struct Histogram {
    primary: usize,
    secondary: Option<usize>,
    colors: [Color; 3],
    horizontal: bool,
    left: bool,
    flip: bool,
    auto: bool,
    tick: Option<u64>,
    samples: VecDeque<[f64; 2]>,
    ranges: [[f64; 2]; 2],
}

impl Histogram {
    pub(super) fn parse(options: &Options, names: &HashMap<String, usize>) -> Result<Self, String> {
        for key in ["primaryimage", "secondaryimage", "bothimage"] {
            if !option(options, key, "").is_empty() {
                return Err(format!("unsupported Histogram {key}"));
            }
        }
        let secondary = option(
            options,
            "measurename2",
            option(options, "secondarymeasurename", ""),
        );
        Ok(Self {
            primary: measure_index(names, option(options, "measurename", ""))?,
            secondary: (!secondary.is_empty())
                .then(|| measure_index(names, secondary))
                .transpose()?,
            colors: [
                color_option(options, "primarycolor", [0, 128, 0, 255])?,
                color_option(options, "secondarycolor", [255, 0, 0, 255])?,
                color_option(options, "bothcolor", [255, 255, 0, 255])?,
            ],
            horizontal: option(options, "graphorientation", "Vertical")
                .eq_ignore_ascii_case("horizontal"),
            left: option(options, "graphstart", "Right").eq_ignore_ascii_case("left"),
            flip: integer_option(options, "flip", 0)? != 0,
            auto: integer_option(options, "autoscale", 0)? != 0,
            tick: None,
            samples: VecDeque::new(),
            ranges: [[0.0, 1.0]; 2],
        })
    }

    pub(super) fn update(
        &mut self,
        measures: &[Measure],
        tick: u64,
        width: i32,
        height: i32,
    ) -> bool {
        let limit = (if self.horizontal { height } else { width }).max(0) as usize;
        if tick == 0 || self.tick == Some(tick) || limit == 0 {
            return false;
        }
        self.tick = Some(tick);
        let mut next = [0.0; 2];
        for (i, id) in [Some(self.primary), self.secondary].into_iter().enumerate() {
            if let Some(id) = id {
                let m = &measures[id];
                next[i] = m.number(tick);
                self.ranges[i] = [m.min, m.max];
            }
        }
        while self.samples.len() >= limit {
            self.samples.pop_front();
        }
        self.samples.push_back(next);
        if self.auto {
            let mut peak: f64 = 2.0;
            for i in 0..2 {
                for s in &self.samples {
                    peak = peak.max(s[i]);
                }
                self.ranges[i][1] = 2.0_f64.powf(peak.log2().ceil()).min(f64::MAX);
            }
        }
        true
    }

    pub(super) fn snapshot(&self) -> String {
        let latest = self.samples.back().map_or(0.0, |s| s[0]);
        format!("samples={} latest={latest}", self.samples.len())
    }

    pub fn draw(&self, bounds: &RECT, mut fill: impl FnMut(RECT, Color)) {
        let width = bounds.right - bounds.left;
        let height = bounds.bottom - bounds.top;
        let (length, count, reverse_time, reverse_level) = if self.horizontal {
            (width, height, self.flip, !self.left)
        } else {
            (height, width, self.left, !self.flip)
        };
        for (age, sample) in self
            .samples
            .iter()
            .rev()
            .take(count.max(0) as usize)
            .enumerate()
        {
            let step = if reverse_time {
                age as i32
            } else {
                count - 1 - age as i32
            };
            let size = |i: usize| {
                let [lo, hi] = self.ranges[i];
                let fraction = if hi > lo {
                    (sample[i] - lo) / (hi - lo)
                } else {
                    f64::from(hi == lo)
                };
                (fraction.clamp(0.0, 1.0) * f64::from(length)) as i32
            };
            let (a, b) = (size(0), if self.secondary.is_some() { size(1) } else { 0 });
            let common = a.min(b);
            for (low, high, color) in [
                (0, common, self.colors[2]),
                (common, a, self.colors[0]),
                (common, b, self.colors[1]),
            ] {
                if high <= low || color[3] == 0 {
                    continue;
                }
                let (from, to) = if reverse_level {
                    (length - high, length - low)
                } else {
                    (low, high)
                };
                let (x, y, w, h) = if self.horizontal {
                    (from, step, to - from, 1)
                } else {
                    (step, from, 1, to - from)
                };
                fill(
                    RECT {
                        left: bounds.left + x,
                        top: bounds.top + y,
                        right: bounds.left + x + w,
                        bottom: bounds.top + y + h,
                    },
                    color,
                );
            }
        }
    }
}
