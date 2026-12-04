use super::wide;
use crate::skin::{InlineRange, InlineStyle, Meter, MeterKind, Skin, TextAlign, VerticalAlign};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    ptr::null_mut,
};
use windows_sys::Win32::Foundation::{RECT, SIZE};
use windows_sys::Win32::Graphics::Gdi::*;

pub(super) fn draw_skin(target: HDC, skin: &Skin) {
    let draw_list = DrawList::new(skin);
    // SAFETY: Called with a live paint or print DC. Every selected object is restored before
    // deleting the bitmap or DC. The target DC is owned by the caller.
    unsafe {
        let buffer = CreateCompatibleDC(target);
        if buffer.is_null() {
            draw_list.paint(target);
            return;
        }
        let bitmap = CreateCompatibleBitmap(target, skin.width, skin.height);
        if bitmap.is_null() {
            DeleteDC(buffer);
            draw_list.paint(target);
            return;
        }
        let previous = SelectObject(buffer, bitmap);
        if previous.is_null() {
            DeleteObject(bitmap);
            DeleteDC(buffer);
            draw_list.paint(target);
            return;
        }
        draw_list.paint(buffer);
        BitBlt(target, 0, 0, skin.width, skin.height, buffer, 0, 0, SRCCOPY);
        SelectObject(buffer, previous);
        DeleteObject(bitmap);
        DeleteDC(buffer);
    }
}

pub(crate) struct DrawList<'a> {
    skin: &'a Skin,
    children: HashMap<&'a str, Vec<&'a Meter>>,
}

impl<'a> DrawList<'a> {
    pub(crate) fn new(skin: &'a Skin) -> Self {
        let mut children: HashMap<&str, Vec<&Meter>> = HashMap::new();
        for meter in &skin.meters {
            if let Some(container) = meter.container.as_deref() {
                children.entry(container).or_default().push(meter);
            }
        }
        Self { skin, children }
    }

    pub(crate) fn paint(&self, dc: HDC) {
        let panel = RECT {
            left: 0,
            top: 0,
            right: self.skin.width,
            bottom: self.skin.height,
        };
        fill(dc, &panel, self.skin.background);
        if let Some(image) = &self.skin.background_image {
            image.draw_background(dc, &panel, self.skin.background_margins);
        }
        for meter in self
            .skin
            .meters
            .iter()
            .filter(|m| m.visible && m.container.is_none())
        {
            if let Some(children) = self.children.get(meter.name.as_str()) {
                let bounds = meter.geometry_bounds();
                let outline = match &meter.kind {
                    MeterKind::Shape { layers } if layers.len() == 1 => layers[0].outline,
                    _ => crate::shape::Outline::Rectangle(0.0),
                };
                if let Some(_clip) = crate::shape::Clip::for_outline(dc, &bounds, outline) {
                    for child in children.iter().filter(|child| child.visible) {
                        draw_meter(dc, child, meter.left(), meter.y);
                    }
                }
            } else {
                draw_meter(dc, meter, 0, 0);
            }
        }
    }
}

