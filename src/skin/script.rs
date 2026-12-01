use super::{Measure, Options, Skin, actions, expand_variables, formula, parse_number};
use mlua::{
    ChunkMode, Function, HookTriggers, Lua, LuaOptions, StdLib, Table, Value, Variadic, VmState,
};
use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
};

pub(super) enum Command {
    Raw(String),
    Bang(Vec<String>),
}

pub(super) struct Script {
    lua: Lua,
    chunk: Option<Function>,
    options: Options,
    initial_commands: Vec<String>,
    name: String,
    pub(super) path: PathBuf,
    fuel: Rc<Cell<u32>>,
    pub(super) number: f64,
    pub(super) text: Option<String>,
}

#[derive(Default)]
struct Context {
    variables: Options,
    measures: HashMap<String, (f64, String)>,
    pending: Vec<Command>,
}

const API: &str = r#"
local lower = string.lower
SKIN = {}
function SKIN:GetVariable(k, def) return __var(lower(k)) or def end
function SKIN:ReplaceVariables(text) return __expand(text) end
function SKIN:MakePathAbsolute(path) return __absolute(path) end
function SKIN:ParseFormula(text) return __number(text) end
function SKIN:GetMeasure(name)
    if not name or not __measure(lower(name), false) then return nil end
    return { GetName = function() return name end,
             GetValue = function() return __measure(lower(name), false) end,
             GetStringValue = function() return __measure(lower(name), true) end }
end
function SKIN:Bang(...) return __bang(...) end
SELF = {}
function SELF:GetOption(k, def) return __expand(__options[lower(k)] or def or '') end
function SELF:GetNumberOption(k, def)
    local raw = __options[lower(k)]
    if not raw or raw == '' then return def or 0 end
    return __number(__expand(raw)) or def or 0
end
function SELF:GetName() return __name end
io = {}
function io.open(path, mode)
    if mode and mode ~= 'r' and mode ~= 'rb' then return nil, 'read-only skin file' end
    local contents, err = __read(path)
    if not contents then return nil,err end
    return {read=function(_,fmt)
        if fmt ~= '*all' and fmt ~= '*a' then error('unsupported read format') end
        return contents
    end, close=function() contents=nil; return true end }
end
"#;

impl Script {
    pub(super) fn new(name: &str, folder: &Path, options: &Options) -> Result<Self, String> {
        let file = options
            .get("scriptfile")
            .filter(|s| !s.is_empty())
            .ok_or("ScriptFile is empty")?;
        let path = folder.join(file);
        let bytes = std::fs::read(&path).map_err(|err| format!("{}: {err}", path.display()))?;
        let code =
            super::ini::decode_file(&bytes).map_err(|err| format!("{}: {err}", path.display()))?;
        Self::prepare(name, folder, &path, &code, options)
            .map_err(|err| format!("{}: {err}", path.display()))
    }

