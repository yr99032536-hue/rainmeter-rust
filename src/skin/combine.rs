use super::{Options, ShapeLayer, option, read_shape};
use crate::shape::VectorPath;
use windows::Win32::Graphics::Direct2D::{
    D2D1_COMBINE_MODE_EXCLUDE, D2D1_COMBINE_MODE_INTERSECT, D2D1_COMBINE_MODE_UNION,
    D2D1_COMBINE_MODE_XOR,
};

pub(super) fn layers(options: &Options) -> Result<Vec<ShapeLayer>, String> {
    let mut shapes = Vec::new();
    let mut pending = Vec::new();
    let mut raw = option(options, "shape", "");
    for index in 0.. {
        if raw
            .split_whitespace()
            .next()
            .is_some_and(|word| word.eq_ignore_ascii_case("combine"))
        {
            pending.push((index, raw));
            shapes.push(None);
        } else {
            shapes.push(Some(read_shape(options, raw)?));
        }
        let Some(next) = options
            .get(&format!("shape{}", index + 2))
            .filter(|s| !s.trim().is_empty())
        else {
            break;
        };
        raw = next;
    }
    if pending.is_empty() {
        return Ok(shapes.into_iter().flatten().collect());
    }
    let mut consumed = vec![false; shapes.len()];
    for (index, raw) in pending {
        let mut parts = raw.split('|').map(str::trim);
        let first = parts.next().unwrap_or_default();
        let (_, name) = first
            .split_once(char::is_whitespace)
            .ok_or("Combine requires a parent shape")?;
        let parent = source_index(name, index, &shapes)?;
        let layer = shapes[parent].as_ref().unwrap();
        let fill = layer.fill.clone();
        let stroke = layer.stroke.clone();
        let outline = layer.outline;
        let mut geometry = vector(layer)?;
        consumed[parent] = true;
        let mut transforms = Vec::new();
        let mut order = Vec::new();
        for part in parts {
            let (verb, arg) = part
                .split_once(char::is_whitespace)
                .ok_or_else(|| format!("invalid Combine modifier {part}"))?;
            let mode = match verb.to_ascii_lowercase().as_str() {
                "union" => D2D1_COMBINE_MODE_UNION,
                "exclude" => D2D1_COMBINE_MODE_EXCLUDE,
                "xor" => D2D1_COMBINE_MODE_XOR,
                "intersect" => D2D1_COMBINE_MODE_INTERSECT,
                "scale" | "rotate" | "skew" | "offset" => {
                    transforms.push((verb.to_ascii_lowercase(), crate::shape::coordinates(arg)?));
                    continue;
                }
                "transformorder" => {
                    order = arg
                        .split(',')
                        .map(|s| s.trim().to_ascii_lowercase())
                        .collect();
                    continue;
                }
                _ => return Err(format!("invalid Combine modifier {part}")),
            };
            let operand = source_index(arg, index, &shapes)?;
            let other = vector(shapes[operand].as_ref().unwrap())?;
            geometry = geometry.combine(&other, mode)?;
            consumed[operand] = true;
        }
        if !transforms.is_empty() {
            geometry.transform(&transforms, &order)?;
        }
        shapes[index] = Some(ShapeLayer {
            rectangle: geometry.bounds(),
            path: Some(geometry),
            outline,
            fill,
            stroke,
        });
    }
    Ok(shapes
        .into_iter()
        .zip(consumed)
        .filter_map(|(layer, hidden)| if hidden { None } else { layer })
        .collect())
}
fn source_index(name: &str, index: usize, shapes: &[Option<ShapeLayer>]) -> Result<usize, String> {
    let lower = name.trim().to_ascii_lowercase();
    let number = lower
        .strip_prefix("shape")
        .ok_or_else(|| format!("invalid shape reference {name}"))?;
    let i = if number.is_empty() {
        0
    } else {
        number
            .parse::<usize>()
            .map_err(|_| format!("invalid shape reference {name}"))?
            .saturating_sub(1)
    };
    if i == index || !matches!(shapes.get(i), Some(Some(_))) {
        return Err(format!("invalid or unresolved shape reference {name}"));
    }
    Ok(i)
}
fn vector(layer: &ShapeLayer) -> Result<VectorPath, String> {
    if let Some(path) = &layer.path {
        path.duplicate()
    } else {
        VectorPath::outline(layer.rectangle, layer.outline)
    }
}
