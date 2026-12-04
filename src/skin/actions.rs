mod execute;
mod measure;
mod meter;

pub struct DelayedActions(Vec<Command>);

#[derive(Default)]
pub struct SkinChanges {
    pub drawing_changed: bool,
    pub opacity: Option<u8>,
    pub effects: Vec<SkinEffect>,
}

pub enum SkinEffect {
    Delay(u32, DelayedActions),
    EmptyRecycleBin(bool),
    Open(String),
    Application(String, Vec<String>),
    Menu(bool),
    Route {
        command: Vec<String>,
        target: String,
        group: bool,
    },
    Visibility {
        show: Option<bool>,
        fade: bool,
    },
    Move(i32, i32),
    Placement {
        position: Option<(String, String)>,
        anchor: Option<(String, String)>,
    },
    WindowFlag(&'static str, i32),
    FadeDuration(u32),
    Clipboard(String),
    ZPosition(i32),
    Refresh(Option<String>),
    RefreshGroup(String),
    Update,
    Deactivate(Option<String>),
    Activate {
        config: String,
        file: Option<String>,
        toggle: bool,
    },
    WriteKey(Vec<String>),
}

enum Target<'a> {
    Named(&'a str),
    Group(&'a str),
    All,
}

impl<'a> Target<'a> {
    fn new(text: &'a str, group: bool) -> Self {
        if group {
            Self::Group(text)
        } else if text == "*" {
            Self::All
        } else {
            Self::Named(text)
        }
    }

    fn matches(&self, name: &str, groups: &[String]) -> bool {
        match self {
            Self::Named(target) => name.eq_ignore_ascii_case(target),
            Self::Group(target) => groups
                .iter()
                .any(|group| group.eq_ignore_ascii_case(target)),
            Self::All => true,
        }
    }
}

pub(crate) enum Command {
    Bang(Vec<String>),
    ExternalBang(Vec<String>),
    Open(String),
}

pub(crate) fn commands(action: &str) -> Vec<Command> {
    let action = action.trim();
    let has_execute_prefix = action
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("!execute"))
        && action[8..].starts_with(|c: char| c == '[' || c.is_whitespace());
    let action = if has_execute_prefix {
        action[8..].trim_start()
    } else {
        action
    };
    if action.is_empty() || action == "[]" {
        return Vec::new();
    }
    if !action.starts_with('[') {
        return vec![command(action)];
    }
    let mut commands = Vec::new();
    let mut depth = 0;
    let mut start = 0;
    let mut quoted = false;
    for (index, character) in action.char_indices() {
        match character {
            '"' => quoted = !quoted,
            '[' if !quoted => {
                if depth == 0 {
                    start = index + 1;
                }
                depth += 1;
            }
            ']' if !quoted && depth != 0 => {
                depth -= 1;
                if depth == 0 {
                    let part = action[start..index].trim();
                    if !part.is_empty() {
                        commands.push(command(part));
                    }
                }
            }
            _ => {}
        }
    }
    commands
}

pub(super) fn route(verb: &str, args: &[String], external: bool) -> Option<super::SkinEffect> {
    let (base, group) = match verb.strip_suffix("group") {
        Some(
            base @ ("!refresh" | "!update" | "!redraw" | "!hide" | "!show" | "!toggle"
            | "!hidefade" | "!showfade" | "!togglefade" | "!zpos" | "!clickthrough"
            | "!draggable" | "!snapedges" | "!fadeduration" | "!keeponscreen"
            | "!autoselectscreen" | "!settransparency" | "!setvariable"
            | "!deactivateconfig"),
        ) => (base, true),
        Some(
            "!disablemouseactionskin"
            | "!clearmouseactionskin"
            | "!enablemouseactionskin"
            | "!togglemouseactionskin",
        ) if args.len() == 2 => {
            return Some(super::SkinEffect::Route {
                command: vec![
                    verb.trim_end_matches("skingroup").to_owned(),
                    "Rainmeter".into(),
                    args[0].clone(),
                ],
                target: args[1].clone(),
                group: true,
            });
        }
        _ => (verb, false),
    };
    let count = match base {
        "!showblur" | "!hideblur" | "!toggleblur" => 0,
        "!addblur" | "!removeblur" => 1,
        "!hide" | "!show" | "!toggle" | "!hidefade" | "!showfade" | "!togglefade" | "!redraw"
        | "!update" | "!skincustommenu" | "!skinmenu" | "!refresh" | "!deactivateconfig" => 0,
        "!fadeduration"
        | "!hidemeter"
        | "!showmeter"
        | "!togglemeter"
        | "!updatemeter"
        | "!disablemeasure"
        | "!enablemeasure"
        | "!togglemeasure"
        | "!pausemeasure"
        | "!unpausemeasure"
        | "!togglepausemeasure"
        | "!updatemeasure"
        | "!zpos"
        | "!changezpos"
        | "!clickthrough"
        | "!draggable"
        | "!snapedges"
        | "!keeponscreen"
        | "!autoselectscreen"
        | "!settransparency"
        | "!hidemetergroup"
        | "!showmetergroup"
        | "!togglemetergroup"
        | "!updatemetergroup"
        | "!disablemeasuregroup"
        | "!enablemeasuregroup"
        | "!togglemeasuregroup"
        | "!pausemeasuregroup"
        | "!unpausemeasuregroup"
        | "!togglepausemeasuregroup"
        | "!updatemeasuregroup" => 1,
        "!move"
        | "!setanchor"
        | "!setvariable"
        | "!commandmeasure"
        | "!disablemouseaction"
        | "!enablemouseaction"
        | "!togglemouseaction"
        | "!clearmouseaction"
        | "!disablemouseactiongroup"
        | "!enablemouseactiongroup"
        | "!togglemouseactiongroup"
        | "!clearmouseactiongroup" => 2,
        "!setoption" | "!setoptiongroup"
            if args.get(2).is_some_and(|value| value.ends_with(',')) =>
        {
            return None;
        }
        "!movemeter" | "!setoption" | "!setoptiongroup" => 3,
        "!setwindowposition" => {
            if args.len() >= 4 {
                4
            } else {
                2
            }
        }
        _ => return None,
    };
    // Stock DoBang broadcasts ordinary commands when there is no originating skin.
    // Group commands and custom handlers have their own targeting rules.
    let ordinary = !group
        && !matches!(
            base,
            "!deactivateconfig" | "!skinmenu" | "!setwindowposition"
        );
    let target = if external && ordinary && args.len() >= count {
        args.get(count)
            .filter(|target| !target.is_empty())
            .map_or("*", String::as_str)
    } else if args.len() == count + 1
        && (group || !matches!(base, "!refresh" | "!deactivateconfig"))
    {
        let target = &args[count];
        if ordinary && target.is_empty() {
            "*"
        } else {
            target
        }
    } else {
        return None;
    };
    let mut command = vec![base.to_owned()];
    command.extend_from_slice(&args[..count]);
    Some(super::SkinEffect::Route {
        command,
        target: target.to_owned(),
        group,
    })
}

fn command(command: &str) -> Command {
    if command.starts_with('!') {
        Command::Bang(arguments(command))
    } else {
        Command::Open(command.to_owned())
    }
}

pub(crate) fn arguments(command: &str) -> Vec<String> {
    let mut arguments = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut started = false;
    for character in command.chars() {
        if character == '"' {
            quoted = !quoted;
            started = true;
        } else if !quoted && character.is_whitespace() {
            if started {
                arguments.push(std::mem::take(&mut current));
                started = false;
            }
        } else {
            current.push(character);
            started = true;
        }
    }
    if started {
        arguments.push(current);
    }
    arguments
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_external_target_arguments_and_order() {
        let parts = commands(
            r#"!Execute ["C:\Program Files\App.exe" "a [b]"][!ShowMeter target][https://example.com/a]"#,
        );
        assert!(
            matches!(parts.as_slice(), [Command::Open(raw), Command::Bang(bang), Command::Open(url)]
            if *raw == r#""C:\Program Files\App.exe" "a [b]""#
                && bang == &["!ShowMeter", "target"] && *url == "https://example.com/a")
        );
        assert!(matches!(
            commands(r#"shell:RecycleBinFolder"#).as_slice(),
            [Command::Open(target)] if target == "shell:RecycleBinFolder"
        ));
    }
}