    fn prepare(
        name: &str,
        folder: &Path,
        path: &Path,
        code: &str,
        options: &Options,
    ) -> mlua::Result<Self> {
        let lua = Lua::new_with(
            StdLib::MATH | StdLib::TABLE | StdLib::STRING | StdLib::OS,
            LuaOptions::default(),
        )?;
        lua.set_memory_limit(64 * 1024 * 1024)?;
        let fuel = Rc::new(Cell::new(1000));
        let remaining = Rc::clone(&fuel);
        lua.set_hook(
            HookTriggers::new().every_nth_instruction(10_000),
            move |_, _| {
                let next: u32 = remaining.get();
                if next == 0 {
                    return Err(mlua::Error::runtime("script exceeded instruction budget"));
                }
                remaining.set(next - 1);
                Ok(VmState::Continue)
            },
        )?;
        lua.set_app_data(Context::default());
        let globals = lua.globals();
        let os: Table = globals.get("os")?;
        for key in ["execute", "exit", "remove", "rename", "tmpname"] {
            os.raw_set(key, Value::Nil)?;
        }
        for key in ["loadfile", "dofile", "load", "loadstring"] {
            globals.raw_set(key, Value::Nil)?;
        }
        globals.set(
            "__options",
            lua.create_table_from(options.iter().map(|(k, v)| (k.as_str(), v.as_str())))?,
        )?;
        globals.set("__name", name)?;
        globals.set(
            "__var",
            lua.create_function(|lua, key: String| {
                Ok(lua
                    .app_data_ref::<Context>()
                    .unwrap()
                    .variables
                    .get(&key)
                    .cloned())
            })?,
        )?;
        globals.set(
            "__expand",
            lua.create_function(|lua, text: String| {
                Ok(expand_variables(
                    &text,
                    &lua.app_data_ref::<Context>().unwrap().variables,
                    0,
                ))
            })?,
        )?;
        globals.set(
            "__number",
            lua.create_function(|_, text: String| Ok(parse_number(&text).ok()))?,
        )?;
        globals.set(
            "__measure",
            lua.create_function(|lua, (name, as_text): (String, bool)| {
                match lua.app_data_ref::<Context>().unwrap().measures.get(&name) {
                    Some((_, text)) if as_text => Ok(Value::String(lua.create_string(text)?)),
                    Some((n, _)) => Ok(Value::Number(*n)),
                    None => Ok(Value::Nil),
                }
            })?,
        )?;
        let base = folder.to_owned();
        globals.set(
            "__absolute",
            lua.create_function(move |_, file: String| {
                Ok(base.join(file).to_string_lossy().into_owned())
            })?,
        )?;
        let base = folder.to_owned();
        globals.set(
            "__read",
            lua.create_function(move |lua, file: String| {
                let host = lua.app_data_ref::<Context>().unwrap();
                let root = host
                    .variables
                    .get("skinspath")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| base.clone());
                let target = base.join(file);
                let result = (|| -> std::io::Result<Vec<u8>> {
                    let path = target.canonicalize()?;
                    if !path.starts_with(root.canonicalize()?) {
                        return Err(std::io::Error::other("file outside skin directory"));
                    }
                    std::fs::read(path)
                })();
                match result {
                    Ok(data) => Ok((Some(lua.create_string(data)?), None)),
                    Err(err) => Ok((None, Some(err.to_string()))),
                }
            })?,
        )?;
        globals.set(
            "__bang",
            lua.create_function(|lua, args: Variadic<Value>| {
                let args = args
                    .into_iter()
                    .map(|v| {
                        lua.coerce_string(v)?
                            .map(|s| s.to_string_lossy())
                            .ok_or_else(|| mlua::Error::runtime("Bang expects strings or numbers"))
                    })
                    .collect::<mlua::Result<Vec<_>>>()?;
                let mut host = lua.app_data_mut::<Context>().unwrap();
                match args.as_slice() {
                    [] => {}
                    [raw] => host.pending.push(Command::Raw(raw.clone())),
                    _ => host.pending.push(Command::Bang(args)),
                }
                Ok(())
            })?,
        )?;
        lua.load(API).set_name("Rainmeter Lua API").exec()?;
        let chunk = lua
            .load(code)
            .set_mode(ChunkMode::Text)
            .set_name(path.to_string_lossy())
            .into_function()?;
        Ok(Self {
            lua,
            chunk: Some(chunk),
            options: options.clone(),
            initial_commands: Vec::new(),
            name: name.to_owned(),
            path: path.into(),
            fuel,
            number: 0.0,
            text: None,
        })
    }

    pub(super) fn needs_init(&self) -> bool {
        self.chunk.is_some()
    }

    fn context(&self, variables: &Options, snapshot: HashMap<String, (f64, String)>) {
        let mut host = self.lua.app_data_mut::<Context>().unwrap();
        host.variables.clone_from(variables);
        host.measures = snapshot;
        self.fuel.set(1000);
    }

    fn execute(&mut self, due: bool) -> mlua::Result<()> {
        let globals = self.lua.globals();
        if let Some(chunk) = self.chunk.take() {
            chunk.call::<()>(())?;
            if let Some(properties) = globals.get::<Option<Table>>("PROPERTIES")? {
                for item in properties.clone().pairs::<String, Value>() {
                    let (key, _) = item?;
                    if let Some(value) = self.options.get(&key.to_ascii_lowercase()) {
                        properties.set(key, value.as_str())?;
                    }
                }
            }
            if let Some(init) = globals.get::<Option<Function>>("Initialize")? {
                init.call::<()>(())?;
            }
            for expression in std::mem::take(&mut self.initial_commands) {
                self.lua
                    .load(expression)
                    .set_mode(ChunkMode::Text)
                    .set_name("CommandMeasure")
                    .exec()?;
            }
        }
        if due {
            let value = match globals.get::<Option<Function>>("Update")? {
                Some(update) => update.call::<Value>(())?,
                None => Value::Nil,
            };
            (self.number, self.text) = match value {
                Value::Integer(n) => (n as f64, None),
                Value::Number(n) => (n, None),
                Value::String(s) => {
                    let text = s.to_string_lossy();
                    (formula::text_number(&text), Some(text))
                }
                _ => (0.0, None),
            };
            if let Some(function) = globals.get::<Option<Function>>("GetStringValue")? {
                let value = function.call::<Value>(())?;
                self.text = self.lua.coerce_string(value)?.map(|s| s.to_string_lossy());
            }
        }
        Ok(())
    }

    pub(super) fn sample(
        &mut self,
        variables: &Options,
        snapshot: HashMap<String, (f64, String)>,
        due: bool,
    ) -> Result<Vec<Command>, String> {
        self.context(variables, snapshot);
        self.execute(due)
            .map_err(|e| format!("[{}] Lua: {e}", self.name))?;
        Ok(std::mem::take(
            &mut self.lua.app_data_mut::<Context>().unwrap().pending,
        ))
    }

    pub(super) fn command(
        &mut self,
        expression: &str,
        variables: &Options,
        values: HashMap<String, (f64, String)>,
    ) -> Result<(), String> {
        if self.chunk.is_some() {
            self.initial_commands.push(expression.to_owned());
            return Ok(());
        }
        self.context(variables, values);
        self.lua
            .load(expression)
            .set_mode(ChunkMode::Text)
            .set_name("CommandMeasure")
            .exec()
            .map_err(|e| format!("[{}] Lua: {e}", self.name))
    }
    pub(super) fn take_commands(&self) -> Vec<Command> {
        std::mem::take(&mut self.lua.app_data_mut::<Context>().unwrap().pending)
    }
}

