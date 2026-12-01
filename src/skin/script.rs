use super::{Options, Skin, actions, expand_variables, formula, parse_number};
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
    snapshot: Snapshot,
    pending: Vec<Command>,
}

#[derive(Default)]
pub(super) struct Snapshot {
    measures: HashMap<String, MeasureView>,
    meters: HashMap<String, MeterView>,
    sections: Option<Rc<HashMap<String, Options>>>,
    window: [i32; 4],
}

struct MeasureView {
    number: f64,
    text: String,
    string_measure: bool,
    min: f64,
    max: f64,
    substitutions: Option<Rc<[super::Substitution]>>,
}

struct MeterView {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    align: super::TextAlign,
    vertical: super::VerticalAlign,
    visible: bool,
    container: Option<String>,
}

const API: &str = r#"
local lower = string.lower
SKIN = {}
function SKIN:GetVariable(k, def) return __var(lower(k)) or def end
function SKIN:ReplaceVariables(text) return __expand(text) end
function SKIN:MakePathAbsolute(path) return __absolute(path) end
function SKIN:ParseFormula(text) return __number(text) end
local Measure = {}
Measure.__index = Measure
function SKIN:GetMeasure(name)
    if not name or __measure(lower(name), 'Value') == nil then return nil end
    return setmetatable({name=name, key=lower(name)}, Measure)
end
function Measure:GetName() return self.name end
for _, key in ipairs({'Value','RelativeValue','ValueRange','MinValue','MaxValue'}) do
    Measure['Get'..key] = function(self) return __measure(self.key, key) end
end
function Measure:GetStringValue(auto,scale,decimals,percent)
    return __measuretext(self.key, auto or 0, scale or 1, decimals or 0, not not percent)
end
function Measure:GetOption(k, def, replace) return __option(self.key, lower(k), tostring(def or ''), replace ~= false) end
function Measure:GetNumberOption(k, def) return __number(self:GetOption(k)) or def or 0 end
function Measure:Disable() SKIN:Bang('!DisableMeasure',self.name) end
function Measure:Enable() SKIN:Bang('!EnableMeasure',self.name) end
local Meter = {}
Meter.__index = Meter
function SKIN:GetMeter(name)
    if not name or __geometry(lower(name), 'W') == nil then return nil end
    return setmetatable({name=name, key=lower(name)}, Meter)
end
function Meter:GetName() return self.name end
Meter.GetOption = Measure.GetOption
function Meter:GetW() return __geometry(self.key, 'W') end
function Meter:GetH() return __geometry(self.key, 'H') end
function Meter:GetX(abs) return __geometry(self.key, abs and 'AnchorX' or 'X') end
function Meter:GetY(abs) return __geometry(self.key, abs and 'AnchorY' or 'Y') end
for _, key in ipairs({'X','Y','W','H'}) do
    Meter['Set'..key] = function(self, value) __setgeometry(self.key,key,value) end
end
function Meter:Hide() __setgeometry(self.key,'Visible',0) end
function Meter:Show() __setgeometry(self.key,'Visible',1) end
function Meter:SetText(text) SKIN:Bang('!SetOption', self.name, 'Text', text) end
for _, key in ipairs({'X','Y','W','H'}) do
    SKIN['Get'..key] = function() return __geometry(nil,key) end
