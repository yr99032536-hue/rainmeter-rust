use crate::gallery_measures::is_http_url;

use super::{
    Command, DelayedActions, SkinChanges, SkinEffect, Target, commands,
    measure::MeasureControl,
    meter::{MeterChange, color_option_value},
    route,
};
use crate::skin::{MeasureKind, MeterPosition, Skin, expand_variables, formula, parse_number};

impl Skin {
    pub fn apply_actions(&mut self, action: &str, tick: u64) -> SkinChanges {
        self.resume_actions(DelayedActions(commands(action)), tick)
    }

    pub fn apply_external_actions(&mut self, command: &str, tick: u64) -> SkinChanges {
        let commands = commands(command)
            .into_iter()
            .map(|entry| match entry {
                Command::Bang(args) => Command::ExternalBang(args),
                other => other,
            })
            .collect();
        self.resume_actions(DelayedActions(commands), tick)
    }

    pub fn resume_actions(&mut self, commands: DelayedActions, tick: u64) -> SkinChanges {
        let mut changes = self.apply_commands(commands.0, tick);
        if self.script_templates.is_some() {
            for _ in 0..16 {
                let mut pending = Vec::new();
                for measure in &self.measures {
                    if let MeasureKind::Script(lua) = &measure.kind {
                        pending.extend(lua.take_commands());
                    }
                }
                if pending.is_empty() {
                    break;
                }
                self.apply_script_commands(pending, tick, &mut changes);
            }
            self.rebuild_script_meters(tick, &mut changes);
        }
        changes
    }

    pub fn dispatch_bang(&mut self, command: Vec<String>, tick: u64) -> SkinChanges {
        self.resume_actions(DelayedActions(vec![Command::Bang(command)]), tick)
    }