pub(super) fn snapshot(measures: &[Measure], tick: u64) -> HashMap<String, (f64, String)> {
    measures
        .iter()
        .map(|m| {
            let mut text = String::new();
            m.write_text(&mut text, tick, 0);
            (m.name.clone(), (m.number(tick), text))
        })
        .collect()
}

impl Skin {
    pub(super) fn apply_script_commands(
        &mut self,
        list: Vec<Command>,
        tick: u64,
        changes: &mut super::SkinChanges,
    ) {
        for command in list {
            let child = match command {
                Command::Raw(raw) => self.apply_commands(actions::commands(&raw), tick),
                Command::Bang(args) => {
                    self.apply_commands(vec![actions::Command::Bang(args)], tick)
                }
            };
            changes.drawing_changed |= child.drawing_changed;
            changes.opacity = child.opacity.or(changes.opacity);
            changes.effects.extend(child.effects);
        }
    }
}

pub(super) struct Templates {
    path: PathBuf,
    sections: HashMap<String, Options>,
    names: HashMap<String, usize>,
    accurate: bool,
    fonts: Option<PathBuf>,
    dirty: HashSet<String>,
}

impl Templates {
    pub(super) fn new(
        path: &Path,
        sections: &[super::Section],
        names: &HashMap<String, usize>,
        accurate: bool,
        fonts: Option<PathBuf>,
    ) -> Self {
        Self {
            path: path.to_owned(),
            sections: sections
                .iter()
                .map(|s| (s.name.clone(), s.options.clone()))
                .collect(),
            names: names.clone(),
            accurate,
            fonts,
            dirty: HashSet::new(),
        }
    }
}

impl Skin {
    pub(super) fn script_variable_changed(&mut self, _: &str) {
        if let Some(cache) = &mut self.script_templates {
            for (name, options) in &cache.sections {
                if options.contains_key("meter")
                    && super::option(options, "dynamicvariables", "0") == "1"
                {
                    cache.dirty.insert(name.clone());
                }
            }
        }
    }