end
function SKIN:MoveWindow(x,y) return SKIN:Bang('!Move',x,y) end
function SKIN:Bang(...) return __bang(...) end
SELF = setmetatable({name=__name, key=lower(__name)}, Measure)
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
            lua.create_function(|lua, (name, key): (String, String)| {
                let ctx = lua.app_data_ref::<Context>().unwrap();
                Ok(ctx
                    .snapshot
                    .measures
                    .get(&name)
                    .map(|m| match key.as_str() {
                        "Value" => m.number,
                        "RelativeValue" => super::relative_value(m.number, m.min, m.max),
                        "ValueRange" => m.max - m.min,
                        "MinValue" => m.min,
                        _ => m.max,
                    }))
            })?,
        )?;
        globals.set(
            "__measuretext",
            lua.create_function(
                |lua, (name, auto, scale, decimals, percent): (String, i32, f64, i32, bool)| {
                    let ctx = lua.app_data_ref::<Context>().unwrap();
                    let Some(m) = ctx.snapshot.measures.get(&name) else {
                        return Ok(None);
                    };
                    if m.string_measure || (auto == 0 && scale == 1.0 && decimals == 0 && !percent)
                    {
                        return Ok(Some(m.text.clone()));
                    }
                    let trim = decimals == -1 && auto == 0 && !percent;
                    let format = super::NumberFormat {
                        decimals: if trim {
                            5
                        } else {
                            decimals.clamp(0, 16) as usize
                        },
                        scale,
                        percent,
                        base: match auto {
                            0 => None,
                            2 | 102 => Some(1000.0),
                            _ => Some(1024.0),
                        },
                        force_kilo: matches!(auto, 101 | 102),
                    };
                    let mut result = String::new();
                    format.write_number(&mut result, m.number, m.min, m.max);
                    if trim && result.contains('.') {
                        result.truncate(result.trim_end_matches('0').trim_end_matches('.').len());
                    }
                    if let Some(rules) = &m.substitutions {
                        super::apply_substitutions(&mut result, 0, rules);
                    }
                    Ok(Some(result))
                },
            )?,
        )?;
        globals.set(
            "__geometry",
            lua.create_function(|lua, (name, key): (Option<String>, String)| {
                let ctx = lua.app_data_ref::<Context>().unwrap();
                let view = &ctx.snapshot;
                let Some(name) = name else {
                    return Ok(match key.as_str() {
                        "X" => Some(view.window[0]),
                        "Y" => Some(view.window[1]),
                        "W" => Some(view.window[2]),
                        "H" => Some(view.window[3]),
                        _ => None,
                    });
                };
                Ok(view.meters.get(&name).map(|m| {
                    let parent = m.container.as_ref().and_then(|n| view.meters.get(n));
                    let x = parent.map_or(m.x, |p| p.x.saturating_add(m.x));
                    let y = parent.map_or(m.y, |p| p.y.saturating_add(m.y));
                    match key.as_str() {
                        "X" => match m.align {
                            super::TextAlign::Left => x,
                            super::TextAlign::Center => x.saturating_sub(m.width / 2),
                            super::TextAlign::Right => x.saturating_sub(m.width),
                        },
                        "AnchorX" => x,
                        "Y" => y.saturating_sub(m.vertical.offset(m.height)),
                        "AnchorY" => y,
                        "W" if m.visible => m.width,
                        "H" if m.visible => m.height,
                        _ => 0,
                    }
                }))
            })?,
        )?;
        globals.set(
            "__setgeometry",
            lua.create_function(|lua, (name, key, value): (String, String, f64)| {
                let mut ctx = lua.app_data_mut::<Context>().unwrap();
                let Some(m) = ctx.snapshot.meters.get_mut(&name) else {
                    return Ok(());
                };
                let value = value as i32;
                match key.as_str() {
                    "X" => m.x = value,
                    "Y" => m.y = value,
                    "W" => m.width = value,
                    "H" => m.height = value,
                    "Visible" => {
                        m.visible = value != 0;
                        let bang = if m.visible {
                            "!ShowMeter"
                        } else {
                            "!HideMeter"
                        };
                        ctx.pending.push(Command::Bang(vec![bang.into(), name]));
                        return Ok(());
                    }
                    _ => return Ok(()),
                }
                ctx.pending.push(Command::Bang(vec![
                    "!SetOption".into(),
                    name,
                    key,
                    value.to_string(),
                ]));
                Ok(())
            })?,
        )?;
        globals.set(
            "__option",
            lua.create_function(
                |lua, (name, key, default, replace): (String, String, String, bool)| {
                    let ctx = lua.app_data_ref::<Context>().unwrap();
                    let Some(sections) = &ctx.snapshot.sections else {
                        return Ok(default);
                    };
                    let Some(raw) = sections.get(&name) else {
                        return Ok(default);
                    };
                    let values = super::styled_meter_options(&name, raw, &ctx.variables, |s| {
                        sections.get(s)
                    });
                    let mut result = values.get(&key).cloned().unwrap_or(default);
                    if replace {
                        let mut start = 0;
                        while let Some(pos) = result[start..].find('[').map(|p| start + p) {
                            let Some(end) = result[pos + 1..].find(']').map(|p| pos + 1 + p) else {
                                break;
                            };
                            if let Some(measure) = ctx
                                .snapshot
                                .measures
                                .get(&result[pos + 1..end].to_ascii_lowercase())
                            {
                                let value = &measure.text;
                                result.replace_range(pos..=end, value);
                                start = pos + value.len();
                            } else {
                                start = end + 1;
                            }
                        }
                    }
                    Ok(result)
                },
            )?,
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

    fn context(&self, variables: &Options, snapshot: Snapshot) {
        let mut host = self.lua.app_data_mut::<Context>().unwrap();
        host.variables.clone_from(variables);
        host.snapshot = snapshot;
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
        snapshot: Snapshot,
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
        values: Snapshot,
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

pub(super) fn snapshot(skin: &Skin, tick: u64) -> Snapshot {
    let mut rect = windows_sys::Win32::Foundation::RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    if !skin.window.is_null() {
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect(skin.window, &mut rect)
        };
    }
    Snapshot {
        measures: skin
            .measures
            .iter()
            .map(|m| {
                let mut text = String::new();
                m.write_text(&mut text, tick, 0);
                (
                    m.name.clone(),
                    MeasureView {
                        number: m.number(tick),
                        min: m.min,
                        max: m.max,
                        string_measure: m.text_value().is_some(),
                        substitutions: m.substitutions.clone(),
                        text,
                    },
                )
            })
            .collect(),
        meters: skin
            .meters
            .iter()
            .map(|m| {
                let (align, vertical) = match m.kind {
                    super::MeterKind::Text {
                        align, vertical, ..
                    } => (align, vertical),
                    _ => (super::TextAlign::Left, super::VerticalAlign::Top),
                };
                (
                    m.name.clone(),
                    MeterView {
                        x: m.x,
                        y: m.y,
                        width: m.width,
                        height: m.height,
                        visible: m.visible,
                        container: m.container.clone(),
                        align,
                        vertical,
                    },
                )
            })
            .collect(),
        sections: skin
            .script_templates
            .as_ref()
            .map(|cache| Rc::clone(&cache.sections)),
        window: [rect.left, rect.top, skin.width, skin.height],
    }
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
    sections: Rc<HashMap<String, Options>>,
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
                .collect::<HashMap<_, _>>()
                .into(),
            names: names.clone(),
            accurate,
            fonts,
            dirty: HashSet::new(),
        }
    }
}