    pub(in crate::skin) fn apply_commands(
        &mut self,
        commands: Vec<Command>,
        tick: u64,
    ) -> SkinChanges {
        let mut changes = SkinChanges::default();
        let mut position_changed = false;
        let mut pending = commands.into_iter();
        while let Some(action) = pending.next() {
            let external = matches!(&action, Command::ExternalBang(_));
            let (Command::Bang(command) | Command::ExternalBang(command)) = action else {
                if let Command::Open(raw) = action
                    && let Some(raw) = self.open_target(&raw)
                {
                    changes.effects.push(SkinEffect::Open(raw));
                }
                continue;
            };
            let Some((verb, arguments)) = command.split_first() else {
                continue;
            };
            let mut command = verb.to_ascii_lowercase();
            if let Some(legacy) = command.strip_prefix("!rainmeter") {
                command = format!("!{legacy}");
            }
            let legacy_measure;
            let arguments = if let [request, tail @ ..] = arguments
                && (command == "!pluginbang"
                    || (command == "!commandmeasure" && tail.is_empty() && request.contains(' ')))
            {
                let (measure, value) = request.split_once(' ').unwrap_or((request, ""));
                legacy_measure = [measure.to_owned(), value.to_owned()]
                    .into_iter()
                    .chain(tail.iter().cloned())
                    .collect::<Vec<_>>();
                command = "!commandmeasure".into();
                legacy_measure.as_slice()
            } else {
                arguments
            };
            if external {
                if let Some(route) = route(&command, arguments, true) {
                    changes.effects.push(route);
                    continue;
                }
                // Without an originating skin these custom forms have no default target.
                if matches!(
                    (command.as_str(), arguments.len()),
                    ("!deactivateconfig" | "!editskin" | "!skinmenu", 0)
                        | ("!setwindowposition", 2 | 4)
                        | ("!writekeyvalue", 3)
                ) {
                    continue;
                }
            }
            let expanded;
            let arguments = if arguments.iter().any(|arg| arg.contains('#')) {
                expanded = arguments
                    .iter()
                    .map(|arg| expand_variables(arg, &self.variables, 0))
                    .collect::<Vec<_>>();
                expanded.as_slice()
            } else {
                arguments
            };
            if let Some(route) = route(&command, arguments, false) {
                changes.effects.push(route);
                continue;
            }
            if let Some(target) = arguments.first()
                && let Some(verb) =
                    MeasureControl::parse(command.strip_suffix("group").unwrap_or(&command))
            {
                self.control_measures(
                    verb,
                    Target::new(target, command.ends_with("group")),
                    tick,
                    &mut changes,
                );
                continue;
            }
            match (command.as_str(), arguments) {
                ("!lsboxhook", _) => {} // Deprecated upstream with an empty handler.
                (
                    "!manage" | "!about" | "!traymenu" | "!loadlayout" | "!refreshapp" | "!quit"
                    | "!editskin" | "!log" | "!resetstats" | "!setwallpaper",
                    _,
                ) => {
                    changes
                        .effects
                        .push(SkinEffect::Application(command.clone(), arguments.to_vec()));
                }
                ("!delay", [interval]) => {
                    if let Ok(ms) = parse_number(interval)
                        && ms >= 1.0
                        && !pending.as_slice().is_empty()
                    {
                        changes.effects.push(SkinEffect::Delay(
                            ms as u32,
                            DelayedActions(pending.collect()),
                        ));
                        break;
                    }
                }
                ("!setvariable", [key, value]) => self.set_action_variable(key, value, tick),
                ("!settransparency", [value, ..]) => {
                    changes.opacity = parse_number(value).ok().map(|n| n.clamp(0.0, 255.0) as u8)
                }
                ("!skinmenu", _) => changes.effects.push(SkinEffect::Menu(false)),
                ("!skincustommenu", _) => changes.effects.push(SkinEffect::Menu(true)),
                ("!hide" | "!hidefade" | "!show" | "!showfade" | "!toggle" | "!togglefade", []) => {
                    let show = if command.starts_with("!show") {
                        Some(true)
                    } else if command.starts_with("!hide") {
                        Some(false)
                    } else {
                        None
                    };
                    changes.effects.push(SkinEffect::Visibility {
                        show,
                        fade: command.ends_with("fade"),
                    });
                }
                ("!showblur" | "!hideblur" | "!toggleblur", []) => {
                    let enabled = match command.as_str() {
                        "!showblur" => true,
                        "!hideblur" => false,
                        _ => !self.blur.enabled,
                    };
                    self.blur.set(self.window, enabled);
                }
                ("!addblur" | "!removeblur", [region]) => {
                    self.blur.modify(region, command == "!addblur");
                    if self.blur.enabled {
                        self.blur.apply(self.window);
                    }
                }
                ("!setclip", [text, ..]) => changes
                    .effects
                    .push(SkinEffect::Clipboard(self.action_value(text, tick))),
                ("!fadeduration", [ms]) => {
                    if let Ok(value) = parse_number(ms) {
                        self.fade_duration = value.max(0.0) as u32;
                        changes
                            .effects
                            .push(SkinEffect::FadeDuration(self.fade_duration));
                    }
                }
                ("!move", [x, y]) => {
                    if let (Ok(x), Ok(y)) = (parse_number(x), parse_number(y)) {
                        changes.effects.push(SkinEffect::Move(x as i32, y as i32));
                    }
                }
                ("!setanchor", [x, y]) => changes.effects.push(SkinEffect::Placement {
                    position: None,
                    anchor: Some((x.clone(), y.clone())),
                }),
                ("!setwindowposition", [x, y, rest @ ..]) if rest.is_empty() || rest.len() == 2 => {
                    changes.effects.push(SkinEffect::Placement {
                        position: Some((x.clone(), y.clone())),
                        anchor: rest
                            .first()
                            .zip(rest.get(1))
                            .map(|(x, y)| (x.clone(), y.clone())),
                    })
                }
                (
                    "!clickthrough" | "!draggable" | "!snapedges" | "!keeponscreen"
                    | "!autoselectscreen",
                    [value],
                ) => {
                    if let Ok(value) = parse_number(value) {
                        let key = match command.as_str() {
                            "!clickthrough" => "ClickThrough",
                            "!draggable" => "Draggable",
                            "!snapedges" => "SnapEdges",
                            "!keeponscreen" => "KeepOnScreen",
                            _ => "AutoSelectScreen",
                        };
                        changes
                            .effects
                            .push(SkinEffect::WindowFlag(key, value as i32));
                    }
                }
                ("!zpos" | "!changezpos", [position, ..]) => {
                    if let Ok(position) = position.parse() {
                        changes.effects.push(SkinEffect::ZPosition(position));
                    }
                }
                ("!deactivateconfig", _) => changes
                    .effects
                    .push(SkinEffect::Deactivate(arguments.first().cloned())),
                ("!refresh", _) => changes
                    .effects
                    .push(SkinEffect::Refresh(arguments.first().cloned())),
                ("!refreshgroup", [group, ..]) => changes
                    .effects
                    .push(SkinEffect::RefreshGroup(group.clone())),
                ("!activateconfig" | "!toggleconfig", [config, ..]) => {
                    changes.effects.push(SkinEffect::Activate {
                        config: config.clone(),
                        file: arguments.get(1).cloned(),
                        toggle: command == "!toggleconfig",
                    })
                }
                ("!writekeyvalue", [_, _, _, ..]) => {
                    let mut values = arguments.to_vec();
                    if self.web_value_unavailable(&values[2]) {
                        continue;
                    }
                    values[2] = self.action_value(&values[2], tick);
                    changes.effects.push(SkinEffect::WriteKey(values));
                }
                ("!update", _) => {
                    for meter in &mut self.meters {
                        meter.update(&self.measures, tick, &mut self.binding_buffer, false);
                    }
                    changes.drawing_changed = true;
                    changes.effects.push(SkinEffect::Update);
                }
                ("!redraw", _) => changes.drawing_changed = true,
                ("!updatemeter" | "!updatemetergroup", [name, ..]) => {
                    let target = Target::new(name, command.ends_with("group"));
                    for meter in &mut self.meters {
                        if target.matches(&meter.name, &meter.groups) {
                            changes.drawing_changed |=
                                meter.update(&self.measures, tick, &mut self.binding_buffer, true);
                        }
                    }
                }
                (
                    "!showmeter" | "!hidemeter" | "!showmetergroup" | "!hidemetergroup"
                    | "!togglemeter" | "!togglemetergroup",
                    [target, ..],
                ) => {
                    let target = Target::new(target, command.ends_with("group"));
                    let visible = match command.strip_suffix("group").unwrap_or(&command) {
                        "!showmeter" => Some(true),
                        "!hidemeter" => Some(false),
                        _ => None,
                    };
                    changes.drawing_changed |= self.set_meter_visibility(target, visible);
                }
                ("!movemeter", [x, y, name]) => {
                    if let (Some(meter), Ok(x), Ok(y)) = (
                        self.meters
                            .iter_mut()
                            .find(|m| m.name.eq_ignore_ascii_case(name)),
                        parse_number(x),
                        parse_number(y),
                    ) {
                        meter.position = [
                            MeterPosition::Absolute(x as i32),
                            MeterPosition::Absolute(y as i32),
                        ];
                        position_changed = true;
                    }
                }
                (
                    "!disablemouseaction"
                    | "!clearmouseaction"
                    | "!enablemouseaction"
                    | "!togglemouseaction"
                    | "!disablemouseactiongroup"
                    | "!clearmouseactiongroup"
                    | "!enablemouseactiongroup"
                    | "!togglemouseactiongroup",
                    [a, b],
                ) => {
                    let group = command.ends_with("group");
                    let (target, events) = if group { (b, a) } else { (a, b) };
                    if target.eq_ignore_ascii_case("rainmeter") {
                        self.mouse.change(&command, events);
                    } else {
                        let target = Target::new(target, group);
                        for meter in &mut self.meters {
                            if target.matches(&meter.name, &meter.groups) {
                                meter.mouse.change(&command, events);
                            }
                        }
                    }
                }
                ("!setoptiongroup", [group, key, value]) => {
                    let next = self.set_group_option(group, key, value, tick);
                    changes.drawing_changed |= next.drawing_changed;
                    changes.effects.extend(next.effects);
                }
                ("!commandmeasure", [measure, value, ..]) => {
                    self.command_measure(measure, value, tick, &mut changes);
                }
                ("!setoption", [name, key, value, remaining @ ..]) => {
                    let value = color_option_value(key, value, remaining);
                    if !self.script_option_changed(name, key, &value)
                        && let Some(meter) = self
                            .meters
                            .iter_mut()
                            .find(|meter| meter.name.eq_ignore_ascii_case(name))
                    {
                        match meter.set_render_option(key, &value, &self.folder) {
                            MeterChange::None => {}
                            MeterChange::Paint => changes.drawing_changed = true,
                            MeterChange::Layout => position_changed = true,
                        }
                    }
                }
                _ => {}
            }
        }
        changes.drawing_changed |= position_changed;
        if changes.drawing_changed {
            self.layout_for_change(position_changed);
        }
        changes
    }