    pub(super) fn script_option_changed(&mut self, name: &str, key: &str, value: &str) -> bool {
        let Some(cache) = &mut self.script_templates else {
            return false;
        };
        let name = name.to_ascii_lowercase();
        let key = key.to_ascii_lowercase();
        let Some(section) = cache.sections.get_mut(&name) else {
            return false;
        };
        if section.contains_key("meter") {
            if section.get(&key).map(String::as_str) != Some(value) {
                if value.is_empty() {
                    section.remove(&key);
                } else {
                    section.insert(key, value.to_owned());
                }
                cache.dirty.insert(name);
            }
            return true;
        }
        if key == "formula" && super::option(section, "measure", "").eq_ignore_ascii_case("calc") {
            match formula::Expression::parse(
                &expand_variables(value, &self.variables, 0),
                &cache.names,
            ) {
                Ok(formula::Expression::Literal(v)) => {
                    self.measures[cache.names[&name]].kind = super::MeasureKind::Number(v)
                }
                Ok(expr) => {
                    self.measures[cache.names[&name]].kind = super::MeasureKind::Calculated {
                        expression: Box::new(expr),
                        value: 0.0,
                    }
                }
                Err(e) => self.script_error = Some(format!("[{name}] {e}")),
            }
            section.insert(key, value.to_owned());
            return true;
        }
        if let Some(&index) = cache.names.get(&name) {
            if key == "disabled" {
                self.measures[index].disabled = parse_number(value).unwrap_or(0.) != 0.;
                return true;
            }
            if let super::MeasureKind::Script(lua) = &mut self.measures[index].kind {
                lua.options.insert(key.clone(), value.to_owned());
                if let Err(err) = lua
                    .lua
                    .globals()
                    .get::<Table>("__options")
                    .and_then(|t| t.set(key, value))
                {
                    self.script_error = Some(err.to_string());
                }
                return true;
            }
        }
        false
    }

    pub(super) fn rebuild_script_meters(&mut self, tick: u64, changes: &mut super::SkinChanges) {
        let Some(cache) = &mut self.script_templates else {
            return;
        };
        if cache.dirty.is_empty() {
            return;
        }
        for meter in &mut self.meters {
            if !cache.dirty.remove(&meter.name) {
                continue;
            }
            let raw = &cache.sections[&meter.name];
            let mut options =
                super::styled_meter_options(&meter.name, raw, &self.variables, |key| {
                    cache.sections.get(key)
                });
            match super::parse_meter(
                &meter.name,
                &mut options,
                &self.measures,
                &cache.names,
                &cache.path,
                (cache.accurate, cache.fonts.as_deref()),
                &mut Vec::new(),
            ) {
                Ok(mut new) => {
                    new.update(&self.measures, tick, &mut self.binding_buffer, false);
                    self.has_dynamic_geometry |= new
                        .numeric_options
                        .iter()
                        .any(super::dynamic::NumericOption::affects_layout);
                    *meter = new;
                    changes.drawing_changed = true;
                }
                Err(error) => {
                    self.script_error = Some(format!("[{}] {error}", meter.name));
                    break;
                }
            }
        }
        if changes.drawing_changed {
            self.layout_meters();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skin::{MeterKind, clock};

    #[test]
    fn script_lifecycle_binds_measure_values_commands_and_styles() {
        let path = std::env::temp_dir().join(format!("rr-script-api-{}.lua", std::process::id()));
        std::fs::write(
            &path,
            r#"
            PROPERTIES={Start=0}
            function Initialize()
                count=tonumber(PROPERTIES.Start)
                source=SKIN:GetMeasure("Data")
            end
            function Bump() count=count+SELF:GetNumberOption("Step",1) end
            function Update()
                SKIN:Bang("!SetOption","Label","MeterStyle","Large")
                SKIN:Bang("!SetOption","Label","Text",count..":"..source:GetStringValue())
                return count
            end"#,
        )
        .unwrap();
        let mut skin = Skin::from_ini(&format!(
            "[Data]\nMeasure=String\nString=ok\n\
            [Script]\nMeasure=Script\nScriptFile={}\nStart=5\nStep=2\n\
            [Large]\nW=72\n[Label]\nMeter=String\nText=uninitialized",
            path.display()
        ))
        .unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(skin.meters[0].bounds().right, skin.meters[0].width);
        assert!(matches!(&skin.meters[0].kind,MeterKind::Text{text,..} if text=="uninitialized"));
        skin.apply_actions("[!CommandMeasure Script Bump()]", 0);
        skin.initialize_plugins(
            windows_sys::Win32::UI::WindowsAndMessaging::HWND_MESSAGE,
            &[],
        )
        .unwrap();
        skin.update(1, &clock::local());
        assert!(skin.script_error.is_none(), "{:?}", skin.script_error);
        assert!(matches!(&skin.meters[0].kind,MeterKind::Text{text,..} if text=="7:ok"));
        assert_eq!(skin.meters[0].width, 72);
        skin.apply_actions(
            "[!SetOption Script Step 3][!CommandMeasure Script Bump()]",
            1,
        );
        skin.update(2, &clock::local());
        assert!(matches!(&skin.meters[0].kind,MeterKind::Text{text,..} if text=="10:ok"));
        assert_eq!(skin.measures[1].number(2), 10.);
    }
}
