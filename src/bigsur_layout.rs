pub struct AlignOptions {
    pub scale: f64,
    pub desktop_width: i32,
    pub x: f64,
    pub y: f64,
    pub anchor: f64,
}

/// Positions the active BigSur panels in the same order as Rainmeter.ini.
pub fn align(panels: &[(usize, &str, usize)], options: AlignOptions) -> Vec<(usize, i32, i32)> {
    let panels = panels.iter().filter(|(_, name, active)| {
        let mut parts = name.split(['\\', '/']);
        *active != 0
            && parts
                .next()
                .is_some_and(|part| part.eq_ignore_ascii_case("BigSur"))
            && parts.next().is_some_and(|part| {
                ["Widgets", "Shortcuts", "Web"]
                    .iter()
                    .any(|family| part.eq_ignore_ascii_case(family))
            })
    });

    // The bundled helper counts space in quarter-panel units.
    let quarters: usize = panels
        .clone()
        .map(|(_, _, active)| match active {
            1 => 4,
            2 => 8,
            3 => 1,
            _ => 0,
        })
        .sum();
    let columns = match quarters {
        4..=32 => 2,
        36..=48 => 3,
        52..=64 => 4,
        65.. => 5,
        _ => return Vec::new(),
    };
    let spacing_x = 170.0 * options.scale;
    let spacing_y = 180.0 * options.scale;
    let row_width = spacing_x * f64::from(columns);
    let mut x = 68.0 + options.x;
    let y = 36.0 + options.y;
    match options.anchor {
        0.0 => x = x.min(f64::from(options.desktop_width) - row_width - 50.0),
        1.0 => x = x.max(row_width + 100.0),
        0.000001 => x = (f64::from(options.desktop_width) - row_width) / 2.0 + 25.0,
        _ => {}
    }
    x -= options.anchor * row_width + options.anchor + 25.0;
    let mut slot = 0;
    let mut quarter = 0;
    let mut moves = Vec::new();
    for &(index, _, active) in panels {
        let (column, row) = (slot % columns, slot / columns);
        if row >= 4 {
            break;
        }
        let mut panel_x = x + spacing_x * f64::from(column);
        let mut panel_y = y + spacing_y * f64::from(row);
        match active {
            1 | 4 | 5 => slot += 1,
            2 => slot += 2,
            _ => {
                panel_x += spacing_x * f64::from(quarter % 2) / 2.0;
                panel_y += spacing_y * f64::from(quarter / 2) / 2.0;
                quarter += 1;
                if quarter == 4 {
                    quarter = 0;
                    slot += 1;
                }
            }
        }
        moves.push((index, panel_x as i32, panel_y as i32));
    }
    moves
}

pub fn next_draggable(current: &str) -> bool {
    current.trim() != "1"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installed_order_places_double_then_mini_panels_and_leaves_other_skins() {
        let panels = [
            (0, "BigSur", 2),
            (1, "BigSur\\Widgets\\Spotify", 2),
            (2, "BigSur\\Shortcuts\\Chrome", 3),
            (3, "BigSur\\Web\\YouTube", 3),
            (4, "BigSur\\Web\\Github", 3),
            (5, "BigSur\\Extras\\Visualizer", 1),
            (6, "Frieren\\Dock", 1),
            (7, "Frieren\\Date", 1),
            (8, "BigSur\\Shortcuts\\Custom1", 3),
            (9, "BigSur\\Shortcuts\\Custom2", 3),
            (10, "BigSur\\Shortcuts\\Custom4", 3),
            (11, "BigSur\\Web\\Custom1", 3),
        ];
        let moves = align(
            &panels,
            AlignOptions {
                scale: 1.25,
                desktop_width: 2560,
                x: 2510.0,
                y: 0.0,
                anchor: 1.0,
            },
        );
        assert_eq!(
            moves,
            [
                (1, 2127, 36),
                (2, 2127, 261),
                (3, 2233, 261),
                (4, 2127, 373),
                (8, 2233, 373),
                (9, 2339, 261),
                (10, 2445, 261),
                (11, 2339, 373)
            ]
        );
        assert!(!next_draggable("1"));
        assert!(next_draggable("0"));
    }
}