    fn set_action_variable(&mut self, key: &str, value: &str, tick: u64) {
        let key = key.to_ascii_lowercase();
        let value = if value.starts_with('(') && value.ends_with(')') {
            parse_number(value).map_or_else(|_| value.to_owned(), |n| n.to_string())
        } else {
            self.action_value(value, tick)
        };
        if self.variables.get(&key) == Some(&value) {
            return;
        }
        if let Some(host) = &self.plugins {
            host.set_variable(&key, &value);
        }
        std::sync::Arc::make_mut(&mut self.variables).insert(key.clone(), value);
        if let Some(entry) = &self.legacy_skin {
            entry.sync(&self.variables);
        }
        self.conditions.variables_changed(&self.variables);
        self.rebind_variable_formulas(tick);
        self.script_variable_changed(&key);
    }

    fn set_group_option(&mut self, group: &str, key: &str, value: &str, tick: u64) -> SkinChanges {
        let target = Target::Group(group);
        let names = self
            .meters
            .iter()
            .map(|m| (&m.name, &m.groups))
            .chain(self.measures.iter().map(|m| (&m.name, &m.groups)))
            .filter(|(name, groups)| target.matches(name, groups))
            .map(|(name, _)| name.clone())
            .collect::<Vec<_>>();
        let mut changes = SkinChanges::default();
        for name in names {
            let next = self.apply_commands(
                vec![Command::Bang(vec![
                    "!setoption".into(),
                    name,
                    key.into(),
                    value.into(),
                ])],
                tick,
            );
            changes.drawing_changed |= next.drawing_changed;
            changes.effects.extend(next.effects);
        }
        changes
    }