impl Skin {
    fn ensure_option_table(&mut self) {
        if self.script_templates.is_none() {
            let root = self.variables.get("skinspath").map(Path::new);
            if let Ok((sections, _, _, _)) = super::ini::read_with_variables(
                &self.source_path,
                root,
                self.variables.as_ref().clone(),
            ) {
                let names = self
                    .measures
                    .iter()
                    .enumerate()
                    .map(|(i, m)| (m.name.clone(), i))
                    .collect();
                let accurate = sections
                    .iter()
                    .find(|s| s.name == "rainmeter")
                    .and_then(|s| s.options.get("accuratetext"))
                    .is_some_and(|s| s == "1");
                self.script_templates = Some(Templates::new(
                    &self.source_path,
                    &sections,
                    &names,
                    accurate,
                    self.variables.get("@").map(|r| Path::new(r).join("Fonts")),
                ));
            }
        }
    }

    pub(super) fn remember_option(&mut self, name: &str, key: &str, value: String) {
        if let Some(cache) = &mut self.script_templates
            && let Some(opts) = Rc::make_mut(&mut cache.sections).get_mut(name)
        {
            opts.insert(key.to_owned(), value);
        }
    }
    pub(super) fn script_variable_changed(&mut self, _: &str) {
        self.ensure_option_table();
        if let Some(cache) = &mut self.script_templates {
            for (name, options) in cache.sections.iter() {
                if options.contains_key("meter")
                    && super::option(options, "dynamicvariables", "0") == "1"
                {
                    cache.dirty.insert(name.clone());
                }
            }
        }
    }