fn draw_meter(dc: HDC, meter: &Meter, x: i32, y: i32) {
    let bounds = meter.geometry_bounds();
    let mut bounds = RECT {
        left: bounds.left.saturating_add(x),
        top: bounds.top.saturating_add(y),
        right: bounds.right.saturating_add(x),
        bottom: bounds.bottom.saturating_add(y),
    };
    if let Some(gradient) = &meter.background_gradient {
        crate::shape::draw(
            dc,
            &bounds,
            crate::shape::Outline::Rectangle(0.0),
            gradient,
            None,
        );
    }
    let base = |color| {
        if meter.background_gradient.is_none() {
            fill(dc, &bounds, color)
        }
    };
    match &meter.kind {
        MeterKind::ImageBar {
            image,
            fraction,
            horizontal,
            flip,
            border,
            tint,
            background,
            ..
        } => {
            base(*background);
            crate::image::ImageLayout::draw_bar(
                image,
                dc,
                &bounds,
                *fraction,
                *horizontal,
                *flip,
                *border,
                *tint,
            );
        }
        MeterKind::Line(graph) => {
            base(graph.background);
            graph.draw(dc, &bounds);
        }
        MeterKind::Bitmap(bitmap) => {
            base(bitmap.background);
            bitmap.draw(dc, &bounds);
        }
        MeterKind::Histogram { graph, background } => {
            base(*background);
            graph.draw(&bounds, |rect, color| fill(dc, &rect, color));
        }
        MeterKind::RoundLine {
            line,
            fraction,
            background,
        } => {
            base(*background);
            let _ = line.draw(dc, &bounds, *fraction as f32);
        }
        MeterKind::Box { color } => base(*color),
        MeterKind::Shape { layers } => {
            for layer in layers {
                if let Some(path) = &layer.path {
                    path.draw(
                        dc,
                        meter.x.saturating_add(x),
                        meter.y.saturating_add(y),
                        &layer.fill,
                        layer.stroke.as_ref().map(|(p, w)| (p, *w)),
                    );
                    continue;
                }
                let r = layer.bounds(meter.x.saturating_add(x), meter.y.saturating_add(y));
                crate::shape::draw(
                    dc,
                    &r,
                    layer.outline,
                    &layer.fill,
                    layer.stroke.as_ref().map(|(p, w)| (p, *w)),
                );
            }
        }
        MeterKind::Image {
            image,
            tint,
            background,
            frame,
            effects,
            rotation,
            layout,
        } => {
            base(*background);
            if let Some(image) = image {
                if let Some(rotation) = rotation {
                    image.draw_rotated(
                        dc,
                        &bounds,
                        rotation.pivot,
                        rotation.angle,
                        *tint,
                        *effects,
                    );
                    return;
                }
                let source = frame.map(|[left, top, right, bottom]| RECT {
                    left,
                    top,
                    right,
                    bottom,
                });
                if let Some(layout) = layout
                    && source.is_none()
                {
                    layout.draw(image, dc, &bounds, *tint, *effects);
                } else {
                    image.draw_effects(dc, &bounds, source, *tint, *effects);
                }
            }
        }
        MeterKind::Bar {
            fraction,
            color,
            background,
            horizontal,
            flip,
        } => {
            base(*background);
            let bar = crate::shape::filled_bar(bounds, *fraction, *horizontal, *flip);
            fill(dc, &bar, *color);
        }
        MeterKind::Text {
            text,
            size,
            color,
            clip,
            antialias,
            inline,
            accurate_font,
            face,
            bold,
            italic,
            align,
            vertical,
            background,
            ..
        } => {
            base(*background);
            let style = TextStyle {
                size: *size,
                color: *color,
                clip: *clip,
                antialias: *antialias,
                face,
                bold: *bold,
                italic: *italic,
                align: *align,
                vertical: *vertical,
            };
            if !text.is_empty()
                && !accurate_font.as_ref().is_some_and(|font| {
                    font.draw(
                        dc,
                        &bounds,
                        text,
                        inline,
                        crate::accurate_text::TextPaint {
                            align: style.align,
                            vertical: style.vertical,
                            color: style.color,
                            antialias: style.antialias,
                            clip: style.clip,
                        },
                    )
                    .is_ok()
                })
            {
                draw_text(dc, &mut bounds, text, style, inline);
            }
        }
    }
}

fn fill(dc: HDC, rect: &RECT, color: [u8; 4]) {
    if color[3] == 0 || rect.right <= rect.left || rect.bottom <= rect.top {
        return;
    }
    if color[3] < 255 {
        crate::shape::draw(
            dc,
            rect,
            crate::shape::Outline::Rectangle(0.0),
            &crate::shape::Paint::Solid(color),
            None,
        );
        return;
    }
    // SAFETY: `dc` is live during drawing and FillRect does not take ownership of the brush.
    unsafe {
        let brush = CreateSolidBrush(color_ref(color));
        if !brush.is_null() {
            FillRect(dc, rect, brush);
            DeleteObject(brush);
        }
    }
}

#[derive(Clone, Copy)]
struct TextStyle<'a> {
    size: f64,
    clip: bool,
    antialias: bool,
    color: [u8; 4],
    face: &'a str,
    bold: bool,
    italic: bool,
    align: TextAlign,
    vertical: VerticalAlign,
}

fn draw_text(dc: HDC, rect: &mut RECT, text: &str, style: TextStyle<'_>, inline: &[InlineRange]) {
    if text.is_empty() {
        return;
    }
    if inline.is_empty() {
        draw_text_run(dc, rect, text, style);
        return;
    }
    let mut boundaries = vec![0, text.len()];
    for rule in inline {
        boundaries.extend([rule.range.start, rule.range.end]);
    }
    boundaries.sort_unstable();
    boundaries.dedup();
    let runs: Vec<_> = boundaries
        .windows(2)
        .map(|pair| {
            let (start, end) = (pair[0], pair[1]);
            let mut run_style = TextStyle {
                align: TextAlign::Left,
                vertical: VerticalAlign::Top,
                ..style
            };
            for rule in inline.iter().filter(|rule| rule.range.contains(&start)) {
                match rule.style {
                    InlineStyle::Size(size) => run_style.size = size,
                    InlineStyle::Color(color) => run_style.color = color,
                }
            }
            let run = &text[start..end];
            let extent = text_extent(
                run,
                run_style.size,
                run_style.face,
                run_style.bold,
                run_style.italic,
            );
            (run, run_style, extent)
        })
        .collect();
    let total_width: i32 = runs.iter().map(|run| run.2.0).sum();
    let max_height = runs.iter().map(|run| run.2.1).max().unwrap_or(0);
    let remaining = rect
        .right
        .saturating_sub(rect.left)
        .saturating_sub(total_width);
    let mut x = rect.left.saturating_add(match style.align {
        TextAlign::Left => 0,
        TextAlign::Center => remaining / 2,
        TextAlign::Right => remaining,
    });
    let text_top = rect.top.saturating_add(
        style.vertical.offset(
            rect.bottom
                .saturating_sub(rect.top)
                .saturating_sub(max_height),
        ),
    );
    for (text, style, (width, height)) in runs {
        let right = x.saturating_add(width);
        let top = text_top.saturating_add((max_height - height) * 3 / 4);
        let mut bounds = RECT {
            left: x,
            top,
            right: if style.clip {
                right.min(rect.right)
            } else {
                right
            },
            bottom: rect.bottom,
        };
        draw_text_run(dc, &mut bounds, text, style);
        x = right;
    }
}

