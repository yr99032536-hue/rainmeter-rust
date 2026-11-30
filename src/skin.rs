use crate::{
    gallery_measures::{WebMeasure, is_http_url, windows_version},
    image::{Image, ImageEffects},
    plugins::{PluginHost, PluginMeasure},
    settings_watch::FileStamp,
    shape::Paint,
};
use std::{
    collections::HashMap,
    fmt::Write,
    path::{Path, PathBuf},
};
use windows_sys::Win32::Foundation::{HWND, RECT, SYSTEMTIME};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN, SPI_GETWORKAREA, SystemParametersInfoW,
};

mod actions;
mod clock;
mod formula;
mod ini;
mod profile;

pub use profile::{Profile, Selection};

type Color = [u8; 4];
type Options = HashMap<String, String>;

const TRANSPARENT: Color = [0, 0, 0, 0];

pub struct Skin {
    pub width: i32,
    pub height: i32,
    pub interval_ms: u32,
    dynamic_window_size: bool,
    pub background: Color,
    pub meters: Vec<Meter>,
    measures: Vec<Measure>,
    plugin_config: Option<PluginConfig>,
    plugins: Option<PluginHost>,
    plugin_options: Vec<(String, Options)>,
    refresh: String,
    pub folder: PathBuf,
    pub groups: Vec<String>,
    pub drag_groups: Vec<String>,
    pub settings_files: HashMap<PathBuf, Option<crate::settings_watch::FileStamp>>,
    mouse: MouseActions,
    tooltip: Option<Tooltip>,
    pub menu: Vec<MenuEntry>,
    variables: Options,
    binding_buffer: String,
    window: HWND,
}

#[derive(Default)]
pub struct SkinChanges {
    pub drawing_changed: bool,
    pub opacity: Option<u8>,
    pub effects: Vec<SkinEffect>,
}

pub enum SkinEffect {
    Open(String),
    Menu(bool),
    GroupFade(String),
    Show,
    ZPosition(i32),
    Refresh(Option<String>),
    RefreshGroup(String),
    Update,
    Deactivate(Option<String>),
    Activate(String, Option<String>),
    WriteKey(Vec<String>),
}

pub struct MenuEntry {
    pub title: String,
    pub action: String,
}

#[derive(Clone, Copy, Debug)]
pub enum MouseAction {
    Left,
    Double,
    Right,
    Middle,
    Enter,
    Leave,
    WheelUp,
    WheelDown,
}

#[derive(Default)]
struct MouseActions {
    actions: [String; 8],
    hand: Option<bool>,
}

impl MouseActions {
    fn read(options: &Options) -> Self {
        Self {
            actions: [
                "leftmouseupaction",
                "leftmousedoubleclickaction",
                "rightmouseupaction",
                "middlemouseupaction",
                "mouseoveraction",
                "mouseleaveaction",
                "mousescrollupaction",
                "mousescrolldownaction",
            ]
            .map(|name| {
                let key = if name == "leftmouseupaction" && !options.contains_key(name) {
                    "buttoncommand"
                } else {
                    name
                };
                option(options, key, "").to_owned()
            }),
            hand: options.get("mouseactioncursor").map(|option| option != "0"),
        }
    }

    fn get(&self, event: MouseAction) -> Option<&str> {
        let action = self.actions[event as usize].as_str();
        (!action.is_empty()).then_some(action)
    }
}

struct Tooltip {
    title: Vec<TextPiece>,
    text: Vec<TextPiece>,
}

impl Tooltip {
    fn read(options: &Options, measures: &HashMap<String, usize>) -> Result<Option<Self>, String> {
        let title = option(options, "tooltiptitle", "");
        let text = option(options, "tooltiptext", "");
        if option(options, "tooltiphidden", "0") == "1" || (title.is_empty() && text.is_empty()) {
            return Ok(None);
        }
        let newlines = HashMap::from([("crlf".to_owned(), "\r\n".to_owned())]);
        let compile = |template| {
            compile_text_mode(
                &expand_variables(template, &newlines, 0),
                options,
                measures,
                true,
            )
        };
        Ok(Some(Self {
            title: compile(title)?,
            text: compile(text)?,
        }))
    }
}

struct PluginConfig {
    path: PathBuf,
    name: String,
    sections: HashMap<String, Options>,
    variables: Options,
}

pub struct Meter {
    pub name: String,
    pub x: i32,
    pub y: i32,
    position: [MeterPosition; 2],
    pub width: i32,
    pub height: i32,
    pub kind: MeterKind,
    pub visible: bool,
    hidden: Option<Vec<TextPiece>>,
    pub container: Option<String>,
    mouse: MouseActions,
    tooltip: Option<Tooltip>,
    binding: Binding,
}

#[derive(Clone, Copy)]
enum MeterPosition {
    Absolute(i32),
    Relative(i32),
    After(i32),
}

impl MeterPosition {
    fn resolve(self, previous: i32, extent: i32) -> i32 {
        match self {
            Self::Absolute(value) => value,
            Self::Relative(value) => previous.saturating_add(value),
            Self::After(value) => previous.saturating_add(extent).saturating_add(value),
        }
    }
}

impl Meter {
    fn update(
        &mut self,
        measures: &[Measure],
        tick: u64,
        text_buffer: &mut String,
        reload_image: bool,
    ) -> bool {
        let old_visibility = self.visible;
        if let Some(hidden) = &self.hidden {
            write_pieces(text_buffer, hidden, measures, tick, 10);
            self.visible = !meter_hidden(text_buffer);
        }
        let binding_changed = self.update_binding(measures, tick, text_buffer, reload_image);
        old_visibility != self.visible || binding_changed
    }

    pub fn left(&self) -> i32 {
        let offset = match &self.kind {
            MeterKind::Text {
                align: TextAlign::Center,
                ..
            } => self.width / 2,
            MeterKind::Text {
                align: TextAlign::Right,
                ..
            } => self.width,
            _ => 0,
        };
        self.x.saturating_sub(offset)
    }

    pub fn bounds(&self) -> RECT {
        let left = self.left();
        RECT {
            left,
            top: self.y,
            right: left.saturating_add(self.width),
            bottom: self.y.saturating_add(self.height),
        }
    }

    pub fn geometry_bounds(&self) -> RECT {
        if let MeterKind::Shape {
            rectangle: [x, y, width, height],
            ..
        } = self.kind
        {
            let left = self.x.saturating_add(x);
            let top = self.y.saturating_add(y);
            return RECT {
                left,
                top,
                right: left.saturating_add(width),
                bottom: top.saturating_add(height),
            };
        }
        self.bounds()
    }

    fn update_binding(
        &mut self,
        measures: &[Measure],
        tick: u64,
        text_buffer: &mut String,
        reload_image: bool,
    ) -> bool {
        match (&mut self.binding, &mut self.kind) {
            (
                Binding::Text {
                    pieces,
                    decimals,
                    inline_rules,
                },
                MeterKind::Text {
                    text,
                    color,
                    inline,
                    size,
                    face,
                    bold,
                    italic,
                    auto_width,
                    auto_height,
                    accurate_font,
                    ..
                },
            ) => {
                write_pieces(text_buffer, pieces, measures, tick, *decimals);
                let styled = if inline_rules.is_empty() {
                    false
                } else {
                    let next = inline_ranges(text_buffer, inline_rules, measures, tick);
                    let changed = *inline != next;
                    *inline = next;
                    changed
                };
                if text == text_buffer && !styled {
                    return false;
                }
                std::mem::swap(text, text_buffer);
                if *auto_width || *auto_height {
                    let (width, height) = accurate_font
                        .as_ref()
                        .and_then(|font| font.extent(text, inline).ok())
                        .unwrap_or_else(|| {
                            crate::desktop::text_extent(text, *size, face, *bold, *italic)
                        });
                    if *auto_width {
                        self.width = width;
                    }
                    if *auto_height {
                        self.height = height;
                    }
                }
                self.visible && color[3] != 0
            }
            (
                Binding::Bar(index),
                MeterKind::Bar {
                    fraction,
                    horizontal,
                    color,
                    ..
                },
            ) => {
                let previous = *fraction;
                *fraction = measures[*index].fraction(tick);
                let length = if *horizontal { self.width } else { self.height };
                self.visible
                    && color[3] != 0
                    && bar_extent(length, previous) != bar_extent(length, *fraction)
            }
            (
                Binding::Image {
                    pieces,
                    folder,
                    path,
                    stamp,
                },
                MeterKind::Image { image, tint, .. },
            ) => {
                write_pieces(text_buffer, pieces, measures, tick, 0);
                let wanted = image_path(folder, text_buffer);
                let version = wanted.as_deref().and_then(FileStamp::read);
                if !reload_image && *path == wanted && *stamp == version {
                    return false;
                }
                let next = wanted
                    .as_deref()
                    .and_then(|wanted| Image::load(wanted).ok());
                let changed = self.visible && tint[3] != 0 && (image.is_some() || next.is_some());
                *stamp = if next.is_some() { version } else { None };
                *image = next;
                *path = wanted;
                changed
            }
            _ => false,
        }
    }
}

