use super::Target;
use crate::{
    image::Image,
    skin::{
        Binding, Meter, MeterKind, Skin, image_path, parse_color, read_position, text_alignment,
    },
};

impl Skin {
    pub(super) fn set_meter_visibility(
        &mut self,
        target: Target<'_>,
        visibility: Option<bool>,
    ) -> bool {
        let mut drawing_changed = false;
        let mut updated = Vec::new();
        for meter in &mut self.meters {
            if target.matches(&meter.name, &meter.groups) {
                let visible = visibility.unwrap_or(!meter.visible);
                drawing_changed |= meter.visible != visible;
                meter.visible = visible;
                meter.hidden = None;
                updated.push((meter.name.clone(), if visible { "0" } else { "1" }));
            }
        }
        // Rainmeter also overwrites Hidden in the skin's option table.
        for (name, hidden) in updated {
            self.remember_option(&name, "hidden", hidden.into());
        }
        drawing_changed
    }
}

pub(super) fn color_option_value<'a>(
    key: &str,
    value: &'a str,
    remaining: &[String],
) -> std::borrow::Cow<'a, str> {
    // Expanded color variables can contain whitespace after component separators.
    if remaining.is_empty()
        || !value.ends_with(',')
        || !(key.to_ascii_lowercase().ends_with("color") || key.eq_ignore_ascii_case("imagetint"))
    {
        return value.into();
    }
    let mut combined = value.to_owned();
    for part in remaining {
        if !combined.ends_with(',') {
            break;
        }
        combined.push_str(part);
    }
    combined.into()
}

pub(super) enum MeterChange {
    None,
    Paint,
    Layout,
}

impl Meter {
    pub(super) fn set_render_option(
        &mut self,
        key: &str,
        value: &str,
        folder: &std::path::Path,
    ) -> MeterChange {
        let visible = self.visible;
        let needs_paint = match (&mut self.kind, key.to_ascii_lowercase().as_str()) {
            (_, key @ ("x" | "y")) => {
                let axis = usize::from(key == "y");
                if let Some(position) = read_position(value, None)
                    && self.position[axis] != position
                {
                    self.position[axis] = position;
                    return MeterChange::Layout;
                }
                false
            }
            (
                MeterKind::Text {
                    align, vertical, ..
                },
                "stringalign",
            ) => {
                if let Some(next) = text_alignment(value)
                    && (*align, *vertical) != next
                {
                    (*align, *vertical) = next;
                    return MeterChange::Layout;
                }
                false
            }
            (MeterKind::RoundLine { line, .. }, "linecolor") => {
                let Ok(next) = parse_color(value) else {
                    return MeterChange::None;
                };
                let changed = line.color != next;
                line.color = next;
                changed
            }
            (MeterKind::Text { color, text, .. }, "fontcolor") => {
                let Ok(next) = parse_color(value) else {
                    return MeterChange::None;
                };
                let changed = !text.is_empty() && *color != next && (color[3] != 0 || next[3] != 0);
                *color = next;
                changed
            }
            (MeterKind::Image { tint, image, .. }, "imagetint") => {
                let Ok(next) = parse_color(value) else {
                    return MeterChange::None;
                };
                let changed = image.is_some() && *tint != next && (tint[3] != 0 || next[3] != 0);
                *tint = next;
                changed
            }
            (MeterKind::Image { tint, image, .. }, "imagealpha") => {
                let Ok(alpha) = value.parse::<u8>() else {
                    return MeterChange::None;
                };
                let changed = image.is_some() && tint[3] != alpha;
                tint[3] = alpha;
                changed
            }
            (MeterKind::Image { image, tint, .. }, "imagename") => {
                let next = image_path(folder, value)
                    .as_deref()
                    .and_then(|path| Image::load(path).ok());
                let changed = tint[3] != 0 && (image.is_some() || next.is_some());
                *image = next;
                self.binding = Binding::Static;
                changed
            }
            _ => false,
        };
        if visible && needs_paint {
            MeterChange::Paint
        } else {
            MeterChange::None
        }
    }
}
