use super::{SkinChanges, SkinEffect, Target};
use crate::skin::{Measure, MeasureKind, Skin, clock, script};

#[derive(Clone, Copy)]
pub(super) enum MeasureControl {
    Update,
    Pause(Option<bool>),
    Disable(Option<bool>),
}

impl MeasureControl {
    pub(super) fn parse(verb: &str) -> Option<Self> {
        Some(match verb {
            "!updatemeasure" => Self::Update,
            "!pausemeasure" => Self::Pause(Some(true)),
            "!unpausemeasure" => Self::Pause(Some(false)),
            "!togglepausemeasure" => Self::Pause(None),
            "!disablemeasure" => Self::Disable(Some(true)),
            "!enablemeasure" => Self::Disable(Some(false)),
            "!togglemeasure" => Self::Disable(None),
            _ => return None,
        })
    }
}

impl Skin {
    pub(super) fn control_measures(
        &mut self,
        operation: MeasureControl,
        target: Target<'_>,
        tick: u64,
        changes: &mut SkinChanges,
    ) {
        let indices = match target {
            Target::Named(name) => {
                let Some(index) = self.measure_index_by_name(name) else {
                    return;
                };
                index..index + 1
            }
            _ => 0..self.measures.len(),
        };
        for index in indices {
            let measure = &mut self.measures[index];
            if !target.matches(&measure.name, &measure.groups) {
                continue;
            }
            match operation {
                MeasureControl::Update => {
                    if !self.window.is_null() {
                        self.sample_one(index, tick, &clock::local(), true, changes);
                    }
                }
                MeasureControl::Pause(paused) => {
                    if !measure.paused {
                        measure.paused_tick = tick;
                    }
                    measure.paused = paused.unwrap_or(!measure.paused);
                }
                MeasureControl::Disable(disabled) => {
                    measure.disabled = disabled.unwrap_or(!measure.disabled);
                }
            }
        }
    }

    pub(super) fn command_measure(
        &mut self,
        name: &str,
        value: &str,
        tick: u64,
        changes: &mut SkinChanges,
    ) {
        let Some(index) = self.measure_index_by_name(name) else {
            return;
        };
        if matches!(self.measures[index].kind, MeasureKind::Script(_)) {
            let snapshot = script::snapshot(self, tick);
            if let MeasureKind::Script(lua) = &mut self.measures[index].kind
                && let Err(error) = lua.command(value, &self.variables, snapshot)
            {
                self.script_error = Some(error);
            }
            return;
        }
        self.measures[index].command(value, tick, self.window, changes);
    }
}

impl Measure {
    fn command(
        &mut self,
        value: &str,
        tick: u64,
        window: windows_sys::Win32::Foundation::HWND,
        changes: &mut SkinChanges,
    ) {
        match &mut self.kind {
            MeasureKind::Plugin {
                instance: Some(plugin),
                ..
            } => plugin.execute(value),
            MeasureKind::MediaKey => crate::desktop::send_media_key(value),
            MeasureKind::Native(native) if native.is_recycle_bin() => {
                if value.eq_ignore_ascii_case("OpenBin") {
                    changes
                        .effects
                        .push(SkinEffect::Open("shell:RecycleBinFolder".into()));
                } else if value.eq_ignore_ascii_case("EmptyBin")
                    || value.eq_ignore_ascii_case("EmptyBinSilent")
                {
                    changes.effects.push(SkinEffect::EmptyRecycleBin(
                        value.eq_ignore_ascii_case("EmptyBinSilent"),
                    ));
                }
            }
            MeasureKind::Native(native) => native.command(value),
            MeasureKind::WebParser(web) if value.eq_ignore_ascii_case("Update") => {
                web.force_update();
                web.start(tick, window);
            }
            _ => {}
        }
    }
}
