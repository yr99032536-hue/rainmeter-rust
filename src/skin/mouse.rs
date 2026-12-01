use super::Options;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseAction {
    Left,
    LeftDown,
    Double,
    Middle,
    MiddleDown,
    MiddleDouble,
    Right,
    RightDown,
    RightDouble,
    X1Up,
    X1Down,
    X1Double,
    X2Up,
    X2Down,
    X2Double,
    WheelUp,
    WheelDown,
    WheelLeft,
    WheelRight,
    Enter,
    Leave,
}

const ACTIONS: &[(MouseAction, &str)] = &[
    (MouseAction::Left, "leftmouseupaction"),
    (MouseAction::LeftDown, "leftmousedownaction"),
    (MouseAction::Double, "leftmousedoubleclickaction"),
    (MouseAction::Middle, "middlemouseupaction"),
    (MouseAction::MiddleDown, "middlemousedownaction"),
    (MouseAction::MiddleDouble, "middlemousedoubleclickaction"),
    (MouseAction::Right, "rightmouseupaction"),
    (MouseAction::RightDown, "rightmousedownaction"),
    (MouseAction::RightDouble, "rightmousedoubleclickaction"),
    (MouseAction::X1Up, "x1mouseupaction"),
    (MouseAction::X1Down, "x1mousedownaction"),
    (MouseAction::X1Double, "x1mousedoubleclickaction"),
    (MouseAction::X2Up, "x2mouseupaction"),
    (MouseAction::X2Down, "x2mousedownaction"),
    (MouseAction::X2Double, "x2mousedoubleclickaction"),
    (MouseAction::WheelUp, "mousescrollupaction"),
    (MouseAction::WheelDown, "mousescrolldownaction"),
    (MouseAction::WheelLeft, "mousescrollleftaction"),
    (MouseAction::WheelRight, "mousescrollrightaction"),
    (MouseAction::Enter, "mouseoveraction"),
    (MouseAction::Leave, "mouseleaveaction"),
];

#[derive(Default)]
pub(super) struct MouseActions {
    bindings: Vec<(MouseAction, String)>,
    disabled: u32,
    cleared: u32,
    previously_cleared: u32,
    pub(super) hand: Option<bool>,
    pub(super) cursor: Option<String>,
}

impl MouseActions {
    pub(super) fn read(options: &Options) -> Self {
        let bindings = ACTIONS
            .iter()
            .filter_map(|&(event, key)| {
                let value = options.get(key).or_else(|| {
                    (event == MouseAction::Left)
                        .then(|| options.get("buttoncommand"))
                        .flatten()
                })?;
                (!value.is_empty()).then(|| (event, value.clone()))
            })
            .collect();
        Self {
            bindings,
            hand: options.get("mouseactioncursor").map(|v| v != "0"),
            cursor: options
                .get("mouseactioncursorname")
                .filter(|v| !v.is_empty())
                .map(|v| v.to_ascii_lowercase()),
            ..Self::default()
        }
    }
    pub(super) fn get(&self, event: MouseAction) -> Option<&str> {
        let bit = 1 << event as u32;
        if self.cleared & bit != 0 {
            return None;
        }
        if self.disabled & bit != 0 {
            return Some("[]");
        }
        self.bindings
            .iter()
            .find(|(e, _)| *e == event)
            .map(|(_, value)| value.as_str())
    }
    pub(super) fn has_click(&self) -> bool {
        self.bindings.iter().any(|(event, _)| {
            (*event as usize) < MouseAction::WheelUp as usize
                && self.get(*event).is_some_and(|a| a != "[]")
        })
    }
    pub(super) fn change(&mut self, verb: &str, names: &str) {
        for &(event, key) in ACTIONS {
            if names != "*"
                && !names.split('|').any(|name| {
                    let name = name.trim();
                    name.eq_ignore_ascii_case(key)
                        || key
                            .strip_suffix("action")
                            .is_some_and(|k| name.eq_ignore_ascii_case(k))
                })
            {
                continue;
            }
            let bit = 1 << event as u32;
            if verb.starts_with("!disable") {
                self.disabled |= bit;
                self.cleared &= !bit;
                self.previously_cleared &= !bit;
            } else if verb.starts_with("!clear") {
                self.cleared |= bit;
                self.disabled &= !bit;
                self.previously_cleared |= bit;
            } else if verb.starts_with("!enable") || (self.cleared | self.disabled) & bit != 0 {
                self.cleared &= !bit;
                self.disabled &= !bit;
            } else if self.previously_cleared & bit != 0 {
                self.cleared |= bit;
            } else {
                self.disabled |= bit;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleared_events_pass_through_and_disabled_events_consume_input() {
        let mut input = MouseActions::read(&Options::from([(
            "middlemousedownaction".into(),
            "!Hide".into(),
        )]));
        input.change("!disablemouseaction", "MiddleMouseDownAction");
        assert_eq!(input.get(MouseAction::MiddleDown), Some("[]"));
        input.change("!togglemouseaction", "MiddleMouseDownAction");
        assert_eq!(input.get(MouseAction::MiddleDown), Some("!Hide"));
        input.change("!clearmouseaction", "MiddleMouseDownAction");
        assert_eq!(input.get(MouseAction::MiddleDown), None);
        input.change("!enablemouseaction", "*");
        assert_eq!(input.get(MouseAction::MiddleDown), Some("!Hide"));
        input.change("!togglemouseaction", "MiddleMouseDownAction");
        assert_eq!(input.get(MouseAction::MiddleDown), None);
    }
}