fn draw_text_run(dc: HDC, rect: &mut RECT, text: &str, style: TextStyle<'_>) {
    if style.color[3] == 0 || rect.right <= rect.left || rect.bottom <= rect.top {
        return;
    }
    let text: Vec<u16> = text.encode_utf16().collect();
    if style.color[3] < 255 {
        crate::layered::blend_text_mask(dc, rect, style.color, |mask, bounds| {
            draw_gdi_text(
                mask,
                bounds,
                &text,
                TextStyle {
                    color: [255; 4],
                    ..style
                },
            );
        });
    } else {
        draw_gdi_text(dc, rect, &text, style);
    }
}

fn draw_gdi_text(dc: HDC, rect: &mut RECT, text: &[u16], style: TextStyle<'_>) {
    let align = match style.align {
        TextAlign::Left => DT_LEFT,
        TextAlign::Center => DT_CENTER,
        TextAlign::Right => DT_RIGHT,
    };
    // SAFETY: The DC and buffers are valid. Restore the DC state and font before releasing it.
    unsafe {
        let font = make_font(
            style.size,
            style.face,
            style.bold,
            style.italic,
            style.antialias,
        );
        if font.is_null() {
            return;
        }
        let previous_font = SelectObject(dc, font);
        if !previous_font.is_null() {
            let previous_color = SetTextColor(dc, color_ref(style.color));
            let previous_mode = SetBkMode(dc, TRANSPARENT as i32);
            DrawTextW(
                dc,
                text.as_ptr(),
                text.len() as i32,
                rect,
                align
                    | match style.vertical {
                        VerticalAlign::Top => DT_TOP,
                        VerticalAlign::Center => DT_VCENTER,
                        VerticalAlign::Bottom => DT_BOTTOM,
                    }
                    | DT_SINGLELINE
                    | DT_NOPREFIX
                    | if style.clip {
                        DT_END_ELLIPSIS
                    } else {
                        DT_NOCLIP
                    },
            );
            SetBkMode(dc, previous_mode);
            SetTextColor(dc, previous_color);
            SelectObject(dc, previous_font);
        }
        DeleteObject(font);
    }
}

fn make_font(size: f64, face: &str, bold: bool, italic: bool, antialias: bool) -> HFONT {
    let face = wide(face);
    let pixels = (size.clamp(1.0, 512.0) * 4.0 / 3.0).round() as i32;
    // SAFETY: CreateFontW copies the face name from the supplied UTF-16 string.
    unsafe {
        CreateFontW(
            -pixels,
            0,
            0,
            0,
            if bold { 700 } else { 400 },
            u32::from(italic),
            0,
            0,
            u32::from(DEFAULT_CHARSET),
            0,
            0,
            u32::from(if antialias {
                ANTIALIASED_QUALITY
            } else {
                NONANTIALIASED_QUALITY
            }),
            0,
            face.as_ptr(),
        )
    }
}

pub(crate) fn text_extent(
    text: &str,
    size: f64,
    face: &str,
    bold: bool,
    italic: bool,
) -> (i32, i32) {
    let text: Vec<u16> = text.encode_utf16().collect();
    let font = make_font(size, face, bold, italic, true);
    // SAFETY: The memory DC and font are owned here. The old font is restored before cleanup.
    unsafe {
        let dc = CreateCompatibleDC(null_mut());
        let mut extent: SIZE = std::mem::zeroed();
        if !dc.is_null() && !font.is_null() {
            let original = SelectObject(dc, font);
            GetTextExtentPoint32W(dc, text.as_ptr(), text.len() as i32, &mut extent);
            if !original.is_null() {
                SelectObject(dc, original);
            }
        }
        if !font.is_null() {
            DeleteObject(font);
        }
        if !dc.is_null() {
            DeleteDC(dc);
        }
        (extent.cx, extent.cy)
    }
}

pub(crate) fn load_private_fonts(resources: &Path) {
    thread_local! {
        static LOADED_FOLDERS: RefCell<HashSet<PathBuf>> = RefCell::new(HashSet::new());
    }
    let folder = resources.join("Fonts");
    if !LOADED_FOLDERS.with(|loaded| loaded.borrow_mut().insert(folder.clone())) {
        return;
    }
    let Ok(files) = std::fs::read_dir(folder) else {
        return;
    };
    for file in files.flatten() {
        let path = file.path();
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("ttf") || ext.eq_ignore_ascii_case("otf"))
        {
            let path = wide(path);
            // SAFETY: The path is NUL terminated and private fonts are scoped to this process.
            unsafe {
                AddFontResourceExW(path.as_ptr(), FR_PRIVATE, null_mut());
            }
        }
    }
}

fn color_ref([r, g, b, _]: [u8; 4]) -> u32 {
    u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16)
}
