use super::*;

enum Field {
    X,
    Y,
    Width {
        auto_height: bool,
    },
    Height {
        auto_width: bool,
    },
    ImageAlpha {
        tint_alpha: u8,
    },
    FontSize {
        accurate: bool,
        directory: Option<PathBuf>,
    },
}

pub(super) struct NumericOption {
    field: Field,
    pieces: Vec<TextPiece>,
    last: String,
}

pub(super) fn prepare(
    options: &mut Options,
    names: &HashMap<String, usize>,
    measures: &[Measure],
    typography: (bool, Option<&Path>),
) -> Result<Box<[NumericOption]>, String> {
    let mut bindings = Vec::new();
    if option(options, "dynamicvariables", "0") == "1" {
        for key in ["x", "y", "w", "h", "imagealpha", "fontsize"] {
            let Some(raw) = options.get(key).filter(|raw| raw.contains('[')) else {
                continue;
            };
            let pieces = compile_text_mode(raw, options, names, true)?;
            if !pieces.iter().any(|p| matches!(p, TextPiece::Measure(_))) {
                continue;
            }
            let field = match key {
                "x" => Field::X,
                "y" => Field::Y,
                "w" => Field::Width {
                    auto_height: !options.contains_key("h"),
                },
                "h" => Field::Height {
                    auto_width: !options.contains_key("w"),
                },
                "imagealpha" => Field::ImageAlpha {
                    tint_alpha: color_option(options, "imagetint", [255; 4])?[3],
                },
                _ => Field::FontSize {
                    accurate: typography.0,
                    directory: typography.1.map(Path::to_path_buf),
                },
            };
            let mut last = String::new();
            write_pieces(&mut last, &pieces, measures, 0, 5);
            options.insert(key.to_owned(), last.clone());
            bindings.push(NumericOption {
                field,
                pieces,
                last,
            });
        }
    }
    Ok(bindings.into_boxed_slice())
}

impl NumericOption {
    pub(super) fn affects_layout(&self) -> bool {
        !matches!(self.field, Field::ImageAlpha { .. })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn update(
        &mut self,
        measures: &[Measure],
        tick: u64,
        buffer: &mut String,
        pos: &mut [MeterPosition; 2],
        w: &mut i32,
        h: &mut i32,
        kind: &mut MeterKind,
    ) -> bool {
        write_pieces(buffer, &self.pieces, measures, tick, 5);
        if *buffer == self.last {
            return false;
        }
        std::mem::swap(buffer, &mut self.last);
        if matches!(self.field, Field::X | Field::Y) {
            let axis = usize::from(matches!(self.field, Field::Y));
            pos[axis] = position(&self.last);
            return true;
        }
        let Ok(value) = parse_number(&self.last) else {
            return false;
        };
        match (&self.field, kind) {
            (Field::Width { auto_height }, kind)
            | (
                Field::Height {
                    auto_width: auto_height,
                },
                kind,
            ) => {
                let is_width = matches!(self.field, Field::Width { .. });
                let value = (value as i32).max(0);
                if is_width {
                    *w = value;
                } else {
                    *h = value;
                }
                if *auto_height
                    && let MeterKind::Image {
                        image: Some(image),
                        frame,
                        rotation: None,
                        ..
                    } = kind
                {
                    let (iw, ih) =
                        frame.map_or_else(|| image.size(), |r| (r[2] - r[0], r[3] - r[1]));
                    if iw > 0 && ih > 0 {
                        if is_width {
                            *h = (f64::from(value) * f64::from(ih) / f64::from(iw)).round() as i32;
                        } else {
                            *w = (f64::from(value) * f64::from(iw) / f64::from(ih)).round() as i32;
                        }
                    }
                }
            }
            (Field::ImageAlpha { tint_alpha }, MeterKind::Image { tint, .. }) => {
                tint[3] = (u16::from(*tint_alpha) * (value.clamp(0., 255.) as u16) / 255) as u8;
            }
            (
                Field::FontSize {
                    accurate,
                    directory,
                },
                MeterKind::Text {
                    size,
                    accurate_font,
                    face,
                    bold,
                    italic,
                    text,
                    inline,
                    auto_width,
                    auto_height,
                    ..
                },
            ) => {
                let next = value.clamp(1., 512.);
                if *size == next {
                    return false;
                }
                *size = next;
                if *accurate {
                    *accurate_font = crate::accurate_text::AccurateFont::new(
                        face,
                        next,
                        *bold,
                        *italic,
                        directory.as_deref(),
                    )
                    .ok();
                }
                if *auto_width || *auto_height {
                    let (nw, nh) = accurate_font
                        .as_ref()
                        .and_then(|font| font.extent(text, inline).ok())
                        .unwrap_or_else(|| {
                            crate::desktop::render::text_extent(text, next, face, *bold, *italic)
                        });
                    if *auto_width {
                        *w = nw;
                    }
                    if *auto_height {
                        *h = nh;
                    }
                }
            }
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measure_changes_move_resize_and_fade_meters_without_resizing_a_fixed_skin() {
        let mut skin = Skin::from_ini(
            "[N]\nMeasure=Calc\nFormula=Counter\n\
            [Canvas]\nMeter=Image\nW=100\nH=100\n[Moving]\nMeter=String\nDynamicVariables=1\n\
            X=([N]*2)\nY=[N]\nW=([N]+5)\nH=([N]+8)\nFontSize=([N]+12)\nText=x\n\
            [Icon]\nMeter=Image\nImageName=unavailable.png\nW=1\nH=1\nDynamicVariables=1\n\
            ImageTint=10,20,30,128\nImageAlpha=([N]*10)\n",
        )
        .unwrap();
        for tick in [1, 4] {
            skin.update(tick, &clock::local());
            let n = tick as i32;
            let moving = &skin.meters[1];
            assert_eq!(
                (moving.x, moving.y, moving.width, moving.height),
                (2 * n, n, n + 5, n + 8)
            );
            assert!(matches!(moving.kind, MeterKind::Text {size, ..} if size == 12. + tick as f64));
            assert!(
                matches!(skin.meters[2].kind, MeterKind::Image {tint, ..} if i32::from(tint[3]) == 128*n*10/255)
            );
            assert_eq!((skin.width, skin.height), (100, 100));
        }
    }

    #[test]
    fn dynamic_strings_regex_substitutions_and_optional_measure_binding_feed_meters() {
        let mut skin = Skin::from_ini(
            r#"
            [Quote]
            Measure=String
            String=abc
            [Length]
            Measure=String
            String=[Quote]
            DynamicVariables=1
            RegExpSubstitute=1
            Substitute=".":"+1","^(.+)":"0\1"
            [LengthNumber]
            Measure=Calc
            Formula=[Length]
            DynamicVariables=1
            [T]
            Meter=String
            MeasureName=LengthNumber
            MeasureName2=Absent
            Text=%1,%2
        "#,
        )
        .unwrap();
        skin.update(1, &clock::local());
        assert!(matches!(&skin.meters[0].kind, MeterKind::Text{text, ..} if text == "3,%2"));
    }
}
