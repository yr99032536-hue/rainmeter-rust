pub(super) enum Command {
    Bang(Vec<String>),
    Open(String),
}

pub(super) fn commands(action: &str) -> Vec<Command> {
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

fn command(command: &str) -> Command {
    if command.starts_with('!') {
        Command::Bang(arguments(command))
    } else {
        Command::Open(command.to_owned())
    }
}

fn arguments(command: &str) -> Vec<String> {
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