    pub(super) fn script_option_changed(&mut self, name: &str, key: &str, value: &str) -> bool {
        self.ensure_option_table();
        let Some(cache) = &mut self.script_templates else {
            return false;
        };
        let name = name.to_ascii_lowercase();
        let key = key.to_ascii_lowercase();
        let Some(section) = Rc::make_mut(&mut cache.sections).get_mut(&name) else {
            return false;
        };
        if let Some(host) = &self.plugins {
            host.set_option(&name, &key, value);
        }
        if name == "rainmeter" && key.starts_with("context") {
            if value.is_empty() {
                section.remove(&key);
            } else {
                section.insert(key, value.to_owned());
            }
            self.menu = super::menu_entries(&super::expand_options(section, &self.variables));
            return true;
        }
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
            match formula::Expression::calc(
                &expand_variables(value, &self.variables, 0),
                &cache.names,
                section,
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
            match key.as_str() {
                "disabled" => {
                    self.measures[index].disabled = parse_number(value).unwrap_or(0.) != 0.
                }
                "paused" => self.measures[index].paused = parse_number(value).unwrap_or(0.) != 0.,
                "updatedivider" => {
                    self.measures[index].divider = parse_number(value).unwrap_or(1.) as i32
                }
                "minvalue" => self.measures[index].min = parse_number(value).unwrap_or(0.),
                "maxvalue" => {
                    self.measures[index].max = parse_number(value).unwrap_or(1.);
                    self.measures[index].max_explicit = !value.is_empty();
                }
                "invertmeasure" => {
                    self.measures[index].invert = parse_number(value).unwrap_or(0.) != 0.
                }
                "onupdateaction" => self.measures[index].on_update = value.to_owned(),
                _ => {}
            }
            if value.is_empty() {
                section.remove(&key);
            } else {
                section.insert(key.clone(), value.to_owned());
            }
            if let super::MeasureKind::Script(lua) = &mut self.measures[index].kind {
                if value.is_empty() {
                    lua.options.remove(&key);
                } else {
                    lua.options.insert(key, value.to_owned());
                }
                return true;
            }
            if let super::MeasureKind::Plugin { instance, .. } = &mut self.measures[index].kind {
                if let Some(plugin) = instance {
                    plugin.options_changed();
                }
                return true;
            }
            if matches!(
                key.as_str(),
                "disabled"
                    | "paused"
                    | "updatedivider"
                    | "minvalue"
                    | "maxvalue"
                    | "invertmeasure"
                    | "onupdateaction"
            ) {
                return true;
            }
            let expanded = super::expand_options(section, &self.variables);
            match super::parse_measure(&name, &expanded, &cache.names, &self.folder) {
                Ok(next) => self.measures[index] = next,
                Err(error) => eprintln!("[{name}] !SetOption: {error}"),
            }
            return true;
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
                local numeric=SKIN:GetMeasure("Numeric")
                assert(numeric:GetMinValue() == 5 and numeric:GetMaxValue() == 45)
                assert(numeric:GetValueRange() == 40 and numeric:GetRelativeValue() == 0.375)
                assert(numeric:GetStringValue(0,2,2) == "10.00")
                assert(numeric:GetStringValue(0,1,1,true) == "37.5")
                assert(numeric:GetNumberOption("MinValue") == 5)
                assert(SELF:GetOption("Joined") == "value=ok" and SELF:GetOption("Joined","",false) == "value=[Data]")
                label=SKIN:GetMeter("Label")
                assert(label and label:GetW() > 0 and not SKIN:GetMeter("Missing"))
                assert(label:GetY(true) == 100 and label:GetY() == 80)
                label:Hide()
                assert(label:GetW() == 0 and label:GetH() == 0)
                label:Show()
                assert(label:GetH() == 20)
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
            [Script]\nMeasure=Script\nScriptFile={}\nStart=5\nStep=2\nJoined=value=[Data]\n[Numeric]\nMeasure=Calc\nFormula=20\nMinValue=5\nMaxValue=45\n\
            [Large]\nW=72\n[Label]\nMeter=String\nStringAlign=LeftBottom\nY=100\nH=20\nText=uninitialized",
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