    fn rebind_variable_formulas(&mut self, tick: u64) {
        if self.variable_formulas.is_empty() {
            return;
        }
        let names = self
            .measures
            .iter()
            .enumerate()
            .map(|(i, m)| (m.name.clone(), i))
            .collect();
        for (index, template) in &self.variable_formulas {
            let source = expand_variables(template, &self.variables, 0);
            if let Ok(expression) = formula::Expression::parse(&source, &names) {
                let old = self.measures[*index].number(tick);
                self.measures[*index].kind = MeasureKind::Calculated {
                    expression: Box::new(expression),
                    value: old,
                };
            }
        }
    }

    fn action_value(&self, text: &str, tick: u64) -> String {
        if let Some(name) = text
            .strip_prefix('[')
            .and_then(|text| text.strip_suffix(']'))
            && let Some(measure) = self
                .measures
                .iter()
                .find(|m| m.name.eq_ignore_ascii_case(name))
        {
            let mut result = String::new();
            measure.write_text(&mut result, tick, 0);
            return result;
        }
        expand_variables(text, &self.variables, 0)
    }

    // A pending or failed request has no value to persist. A successful empty capture
    // and an explicitly empty literal can still clear a setting.
    fn web_value_unavailable(&self, raw: &str) -> bool {
        let Some(name) = raw.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
            return false;
        };
        let lookup = |name: &str| {
            self.measures.iter().find_map(|m| {
                if m.name.eq_ignore_ascii_case(name)
                    && let MeasureKind::WebParser(web) = &m.kind
                {
                    Some(web)
                } else {
                    None
                }
            })
        };
        let Some(web) = lookup(name) else {
            return false;
        };
        if let Some((parent, index)) = web.reference() {
            !lookup(parent).is_some_and(|p| p.has_capture(Some(index)))
        } else {
            !web.has_capture(None)
        }
    }

    fn open_target(&self, raw: &str) -> Option<String> {
        let raw = expand_variables(raw, &self.variables, 0);
        let Some(reference) = raw.strip_prefix('[') else {
            return Some(raw);
        };
        let (name, suffix) = reference.split_once(']')?;
        let web = self
            .measures
            .iter()
            .find(|measure| measure.name.eq_ignore_ascii_case(name))?;
        let MeasureKind::WebParser(web) = &web.kind else {
            return None;
        };
        let value = web.value();
        let url = format!("{value}{suffix}");
        // Server response text can supply a URL only, never a local program or arguments.
        (is_http_url(value) && !url.contains(|c: char| c.is_whitespace() || c == '"'))
            .then_some(url)
    }
}