pub enum MeterKind {
    Text {
        text: String,
        size: f64,
        color: Color,
        clip: bool,
        auto_width: bool,
        auto_height: bool,
        antialias: bool,
        inline: Vec<InlineRange>,
        accurate_font: Option<crate::accurate_text::AccurateFont>,
        face: String,
        bold: bool,
        italic: bool,
        align: TextAlign,
        background: Color,
    },
    Box {
        color: Color,
    },
    Image {
        image: Option<Image>,
        tint: Color,
        background: Color,
        frame: Option<[i32; 4]>,
        effects: ImageEffects,
    },
    Shape {
        rectangle: [i32; 4],
        radius: f32,
        fill: Paint,
        stroke: Option<(Paint, f32)>,
    },
    Bar {
        fraction: f64,
        color: Color,
        background: Color,
        horizontal: bool,
        flip: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextAlign {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum InlineStyle {
    Size(f64),
    Color(Color),
}

#[derive(Clone, Debug, PartialEq)]
pub struct InlineRange {
    pub range: std::ops::Range<usize>,
    pub style: InlineStyle,
}

struct InlineRule {
    pattern: Vec<TextPiece>,
    style: InlineStyle,
}

struct Section {
    name: String,
    options: Options,
}

enum MeasureKind {
    Number(f64),
    Counter,
    Time {
        format: String,
        value: String,
    },
    Text(String),
    SystemVersion(&'static str, f64),
    WebParser(Box<WebMeasure>),
    MediaKey,
    Plugin {
        name: String,
        instance: Option<Box<PluginMeasure>>,
        value: f64,
        text: Option<String>,
    },
}

struct Measure {
    name: String,
    kind: MeasureKind,
    min: f64,
    max: f64,
    max_explicit: bool,
    invert: bool,
    disabled: bool,
    divider: i32,
    substitutions: Vec<(String, String)>,
    action: Option<MeasureAction>,
}

struct MeasureAction {
    predicate: MeasurePredicate,
    positive: String,
    negative: String,
    previous: Option<bool>,
}

enum MeasurePredicate {
    Matches(regex::Regex),
    Below(f64),
}

enum Binding {
    Static,
    Text {
        pieces: Vec<TextPiece>,
        decimals: usize,
        inline_rules: Vec<InlineRule>,
    },
    Bar(usize),
    Image {
        pieces: Vec<TextPiece>,
        folder: PathBuf,
        path: Option<PathBuf>,
        stamp: Option<FileStamp>,
    },
}

enum TextPiece {
    Literal(String),
    Measure(usize),
}

impl Skin {
    pub fn load_selected(
        selection: &Selection,
        skins_root: Option<&Path>,
    ) -> Result<(Self, Vec<String>), String> {
        let path = &selection.path;
        let (sections, mut variables, mut warnings, settings_files) =
            ini::read(path, skins_root).map_err(|error| format!("{}: {error}", path.display()))?;
        display_variables(&mut variables, selection);
        if let Some(settings) = &selection.settings_dir {
            variables.insert(
                "settingspath".into(),
                settings.join("").to_string_lossy().into_owned(),
            );
        }
        if let Some(program) = &selection.program_dir {
            variables.insert(
                "programpath".into(),
                program.join("").to_string_lossy().into_owned(),
            );
        }
        if let Some(resources) = variables.get("@") {
            crate::desktop::load_private_fonts(Path::new(resources));
        }
        let mut skin = Self::from_sections(&sections, &variables, path, &mut warnings)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        skin.settings_files = settings_files;
        Ok((skin, warnings))
    }

    #[cfg(test)]
    pub(crate) fn from_ini(source: &str) -> Result<Self, String> {
        let (sections, variables, _, _) = ini::read_source(source)?;
        Self::from_sections(
            &sections,
            &variables,
            Path::new("Fixture.ini"),
            &mut Vec::new(),
        )
    }

    fn from_sections(
        sections: &[Section],
        variables: &Options,
        path: &Path,
        warnings: &mut Vec<String>,
    ) -> Result<Self, String> {
        let options_by_section: HashMap<_, _> = sections
            .iter()
            .map(|section| (section.name.as_str(), &section.options))
            .collect();
        let settings = expand_options(
            options_by_section
                .get("rainmeter")
                .copied()
                .unwrap_or(&Options::new()),
            variables,
        );
        let interval_ms = match option(&settings, "update", "1000").parse::<i32>() {
            Ok(-1) => 0,
            Ok(value) if value > 0 => value as u32,
            _ => return Err("[Rainmeter] Update must be positive or -1".into()),
        };
        let background = if option(&settings, "backgroundmode", "0") == "2" {
            color_option(&settings, "solidcolor", TRANSPARENT)?
        } else {
            TRANSPARENT
        };

        let mut measures = Vec::new();
        let mut plugin_options = Vec::new();
        let mut measure_names = HashMap::new();
        for section in sections {
            if !section.options.contains_key("measure") {
                continue;
            }
            let options = expand_options(&section.options, variables);
            let measure = parse_measure(&section.name, &options)
                .map_err(|error| format!("[{}] {error}", section.name))?;
            if matches!(measure.kind, MeasureKind::Plugin { .. }) {
                plugin_options.push((section.name.clone(), options));
            }
            measure_names.insert(section.name.clone(), measures.len());
            measures.push(measure);
        }

        let accurate_text = option(&settings, "accuratetext", "0") == "1";
        let private_fonts = variables.get("@").map(|root| Path::new(root).join("Fonts"));
        let mut meters = Vec::new();
        for section in sections {
            if !section.options.contains_key("meter") {
                continue;
            }
            let options = expand_options(&section.options, variables);
            let mut styled = Options::new();
            for style in option(&options, "meterstyle", "").split('|') {
                if let Some(style) =
                    options_by_section.get(style.trim().to_ascii_lowercase().as_str())
                {
                    styled.extend(expand_options(style, variables));
                }
            }
            styled.extend(options);
            for value in styled.values_mut() {
                *value = replace_current_section(value, &section.name);
            }
            if option(&styled, "meter", "").eq_ignore_ascii_case("text") {
                warnings.push(format!("[{}] invalid Meter=Text is ignored", section.name));
                continue;
            }
            let meter = parse_meter(
                &section.name,
                &styled,
                &measures,
                &measure_names,
                path,
                (accurate_text, private_fonts.as_deref()),
                warnings,
            )
            .map_err(|error| format!("[{}] {error}", section.name))?;
            meters.push(meter);
        }
        if !meters.iter().any(|meter| meter.visible) {
            return Err("skin has no visible supported meters".into());
        }

        let mut skin = Self {
            width: 1,
            height: 1,
            interval_ms,
            dynamic_window_size: option(&settings, "dynamicwindowsize", "0") == "1",
            background,
            meters,
            plugin_config: measures
                .iter()
                .any(|measure| matches!(measure.kind, MeasureKind::Plugin { .. }))
                .then(|| PluginConfig {
                    path: path.to_path_buf(),
                    name: option(variables, "currentconfig", "").into(),
                    sections: sections
                        .iter()
                        .map(|section| (section.name.clone(), section.options.clone()))
                        .collect(),
                    variables: variables.clone(),
                }),
            measures,
            plugins: None,
            plugin_options,
            refresh: option(&settings, "onrefreshaction", "").into(),
            groups: groups(&settings, "group"),
            drag_groups: groups(&settings, "draggroup"),
            settings_files: HashMap::new(),
            mouse: MouseActions::read(&settings),
            tooltip: Tooltip::read(&settings, &measure_names)?,
            menu: menu_entries(&settings),
            variables: variables.clone(),
            folder: path
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .to_path_buf(),
            binding_buffer: String::new(),
            window: std::ptr::null_mut(),
        };
        skin.update(0, &clock::local());
        skin.layout_meters();
        Ok(skin)
    }

    pub fn layout(&mut self) {
        if self.dynamic_window_size {
            self.layout_meters();
        }
    }

    fn layout_meters(&mut self) {
        let mut previous = [0i32; 4];
        let mut width = 1;
        let mut height = 1;
        for meter in self
            .meters
            .iter_mut()
            .filter(|meter| meter.container.is_none())
        {
            meter.x = meter.position[0].resolve(previous[0], previous[2]);
            meter.y = meter.position[1].resolve(previous[1], previous[3]);
            let bounds = meter.bounds();
            let meter_width = if meter.visible { meter.width } else { 0 };
            let meter_height = if meter.visible { meter.height } else { 0 };
            width = width.max(bounds.left.saturating_add(meter_width));
            height = height.max(bounds.top.saturating_add(meter_height));
            previous = [bounds.left, bounds.top, meter_width, meter_height];
        }
        if self.meters.iter().any(|meter| meter.container.is_some()) {
            let mut containers = HashMap::new();
            for meter in self.meters.iter().filter(|meter| meter.container.is_none()) {
                containers.insert(meter.name.clone(), [0, 0, meter.width, meter.height]);
            }
            for meter in self
                .meters
                .iter_mut()
                .filter(|meter| meter.container.is_some())
            {
                if let Some(previous) = meter
                    .container
                    .as_ref()
                    .and_then(|name| containers.get_mut(name))
                {
                    meter.x = meter.position[0].resolve(previous[0], previous[2]);
                    meter.y = meter.position[1].resolve(previous[1], previous[3]);
                    *previous = [
                        meter.left(),
                        meter.y,
                        if meter.visible { meter.width } else { 0 },
                        if meter.visible { meter.height } else { 0 },
                    ];
                }
            }
        }
        self.width = width;
        self.height = height;
    }

    pub fn initialize_plugins(&mut self, window: HWND, dirs: &[PathBuf]) -> Result<(), String> {
        self.window = window;
        let Some(config) = self.plugin_config.take() else {
            return Ok(());
        };
        let host = PluginHost::new(
            &config.path,
            &config.name,
            config.sections,
            config.variables,
            dirs.to_vec(),
        )?;
        host.set_window(window);
        for measure in &mut self.measures {
            if let MeasureKind::Plugin { name, instance, .. } = &mut measure.kind {
                let Some(plugin) = host.load(name, &measure.name, 0.0).map_err(|error| {
                    format!("{} [{}] {error}", config.path.display(), measure.name)
                })? else {
                    continue;
                };
                measure.max = configured_plugin_max(
                    measure.max_explicit.then_some(measure.max),
                    plugin.max(),
                );
                *instance = Some(Box::new(plugin));
            }
        }
        self.plugins = Some(host);
        Ok(())
    }

    pub fn reuse_plugins_from(&mut self, current: &mut Skin) -> bool {
        if self.plugin_options != current.plugin_options {
            return false;
        }
        self.window = current.window;
        self.plugin_config = None;
        self.plugins = current.plugins.take();
        let mut existing = current
            .measures
            .iter_mut()
            .filter(|measure| matches!(measure.kind, MeasureKind::Plugin { .. }));
        for measure in &mut self.measures {
            if matches!(measure.kind, MeasureKind::Plugin { .. })
                && let Some(old) = existing.next()
            {
                std::mem::swap(&mut measure.kind, &mut old.kind);
                measure.max = old.max;
            }
        }
        true
    }

    pub fn finalize_plugins(&mut self) {
        for measure in &mut self.measures {
            if let MeasureKind::Plugin { instance, .. } = &mut measure.kind {
                instance.take();
            }
        }
        self.plugins.take();
    }

    pub fn refresh_actions(&mut self) -> SkinChanges {
        self.apply_actions(&self.refresh.clone(), 0)
    }

    pub fn hit_meter(&self, x: i32, y: i32, predicate: impl Fn(&Meter) -> bool) -> Option<usize> {
        self.meters
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, meter)| {
                if !meter.visible || !predicate(meter) {
                    return None;
                }
                let container = meter
                    .container
                    .as_deref()
                    .and_then(|name| self.meters.iter().find(|candidate| candidate.name == name));
                let in_rect = |bounds: RECT, x, y| {
                    x >= bounds.left && x < bounds.right && y >= bounds.top && y < bounds.bottom
                };
                if container
                    .is_some_and(|clip| !clip.visible || !in_rect(clip.geometry_bounds(), x, y))
                {
                    return None;
                }
                let local_x = x.saturating_sub(container.map_or(0, Meter::left));
                let local_y = y.saturating_sub(container.map_or(0, |meter| meter.y));
                in_rect(meter.geometry_bounds(), local_x, local_y).then_some(index)
            })
    }

    pub fn tooltip_at(&self, x: i32, y: i32, tick: u64) -> Option<(String, String)> {
        let data = self
            .hit_meter(x, y, |meter| meter.tooltip.is_some())
            .and_then(|index| self.meters[index].tooltip.as_ref())
            .or(self.tooltip.as_ref())?;
        let mut title = String::new();
        let mut text = String::new();
        write_pieces(&mut title, &data.title, &self.measures, tick, 0);
        write_pieces(&mut text, &data.text, &self.measures, tick, 0);
        if title.is_empty() && text.is_empty() {
            return None;
        }
        Some((title, text))
    }

    pub fn mouse_at(&self, event: MouseAction, x: i32, y: i32) -> Option<&str> {
        self.hit_meter(x, y, |meter| meter.mouse.get(event).is_some())
            .and_then(|index| self.meters[index].mouse.get(event))
            .or(self.mouse.get(event))
    }

    pub fn mouse_hand(&self, x: i32, y: i32) -> bool {
        let event = MouseAction::Left;
        let default = self.mouse.hand.unwrap_or(true);
        self.hit_meter(x, y, |meter| {
            meter.mouse.get(event).is_some() || meter.mouse.get(MouseAction::Double).is_some()
        })
        .map_or(
            default
                && (self.mouse.get(event).is_some()
                    || self.mouse.get(MouseAction::Double).is_some()),
            |index| self.meters[index].mouse.hand.unwrap_or(default),
        )
    }

    pub fn hover_target(&self, x: i32, y: i32) -> Option<usize> {
        self.hit_meter(x, y, |meter| {
            meter.mouse.get(MouseAction::Enter).is_some()
                || meter.mouse.get(MouseAction::Leave).is_some()
        })
    }

    pub fn hover_action(&self, index: Option<usize>, event: MouseAction) -> Option<&str> {
        index.map_or_else(
            || self.mouse.get(event),
            |index| self.meters[index].mouse.get(event),
        )
    }

    pub fn apply_actions(&mut self, action: &str, tick: u64) -> SkinChanges {
        let mut changes = SkinChanges::default();
        for action in actions::commands(action) {
            let actions::Command::Bang(command) = action else {
                if let actions::Command::Open(raw) = action
                    && let Some(raw) = self.open_target(raw)
                {
                    changes.effects.push(SkinEffect::Open(raw));
                }
                continue;
            };
            let Some((verb, arguments)) = command.split_first() else {
                continue;
            };
            let command = verb.to_ascii_lowercase();
            match (command.as_str(), arguments) {
                ("!settransparency", [value, ..]) => changes.opacity = value.parse::<u8>().ok(),
                ("!skinmenu", _) => changes.effects.push(SkinEffect::Menu(false)),
                ("!skincustommenu", _) => changes.effects.push(SkinEffect::Menu(true)),
                ("!togglefadegroup", [group, ..]) => {
                    changes.effects.push(SkinEffect::GroupFade(group.clone()))
                }
                ("!show" | "!showfade", []) => changes.effects.push(SkinEffect::Show),
                ("!zpos", [position, ..]) => {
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
                ("!activateconfig", [config, ..]) => changes.effects.push(SkinEffect::Activate(
                    config.clone(),
                    arguments.get(1).cloned(),
                )),
                ("!writekeyvalue", [_, _, _, ..]) => {
                    let mut values = arguments.to_vec();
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
                ("!updatemeter", [name, ..]) => {
                    for meter in &mut self.meters {
                        if name == "*" || meter.name.eq_ignore_ascii_case(name) {
                            changes.drawing_changed |=
                                meter.update(&self.measures, tick, &mut self.binding_buffer, true);
                        }
                    }
                }
                ("!showmeter" | "!hidemeter", [meter, ..]) => {
                    if let Some(meter) = self
                        .meters
                        .iter_mut()
                        .find(|candidate| candidate.name.eq_ignore_ascii_case(meter))
                    {
                        let visible = command == "!showmeter";
                        changes.drawing_changed |= meter.visible != visible;
                        meter.visible = visible;
                        // Rainmeter also overwrites Hidden in the skin's option table.
                        meter.hidden = None;
                    }
                }
                ("!commandmeasure", [measure, value, ..]) => {
                    if let Some(measure) = self
                        .measures
                        .iter_mut()
                        .find(|candidate| candidate.name.eq_ignore_ascii_case(measure))
                    {
                        match &mut measure.kind {
                            MeasureKind::Plugin {
                                instance: Some(plugin),
                                ..
                            } => plugin.execute(value),
                            MeasureKind::MediaKey => crate::desktop::send_media_key(value),
                            MeasureKind::WebParser(web) if value.eq_ignore_ascii_case("Update") => {
                                web.force_update();
                                web.start(tick, self.window);
                            }
                            _ => {}
                        }
                    }
                }
                ("!setoption", [name, key, value, ..]) => {
                    if let Some(meter) = self
                        .meters
                        .iter_mut()
                        .find(|meter| meter.name.eq_ignore_ascii_case(name))
                    {
                        match (&mut meter.kind, key.to_ascii_lowercase().as_str()) {
                            (MeterKind::Text { color, text, .. }, "fontcolor") => {
                                if let Ok(value) = parse_color(value) {
                                    changes.drawing_changed |= meter.visible
                                        && !text.is_empty()
                                        && *color != value
                                        && (color[3] != 0 || value[3] != 0);
                                    *color = value;
                                }
                            }
                            (MeterKind::Image { tint, image, .. }, "imagetint") => {
                                if let Ok(value) = parse_color(value) {
                                    changes.drawing_changed |= meter.visible
                                        && image.is_some()
                                        && *tint != value
                                        && (tint[3] != 0 || value[3] != 0);
                                    *tint = value;
                                }
                            }
                            (MeterKind::Image { tint, image, .. }, "imagealpha") => {
                                if let Ok(alpha) = value.parse::<u8>() {
                                    changes.drawing_changed |=
                                        meter.visible && image.is_some() && tint[3] != alpha;
                                    tint[3] = alpha;
                                }
                            }
                            (MeterKind::Image { image, tint, .. }, "imagename") => {
                                let next = image_path(&self.folder, value)
                                    .as_deref()
                                    .and_then(|path| Image::load(path).ok());
                                changes.drawing_changed |= meter.visible
                                    && tint[3] != 0
                                    && (image.is_some() || next.is_some());
                                *image = next;
                                meter.binding = Binding::Static;
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        if changes.drawing_changed {
            self.layout();
        }
        changes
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

    fn open_target(&self, raw: &str) -> Option<String> {
        let Some(reference) = raw.strip_prefix('[') else {
            return Some(raw.to_owned());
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

    pub fn update(&mut self, tick: u64, local_time: &SYSTEMTIME) -> SkinChanges {
        let mut changes = SkinChanges::default();
        let mut commands = Vec::new();
        for measure in &mut self.measures {
            if let MeasureKind::WebParser(web) = &mut measure.kind
                && let Some(action) = web.poll()
                && !action.is_empty()
            {
                commands.push(action);
            }
            if measure.due(tick) {
                match &mut measure.kind {
                    MeasureKind::Time { format, value } => {
                        *value = clock::format_clock(format, local_time).unwrap_or_default()
                    }
                    MeasureKind::Plugin {
                        instance: Some(plugin),
                        value,
                        text,
                        ..
                    } => (*value, *text) = plugin.update(),
                    MeasureKind::WebParser(web) => web.start(tick, self.window),
                    _ => {}
                }
            }
        }
        self.read_web_references();
        for measure in &mut self.measures {
            if let Some(action) = measure.condition_action(tick) {
                commands.push(action);
            }
        }
        for meter in &mut self.meters {
            changes.drawing_changed |=
                meter.update(&self.measures, tick, &mut self.binding_buffer, false);
        }
        if let Some(plugins) = &self.plugins {
            commands.extend(plugins.drain_commands());
        }
        for command in commands {
            let command_changes = self.apply_actions(&command, tick);
            changes.drawing_changed |= command_changes.drawing_changed;
            changes.opacity = command_changes.opacity.or(changes.opacity);
            changes.effects.extend(command_changes.effects);
        }
        if changes.drawing_changed {
            self.layout();
        }
        changes
    }

    fn read_web_references(&mut self) {
        for child in 0..self.measures.len() {
            let MeasureKind::WebParser(web) = &self.measures[child].kind else {
                continue;
            };
            let Some((parent, index)) = web.reference() else {
                continue;
            };
            let result = self
                .measures
                .iter()
                .find_map(|measure| {
                    if measure.name == parent
                        && let MeasureKind::WebParser(web) = &measure.kind
                    {
                        return Some(web.capture(index));
                    }
                    None
                })
                .unwrap_or_default();
            if web.value() != result {
                let value = result.to_owned();
                if let MeasureKind::WebParser(web) = &mut self.measures[child].kind {
                    web.set_reference_value(value);
                }
            }
        }
    }
}

fn groups(options: &Options, key: &str) -> Vec<String> {
    option(options, key, "")
        .split('|')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_ascii_lowercase)
        .collect()
}

fn menu_entries(options: &Options) -> Vec<MenuEntry> {
    (1..=100)
        .filter_map(|index| {
            let suffix = if index == 1 {
                String::new()
            } else {
                index.to_string()
            };
            let title = options.get(&format!("contexttitle{suffix}"))?;
            let action = option(options, &format!("contextaction{suffix}"), "");
            Some(MenuEntry {
                title: title.clone(),
                action: action.into(),
            })
        })
        .collect()
}

fn replace_current_section(value: &str, section: &str) -> String {
    if let Some(index) = value.to_ascii_lowercase().find("#currentsection#") {
        let (before, token) = value.split_at(index);
        return format!(
            "{before}{section}{}",
            replace_current_section(&token[16..], section)
        );
    }
    value.to_owned()
}

pub(crate) fn bar_extent(length: i32, fraction: f64) -> i32 {
    (f64::from(length) * fraction).round() as i32
}

fn write_pieces(
    text: &mut String,
    pieces: &[TextPiece],
    measures: &[Measure],
    tick: u64,
    decimals: usize,
) {
    text.clear();
    for piece in pieces {
        match piece {
            TextPiece::Literal(literal) => text.push_str(literal),
            TextPiece::Measure(index) => measures[*index].write_text(text, tick, decimals),
        }
    }
}

fn display_variables(variables: &mut Options, selection: &Selection) {
    // SAFETY: SystemParametersInfoW writes a RECT through the supplied pointer.
    let (width, height, work) = unsafe {
        let width = GetSystemMetrics(SM_CXSCREEN);
        let height = GetSystemMetrics(SM_CYSCREEN);
        let mut work = RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        };
        SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut work as *mut RECT).cast(), 0);
        (width, height, work)
    };
    variables.extend(
        [
            ("screenareawidth", width),
            ("screenareaheight", height),
            ("workareawidth", work.right - work.left),
            ("workareaheight", work.bottom - work.top),
            ("currentconfigx", selection.x),
            ("currentconfigy", selection.y),
        ]
        .into_iter()
        .map(|(key, value)| (key.into(), value.to_string())),
    );
}

impl Measure {
    fn condition_action(&mut self, tick: u64) -> Option<String> {
        if self.disabled {
            return None;
        }
        let action = self.action.as_ref()?;
        let passes = match &action.predicate {
            MeasurePredicate::Below(threshold) => self.number(tick) < *threshold,
            MeasurePredicate::Matches(regex) => {
                let mut value = String::new();
                self.write_text(&mut value, tick, 0);
                regex.is_match(&value)
            }
        };
        let action = self.action.as_mut()?;
        if action.previous.replace(passes) == Some(passes) {
            return None;
        }
        let command = if passes {
            &action.positive
        } else {
            &action.negative
        };
        (!command.is_empty()).then(|| command.clone())
    }

    fn due(&self, tick: u64) -> bool {
        !self.disabled
            && (tick <= 1 || self.divider > 0 && (tick - 1).is_multiple_of(self.divider as u64))
    }

    fn number(&self, tick: u64) -> f64 {
        let value = match self.kind {
            MeasureKind::Number(value) => value,
            MeasureKind::Counter => tick as f64,
            MeasureKind::Plugin { value, .. } => value,
            MeasureKind::SystemVersion(_, value) => value,
            _ => 0.0,
        };
        if self.invert {
            self.max - value + self.min
        } else {
            value
        }
    }

    fn fraction(&self, tick: u64) -> f64 {
        if self.max <= self.min {
            return 0.0;
        }
        ((self.number(tick) - self.min) / (self.max - self.min)).clamp(0.0, 1.0)
    }

    fn write_text(&self, output: &mut String, tick: u64, decimals: usize) {
        let start = output.len();
        match &self.kind {
            MeasureKind::Text(text)
            | MeasureKind::Time { value: text, .. }
            | MeasureKind::Plugin {
                text: Some(text), ..
            } => output.push_str(text),
            MeasureKind::SystemVersion(text, _) => output.push_str(text),
            MeasureKind::WebParser(web) => output.push_str(web.value()),
            _ => {
                let _ = write!(output, "{:.*}", decimals, self.number(tick));
            }
        }
        for (from, to) in &self.substitutions {
            let value = &output[start..];
            if from.is_empty() {
                if value.is_empty() {
                    output.push_str(to);
                }
            } else if value.contains(from) {
                let replaced = value.replace(from, to);
                output.truncate(start);
                output.push_str(&replaced);
            }
        }
    }
}

fn decode_ini(bytes: &[u8]) -> Result<String, String> {
    let (data, little_endian) = if let Some(data) = bytes.strip_prefix(&[0xff, 0xfe]) {
        (data, true)
    } else if let Some(data) = bytes.strip_prefix(&[0xfe, 0xff]) {
        (data, false)
    } else {
        return std::str::from_utf8(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes))
            .map(str::to_owned)
            .map_err(|_| "expected UTF-8 or UTF-16 with a BOM".into());
    };
    let (pairs, remainder) = data.as_chunks::<2>();
    if !remainder.is_empty() {
        return Err("incomplete UTF-16 code unit".into());
    }
    let units: Vec<_> = pairs
        .iter()
        .map(|&bytes| {
            if little_endian {
                u16::from_le_bytes(bytes)
            } else {
                u16::from_be_bytes(bytes)
            }
        })
        .collect();
    String::from_utf16(&units).map_err(|_| "invalid UTF-16".into())
}

fn option<'a>(options: &'a Options, key: &str, default: &'a str) -> &'a str {
    options.get(key).map_or(default, String::as_str)
}

fn expand_options(options: &Options, variables: &Options) -> Options {
    options
        .iter()
        .map(|(key, value)| (key.clone(), expand_variables(value, variables, 0)))
        .collect()
}

fn expand_variables(source: &str, variables: &Options, depth: usize) -> String {
    if depth == 8 || !source.contains('#') {
        return source.to_owned();
    }
    let mut output = String::with_capacity(source.len());
    let mut remaining = source;
    while let Some((literal, after_start)) = remaining.split_once('#') {
        output.push_str(literal);
        let Some((name, after_end)) = after_start.split_once('#') else {
            output.push('#');
            remaining = after_start;
            break;
        };
        if let Some(value) = variables.get(&name.to_ascii_lowercase()) {
            output.push_str(&expand_variables(value, variables, depth + 1));
        } else {
            output.push('#');
            output.push_str(name);
            output.push('#');
        }
        remaining = after_end;
    }
    output.push_str(remaining);
    output
}

fn color_option(options: &Options, key: &str, default: Color) -> Result<Color, String> {
    options
        .get(key)
        .filter(|value| !value.is_empty())
        .map_or(Ok(default), |value| parse_color(value))
}

fn parse_color(value: &str) -> Result<Color, String> {
    let mut color = [255, 255, 255, 255];
    if value.contains(',') {
        for (destination, channel) in color.iter_mut().zip(value.split(',').map(str::trim)) {
            if !channel.is_empty() {
                *destination = parse_number(channel).unwrap_or(0.0).clamp(0.0, 255.0) as u8;
            }
        }
    } else {
        let hex = value.trim_start_matches("0x").trim_start_matches('#');
        if hex.len() >= 6 {
            for (channel, pair) in color.iter_mut().zip(hex.as_bytes().as_chunks::<2>().0) {
                let Some(parsed) = std::str::from_utf8(pair)
                    .ok()
                    .and_then(|pair| u8::from_str_radix(pair, 16).ok())
                else {
                    break;
                };
                *channel = parsed;
            }
        }
    }
    Ok(color)
}

pub(crate) fn parse_number(value: &str) -> Result<f64, String> {
    formula::number(value)
}

fn parse_measure(name: &str, options: &Options) -> Result<Measure, String> {
    let divider = integer_option(options, "updatedivider", 1)?;
    let kind = match option(options, "measure", "").to_ascii_lowercase().as_str() {
        "calc" => {
            let formula = option(options, "formula", "0");
            if formula.eq_ignore_ascii_case("counter") {
                MeasureKind::Counter
            } else {
                MeasureKind::Number(parse_number(formula)?)
            }
        }
        "time" => {
            let format = option(options, "format", "%H:%M:%S").to_owned();
            let value = clock::format_clock(&format, &clock::local())?;
            MeasureKind::Time { format, value }
        }
        // MediaKey sends commands on ExecuteBang. Its sampled numeric value is zero.
        "mediakey" => MeasureKind::MediaKey,
        "plugin" => MeasureKind::Plugin {
            name: options
                .get("plugin")
                .filter(|name| !name.is_empty())
                .ok_or("Plugin name is empty")?
                .clone(),
            instance: None,
            value: 0.0,
            text: None,
        },
        "string" => MeasureKind::Text(option(options, "string", "").to_owned()),
        "sysinfo" if option(options, "sysinfotype", "").eq_ignore_ascii_case("os_version") => {
            let (text, number) = windows_version()?;
            MeasureKind::SystemVersion(text, number)
        }
        "webparser" => {
            let rate = u64::from(integer_option(options, "updaterate", 600)?.max(1) as u32)
                * u64::from(divider.max(1) as u32);
            let index = usize::try_from(integer_option(options, "stringindex", 0)?)
                .map_err(|_| "WebParser StringIndex must be nonnegative")?;
            MeasureKind::WebParser(Box::new(WebMeasure::parse(
                option(options, "url", ""),
                option(options, "regexp", ""),
                index,
                rate,
                option(options, "finishaction", ""),
            )?))
        }
        kind => return Err(format!("unsupported Measure={kind}")),
    };
    let min = parse_number(option(options, "minvalue", "0"))?;
    let max = options
        .get("maxvalue")
        .filter(|value| !value.is_empty())
        .map(|value| parse_number(value))
        .transpose()?;
    Ok(Measure {
        name: name.to_owned(),
        kind,
        min,
        max: max.unwrap_or(1.0),
        max_explicit: max.is_some(),
        invert: option(options, "invertmeasure", "0") == "1",
        disabled: option(options, "disabled", "0") == "1",
        divider,
        substitutions: parse_substitutions(option(options, "substitute", "")),
        action: parse_measure_action(name, options)?,
    })
}

fn parse_measure_action(name: &str, options: &Options) -> Result<Option<MeasureAction>, String> {
    if let Some(pattern) = options.get("ifmatch") {
        let predicate = MeasurePredicate::Matches(
            regex::Regex::new(pattern).map_err(|err| format!("invalid IfMatch regex: {err}"))?,
        );
        return Ok(Some(MeasureAction {
            predicate,
            positive: option(options, "ifmatchaction", "").to_owned(),
            negative: option(options, "ifnotmatchaction", "").to_owned(),
            previous: None,
        }));
    }
    if let Some(condition) = options.get("ifcondition")
        && let Some((left, right)) = condition.split_once('<')
        && left
            .trim()
            .strip_prefix('[')
            .and_then(|value| value.strip_suffix(']'))
            .is_some_and(|reference| reference.eq_ignore_ascii_case(name))
    {
        return Ok(Some(MeasureAction {
            predicate: MeasurePredicate::Below(parse_number(right.trim())?),
            positive: option(options, "iftrueaction", "").to_owned(),
            negative: option(options, "iffalseaction", "").to_owned(),
            previous: None,
        }));
    }
    Ok(None)
}

fn configured_plugin_max(explicit: Option<f64>, reported: f64) -> f64 {
    explicit.unwrap_or(if reported == 0.0 { 1.0 } else { reported })
}

fn parse_substitutions(source: &str) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    let mut start = 0;
    let mut quoted = false;
    for (index, character) in source.char_indices() {
        if character == '"' {
            quoted = !quoted;
        } else if character == ',' && !quoted {
            push_substitution(&mut pairs, &source[start..index]);
            start = index + 1;
        }
    }
    push_substitution(&mut pairs, &source[start..]);
    pairs
}

fn push_substitution(pairs: &mut Vec<(String, String)>, pair: &str) {
    if let Some((from, to)) = pair.split_once(':') {
        let from = from.trim().trim_matches('"');
        let to = to.trim().trim_matches('"');
        if from != to {
            pairs.push((from.to_owned(), to.to_owned()));
        }
    }
}

fn integer_option(options: &Options, key: &str, default: i32) -> Result<i32, String> {
    options.get(key).map_or(Ok(default), |value| {
        parse_number(value)
            .map(|value| value as i32)
            .map_err(|_| format!("invalid {key}={value:?}"))
    })
}

fn position(value: &str) -> MeterPosition {
    let number = |value: &str| parse_number(value.trim()).unwrap_or_default() as i32;
    if let Some(value) = value.strip_suffix('r') {
        MeterPosition::Relative(number(value))
    } else if let Some(value) = value.strip_suffix('R') {
        MeterPosition::After(number(value))
    } else {
        MeterPosition::Absolute(number(value))
    }
}

fn parse_meter(
    name: &str,
    options: &Options,
    measures: &[Measure],
    names: &HashMap<String, usize>,
    skin: &Path,
    typography: (bool, Option<&Path>),
    warnings: &mut Vec<String>,
) -> Result<Meter, String> {
    let position = [
        position(option(options, "x", "0")),
        position(option(options, "y", "0")),
    ];
    let background = color_option(options, "solidcolor", TRANSPARENT)?;
    let (width, height, kind, binding) = match option(options, "meter", "")
        .to_ascii_lowercase()
        .as_str()
    {
        "string" => {
            let size = parse_number(option(options, "fontsize", "10"))?.clamp(1.0, 512.0);
            let style = option(options, "stringstyle", "normal").to_ascii_lowercase();
            let font_weight = match option(options, "fontweight", "400")
                .to_ascii_lowercase()
                .as_str()
            {
                "normal" => 400,
                "bold" => 700,
                value => parse_number(value)? as i32,
            };
            let first = option(options, "measurename", "");
            let template = option(options, "text", if first.is_empty() { "" } else { "%1" });
            let pieces = compile_text(template, options, names)?;
            let decimals = integer_option(options, "numofdecimals", 0)?.clamp(0, 12) as usize;
            let mut text = String::new();
            write_pieces(&mut text, &pieces, measures, 1, decimals);
            let face = option(options, "fontface", "Segoe UI");
            let bold = style.contains("bold") || font_weight >= 600;
            let italic = style.contains("italic");
            let inline_rules = read_inline_rules(options, names)?;
            let inline = inline_ranges(&text, &inline_rules, measures, 1);
            let accurate_font = if typography.0 {
                crate::accurate_text::AccurateFont::new(face, size, bold, italic, typography.1).ok()
            } else {
                None
            };
            let (natural_width, natural_height) = accurate_font
                .as_ref()
                .and_then(|font| font.extent(&text, &inline).ok())
                .unwrap_or_else(|| crate::desktop::text_extent(&text, size, face, bold, italic));
            let width = integer_option(options, "w", natural_width)?;
            let height = integer_option(options, "h", natural_height)?;
            let align = match option(options, "stringalign", "left")
                .to_ascii_lowercase()
                .as_str()
            {
                "center" => TextAlign::Center,
                "right" => TextAlign::Right,
                _ => TextAlign::Left,
            };
            let kind = MeterKind::Text {
                text,
                size,
                clip: option(options, "clipstring", "0") != "0",
                auto_width: !options.contains_key("w"),
                auto_height: !options.contains_key("h"),
                antialias: option(options, "antialias", "1") != "0",
                inline,
                accurate_font,
                color: color_option(options, "fontcolor", [255, 255, 255, 255])?,
                face: face.to_owned(),
                bold,
                italic,
                align,
                background,
            };
            let binding = if pieces
                .iter()
                .any(|piece| matches!(piece, TextPiece::Measure(_)))
                || !inline_rules.is_empty()
            {
                Binding::Text {
                    pieces,
                    decimals,
                    inline_rules,
                }
            } else {
                Binding::Static
            };
            (width, height, kind, binding)
        }
        "bar" => {
            if options.contains_key("barimage") {
                return Err("BarImage is unsupported".into());
            }
            let measure = measure_index(names, option(options, "measurename", ""))?;
            let kind = MeterKind::Bar {
                fraction: 0.0,
                color: color_option(options, "barcolor", [0, 128, 0, 255])?,
                background,
                horizontal: option(options, "barorientation", "vertical")
                    .eq_ignore_ascii_case("horizontal"),
                flip: option(options, "flip", "0") == "1",
            };
            (
                integer_option(options, "w", 0)?,
                integer_option(options, "h", 0)?,
                kind,
                Binding::Bar(measure),
            )
        }
        "shape" => {
            let (rectangle, radius, fill, stroke) = read_rectangle(options)?;
            let stroke_padding = stroke
                .as_ref()
                .map_or(0, |(_, width)| (width / 2.0).ceil() as i32);
            let right = rectangle[0]
                .saturating_add(rectangle[2])
                .saturating_add(stroke_padding);
            let bottom = rectangle[1]
                .saturating_add(rectangle[3])
                .saturating_add(stroke_padding);
            let width = integer_option(options, "w", right.max(0))?;
            let height = integer_option(options, "h", bottom.max(0))?;
            let kind = MeterKind::Shape {
                rectangle,
                radius,
                fill,
                stroke,
            };
            (width, height, kind, Binding::Static)
        }
        "image" if !options.contains_key("imagename") && !options.contains_key("measurename") => {
            let kind = MeterKind::Box { color: background };
            (
                integer_option(options, "w", 0)?,
                integer_option(options, "h", 0)?,
                kind,
                Binding::Static,
            )
        }
        "image" | "button" => {
            let button = option(options, "meter", "").eq_ignore_ascii_case("button");
            let folder = skin.parent().unwrap_or_else(|| Path::new(".")).join(option(
                options,
                "imagepath",
                "",
            ));
            let template = if button {
                option(options, "buttonimage", "")
            } else {
                option(options, "imagename", "%1")
            };
            let pieces = compile_text(template, options, names)?;
            let path = if let [TextPiece::Literal(name)] = pieces.as_slice() {
                image_path(&folder, name)
            } else {
                None
            };
            let image = match path.as_deref().map(Image::load_shared).transpose() {
                Ok(image) => image,
                Err(error) => {
                    warnings.push(format!("[{name}] image unavailable: {error}"));
                    None
                }
            };
            let (native_width, native_height) = image.as_ref().map_or((0, 0), Image::size);
            let frame = button.then_some({
                if native_width > native_height {
                    [0, 0, native_width / 3, native_height]
                } else {
                    [0, 0, native_width, native_height / 3]
                }
            });
            let (image_width, image_height) =
                frame.map_or((native_width, native_height), |frame| (frame[2], frame[3]));
            let mut tint = color_option(options, "imagetint", [255; 4])?;
            let alpha = integer_option(options, "imagealpha", 255)?.clamp(0, 255) as u16;
            tint[3] = (u16::from(tint[3]) * alpha / 255) as u8;
            let flip = option(options, "imageflip", "").to_ascii_lowercase();
            let kind = MeterKind::Image {
                image,
                tint,
                background,
                frame,
                effects: ImageEffects {
                    greyscale: option(options, "greyscale", "0") == "1",
                    flip_x: matches!(flip.as_str(), "horizontal" | "both"),
                    flip_y: matches!(flip.as_str(), "vertical" | "both"),
                },
            };
            let binding = if path.is_some() || button {
                Binding::Static
            } else {
                Binding::Image {
                    pieces,
                    folder,
                    path,
                    stamp: None,
                }
            };
            let mut width = integer_option(options, "w", image_width)?;
            let mut height = integer_option(options, "h", image_height)?;
            if image_width > 0 && image_height > 0 {
                if options.contains_key("w") && !options.contains_key("h") {
                    height = (f64::from(width) * f64::from(image_height) / f64::from(image_width))
                        .round() as i32;
                } else if options.contains_key("h") && !options.contains_key("w") {
                    width = (f64::from(height) * f64::from(image_width) / f64::from(image_height))
                        .round() as i32;
                }
            }
            (width, height, kind, binding)
        }
        kind => return Err(format!("unsupported Meter={kind}")),
    };
    if width < 0 || height < 0 {
        return Err("meter requires positive dimensions".into());
    }
    let hidden = option(options, "hidden", "0");
    let dynamic_hidden = if hidden.contains('[') && option(options, "dynamicvariables", "0") == "1"
    {
        let pieces = compile_text_mode(hidden, options, names, true)?;
        pieces
            .iter()
            .any(|piece| matches!(piece, TextPiece::Measure(_)))
            .then_some(pieces)
    } else {
        None
    };
    let visible = if let Some(pieces) = &dynamic_hidden {
        let mut value = String::new();
        write_pieces(&mut value, pieces, measures, 0, 10);
        !meter_hidden(&value)
    } else {
        !meter_hidden(hidden)
    };
    Ok(Meter {
        name: name.to_owned(),
        x: 0,
        y: 0,
        position,
        width,
        height,
        kind,
        visible,
        hidden: dynamic_hidden,
        container: options
            .get("container")
            .filter(|name| !name.is_empty())
            .map(|name| name.to_ascii_lowercase()),
        mouse: MouseActions::read(options),
        tooltip: Tooltip::read(options, names)?,
        binding,
    })
}

fn meter_hidden(value: &str) -> bool {
    parse_number(value.trim()).is_ok_and(|number| number.trunc() != 0.0)
}

fn read_inline_rules(
    options: &Options,
    names: &HashMap<String, usize>,
) -> Result<Vec<InlineRule>, String> {
    let mut rules = Vec::new();
    for n in 1.. {
        let suffix = if n == 1 { String::new() } else { n.to_string() };
        let Some(setting) = options.get(&format!("inlinesetting{suffix}")) else {
            break;
        };
        let Some((kind, value)) = setting.split_once('|') else {
            continue;
        };
        let style = match kind.trim().to_ascii_lowercase().as_str() {
            "size" => InlineStyle::Size(parse_number(value.trim())?.clamp(1.0, 512.0)),
            "color" => InlineStyle::Color(parse_color(value.trim())?),
            _ => continue,
        };
        rules.push(InlineRule {
            pattern: compile_text_mode(
                option(options, &format!("inlinepattern{suffix}"), ".*"),
                options,
                names,
                true,
            )?,
            style,
        });
    }
    Ok(rules)
}

fn inline_ranges(
    text: &str,
    rules: &[InlineRule],
    measures: &[Measure],
    tick: u64,
) -> Vec<InlineRange> {
    let mut found = Vec::new();
    let mut pattern = String::new();
    for rule in rules {
        write_pieces(&mut pattern, &rule.pattern, measures, tick, 0);
        if pattern == ".*" {
            found.push(InlineRange {
                range: 0..text.len(),
                style: rule.style,
            });
        } else if !pattern.is_empty() {
            for (start, part) in text.match_indices(&pattern) {
                found.push(InlineRange {
                    range: start..start + part.len(),
                    style: rule.style,
                });
            }
        }
    }
    found
}

fn image_path(folder: &Path, name: &str) -> Option<PathBuf> {
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    let mut file = folder.join(name);
    if file.extension().is_none() {
        file.set_extension("png");
    }
    Some(file)
}

fn measure_index(measures: &HashMap<String, usize>, name: &str) -> Result<usize, String> {
    measures
        .get(&name.to_ascii_lowercase())
        .copied()
        .ok_or_else(|| format!("unknown measure {name:?}"))
}

fn compile_text(
    template: &str,
    options: &Options,
    measures: &HashMap<String, usize>,
) -> Result<Vec<TextPiece>, String> {
    compile_text_mode(
        template,
        options,
        measures,
        option(options, "dynamicvariables", "0") == "1",
    )
}

fn compile_text_mode(
    template: &str,
    options: &Options,
    measures: &HashMap<String, usize>,
    dynamic: bool,
) -> Result<Vec<TextPiece>, String> {
    let mut pieces = Vec::new();
    let mut remaining = template;
    let mut literal = String::new();
    while let Some(character) = remaining.chars().next() {
        let after = &remaining[character.len_utf8()..];
        let token = if character == '%' {
            let digits = after.bytes().take_while(u8::is_ascii_digit).count();
            let number = &after[..digits];
            let key = if number == "1" {
                "measurename".into()
            } else {
                format!("measurename{number}")
            };
            options
                .get(&key)
                .map(|name| (name.as_str(), &after[digits..]))
                .filter(|_| digits > 0)
        } else if character == '[' && dynamic {
            after
                .split_once(']')
                .filter(|(name, _)| measures.contains_key(&name.to_ascii_lowercase()))
        } else {
            None
        };
        if let Some((name, rest)) = token {
            if !literal.is_empty() {
                pieces.push(TextPiece::Literal(std::mem::take(&mut literal)));
            }
            pieces.push(TextPiece::Measure(measure_index(measures, name)?));
            remaining = rest;
        } else {
            literal.push(character);
            remaining = after;
        }
    }
    if !literal.is_empty() {
        pieces.push(TextPiece::Literal(literal));
    }
    Ok(pieces)
}

type Rectangle = ([i32; 4], f32, Paint, Option<(Paint, f32)>);

fn read_rectangle(options: &Options) -> Result<Rectangle, String> {
    let mut parts = option(options, "shape", "").split('|').map(str::trim);
    let rectangle = parts.next().unwrap_or_default();
    let Some((kind, coordinates)) = rectangle.split_once(char::is_whitespace) else {
        return Err("expected Shape=Rectangle X,Y,W,H".into());
    };
    if !kind.eq_ignore_ascii_case("rectangle") {
        return Err(format!("unsupported Shape={kind}"));
    }
    let coordinates: Vec<f64> = coordinates
        .split(',')
        .map(|value| parse_number(value.trim()))
        .collect::<Result<_, _>>()?;
    if !(4..=6).contains(&coordinates.len()) {
        return Err("expected four rectangle coordinates and optional corner radius".into());
    }
    let rectangle = std::array::from_fn(|index| coordinates[index].round() as i32);
    let radius = coordinates.get(4).copied().unwrap_or(0.0) as f32;
    let mut fill = Paint::Solid([255, 255, 255, 255]);
    let mut stroke = Paint::Solid([0, 0, 0, 255]);
    let mut stroke_width = 0.0;
    for part in parts {
        let words = part.to_ascii_lowercase();
        if let Some(value) = words
            .strip_prefix("strokewidth ")
            .or_else(|| words.strip_prefix("stroke width "))
        {
            stroke_width = parse_number(value)? as f32;
        } else if let Some(value) = words
            .strip_prefix("fill color ")
            .or_else(|| words.strip_prefix("fillcolor "))
        {
            fill = Paint::Solid(parse_color(value.trim())?);
        } else if let Some(value) = words
            .strip_prefix("stroke color ")
            .or_else(|| words.strip_prefix("strokecolor "))
        {
            stroke = Paint::Solid(parse_color(value.trim())?);
        } else if let Some(name) = words.strip_prefix("fill lineargradient ") {
            fill = read_gradient(options, name.trim())?;
        } else if let Some(name) = words.strip_prefix("stroke lineargradient ") {
            stroke = read_gradient(options, name.trim())?;
        } else if !part.is_empty() {
            return Err(format!("unsupported rectangle modifier {part:?}"));
        }
    }
    Ok((
        rectangle,
        radius,
        fill,
        (stroke_width > 0.0).then_some((stroke, stroke_width)),
    ))
}

fn read_gradient(options: &Options, name: &str) -> Result<Paint, String> {
    let value = options
        .get(name)
        .ok_or_else(|| format!("missing gradient {name:?}"))?;
    let mut parts = value.split('|').map(str::trim);
    let angle = parse_number(parts.next().unwrap_or_default())? as f32;
    let mut stops = Vec::new();
    for stop in parts {
        let (color, offset) = stop
            .split_once(';')
            .ok_or("expected gradient color ; position")?;
        stops.push((
            parse_number(offset.trim())? as f32,
            parse_color(color.trim())?,
        ));
    }
    if stops.len() < 2 {
        return Err("gradient needs at least two stops".into());
    }
    Ok(Paint::Linear { angle, stops })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = "
        [Rainmeter]
        Update=80
        BackgroundMode=2
        SolidColor=#Background#
        [Variables]
        Background=10,30,50,255
        [Clock]
        Measure=Time
        Format=%H:%M
        [Tick]
        Measure=Calc
        Formula=Counter
        MaxValue=20
        [Text]
        Meter=String
        MeasureName=Clock
        MeasureName2=Tick
        Text=시간 %1 - %2 [Tick]
        DynamicVariables=1
        W=160
        H=24
        [Bar]
        Meter=Bar
        MeasureName=Tick
        Y=2R
        W=160
        H=5
        BarOrientation=Horizontal
    ";

    #[test]
    fn contained_meter_uses_mask_anchor_for_mouse_coordinates() {
        let skin = Skin::from_ini(
            r#"
[Child]
Meter=Image
X=14
Y=16
W=30
H=30
SolidColor=10,20,30
LeftMouseUpAction=["example.txt"]
Container=Mask
[Mask]
Meter=Shape
X=5
Y=7
Shape=Rectangle 10,12,20,20,3 | Fill Color 255,255,255 | StrokeColor 0,0,0 | StrokeWidth 0
"#,
        )
        .unwrap();
        assert_eq!((skin.width, skin.height), (35, 39));
        assert_eq!(
            skin.mouse_at(MouseAction::Left, 19, 23),
            Some("[\"example.txt\"]")
        );
        assert_eq!(skin.mouse_at(MouseAction::Left, 35, 28), None);
    }

    #[test]
    fn substitutions_apply_in_order_to_only_the_current_measure() {
        let skin = Skin::from_ini(
            r#"
[Rainmeter]
[Part]
Measure=String
String=aa
Substitute="a":"a","a":"猫","猫猫":"","":"월","월":"요일"
[Text]
Meter=String
MeasureName=Part
Text=aa %1 / %1
"#,
        )
        .unwrap();
        let MeterKind::Text { text, .. } = &skin.meters[0].kind else {
            panic!("expected text");
        };
        assert_eq!(text, "aa 요일 / 요일");
    }

    #[test]
    fn date_style_inline_colors_and_relative_layout_follow_current_measure() {
        let mut skin = Skin::from_ini(
            r#"
[Rainmeter]
DynamicWindowSize=1
[Count]
Measure=Calc
Formula=Counter
[Text]
Meter=String
MeasureName=Count
Text=Value %1
InlinePattern=[Count]
InlineSetting=Color | 12,34,56
[Marker]
Meter=Image
X=2R
Y=r
W=3
H=5
SolidColor=255,255,255
"#,
        )
        .unwrap();
        let old = skin.meters[1].x;
        skin.update(123, &clock::local());
        let MeterKind::Text { text, inline, .. } = &skin.meters[0].kind else {
            panic!("expected text");
        };
        assert_eq!(text, "Value 123");
        assert_eq!(
            inline,
            &[InlineRange {
                range: 6..9,
                style: InlineStyle::Color([12, 34, 56, 255])
            }]
        );
        assert!(skin.meters[1].x > old);
        assert_eq!(skin.width, skin.meters[1].x + 3);
    }

    #[test]
    fn plugin_with_unspecified_max_displays_a_nonzero_bar() {
        let options = Options::from([
            ("measure".into(), "Plugin".into()),
            ("plugin".into(), "AudioLevel".into()),
        ]);
        let mut measure = parse_measure("band", &options).unwrap();
        measure.max = configured_plugin_max(None, 0.0);
        if let MeasureKind::Plugin { value, .. } = &mut measure.kind {
            *value = 0.75;
        }
        assert_eq!(measure.fraction(1), 0.75);
        assert_eq!(configured_plugin_max(Some(4.0), 2.0), 4.0);
        assert_eq!(configured_plugin_max(None, 2.0), 2.0);
    }

    #[test]
    fn updates_text_geometry_and_bar_from_measures() {
        let mut skin = Skin::from_ini(FIXTURE).unwrap();
        assert_eq!((skin.width, skin.height, skin.interval_ms), (160, 31, 80));
        assert_eq!(skin.background, [10, 30, 50, 255]);
        skin.update(
            5,
            &SYSTEMTIME {
                wHour: 2,
                wMinute: 4,
                wSecond: 6,
                wYear: 2026,
                wMonth: 11,
                wDayOfWeek: 1,
                wDay: 30,
                wMilliseconds: 0,
            },
        );
        let MeterKind::Text { text, .. } = &skin.meters[0].kind else {
            panic!("missing text")
        };
        assert_eq!(text, "시간 02:04 - 5 5");
        let MeterKind::Bar {
            fraction,
            horizontal,
            ..
        } = &skin.meters[1].kind
        else {
            panic!("missing bar")
        };
        assert!(*horizontal);
        assert_eq!(*fraction, 0.25);
    }

    #[test]
    fn redraws_for_due_clock_changes_and_new_bar_pixels() {
        let mut skin = Skin::from_ini(
            "
            [Clock]
            Measure=Time
            Format=%H:%M:%S
            UpdateDivider=2
            [Tick]
            Measure=Calc
            Formula=Counter
            MaxValue=1000
            [Text]
            Meter=String
            MeasureName=Clock
            W=160
            H=24
            [Bar]
            Meter=Bar
            MeasureName=Tick
            W=2
            H=5
            BarOrientation=Horizontal
            ",
        )
        .unwrap();
        let mut time = clock::local();
        time.wSecond = 1;
        skin.update(1, &time);

        time.wSecond = 2;
        assert!(!skin.update(2, &time).drawing_changed);
        assert!(skin.update(3, &time).drawing_changed);
        assert!(!skin.update(4, &time).drawing_changed);
        assert!(skin.update(250, &time).drawing_changed);
        assert!(!skin.update(251, &time).drawing_changed);

        let MeterKind::Bar { fraction, .. } = skin.meters[1].kind else {
            panic!("missing bar");
        };
        assert_eq!(fraction, 0.251);
    }

    #[test]
    fn hidden_measure_controls_stacked_icons_and_show_overrides_it() {
        let mut skin = Skin::from_ini(
            "[Frame]\nMeter=Image\nW=30\nH=30\nSolidColor=255,0,0,255\n\
             [HiddenValue]\nMeasure=Calc\nFormula=Counter\n\
             [Overlay]\nMeter=Image\nW=30\nH=30\nSolidColor=0,0,0,255\nHidden=[HiddenValue]\nDynamicVariables=1\n",
        ).unwrap();
        let time = clock::local();
        assert!(skin.meters[1].visible);
        assert!(skin.update(1, &time).drawing_changed);
        assert!(!skin.meters[1].visible);
        assert!(!skin.update(2, &time).drawing_changed);
        skin.apply_actions("[!ShowMeter Overlay]", 2);
        skin.update(3, &time);
        assert!(skin.meters[1].visible);
    }

    #[test]
    fn action_changes_redraw_without_discarding_hidden_updates_or_opacity() {
        let mut skin = Skin::from_ini(FIXTURE).unwrap();
        assert!(
            skin.apply_actions("[!HideMeter Text][!HideMeter Bar]", 0)
                .drawing_changed
        );
        assert!(!skin.apply_actions("!HideMeter Text", 0).drawing_changed);
        assert!(!skin.update(42, &clock::local()).drawing_changed);

        let MeterKind::Text { text, .. } = &skin.meters[0].kind else {
            panic!("missing text");
        };
        assert!(text.ends_with("42 42"));

        let changes = skin.apply_actions("[!ShowMeter Text][!SetTransparency 125]", 42);
        assert!(changes.drawing_changed);
        assert_eq!(changes.opacity, Some(125));
        assert!(
            !skin
                .apply_actions("!SetOption Text FontColor 255,255,255,255", 42)
                .drawing_changed
        );
        assert!(
            skin.apply_actions("!SetOption Text FontColor 90,90,90,255", 42)
                .drawing_changed
        );
        assert!(!skin.apply_actions("!Unknown", 42).drawing_changed);
        assert!(skin.apply_actions("[!Redraw]", 42).drawing_changed);
    }

    #[test]
    fn dynamic_images_follow_file_changes_and_explicit_refresh() {
        let mut skin = Skin::from_ini(
            "
            [CurrentImage]
            Measure=String
            [Image]
            Meter=Image
            ImageName=%1
            MeasureName=CurrentImage
            W=1
            H=1
            ",
        )
        .unwrap();
        let path =
            std::env::temp_dir().join(format!("rainmeter-rust-test-{}.bmp", std::process::id()));
        let mut bitmap = vec![
            66, 77, 58, 0, 0, 0, 0, 0, 0, 0, 54, 0, 0, 0, 40, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1,
            0, 24, 0, 0, 0, 0, 0, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 12,
            34, 56, 0,
        ];
        std::fs::write(&path, &bitmap).unwrap();
        skin.measures[0].kind = MeasureKind::Text(path.to_string_lossy().into_owned());
        let time = clock::local();
        let added = skin.update(1, &time);
        let unchanged = skin.update(2, &time);

        bitmap[2] = 62; // File size.
        bitmap[18] = 2; // Bitmap width.
        bitmap[34] = 8; // Padded pixel row size.
        bitmap.extend([56, 34, 12, 0]);
        std::fs::write(&path, bitmap).unwrap();
        let replaced = skin.update(3, &time);
        let dimensions = |skin: &Skin| match &skin.meters[0].kind {
            MeterKind::Image { image, .. } => image.as_ref().map(Image::size),
            _ => None,
        };
        let before_reload = dimensions(&skin);
        let reloaded = skin.apply_actions("[!UpdateMeter Image]", 3);
        let after_reload = dimensions(&skin);
        skin.measures[0].kind = MeasureKind::Text(String::new());
        let removed = skin.update(4, &time);
        std::fs::remove_file(path).unwrap();
        assert!(added.drawing_changed);
        assert!(!unchanged.drawing_changed);
        assert!(replaced.drawing_changed);
        assert_eq!(before_reload, Some((2, 1)));
        assert!(reloaded.drawing_changed);
        assert_eq!(after_reload, Some((2, 1)));
        assert!(removed.drawing_changed);
    }

    #[test]
    fn reads_utf16_and_utf8_bom_and_rejects_truncated_utf16() {
        let mut bytes = vec![0xff, 0xfe];
        bytes.extend(FIXTURE.encode_utf16().flat_map(u16::to_le_bytes));
        assert_eq!(decode_ini(&bytes).unwrap(), FIXTURE);
        let mut bytes = vec![0xfe, 0xff];
        bytes.extend(FIXTURE.encode_utf16().flat_map(u16::to_be_bytes));
        assert_eq!(decode_ini(&bytes).unwrap(), FIXTURE);
        assert_eq!(decode_ini(b"\xef\xbb\xbftext").unwrap(), "text");
        assert!(decode_ini(&[0xff, 0xfe, 0xff]).is_err());
    }

    #[test]
    fn rejects_an_unknown_measure_instead_of_displaying_a_substitute() {
        let error = Skin::from_ini("[M]\nMeasure=Script").err().unwrap();
        assert!(error.contains("unsupported Measure=script"));
    }
}
