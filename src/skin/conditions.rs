use super::{Measure, Options, Section, expand_variables, formula, option};
use std::collections::HashMap;

pub(super) struct Conditions {
    entries: Vec<Condition>,
    names: HashMap<String, usize>,
}

struct Condition {
    owner: usize,
    template: Option<String>,
    expression: Option<formula::Expression>,
    yes: String,
    no: String,
    repeat: bool,
    previous: Option<bool>,
}

impl Conditions {
    pub fn read(
        sections: &[Section],
        variables: &Options,
        names: &HashMap<String, usize>,
        warnings: &mut Vec<String>,
    ) -> Self {
        let mut entries = Vec::new();
        for section in sections {
            let Some(&owner) = names.get(&section.name) else {
                continue;
            };
            let opts = &section.options;
            for n in 1.. {
                let suffix = if n == 1 { String::new() } else { n.to_string() };
                let Some(raw) = opts.get(&format!("ifcondition{suffix}")) else {
                    break;
                };
                let expanded = expand_variables(raw, variables, 0);
                let expression = formula::Expression::parse(&expanded, names);
                if let Err(message) = &expression {
                    warnings.push(format!("[{}] IfCondition{suffix}: {message}", section.name));
                }
                let dynamic = option(opts, "dynamicvariables", "0") == "1";
                let action = |key: &str| {
                    let raw = option(opts, &format!("{key}{suffix}"), "");
                    if dynamic {
                        raw.to_owned()
                    } else {
                        expand_variables(raw, variables, 0)
                    }
                };
                entries.push(Condition {
                    owner,
                    expression: expression.ok(),
                    template: (dynamic && raw.contains('#')).then(|| raw.clone()),
                    yes: action("iftrueaction"),
                    no: action("iffalseaction"),
                    repeat: option(opts, "ifconditionmode", "0") == "1",
                    previous: None,
                });
            }
        }
        let need_names = entries.iter().any(|entry| entry.template.is_some());
        Self {
            entries,
            names: if need_names {
                names.clone()
            } else {
                HashMap::new()
            },
        }
    }

    pub fn variables_changed(&mut self, variables: &Options) {
        for entry in &mut self.entries {
            if let Some(template) = &entry.template {
                entry.expression = formula::Expression::parse(
                    &expand_variables(template, variables, 0),
                    &self.names,
                )
                .ok();
            }
        }
    }

    pub fn update(&mut self, measures: &[Measure], tick: u64, commands: &mut Vec<String>) {
        for entry in &mut self.entries {
            let Some(expr) = &entry.expression else {
                continue;
            };
            if !measures[entry.owner].due(tick) {
                continue;
            }
            let value = expr.value(tick as f64, &|i, bracketed| {
                if bracketed {
                    let mut value = String::new();
                    measures[i].write_text(&mut value, tick, 5);
                    formula::text_number(&value)
                } else {
                    measures[i].number(tick)
                }
            });
            let yes = value != 0.0 && value.is_finite();
            if entry.previous.replace(yes) != Some(yes) || entry.repeat {
                let action = if yes { &entry.yes } else { &entry.no };
                if !action.is_empty() {
                    commands.push(action.clone());
                }
            }
        }
    }
}
