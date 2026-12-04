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

pub(crate) mod actions;
mod bitmap;
mod blur;
mod clock;
mod combine;
mod conditions;
mod dynamic;
mod formula;
mod graph;
mod histogram;
mod ini;
mod native;
pub(crate) mod profile;
mod registry;
mod script;

pub(crate) use native::stats::{network_stats_profile, reset_network_stats};
pub use profile::{Profile, Selection};

type Color = [u8; 4];
type Options = HashMap<String, String>;

const TRANSPARENT: Color = [0, 0, 0, 0];

pub struct Skin {
    pub width: i32,
    pub height: i32,
    pub interval_ms: u32,
    dynamic_window_size: bool,
    has_dynamic_geometry: bool,
    pub background: Color,
    pub background_image: Option<Image>,
    background_mode: i32,
    pub background_margins: [i32; 4],
    pub meters: Vec<Meter>,
    pub has_buttons: bool,
    pub bitmap_transition_ms: Option<u32>,
    measures: Vec<Measure>,
    conditions: conditions::Conditions,
    variable_formulas: Vec<(usize, String)>,
    plugin_config: Option<PluginConfig>,
    plugins: Option<PluginHost>,
    plugin_options: Vec<(String, Options)>,
    refresh: String,
    pub lifecycle: Lifecycle,
    pub blur: blur::Blur,
    pub fade_duration: u32,
    pub folder: PathBuf,
    source_path: PathBuf,
    pub groups: Vec<String>,
    pub drag_groups: Vec<String>,
    pub settings_files: HashMap<PathBuf, Option<crate::settings_watch::FileStamp>>,
    mouse: MouseActions,
    tooltip: Option<Tooltip>,
    pub menu: Vec<MenuEntry>,
    config_aliases: Options,
    variables: std::sync::Arc<Options>,
    legacy_skin: Option<std::sync::Arc<crate::plugins::LegacySkin>>,
    binding_buffer: String,
    script_templates: Option<script::Templates>,
    pub(crate) script_error: Option<String>,
    updating_measures: Vec<usize>,
    window: HWND,
}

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

#[derive(Default)]
pub struct Lifecycle {
    pub close: String,
    pub focus: String,
    pub unfocus: String,
    pub wake: String,
    update: String,
}

pub struct DelayedActions(Vec<actions::Command>);

pub struct MenuEntry {
    pub title: String,
    pub action: String,
}

mod mouse;
pub use mouse::MouseAction;
use mouse::MouseActions;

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
    groups: Vec<String>,
    pub x: i32,
    pub y: i32,
    position: [MeterPosition; 2],
    pub width: i32,
    pub height: i32,
    pub kind: MeterKind,
    pub background_gradient: Option<Paint>,
    pub visible: bool,
    hidden: Option<Vec<TextPiece>>,
    pub container: Option<String>,
    mouse: MouseActions,
    tooltip: Option<Tooltip>,
    binding: Binding,
    numeric_options: Box<[dynamic::NumericOption]>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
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
        let mut numeric_changed = false;
        for property in &mut self.numeric_options {
            numeric_changed |= property.update(
                measures,
                tick,
                text_buffer,
                &mut self.position,
                &mut self.width,
                &mut self.height,
                &mut self.kind,
            );
        }
        let binding_changed = self.update_binding(measures, tick, text_buffer, reload_image);
        let angle_changed = if let MeterKind::Image {
            rotation: Some(r),
            image,
            ..
        } = &mut self.kind
        {
            let measure = &measures[r.measure];
            let fraction = if r.remainder > 0 {
                (measure.number(tick) as i64 % i64::from(r.remainder)) as f64
                    / f64::from(r.remainder)
            } else {
                measure.fraction(tick)
            };
            let angle = (r.start + r.sweep * fraction) as f32;
            let changed = r.angle != angle;
            r.angle = angle;
            changed && self.visible && image.is_some()
        } else {
            false
        };
        old_visibility != self.visible || binding_changed || angle_changed || numeric_changed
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
        let top = match self.kind {
            MeterKind::Text { vertical, .. } => self.y.saturating_sub(vertical.offset(self.height)),
            _ => self.y,
        };
        RECT {
            left,
            top,
            right: left.saturating_add(self.width),
            bottom: top.saturating_add(self.height),
        }
    }

    pub fn geometry_bounds(&self) -> RECT {
        if let MeterKind::Shape { layers } = &self.kind
            && let [layer] = layers.as_slice()
        {
            return layer.bounds(self.x, self.y);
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
                _,
                MeterKind::ImageBar {
                    measure, fraction, ..
                },
            ) => {
                let old = *fraction;
                *fraction = measures[*measure].fraction(tick);
                (old != *fraction) && self.visible
            }
            (_, MeterKind::Line(graph)) => {
                graph.update(measures, tick, self.width, self.height) && self.visible
            }
            (_, MeterKind::Bitmap(bitmap)) => bitmap.update(measures, tick) && self.visible,
            (_, MeterKind::Histogram { graph, .. }) => {
                graph.update(measures, tick, self.width, self.height) && self.visible
            }
            (
                Binding::RoundLine { measure, remainder },
                MeterKind::RoundLine { line, fraction, .. },
            ) => {
                let m = &measures[*measure];
                let next = if *remainder > 0 {
                    (m.number(tick) as i64 % i64::from(*remainder)) as f64 / f64::from(*remainder)
                } else {
                    m.fraction(tick)
                };
                let changed = *fraction != next;
                *fraction = next;
                self.visible && line.color[3] != 0 && changed
            }
            (
                Binding::Text {
                    pieces,
                    format,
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
                write_pieces(text_buffer, pieces, measures, tick, *format);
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
                            crate::desktop::render::text_extent(text, *size, face, *bold, *italic)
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
    ImageBar {
        image: Image,
        measure: usize,
        fraction: f64,
        horizontal: bool,
        flip: bool,
        border: i32,
        tint: Color,
        background: Color,
    },
    Line(graph::Line),
    Bitmap(bitmap::Bitmap),
    Histogram {
        graph: histogram::Histogram,
        background: Color,
    },
    RoundLine {
        line: crate::shape::RoundLine,
        fraction: f64,
        background: Color,
    },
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
        vertical: VerticalAlign,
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
        rotation: Option<Rotation>,
        layout: Option<Box<crate::image::ImageLayout>>,
    },
    Shape {
        layers: Vec<ShapeLayer>,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerticalAlign {
    Top,
    Center,
    Bottom,
}

impl VerticalAlign {
    pub fn offset(self, height: i32) -> i32 {
        match self {
            Self::Top => 0,
            Self::Center => height / 2,
            Self::Bottom => height,
        }
    }
}

fn text_alignment(value: &str) -> Option<(TextAlign, VerticalAlign)> {
    let name = value.trim().to_ascii_lowercase();
    let (align, suffix) = if let Some(s) = name.strip_prefix("left") {
        (TextAlign::Left, s)
    } else if let Some(s) = name.strip_prefix("center") {
        (TextAlign::Center, s)
    } else {
        (TextAlign::Right, name.strip_prefix("right")?)
    };
    let vertical = match suffix {
        "" | "top" => VerticalAlign::Top,
        "center" => VerticalAlign::Center,
        "bottom" => VerticalAlign::Bottom,
        _ => return None,
    };
    Some((align, vertical))
}

pub struct Rotation {
    measure: usize,
    remainder: i32,
    start: f64,
    sweep: f64,
    pub angle: f32,
    pub pivot: [f32; 2],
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
    Script(Box<script::Script>),
    Native(Box<native::NativeMeasure>),
    Number(f64),
    Counter,
    Calculated {
        expression: Box<formula::Expression>,
        value: f64,
    },
    Time {
        format: clock::Format,
        value: String,
        numeric: f64,
        seconds: f64,
        source: Option<Box<formula::Expression>>,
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
    groups: Vec<String>,
    on_update: String,
    kind: MeasureKind,
    min: f64,
    max: f64,
    max_explicit: bool,
    invert: bool,
    disabled: bool,
    paused: bool,
    paused_tick: u64,
    divider: i32,
    substitutions: Option<std::rc::Rc<[Substitution]>>,
    dynamic_string: Option<Vec<TextPiece>>,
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
}

enum Binding {
    Static,
    RoundLine {
        measure: usize,
        remainder: u32,
    },
    Text {
        pieces: Vec<TextPiece>,
        format: NumberFormat,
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
    pub(crate) fn has_active_transitions(&self) -> bool {
        self.bitmap_transition_ms.is_some()
            && self
                .meters
                .iter()
                .any(|m| m.visible && matches!(&m.kind,MeterKind::Bitmap(b) if b.moving()))
    }
    pub(crate) fn advance_transitions(&mut self, now: std::time::Instant) -> bool {
        let Some(interval) = self.bitmap_transition_ms else {
            return false;
        };
        let mut changed = false;
        for m in &mut self.meters {
            if m.visible
                && let MeterKind::Bitmap(b) = &mut m.kind
            {
                changed |= b.advance(now, interval);
            }
        }
        changed
    }
    pub fn load_selected(
        selection: &Selection,
        skins_root: Option<&Path>,
    ) -> Result<(Self, Vec<String>), String> {
        let path = &selection.path;
        let mut builtins = Options::new();
        display_variables(&mut builtins, selection);
        let editor = selection
            .settings_dir
            .as_ref()
            .and_then(|dir| {
                crate::desktop::read_ini(&dir.join("Rainmeter.ini"), "Rainmeter", "ConfigEditor")
                    .ok()
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "notepad.exe".into());
        builtins.insert("configeditor".into(), editor);
        if let Some(settings) = &selection.settings_dir {
            builtins.insert(
                "settingspath".into(),
                settings.join("").to_string_lossy().into_owned(),
            );
            builtins.insert(
                "addonspath".into(),
                settings
                    .join("Addons")
                    .join("")
                    .to_string_lossy()
                    .into_owned(),
            );
        }
        if let Some(program) = &selection.program_dir {
            if let Some(std::path::Component::Prefix(drive)) = program.components().next() {
                builtins.insert(
                    "programdrive".into(),
                    drive.as_os_str().to_string_lossy().into_owned(),
                );
            }
            builtins.insert(
                "pluginspath".into(),
                program
                    .join("Plugins")
                    .join("")
                    .to_string_lossy()
                    .into_owned(),
            );
            builtins.insert(
                "programpath".into(),
                program.join("").to_string_lossy().into_owned(),
            );
        }
        let (sections, variables, mut warnings, settings_files) =
            ini::read_with_variables(path, skins_root, builtins)
                .map_err(|error| format!("{}: {error}", path.display()))?;
        if let Some(resources) = variables.get("@") {
            crate::desktop::render::load_private_fonts(Path::new(resources));
        }
        let mut skin = Self::from_sections(&sections, &variables, path, &mut warnings)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        skin.settings_files = settings_files;
        for measure in &skin.measures {
            if let MeasureKind::Script(lua) = &measure.kind {
                skin.settings_files
                    .insert(lua.path.clone(), FileStamp::read(&lua.path));
            }
        }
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
        let raw_interval = option(&settings, "update", "1000");
        let interval_ms = match option_number(raw_interval, 1000.0)? as i32 {
            n if n < 0 => 0,
            0 => 10, // USER_TIMER_MINIMUM applied by SetTimer.
            n => n as u32,
        };
        let background_mode = integer_option(&settings, "backgroundmode", 0)?;
        let background = if background_mode == 2 {
            color_option(&settings, "solidcolor", TRANSPARENT)?
        } else {
            TRANSPARENT
        };

        let mut background_margins = [0; 4];
        if let Some(raw) = settings.get("backgroundmargins") {
            for (output, field) in background_margins.iter_mut().zip(raw.split(',')) {
                *output = (parse_number(field.trim())? as i32).max(0);
            }
        }
        let background_image = match (background_mode, option(&settings, "background", "")) {
            (_, "") | (1 | 2, _) => None,
            (0 | 3, file) => {
                let folder = path.parent().unwrap_or_else(|| Path::new("."));
                Some(Image::load_shared(&folder.join(file))?)
            }
            (mode, _) => return Err(format!("unsupported BackgroundMode={mode}")),
        };
        let mut measures = Vec::new();
        let mut plugin_options = Vec::new();
        let measure_sections: Vec<_> = sections
            .iter()
            .filter_map(|section| {
                let raw = section.options.get("measure")?;
                let kind = expand_variables(raw, variables, 0).to_ascii_lowercase();
                // Rainmeter leaves invalid measure declarations out of its section lookup.
                // Valid measures that this host cannot run still fail during parse_measure.
                if !matches!(
                    kind.as_str(),
                    "cpu"
                        | "mediakey"
                        | "memory"
                        | "netin"
                        | "netout"
                        | "nettotal"
                        | "nowplaying"
                        | "physicalmemory"
                        | "swapmemory"
                        | "freediskspace"
                        | "uptime"
                        | "time"
                        | "plugin"
                        | "process"
                        | "recyclemanager"
                        | "registry"
                        | "calc"
                        | "script"
                        | "string"
                        | "sysinfo"
                        | "loop"
                        | "webparser"
                        | "wifistatus"
                ) {
                    warnings.push(format!(
                        "[{}] invalid Measure={kind} is ignored",
                        section.name
                    ));
                    return None;
                }
                Some(section)
            })
            .collect();
        let measure_names: HashMap<String, usize> = measure_sections
            .iter()
            .enumerate()
            .map(|(index, section)| (section.name.clone(), index))
            .collect();
        for section in measure_sections {
            let mut options = expand_options(&section.options, variables);
            if option(&options, "measure", "").eq_ignore_ascii_case("nowplaying")
                && let Some(parent) = option(&options, "playername", "")
                    .strip_prefix('[')
                    .and_then(|v| v.strip_suffix(']'))
            {
                let parent = options_by_section
                    .get(parent.to_ascii_lowercase().as_str())
                    .ok_or_else(|| format!("unknown NowPlaying parent [{parent}]"))?;
                options.insert(
                    "playername".into(),
                    expand_variables(option(parent, "playername", ""), variables, 0),
                );
                for key in ["disableleadingzero", "playerpath"] {
                    if let Some(v) = parent.get(key) {
                        options.insert(key.into(), expand_variables(v, variables, 0));
                    }
                }
            }
            if option(&options, "measure", "").eq_ignore_ascii_case("calc")
                && option(&options, "formula", "").matches('#').count() >= 2
            {
                warnings.push(format!(
                    "[{}] Calc has an undefined variable in {}; its initial value is zero",
                    section.name,
                    option(&options, "formula", "")
                ));
            }
            let measure = parse_measure(
                &section.name,
                &options,
                &measure_names,
                path.parent().unwrap_or(Path::new(".")),
            )
            .map_err(|error| format!("[{}] {error}", section.name))?;
            if matches!(measure.kind, MeasureKind::Plugin { .. }) {
                plugin_options.push((section.name.clone(), options));
            }
            measures.push(measure);
        }

        let accurate_text = option(&settings, "accuratetext", "0") == "1";
        let private_fonts = variables.get("@").map(|root| Path::new(root).join("Fonts"));
        let mut meters = Vec::new();
        for section in sections {
            if !section.options.contains_key("meter") {
                continue;
            }
            let mut styled =
                styled_meter_options(&section.name, &section.options, variables, |key| {
                    options_by_section.get(key).copied()
                });
            if option(&styled, "meter", "").eq_ignore_ascii_case("text") {
                warnings.push(format!("[{}] invalid Meter=Text is ignored", section.name));
                continue;
            }
            let meter = parse_meter(
                &section.name,
                &mut styled,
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
            script_templates: measures
                .iter()
                .any(|m| matches!(m.kind, MeasureKind::Script(_)))
                .then(|| {
                    script::Templates::new(
                        path,
                        sections,
                        &measure_names,
                        accurate_text,
                        private_fonts.clone(),
                    )
                }),
            source_path: path.to_owned(),
            script_error: None,
            updating_measures: Vec::new(),
            width: 1,
            height: 1,
            interval_ms,
            dynamic_window_size: option(&settings, "dynamicwindowsize", "0") == "1",
            has_dynamic_geometry: meters.iter().any(|m| {
                m.numeric_options
                    .iter()
                    .any(dynamic::NumericOption::affects_layout)
            }),
            background,
            background_image,
            background_mode,
            background_margins,
            bitmap_transition_ms: meters
                .iter()
                .any(|m| matches!(&m.kind, MeterKind::Bitmap(b) if b.uses_transitions()))
                .then(|| {
                    integer_option(&settings, "transitionupdate", 100).map(|n| n.max(1) as u32)
                })
                .transpose()?,
            has_buttons: meters
                .iter()
                .any(|m| matches!(m.kind, MeterKind::Image { frame: Some(_), .. })),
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
            conditions: conditions::Conditions::read(sections, variables, &measure_names, warnings),
            variable_formulas: sections
                .iter()
                .filter_map(|section| {
                    let raw = section.options.get("formula")?;
                    (option(&section.options, "measure", "").eq_ignore_ascii_case("calc")
                        && option(&section.options, "dynamicvariables", "0") == "1"
                        && raw.contains('#'))
                    .then(|| measure_names.get(&section.name).map(|i| (*i, raw.clone())))
                    .flatten()
                })
                .collect(),
            plugins: None,
            plugin_options,
            refresh: option(&settings, "onrefreshaction", "").into(),
            blur: blur::Blur::new(&settings),
            lifecycle: Lifecycle {
                close: option(&settings, "oncloseaction", "").into(),
                focus: option(&settings, "onfocusaction", "").into(),
                unfocus: option(&settings, "onunfocusaction", "").into(),
                wake: option(&settings, "onwakeaction", "").into(),
                update: option(&settings, "onupdateaction", "").into(),
            },
            fade_duration: integer_option(&settings, "fadeduration", 250)?.max(0) as u32,
            groups: groups(&settings, "group"),
            drag_groups: groups(&settings, "draggroup"),
            settings_files: HashMap::new(),
            mouse: MouseActions::read(&settings),
            tooltip: Tooltip::read(&settings, &measure_names)?,
            menu: menu_entries(&settings),
            config_aliases: sections
                .iter()
                .find(|section| section.name == "configaliases")
                .map(|section| expand_options(&section.options, variables))
                .unwrap_or_default(),
            variables: std::sync::Arc::new(variables.clone()),
            legacy_skin: None,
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

    pub fn config_target(&self, config: &str, file: Option<&str>) -> (String, Option<String>) {
        let config = config.replace('/', "\\");
        let key = config.to_ascii_lowercase();
        if let Some(file) = file
            && let Some(target) = self
                .config_aliases
                .get(&format!("{key}\\{}", file.to_ascii_lowercase()))
            && let Some((folder, variant)) = target.rsplit_once('\\')
            && !folder.is_empty()
            && !variant.is_empty()
        {
            return (folder.to_owned(), Some(variant.to_owned()));
        }
        let prefix = std::iter::once(key.len())
            .chain(key.rmatch_indices('\\').map(|(index, _)| index))
            .find_map(|end| {
                self.config_aliases
                    .get(&key[..end])
                    .filter(|target| !target.is_empty())
                    .map(|target| (end, target))
            });
        let resolved = prefix.map_or(config.clone(), |(end, target)| {
            format!("{target}{}", &config[end..])
        });
        (resolved, file.map(str::to_owned))
    }

    pub fn loaded_plugins(&self) -> Vec<PathBuf> {
        self.plugins
            .as_ref()
            .map(PluginHost::loaded_modules)
            .unwrap_or_default()
    }

    pub fn write_diagnostics(
        &self,
        output: &mut impl std::io::Write,
        tick: u64,
    ) -> std::io::Result<()> {
        self.write_snapshot(output, tick)?;
        let mut vars: Vec<_> = self.variables.iter().collect();
        vars.sort_by_key(|(key, _)| *key);
        for (key, value) in vars {
            writeln!(output, "variable\t{key}\t{value}")?;
        }
        if let Some(host) = &self.plugins {
            for module in host.loaded_modules() {
                writeln!(output, "plugin\t{}", module.display())?;
            }
        }
        Ok(())
    }

    pub fn write_snapshot(
        &self,
        output: &mut impl std::io::Write,
        tick: u64,
    ) -> std::io::Result<()> {
        writeln!(output, "snapshot\t{tick}")?;
        for measure in &self.measures {
            let mut value = String::new();
            measure.write_text(&mut value, tick, 5);
            writeln!(
                output,
                "sample\t{}\t{}\t{}",
                measure.name,
                measure.number(tick),
                value.replace(['\r', '\n', '\t'], " ")
            )?;
        }
        for meter in &self.meters {
            let detail = match &meter.kind {
                MeterKind::RoundLine { line, fraction, .. } => {
                    format!("fraction={fraction:.8} color={:?}", line.color)
                }
                MeterKind::Line(graph) => graph.snapshot(),
                MeterKind::Bitmap(bitmap) => bitmap.snapshot(),
                MeterKind::Histogram { graph, .. } => graph.snapshot(),
                MeterKind::Text { text, .. } => text.replace(['\r', '\n', '\t'], " "),
                MeterKind::Image { tint, .. } => format!("alpha={}", tint[3]),
                _ => String::new(),
            };
            writeln!(
                output,
                "surface\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                meter.name, meter.visible, meter.x, meter.y, meter.width, meter.height, detail
            )?;
        }
        output.flush()
    }

    pub fn layout(&mut self) {
        self.layout_for_change(false);
    }

    fn layout_for_change(&mut self, position_changed: bool) {
        if self.dynamic_window_size {
            self.layout_meters();
        } else if self.has_dynamic_geometry || position_changed {
            let (w, h) = (self.width, self.height);
            self.layout_meters();
            (self.width, self.height) = (w, h);
        }
    }

    fn layout_meters(&mut self) {
        let mut previous = [0i32; 4];
        let [left, top, right, bottom] = self.background_margins;
        let mut width = left.max(1);
        let mut height = top.max(1);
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
            previous = [meter.x, meter.y, meter_width, meter_height];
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
                        meter.x,
                        meter.y,
                        if meter.visible { meter.width } else { 0 },
                        if meter.visible { meter.height } else { 0 },
                    ];
                }
            }
        }
        self.width = width.saturating_add(right);
        self.height = height.saturating_add(bottom);
        if let Some(image) = &self.background_image {
            let (w, h) = image.size();
            if self.background_mode == 0 {
                (self.width, self.height) = (w, h);
            } else {
                self.width = self.width.max(w);
                self.height = self.height.max(h);
            }
        }
    }

    pub fn initialize_plugins(&mut self, window: HWND, dirs: &[PathBuf]) -> Result<(), String> {
        self.window = window;
        self.legacy_skin =
            crate::plugins::LegacySkin::register(window, &self.folder, &self.variables);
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
                })?
                else {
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
        if self.plugin_options != current.plugin_options || self.script_templates.is_some() {
            return false;
        }
        self.window = current.window;
        self.plugins = current.plugins.take();
        if let Some(config) = self.plugin_config.take()
            && let Some(host) = &self.plugins
        {
            host.reset_options(config.sections, config.variables);
        }
        self.legacy_skin =
            crate::plugins::LegacySkin::register(self.window, &self.folder, &self.variables);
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
                if let MeasureKind::Plugin {
                    instance: Some(plugin),
                    ..
                } = &mut measure.kind
                {
                    plugin.options_changed();
                }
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

    pub fn set_screen_position(&mut self, x: i32, y: i32) {
        let vars = std::sync::Arc::make_mut(&mut self.variables);
        vars.insert("currentconfigx".into(), x.to_string());
        vars.insert("currentconfigy".into(), y.to_string());
        if let Some(entry) = &self.legacy_skin {
            entry.sync(&self.variables);
        }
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

    pub fn mouse_command(&self, event: MouseAction, x: i32, y: i32) -> Option<String> {
        let hit = self.hit_meter(x, y, |m| m.mouse.get(event).is_some());
        let data = hit.map(|i| &self.meters[i]);
        let raw = data
            .and_then(|m| m.mouse.get(event))
            .or_else(|| self.mouse.get(event))?;
        let Some(_) = raw.find('$') else {
            return Some(raw.to_owned());
        };
        let (px, py, width, height) = data.map_or((x, y, self.width, self.height), |m| {
            (x - m.x, y - m.y, m.width, m.height)
        });
        let mut text = raw.to_owned();
        for (key, v, extent) in [("mousex", px, width), ("mousey", py, height)] {
            for (suffix, n) in [
                ("", v),
                (
                    ":%",
                    ((f64::from(v) + 1.) * 100. / f64::from(extent.max(1))) as i32,
                ),
            ] {
                for pattern in [format!("[${key}{suffix}]"), format!("${key}{suffix}$")] {
                    while let Some(index) = text.to_ascii_lowercase().find(&pattern) {
                        text.replace_range(index..index + pattern.len(), &n.to_string());
                    }
                }
            }
        }
        Some(text)
    }

    pub fn cursor_file(&self, name: &str) -> Option<PathBuf> {
        self.variables
            .get("@")
            .map(|root| Path::new(root).join("Cursors").join(name))
    }

    pub fn cursor_name(&self, x: i32, y: i32) -> &str {
        let local = self
            .hit_meter(x, y, |m| m.mouse.has_click())
            .map(|i| &self.meters[i].mouse);
        if local.is_none() && !self.mouse.has_click() {
            return "arrow";
        }
        if !local
            .and_then(|m| m.hand)
            .or(self.mouse.hand)
            .unwrap_or(true)
        {
            return "arrow";
        }
        local
            .and_then(|m| m.cursor.as_deref())
            .or(self.mouse.cursor.as_deref())
            .unwrap_or("hand")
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
        self.resume_actions(DelayedActions(actions::commands(action)), tick)
    }

    pub fn apply_external_actions(&mut self, command: &str, tick: u64) -> SkinChanges {
        let commands = actions::commands(command)
            .into_iter()
            .map(|entry| match entry {
                actions::Command::Bang(args) => actions::Command::ExternalBang(args),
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
        self.resume_actions(DelayedActions(vec![actions::Command::Bang(command)]), tick)
    }

    fn apply_commands(&mut self, commands: Vec<actions::Command>, tick: u64) -> SkinChanges {
        let mut changes = SkinChanges::default();
        let mut position_changed = false;
        let mut pending = commands.into_iter();
        while let Some(action) = pending.next() {
            let external = matches!(&action, actions::Command::ExternalBang(_));
            let (actions::Command::Bang(command) | actions::Command::ExternalBang(command)) =
                action
            else {
                if let actions::Command::Open(raw) = action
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
                if let Some(route) = actions::route(&command, arguments, true) {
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
            if let Some(route) = actions::route(&command, arguments, false) {
                changes.effects.push(route);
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
                (
                    "!enablemeasure"
                    | "!enablemeasuregroup"
                    | "!disablemeasure"
                    | "!disablemeasuregroup"
                    | "!togglemeasure"
                    | "!togglemeasuregroup"
                    | "!updatemeasure"
                    | "!updatemeasuregroup"
                    | "!pausemeasure"
                    | "!unpausemeasure"
                    | "!togglepausemeasure"
                    | "!pausemeasuregroup"
                    | "!unpausemeasuregroup"
                    | "!togglepausemeasuregroup",
                    [target, ..],
                ) => {
                    let is_group = command.ends_with("group");
                    for index in 0..self.measures.len() {
                        let m = &mut self.measures[index];
                        let matches = if is_group {
                            m.groups.iter().any(|g| g.eq_ignore_ascii_case(target))
                        } else {
                            target == "*" || m.name.eq_ignore_ascii_case(target)
                        };
                        if !matches {
                            continue;
                        }
                        if command.starts_with("!update") {
                            if !self.window.is_null() {
                                self.sample_one(index, tick, &clock::local(), true, &mut changes);
                            }
                        } else if command.contains("pause") {
                            if !m.paused {
                                m.paused_tick = tick;
                            }
                            m.paused = if command.starts_with("!toggle") {
                                !m.paused
                            } else {
                                command.starts_with("!pause")
                            };
                        } else {
                            m.disabled = if command.starts_with("!toggle") {
                                !m.disabled
                            } else {
                                command.starts_with("!disable")
                            };
                        }
                    }
                }
                ("!setvariable", [key, value]) => {
                    let key = key.to_ascii_lowercase();
                    let value = if value.starts_with('(') && value.ends_with(')') {
                        parse_number(value)
                            .map(|n| n.to_string())
                            .unwrap_or_else(|_| value.clone())
                    } else {
                        self.action_value(value, tick)
                    };
                    if self.variables.get(&key) != Some(&value) {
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
                }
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
                    for meter in &mut self.meters {
                        if if command.ends_with("group") {
                            meter.groups.iter().any(|g| g.eq_ignore_ascii_case(name))
                        } else {
                            name == "*" || meter.name.eq_ignore_ascii_case(name)
                        } {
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
                    let mut updated = Vec::new();
                    for meter in self.meters.iter_mut().filter(|meter| {
                        if command.ends_with("group") {
                            meter
                                .groups
                                .iter()
                                .any(|name| name.eq_ignore_ascii_case(target))
                        } else {
                            target == "*" || meter.name.eq_ignore_ascii_case(target)
                        }
                    }) {
                        let visible = if command.starts_with("!toggle") {
                            !meter.visible
                        } else {
                            command.starts_with("!show")
                        };
                        changes.drawing_changed |= meter.visible != visible;
                        meter.visible = visible;
                        // Rainmeter also overwrites Hidden in the skin's option table.
                        meter.hidden = None;
                        updated.push((meter.name.clone(), if visible { "0" } else { "1" }));
                    }
                    for (name, hidden) in updated {
                        self.remember_option(&name, "hidden", hidden.into());
                    }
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
                        for m in &mut self.meters {
                            if (!group && (target == "*" || m.name.eq_ignore_ascii_case(target)))
                                || (group
                                    && m.groups.iter().any(|g| g.eq_ignore_ascii_case(target)))
                            {
                                m.mouse.change(&command, events);
                            }
                        }
                    }
                }
                ("!setoptiongroup", [group, key, value]) => {
                    let names: Vec<_> = self
                        .meters
                        .iter()
                        .map(|m| (&m.name, &m.groups))
                        .chain(self.measures.iter().map(|m| (&m.name, &m.groups)))
                        .filter(|(_, groups)| groups.iter().any(|g| g.eq_ignore_ascii_case(group)))
                        .map(|(name, _)| name.clone())
                        .collect();
                    for name in names {
                        let next = self.apply_commands(
                            vec![actions::Command::Bang(vec![
                                "!setoption".into(),
                                name,
                                key.clone(),
                                value.clone(),
                            ])],
                            tick,
                        );
                        changes.drawing_changed |= next.drawing_changed;
                        changes.effects.extend(next.effects);
                    }
                }
                ("!commandmeasure", [measure, value, ..]) => {
                    if let Some(index) = self
                        .measures
                        .iter()
                        .position(|candidate| candidate.name.eq_ignore_ascii_case(measure))
                    {
                        if matches!(self.measures[index].kind, MeasureKind::Script(_)) {
                            let snapshot = script::snapshot(self, tick);
                            if let MeasureKind::Script(lua) = &mut self.measures[index].kind
                                && let Err(error) = lua.command(value, &self.variables, snapshot)
                            {
                                self.script_error = Some(error);
                            }
                            continue;
                        }
                        match &mut self.measures[index].kind {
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
                                web.start(tick, self.window);
                            }
                            _ => {}
                        }
                    }
                }
                ("!setoption", [name, key, value, remaining @ ..]) => {
                    // Expanded color variables can contain whitespace after component separators.
                    let mut combined;
                    let value = if !remaining.is_empty()
                        && value.ends_with(',')
                        && (key.to_ascii_lowercase().ends_with("color")
                            || key.eq_ignore_ascii_case("imagetint"))
                    {
                        combined = value.clone();
                        for part in remaining {
                            if !combined.ends_with(',') {
                                break;
                            }
                            combined.push_str(part);
                        }
                        &combined
                    } else {
                        value
                    };
                    if self.script_option_changed(name, key, value) {
                        continue;
                    }
                    if let Some(meter) = self
                        .meters
                        .iter_mut()
                        .find(|meter| meter.name.eq_ignore_ascii_case(name))
                    {
                        match (&mut meter.kind, key.to_ascii_lowercase().as_str()) {
                            (_, key @ ("x" | "y")) => {
                                let axis = usize::from(key == "y");
                                if let Some(position) = read_position(value, None) {
                                    position_changed |= meter.position[axis] != position;
                                    meter.position[axis] = position;
                                }
                            }
                            (
                                MeterKind::Text {
                                    align, vertical, ..
                                },
                                "stringalign",
                            ) => {
                                if let Some(next) = text_alignment(value) {
                                    position_changed |= (*align, *vertical) != next;
                                    (*align, *vertical) = next;
                                }
                            }
                            (MeterKind::RoundLine { line, .. }, "linecolor") => {
                                if let Ok(next) = parse_color(value) {
                                    changes.drawing_changed |= meter.visible && line.color != next;
                                    line.color = next;
                                }
                            }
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
        changes.drawing_changed |= position_changed;
        if changes.drawing_changed {
            self.layout_for_change(position_changed);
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

    fn sample_one(
        &mut self,
        index: usize,
        tick: u64,
        local_time: &SYSTEMTIME,
        force: bool,
        changes: &mut SkinChanges,
    ) {
        if self.measures[index].paused || self.updating_measures.contains(&index) {
            return;
        }
        let due = if force {
            !self.measures[index].disabled
        } else {
            self.measures[index].due(tick)
        };
        self.updating_measures.push(index);
        let mut deferred = Vec::new();
        self.sample_value(index, tick, local_time, due, changes, &mut deferred);
        if due && !self.window.is_null() && !self.measures[index].on_update.is_empty() {
            deferred.push(self.measures[index].on_update.clone());
        }
        for action in deferred {
            let child = self.apply_actions(&action, tick);
            changes.drawing_changed |= child.drawing_changed;
            changes.opacity = child.opacity.or(changes.opacity);
            changes.effects.extend(child.effects);
        }
        self.updating_measures.pop();
    }

    fn sample_value(
        &mut self,
        index: usize,
        tick: u64,
        local_time: &SYSTEMTIME,
        due: bool,
        changes: &mut SkinChanges,
        deferred: &mut Vec<String>,
    ) {
        if let Some(pieces) = &self.measures[index].dynamic_string
            && due
        {
            write_pieces(&mut self.binding_buffer, pieces, &self.measures, tick, 5);
            if let MeasureKind::Text(value) = &mut self.measures[index].kind {
                std::mem::swap(value, &mut self.binding_buffer);
            }
        }
        let measure = &self.measures[index];
        if let MeasureKind::Script(lua) = &measure.kind {
            if !self.window.is_null() && (lua.needs_init() || due) {
                let values = script::snapshot(self, tick);
                let MeasureKind::Script(lua) = &mut self.measures[index].kind else {
                    unreachable!()
                };
                match lua.sample(&self.variables, values, due) {
                    Ok(pending) => self.apply_script_commands(pending, tick, changes),
                    Err(error) => {
                        self.script_error = Some(error);
                        return;
                    }
                }
            }
            return;
        }
        if let MeasureKind::Calculated { expression, .. } = &measure.kind {
            // Tick zero prepares the layout. Advancing state here would run
            // a self-referencing Calc twice before the first visible frame.
            if tick > 0 && due {
                let value = expression.value(tick as f64, &|index, bracketed| {
                    let source = &self.measures[index];
                    if bracketed {
                        let mut text = String::new();
                        source.write_text(&mut text, tick, 5);
                        formula::number(&text).unwrap_or_else(|_| formula::text_number(&text))
                    } else {
                        source.number(tick)
                    }
                });
                if let MeasureKind::Calculated {
                    value: previous, ..
                } = &mut self.measures[index].kind
                    && value.is_finite()
                {
                    *previous = value;
                }
            }
            return;
        }
        let override_time = if let MeasureKind::Time {
            source: Some(source),
            ..
        } = &self.measures[index].kind
        {
            let count = self.measures.len();
            let seconds = source.value(tick as f64, &|id, _| {
                if id >= count {
                    match &self.measures[id - count].kind {
                        MeasureKind::Time { seconds, .. } => *seconds,
                        _ => self.measures[id - count].number(tick),
                    }
                } else {
                    self.measures[id].number(tick)
                }
            });
            clock::from_seconds(seconds)
        } else {
            None
        };
        if let MeasureKind::WebParser(web) = &mut self.measures[index].kind
            && let Some(action) = web.poll()
        {
            self.read_web_references(deferred);
            if !action.is_empty() {
                deferred.push(action);
            }
        }
        let measure = &mut self.measures[index];
        if due {
            match &mut measure.kind {
                MeasureKind::Time {
                    format,
                    value,
                    numeric,
                    seconds,
                    ..
                } => {
                    let local_time = override_time.as_ref().unwrap_or(local_time);
                    *seconds = clock::seconds_since_1601(local_time);
                    *value = format.render(local_time).unwrap_or_default();
                    *numeric = if format.explicit {
                        formula::text_number(value)
                    } else {
                        *seconds
                    };
                }
                MeasureKind::Plugin {
                    instance: Some(plugin),
                    value,
                    text,
                    ..
                } => {
                    (*value, *text) = plugin.update();
                    if !measure.max_explicit {
                        measure.max = configured_plugin_max(None, plugin.max());
                    }
                }
                MeasureKind::WebParser(web) => web.start(tick, self.window),
                MeasureKind::Native(native) if !self.window.is_null() => {
                    if let Some(max) = native.sample() {
                        measure.max = max;
                    }
                }
                _ => {}
            }
        }
    }

    pub fn update(&mut self, tick: u64, local_time: &SYSTEMTIME) -> SkinChanges {
        let mut changes = SkinChanges::default();
        if let Some(entry) = &self.legacy_skin {
            let updates = entry.drain();
            for (key, value) in updates {
                let child = self.apply_commands(
                    vec![actions::Command::Bang(vec![
                        "!SetVariable".into(),
                        key,
                        value,
                    ])],
                    tick,
                );
                changes.drawing_changed |= child.drawing_changed;
                changes.effects.extend(child.effects);
            }
        }
        let mut commands = Vec::new();
        for index in 0..self.measures.len() {
            self.sample_one(index, tick, local_time, false, &mut changes);
            if self.script_error.is_some() {
                return changes;
            }
        }
        self.rebuild_script_meters(tick, &mut changes);
        self.read_web_references(&mut commands);
        self.conditions.update(&self.measures, tick, &mut commands);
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
        if !self.window.is_null() && !self.lifecycle.update.is_empty() {
            commands.push(self.lifecycle.update.clone());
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

    fn read_web_references(&mut self, commands: &mut Vec<String>) {
        for child in 0..self.measures.len() {
            let MeasureKind::WebParser(web) = &self.measures[child].kind else {
                continue;
            };
            let Some((parent, index)) = web.reference() else {
                continue;
            };
            let Some((base, value, version)) = self.measures.iter().find_map(|m| {
                let MeasureKind::WebParser(p) = &m.kind else {
                    return None;
                };
                (m.name == parent && p.version() != web.parent_version()).then(|| {
                    (
                        p.base_url().to_owned(),
                        p.capture(index).to_owned(),
                        p.version(),
                    )
                })
            }) else {
                continue;
            };
            if let MeasureKind::WebParser(web) = &mut self.measures[child].kind
                && let Some(action) = web.set_reference(base, value, version, self.window)
                && !action.is_empty()
            {
                commands.push(action);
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

fn styled_meter_options<'a>(
    section: &str,
    raw: &Options,
    variables: &Options,
    style: impl Fn(&str) -> Option<&'a Options>,
) -> Options {
    let options = expand_options(raw, variables);
    let mut styled = Options::new();
    for name in option(&options, "meterstyle", "").split('|') {
        if let Some(options) = style(&name.trim().to_ascii_lowercase()) {
            styled.extend(expand_options(options, variables));
        }
    }
    styled.extend(options);
    for value in styled.values_mut() {
        *value = replace_current_section(value, section);
    }
    styled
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

#[derive(Clone, Copy)]
struct NumberFormat {
    decimals: usize,
    scale: f64,
    percent: bool,
    base: Option<f64>,
    force_kilo: bool,
}

impl From<usize> for NumberFormat {
    fn from(decimals: usize) -> Self {
        Self {
            decimals,
            scale: 1.0,
            percent: false,
            base: None,
            force_kilo: false,
        }
    }
}

impl NumberFormat {
    fn parse(options: &Options) -> Result<Self, String> {
        let scale = option(options, "scale", "1");
        let autoscale = option(options, "autoscale", "0");
        let force_kilo = autoscale.ends_with(['k', 'K']);
        let base = match autoscale.trim_end_matches(['k', 'K']) {
            "" | "0" => None,
            "1" => Some(1024.0),
            "2" => Some(1000.0),
            mode => return Err(format!("unsupported AutoScale={mode}")),
        };
        let percent = integer_option(options, "percentual", 0)? != 0;
        let default_decimals = i32::from(scale.contains('.') || (base.is_some() && !percent));
        let precision = integer_option(options, "numofdecimals", -1)?;
        let decimals = if precision < 0 {
            default_decimals
        } else {
            precision.clamp(0, 12)
        } as usize;
        Ok(Self {
            decimals,
            scale: parse_number(scale)?,
            percent,
            base,
            force_kilo,
        })
    }

    fn write(&self, output: &mut String, measure: &Measure, tick: u64) {
        self.write_number(output, measure.number(tick), measure.min, measure.max);
    }

    fn write_number(&self, output: &mut String, mut value: f64, min: f64, max: f64) {
        let mut suffix = "";
        if self.percent {
            value = relative_value(value, min, max) * 100.0;
        } else if let Some(base) = self.base {
            suffix = " ";
            for unit in [" k", " M", " G", " T"] {
                if value < base && !(self.force_kilo && unit == " k") {
                    break;
                }
                value /= base;
                suffix = unit;
            }
        } else {
            value /= self.scale;
        }
        let _ = write!(output, "{:.*}{suffix}", self.decimals, value);
    }
}

fn write_pieces(
    text: &mut String,
    pieces: &[TextPiece],
    measures: &[Measure],
    tick: u64,
    format: impl Into<NumberFormat>,
) {
    let format = format.into();
    text.clear();
    for piece in pieces {
        match piece {
            TextPiece::Literal(literal) => text.push_str(literal),
            TextPiece::Measure(index) => measures[*index].write_text(text, tick, format),
        }
    }
}

fn display_variables(variables: &mut Options, selection: &Selection) {
    use windows_sys::Win32::Graphics::Gdi::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    unsafe extern "system" fn collect(h: HMONITOR, _: HDC, _: *mut RECT, data: isize) -> i32 {
        let out = unsafe { &mut *(data as *mut Vec<MONITORINFOEXW>) };
        let mut info: MONITORINFOEXW = unsafe { std::mem::zeroed() };
        info.monitorInfo.cbSize = std::mem::size_of_val(&info) as u32;
        if unsafe { GetMonitorInfoW(h, &mut info.monitorInfo) } != 0 {
            out.push(info);
        }
        1
    }
    let mut displays: Vec<MONITORINFOEXW> = Vec::new();
    unsafe {
        EnumDisplayMonitors(
            std::ptr::null_mut(),
            std::ptr::null(),
            Some(collect),
            &mut displays as *mut _ as isize,
        );
    }
    let mut values = |prefix: &str, suffix: &str, area: &RECT| {
        for (axis, v) in [
            ("x", area.left),
            ("y", area.top),
            ("width", area.right - area.left),
            ("height", area.bottom - area.top),
        ] {
            variables.insert(format!("{prefix}{axis}{suffix}"), v.to_string());
        }
    };
    let mut current = None;
    let mut primary = None;
    for (ordinal, display) in displays.iter().enumerate() {
        let info = &display.monitorInfo;
        let n = display
            .szDevice
            .iter()
            .position(|c| *c == 0)
            .unwrap_or(display.szDevice.len());
        let name = String::from_utf16_lossy(&display.szDevice[..n]);
        let suffix = format!(
            "@{}",
            name.to_uppercase()
                .rsplit_once("DISPLAY")
                .and_then(|(_, id)| id.parse::<usize>().ok())
                .unwrap_or(ordinal + 1)
        );
        values("screenarea", &suffix, &info.rcMonitor);
        values("workarea", &suffix, &info.rcWork);
        if info.dwFlags & MONITORINFOF_PRIMARY != 0 {
            values("pscreenarea", "", &info.rcMonitor);
            values("pworkarea", "", &info.rcWork);
            primary = Some(info);
        }
        if (info.rcMonitor.left..info.rcMonitor.right).contains(&selection.x)
            && (info.rcMonitor.top..info.rcMonitor.bottom).contains(&selection.y)
        {
            current = Some(info);
        }
    }
    if let Some(info) = current.or(primary) {
        values("screenarea", "", &info.rcMonitor);
        values("workarea", "", &info.rcWork);
    }
    unsafe {
        let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
        values(
            "vscreenarea",
            "",
            &RECT {
                left: x,
                top: y,
                right: x + GetSystemMetrics(SM_CXVIRTUALSCREEN),
                bottom: y + GetSystemMetrics(SM_CYVIRTUALSCREEN),
            },
        );
    }
    variables.insert("currentconfigx".into(), selection.x.to_string());
    variables.insert("currentconfigy".into(), selection.y.to_string());
}

impl Measure {
    fn condition_action(&mut self, tick: u64) -> Option<String> {
        if self.disabled || self.paused {
            return None;
        }
        let action = self.action.as_ref()?;
        let passes = match &action.predicate {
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
            MeasureKind::Script(ref lua) => lua.number,
            MeasureKind::Counter => (if self.paused { self.paused_tick } else { tick }) as f64,
            MeasureKind::Time { numeric, .. } => numeric,
            MeasureKind::Calculated { value, .. } => value,
            MeasureKind::Text(ref text) => formula::text_number(text),
            MeasureKind::WebParser(ref web) => formula::text_number(web.value()),
            MeasureKind::Plugin { value, .. } => value,
            MeasureKind::SystemVersion(_, value) => value,
            MeasureKind::Native(ref native) => native.value,
            _ => 0.0,
        };
        if self.invert {
            self.max - value + self.min
        } else {
            value
        }
    }

    fn fraction(&self, tick: u64) -> f64 {
        relative_value(self.number(tick), self.min, self.max)
    }

    fn text_value(&self) -> Option<&str> {
        match &self.kind {
            MeasureKind::Text(text) | MeasureKind::Time { value: text, .. } => Some(text),
            MeasureKind::Plugin { text, .. } => text.as_deref(),
            MeasureKind::SystemVersion(text, _) => Some(text),
            MeasureKind::Script(lua) => lua.text.as_deref(),
            MeasureKind::WebParser(web) => Some(web.value()),
            MeasureKind::Native(native) => native.text.as_deref(),
            _ => None,
        }
    }

    fn write_text(&self, output: &mut String, tick: u64, format: impl Into<NumberFormat>) {
        let start = output.len();
        if let Some(text) = self.text_value() {
            output.push_str(text);
        } else {
            format.into().write(output, self, tick);
        }
        if let Some(rules) = &self.substitutions {
            apply_substitutions(output, start, rules);
        }
    }
}

fn relative_value(value: f64, min: f64, max: f64) -> f64 {
    if max == min {
        return 1.0;
    }
    (value.min(max).max(min) - min) / (max - min)
}

fn apply_substitutions(output: &mut String, start: usize, rules: &[Substitution]) {
    for substitution in rules {
        let value = &output[start..];
        let Substitution::Literal(from, to) = substitution else {
            if let Substitution::Pattern(pattern, replacement) = substitution
                && let Ok(std::borrow::Cow::Owned(replaced)) =
                    pattern.try_replacen(value, 0, replacement.as_str())
            {
                output.truncate(start);
                output.push_str(&replaced);
            }
            continue;
        };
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
        .map(|(key, value)| {
            let dynamic_mouse = ((key.ends_with("action") && key.contains("mouse"))
                || key == "buttoncommand")
                && option(options, "dynamicvariables", "0") == "1";
            (
                key.clone(),
                if dynamic_mouse {
                    value.clone()
                } else {
                    expand_variables(value, variables, 0)
                },
            )
        })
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

fn option_number(value: &str, default: f64) -> Result<f64, String> {
    if value.matches('#').count() >= 2 {
        // ConfigParser falls back to the option default for an invalid formula.
        // Non-formula options use the numeric prefix, even when it is empty.
        Ok(if value.trim_start().starts_with('(') {
            default
        } else {
            formula::text_number(value)
        })
    } else {
        parse_number(value)
    }
}

fn parse_measure(
    name: &str,
    options: &Options,
    names: &HashMap<String, usize>,
    folder: &Path,
) -> Result<Measure, String> {
    let divider = integer_option(options, "updatedivider", 1)?;
    let mut measure_type = option(options, "measure", "").to_ascii_lowercase();
    let mut dll = option(options, "plugin", "");
    if measure_type == "plugin" {
        if let Some((directory, filename)) = dll.split_once(['\\', '/'])
            && directory.eq_ignore_ascii_case("Plugins")
        {
            dll = filename;
        }
        let stem = Path::new(dll)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if dll
            == Path::new(dll)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
            && Path::new(dll)
                .extension()
                .is_none_or(|s| s.eq_ignore_ascii_case("dll"))
            && matches!(
                stem.as_str(),
                "webparser"
                    | "mediakey"
                    | "recyclemanager"
                    | "sysinfo"
                    | "nowplaying"
                    | "wifistatus"
                    | "process"
            )
        {
            measure_type = stem;
        }
    }
    let kind = match measure_type.as_str() {
        "script" => MeasureKind::Script(Box::new(script::Script::new(name, folder, options)?)),
        "calc" => {
            let formula = option(options, "formula", "0");
            let expression = if formula.matches('#').count() >= 2 {
                formula::Expression::Literal(0.0)
            } else {
                formula::Expression::calc(formula, names, options)?
            };
            match expression {
                formula::Expression::Literal(value) if value.is_finite() => {
                    MeasureKind::Number(value)
                }
                formula::Expression::Literal(_) => {
                    return Err(format!("non-finite Calc result for {formula:?}"));
                }
                formula::Expression::Counter if divider == 1 => MeasureKind::Counter,
                expression => MeasureKind::Calculated {
                    expression: Box::new(expression),
                    value: 0.0,
                },
            }
        }
        "time" => {
            let format = clock::Format::new(
                option(options, "format", ""),
                option(options, "formatlocale", ""),
            );
            let value = format.render(&clock::local())?;
            MeasureKind::Time {
                format,
                value,
                numeric: 0.0,
                seconds: 0.0,
                source: clock::timestamp_formula(options.get("timestamp"), names)?,
            }
        }
        // MediaKey sends commands on ExecuteBang. Its sampled numeric value is zero.
        "mediakey" => MeasureKind::MediaKey,
        "plugin" => MeasureKind::Plugin {
            name: if dll.is_empty() {
                return Err("Plugin name is empty".into());
            } else {
                dll.to_owned()
            },
            instance: None,
            value: 0.0,
            text: None,
        },
        "string" => MeasureKind::Text(option(options, "string", "").to_owned()),
        "sysinfo" if option(options, "sysinfotype", "").eq_ignore_ascii_case("os_version") => {
            let (text, number) = windows_version()?;
            MeasureKind::SystemVersion(text, number)
        }
        "sysinfo" if option(options, "sysinfotype", "").eq_ignore_ascii_case("user_name") => {
            let mut buffer = [0_u16; 257];
            let mut length = buffer.len() as u32;
            if unsafe {
                windows_sys::Win32::System::WindowsProgramming::GetUserNameW(
                    buffer.as_mut_ptr(),
                    &mut length,
                )
            } == 0
            {
                return Err(format!("GetUserNameW: {}", std::io::Error::last_os_error()));
            }
            MeasureKind::Text(String::from_utf16_lossy(
                &buffer[..length.saturating_sub(1) as usize],
            ))
        }
        "webparser" => {
            let rate = u64::from(integer_option(options, "updaterate", 600)?.max(1) as u32)
                * u64::from(divider.max(1) as u32);
            let index = usize::try_from(integer_option(options, "stringindex", 0)?)
                .map_err(|_| "WebParser StringIndex must be nonnegative")?;
            MeasureKind::WebParser(Box::new(
                WebMeasure::parse(
                    option(options, "url", ""),
                    option(options, "regexp", ""),
                    index,
                    rate,
                    option(options, "finishaction", ""),
                )?
                .configure(options, folder)?,
            ))
        }
        kind => MeasureKind::Native(Box::new(native::NativeMeasure::parse(kind, options)?)),
    };
    let defaults = match &kind {
        MeasureKind::Native(m) => m.limits(),
        _ => None,
    };
    let min = if let Some((lo, _)) = defaults {
        lo
    } else {
        parse_number(option(options, "minvalue", "0"))?
    };
    let max = options
        .get("maxvalue")
        .filter(|value| !value.is_empty())
        .map(|value| parse_number(value))
        .transpose()?;
    Ok(Measure {
        name: name.to_owned(),
        groups: groups(options, "group"),
        on_update: option(options, "onupdateaction", "").into(),
        kind,
        min,
        max: max.unwrap_or(defaults.map_or(1.0, |(_, hi)| hi)),
        max_explicit: max.is_some(),
        invert: option(options, "invertmeasure", "0") == "1",
        disabled: option(options, "disabled", "0") == "1",
        paused: option(options, "paused", "0") == "1",
        paused_tick: 0,
        divider,
        substitutions: parse_substitutions(
            option(options, "substitute", ""),
            option(options, "regexpsubstitute", "0") == "1",
        )?,
        dynamic_string: if measure_type == "string"
            && option(options, "dynamicvariables", "0") == "1"
        {
            let pieces = compile_text_mode(option(options, "string", ""), options, names, true)?;
            pieces
                .iter()
                .any(|p| matches!(p, TextPiece::Measure(_)))
                .then_some(pieces)
        } else {
            None
        },
        action: parse_measure_action(name, options)?,
    })
}

fn parse_measure_action(_name: &str, options: &Options) -> Result<Option<MeasureAction>, String> {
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
    Ok(None)
}

fn configured_plugin_max(explicit: Option<f64>, reported: f64) -> f64 {
    explicit.unwrap_or(if reported == 0.0 { 1.0 } else { reported })
}

enum Substitution {
    Literal(String, String),
    Pattern(Box<fancy_regex::Regex>, String),
}

fn parse_substitutions(
    source: &str,
    regexp: bool,
) -> Result<Option<std::rc::Rc<[Substitution]>>, String> {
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
    if pairs.is_empty() {
        return Ok(None);
    }
    pairs
        .into_iter()
        .map(|(from, to)| {
            if !regexp {
                return Ok(Substitution::Literal(from, to));
            }
            let pattern = fancy_regex::Regex::new(if from.is_empty() { "^$" } else { &from })
                .map_err(|e| format!("RegExpSubstitute: {e}"))?;
            let mut replacement = String::new();
            let mut chars = to.chars().peekable();
            while let Some(c) = chars.next() {
                if c == '\\' && chars.peek().is_some_and(char::is_ascii_digit) {
                    replacement.push_str("${");
                    while chars.peek().is_some_and(char::is_ascii_digit) {
                        replacement.push(chars.next().unwrap());
                    }
                    replacement.push('}');
                } else {
                    if c == '$' {
                        replacement.push('$');
                    }
                    replacement.push(c);
                }
            }
            Ok(Substitution::Pattern(Box::new(pattern), replacement))
        })
        .collect::<Result<std::rc::Rc<[_]>, _>>()
        .map(Some)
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
        option_number(value, f64::from(default))
            .map(|value| value as i32)
            .map_err(|_| format!("invalid {key}={value:?}"))
    })
}

fn read_position(value: &str, default: Option<i32>) -> Option<MeterPosition> {
    let value = value.trim();
    let (offset, build): (&str, fn(i32) -> MeterPosition) =
        if let Some(value) = value.strip_suffix('r') {
            (value, MeterPosition::Relative)
        } else if let Some(value) = value.strip_suffix('R') {
            (value, MeterPosition::After)
        } else {
            (value, MeterPosition::Absolute)
        };
    let offset = offset.trim();
    (if offset.is_empty() {
        Some(0)
    } else {
        parse_number(offset)
            .ok()
            .filter(|number| number.is_finite())
            .map(|number| number as i32)
            .or(default)
    })
    .map(build)
}

fn position(value: &str) -> MeterPosition {
    read_position(value, Some(0)).unwrap_or(MeterPosition::Absolute(0))
}

fn parse_meter(
    name: &str,
    options: &mut Options,
    measures: &[Measure],
    names: &HashMap<String, usize>,
    skin: &Path,
    typography: (bool, Option<&Path>),
    warnings: &mut Vec<String>,
) -> Result<Meter, String> {
    let numeric_options = dynamic::prepare(options, names, measures, typography)?;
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
            for index in 1.. {
                let key = if index == 1 {
                    "measurename".to_owned()
                } else {
                    format!("measurename{index}")
                };
                let Some(target) = options.get(&key).filter(|v| !v.is_empty()) else {
                    break;
                };
                if !names.contains_key(&target.to_ascii_lowercase()) {
                    warnings.push(format!("[{name}] {key}={target} does not name a measure"));
                    break;
                }
            }
            let size = option_number(option(options, "fontsize", "10"), 10.0)?.clamp(1.0, 512.0);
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
            let dynamic = option(options, "dynamicvariables", "0") == "1";
            let pieces = compile_pieces(template, options, names, dynamic, Some(measures))?;
            let format = NumberFormat::parse(options)?;
            let mut text = String::new();
            write_pieces(&mut text, &pieces, measures, 1, format);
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
                .unwrap_or_else(|| {
                    crate::desktop::render::text_extent(&text, size, face, bold, italic)
                });
            let width = integer_option(options, "w", natural_width)?;
            let height = integer_option(options, "h", natural_height)?;
            let (align, vertical) = text_alignment(option(options, "stringalign", ""))
                .unwrap_or((TextAlign::Left, VerticalAlign::Top));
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
                vertical,
                background,
            };
            let binding = if pieces
                .iter()
                .any(|piece| matches!(piece, TextPiece::Measure(_)))
                || !inline_rules.is_empty()
            {
                Binding::Text {
                    pieces,
                    format,
                    inline_rules,
                }
            } else {
                Binding::Static
            };
            (width, height, kind, binding)
        }
        "line" => (
            integer_option(options, "w", 0)?,
            integer_option(options, "h", 0)?,
            MeterKind::Line(graph::Line::parse(options, names)?),
            Binding::Static,
        ),
        "bitmap" => {
            let bitmap =
                bitmap::Bitmap::parse(options, names, skin.parent().unwrap_or(Path::new(".")))?;
            let (width, height) = bitmap.size();
            (width, height, MeterKind::Bitmap(bitmap), Binding::Static)
        }
        "histogram" => (
            integer_option(options, "w", 0)?,
            integer_option(options, "h", 0)?,
            MeterKind::Histogram {
                graph: histogram::Histogram::parse(options, names)?,
                background,
            },
            Binding::Static,
        ),
        "roundline" => {
            let number =
                |name, default| parse_number(option(options, name, default)).map(|n| n as f32);
            let flag = |name, default| integer_option(options, name, default).map(|v| v != 0);
            let line = crate::shape::RoundLine {
                width: number("linewidth", "1")?,
                length: number("linelength", "20")?,
                start: number("linestart", "-1")?,
                angle: number("startangle", "0")?,
                sweep: number("rotationangle", "6.2832")?,
                length_shift: if flag("controllength", 0)? {
                    number("lengthshift", "0")?
                } else {
                    0.0
                },
                start_shift: if flag("controlstart", 0)? {
                    number("startshift", "0")?
                } else {
                    0.0
                },
                control_angle: flag("controlangle", 1)?,
                solid: flag("solid", 0)?,
                antialias: flag("antialias", 0)?,
                color: color_option(options, "linecolor", [0, 0, 0, 255])?,
            };
            let remainder = integer_option(
                options,
                "valueremainder",
                integer_option(options, "valuereminder", 0)?,
            )?
            .max(0) as u32;
            let binding = names
                .get(&option(options, "measurename", "").to_ascii_lowercase())
                .map_or(Binding::Static, |&measure| Binding::RoundLine {
                    measure,
                    remainder,
                });
            (
                integer_option(options, "w", 0)?,
                integer_option(options, "h", 0)?,
                MeterKind::RoundLine {
                    line,
                    fraction: 1.0,
                    background,
                },
                binding,
            )
        }
        "bar" if options.get("barimage").is_some_and(|v| !v.is_empty()) => {
            let image = Image::load_shared(
                &skin
                    .parent()
                    .unwrap_or(Path::new("."))
                    .join(option(options, "barimage", "")),
            )?;
            let (w, h) = image.size();
            let measure = measure_index(names, option(options, "measurename", ""))?;
            (
                w,
                h,
                MeterKind::ImageBar {
                    image,
                    measure,
                    fraction: 0.,
                    horizontal: option(options, "barorientation", "vertical")
                        .eq_ignore_ascii_case("horizontal"),
                    flip: integer_option(options, "flip", 0)? != 0,
                    border: integer_option(options, "barborder", 0)?.max(0),
                    tint: color_option(options, "imagetint", [255; 4])?,
                    background,
                },
                Binding::Static,
            )
        }
        "bar" => {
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
            let layers = combine::layers(options)?;
            let mut right = 0;
            let mut bottom = 0;
            for layer in &layers {
                let bounds = layer.bounds(0, 0);
                let pad = layer
                    .stroke
                    .as_ref()
                    .map_or(0, |(_, w)| (w / 2.0).ceil() as i32);
                right = right.max(bounds.right.saturating_add(pad));
                bottom = bottom.max(bounds.bottom.saturating_add(pad));
            }
            let width = integer_option(options, "w", right)?;
            let height = integer_option(options, "h", bottom)?;
            let kind = MeterKind::Shape { layers };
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
        "image" | "button" | "rotator" => {
            let button = option(options, "meter", "").eq_ignore_ascii_case("button");
            let rotator = option(options, "meter", "").eq_ignore_ascii_case("rotator");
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
            let tiled = integer_option(options, "tile", 0)? != 0;
            let mask = image_path(
                skin.parent().unwrap_or(Path::new(".")),
                option(options, "maskimagename", ""),
            )
            .map(|p| Image::load_shared(&p))
            .transpose()?;
            let mask_size = mask.as_ref().map(Image::size);
            let layout = crate::image::ImageLayout::new(
                tiled,
                integer_option(options, "preserveaspectratio", 0)?,
                mask,
                option(options, "scalemargins", ""),
            )?;
            let (native_width, native_height) = mask_size
                .or_else(|| image.as_ref().map(Image::size))
                .unwrap_or((0, 0));
            let frame = button.then_some({
                if native_width >= native_height {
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
                layout: layout.map(Box::new),
                rotation: if rotator {
                    Some(Rotation {
                        measure: measure_index(names, option(options, "measurename", ""))?,
                        remainder: integer_option(
                            options,
                            "valueremainder",
                            integer_option(options, "valuereminder", 0)?,
                        )?,
                        start: parse_number(option(options, "startangle", "0"))?,
                        sweep: options
                            .get("rotationangle")
                            .map_or(Ok(std::f64::consts::TAU), |v| parse_number(v))?,
                        pivot: [
                            parse_number(option(options, "offsetx", "0"))? as f32,
                            parse_number(option(options, "offsety", "0"))? as f32,
                        ],
                        angle: 0.0,
                    })
                } else {
                    None
                },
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
            let mut width = integer_option(options, "w", if rotator { 0 } else { image_width })?;
            let mut height = integer_option(options, "h", if rotator { 0 } else { image_height })?;
            if !rotator && !tiled && image_width > 0 && image_height > 0 {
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
    let hidden_pieces = if hidden.contains('[') {
        let pieces = compile_text_mode(hidden, options, names, true)?;
        pieces
            .iter()
            .any(|piece| matches!(piece, TextPiece::Measure(_)))
            .then_some(pieces)
    } else {
        None
    };
    let visible = if let Some(pieces) = &hidden_pieces {
        let mut value = String::new();
        write_pieces(&mut value, pieces, measures, 0, 10);
        !meter_hidden(&value)
    } else {
        !meter_hidden(hidden)
    };
    Ok(Meter {
        name: name.to_owned(),
        groups: groups(options, "group"),
        x: 0,
        y: 0,
        position,
        width,
        height,
        kind,
        background_gradient: if options.contains_key("solidcolor2") {
            let other = color_option(options, "solidcolor2", background)?;
            (background != other).then_some(Paint::Linear {
                angle: parse_number(option(options, "gradientangle", "0"))? as f32,
                stops: vec![(0., background), (1., other)],
            })
        } else {
            None
        },
        visible,
        hidden: hidden_pieces.filter(|_| option(options, "dynamicvariables", "0") == "1"),
        numeric_options,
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
    compile_pieces(template, options, measures, dynamic, None)
}

fn compile_pieces(
    template: &str,
    options: &Options,
    measures: &HashMap<String, usize>,
    dynamic: bool,
    initial: Option<&[Measure]>,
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
                .filter(|(name, _)| digits > 0 && measures.contains_key(&name.to_ascii_lowercase()))
        } else if character == '[' && (dynamic || initial.is_some()) {
            after
                .split_once(']')
                .filter(|(name, _)| measures.contains_key(&name.to_ascii_lowercase()))
        } else {
            None
        };
        if let Some((name, rest)) = token {
            if character == '['
                && !dynamic
                && let Some(values) = initial
            {
                values[measure_index(measures, name)?].write_text(&mut literal, 0, 5);
                remaining = rest;
                continue;
            }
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

pub struct ShapeLayer {
    pub path: Option<crate::shape::VectorPath>,
    pub rectangle: [i32; 4],
    pub outline: crate::shape::Outline,
    pub fill: Paint,
    pub stroke: Option<(Paint, f32)>,
}
impl ShapeLayer {
    pub fn bounds(&self, x: i32, y: i32) -> RECT {
        let [l, t, w, h] = self.rectangle;
        let left = x.saturating_add(l);
        let top = y.saturating_add(t);
        RECT {
            left,
            top,
            right: left.saturating_add(w),
            bottom: top.saturating_add(h),
        }
    }
}
fn read_shape(options: &Options, raw: &str) -> Result<ShapeLayer, String> {
    let mut parts = raw.split('|').map(str::trim);
    let rectangle = parts.next().unwrap_or_default();
    let Some((kind, coordinates)) = rectangle.split_once(char::is_whitespace) else {
        return Err("expected Shape=Rectangle X,Y,W,H".into());
    };
    let kind = kind.to_ascii_lowercase();
    let mut path = None;
    let mut filled = true;
    let (mut rectangle, outline) = if matches!(kind.as_str(), "rectangle" | "ellipse") {
        let v = crate::shape::coordinates(coordinates)?;
        match (kind.as_str(), v.as_slice()) {
            ("rectangle", [x, y, w, h, rest @ ..]) if rest.len() <= 2 => (
                [*x, *y, *w, *h].map(|a| a.round() as i32),
                crate::shape::Outline::Rectangle(rest.first().copied().unwrap_or(0.)),
            ),
            ("ellipse", [cx, cy, rx, rest @ ..]) if rest.len() <= 1 => {
                let ry = rest.first().copied().unwrap_or(*rx);
                (
                    [cx - rx, cy - ry, 2. * rx, 2. * ry].map(|a| a.round() as i32),
                    crate::shape::Outline::Ellipse,
                )
            }
            _ => return Err(format!("invalid Shape={rectangle}")),
        }
    } else {
        let definition = if matches!(kind.as_str(), "path" | "path1") {
            options
                .get(&coordinates.trim().to_ascii_lowercase())
                .ok_or_else(|| format!("missing shape path {coordinates}"))?
        } else {
            coordinates
        };
        let (custom, closed) = crate::shape::VectorPath::parse(&kind, definition)?;
        filled = closed;
        let bounds = custom.bounds();
        path = Some(custom);
        (bounds, crate::shape::Outline::Rectangle(0.0))
    };
    let mut transforms = Vec::new();
    let mut order = Vec::new();
    let mut fill = Paint::Solid(if filled { [255; 4] } else { [0; 4] });
    let mut stroke = Paint::Solid([0, 0, 0, 255]);
    let mut stroke_width = if path.is_some() { 1.0 } else { 0.0 };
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
        } else if let Some((key, value)) = words.split_once(' ')
            && matches!(key, "scale" | "rotate" | "skew" | "offset")
        {
            transforms.push((key.to_owned(), crate::shape::coordinates(value)?));
        } else if let Some(value) = words.strip_prefix("transformorder ") {
            order = value.split(',').map(|k| k.trim().to_owned()).collect();
        } else if let Some(name) = words
            .strip_prefix("fill radialgradient ")
            .or_else(|| words.strip_prefix("fill radialgradient1 "))
        {
            fill = read_radial(options, name.trim())?;
        } else if let Some(name) = words
            .strip_prefix("stroke radialgradient ")
            .or_else(|| words.strip_prefix("stroke radialgradient1 "))
        {
            stroke = read_radial(options, name.trim())?;
        } else if let Some(name) = words
            .strip_prefix("fill lineargradient ")
            .or_else(|| words.strip_prefix("fill lineargradient1 "))
        {
            fill = read_gradient(options, name.trim())?;
        } else if let Some(name) = words
            .strip_prefix("stroke lineargradient ")
            .or_else(|| words.strip_prefix("stroke lineargradient1 "))
        {
            stroke = read_gradient(options, name.trim())?;
        } else if !part.is_empty() {
            return Err(format!("unsupported rectangle modifier {part:?}"));
        }
    }
    if !transforms.is_empty() {
        let mut v = if let Some(v) = path {
            v
        } else {
            crate::shape::VectorPath::outline(rectangle, outline)?
        };
        v.transform(&transforms, &order)?;
        rectangle = v.bounds();
        path = Some(v);
    }
    Ok(ShapeLayer {
        path,
        rectangle,
        outline,
        fill,
        stroke: (stroke_width > 0.0).then_some((stroke, stroke_width)),
    })
}

fn read_radial(options: &Options, name: &str) -> Result<Paint, String> {
    let raw = options
        .get(name)
        .ok_or_else(|| format!("missing radial gradient {name}"))?;
    let (geom, rest) = raw
        .split_once('|')
        .ok_or("radial gradient has no color stops")?;
    let values = crate::shape::coordinates(geom)?;
    let center = values
        .first_chunk::<2>()
        .copied()
        .ok_or("radial gradient requires center coordinates")?;
    let offset = values.get(2..4).map_or([0.; 2], |v| [v[0], v[1]]);
    let radius = values.get(4..6).map(|v| [v[0], v[1]]);
    let mut stops = Vec::new();
    for part in rest.split('|') {
        let (color, where_) = part
            .split_once(';')
            .ok_or("expected gradient color ; position")?;
        stops.push((
            parse_number(where_.trim())? as f32,
            parse_color(color.trim())?,
        ));
    }
    if stops.len() == 1 {
        stops.push((if stops[0].0 < 0.5 { 1. } else { 0. }, [0; 4]));
    }
    Ok(Paint::Radial {
        center,
        offset,
        radius,
        stops,
    })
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

    #[test]
    fn configuration_aliases_preserve_variants_and_component_boundaries() {
        let mut skin = Skin::from_ini(
            "[Variables]\nSuite=Current\n[ConfigAliases]\n\
             Old\\Dates=#Suite#\\Dates\nOld\\Gallery\\Main.ini=#Suite#\\Gallery\\Gallery.ini\n\
             [Box]\nMeter=Image\nW=8\nH=8\n",
        )
        .unwrap();
        assert_eq!(
            skin.config_target("OLD/Dates/Extra/Config", Some("Config.ini")),
            (
                "Current\\Dates\\Extra\\Config".into(),
                Some("Config.ini".into())
            )
        );
        assert_eq!(
            skin.config_target("Old\\Gallery", Some("MAIN.INI")),
            ("Current\\Gallery".into(), Some("Gallery.ini".into()))
        );
        assert_eq!(
            skin.config_target("Old\\Dates2", None),
            ("Old\\Dates2".into(), None)
        );
        assert!(matches!(
            skin.apply_actions("[!ToggleConfig \"Old\\Dates\\Extra\" \"Day.ini\"]", 0)
                .effects
                .as_slice(),
            [SkinEffect::Activate { toggle: true, .. }]
        ));
    }

    #[test]
    fn legacy_measure_commands_share_the_regular_command_and_target() {
        let mut skin = Skin::from_ini("[Text]\nMeter=String\nText=sample").unwrap();
        for (action, expected_target) in [
            (r#"!CommandMeasure "Player Play Now""#, "*"),
            (r#"!PluginBang "Player Play Now" Media"#, "Media"),
            (r#"!CommandMeasure Player "Play Now" Media"#, "Media"),
        ] {
            let changes = skin.apply_external_actions(action, 1);
            assert!(
                matches!(changes.effects.as_slice(), [SkinEffect::Route { target, command, group: false }]
                if target == expected_target && command == &["!commandmeasure", "Player", "Play Now"])
            );
        }
    }

    #[test]
    fn external_broadcast_target_and_internal_skin_target_remain_distinct() {
        let mut skin = Skin::from_ini("[Text]\nMeter=String\nText=sample").unwrap();
        let internal = skin.apply_actions("!Hide", 1);
        assert!(matches!(
            internal.effects.as_slice(),
            [SkinEffect::Visibility {
                show: Some(false),
                ..
            }]
        ));
        for (command, target) in [
            ("!Hide", "*"),
            ("!RainmeterHide", "*"),
            ("!Hide Target", "Target"),
            ("!Hide \"\"", "*"),
        ] {
            let external = skin.apply_external_actions(command, 1);
            assert!(
                matches!(external.effects.as_slice(), [SkinEffect::Route { target: actual, group: false, command }] if actual == target && command == &["!hide"])
            );
        }
        let group = skin.apply_external_actions("!HideGroup Desktop", 1);
        assert!(
            matches!(group.effects.as_slice(), [SkinEffect::Route {target, group: true, ..}] if target=="Desktop")
        );
        assert!(
            skin.apply_external_actions("!DeactivateConfig", 1)
                .effects
                .is_empty()
        );
        assert!(
            skin.apply_external_actions("!LsBoxHook", 1)
                .effects
                .is_empty()
        );
        let mut delayed = skin.apply_external_actions("[!Delay 20][!Hide]", 1);
        let Some(SkinEffect::Delay(_, tail)) = delayed.effects.pop() else {
            panic!("missing timer")
        };
        assert!(
            matches!(skin.resume_actions(tail,2).effects.as_slice(), [SkinEffect::Route {target, ..}] if target=="*")
        );
    }

    #[test]
    fn dynamic_mouse_launch_resolves_current_target_at_each_click() {
        let mut skin = Skin::from_ini(concat!(
            "[Variables]\nTarget=http://example.com/initial\n",
            "[Launch]\nMeter=Image\nW=50\nH=50\nSolidColor=0,0,0,255\nDynamicVariables=1\n",
            "LeftMouseUpAction=!Execute [\"#Target#\"]",
        ))
        .unwrap();
        for target in ["http://example.com/initial", "https://example.org/changed"] {
            let action = skin.mouse_command(MouseAction::Left, 25, 25).unwrap();
            let result = skin.apply_actions(&action, 1);
            assert!(
                matches!(result.effects.as_slice(), [SkinEffect::Open(actual)] if actual == &format!("\"{target}\""))
            );
            skin.apply_actions("!SetVariable Target https://example.org/changed", 1);
        }
    }

    #[test]
    fn delayed_commands_keep_order_and_resume_against_current_variables() {
        let mut skin = Skin::from_ini("[Box]\nMeter=Image\nW=8\nH=8\n").unwrap();
        let mut first = skin.apply_actions(
            "[!HideMeter Box][!Delay (6*7)][!ShowMeter Box][!Delay 15][!ActivateConfig Target \"#Variant#\"]", 1);
        assert!(!skin.meters[0].visible);
        let Some(SkinEffect::Delay(42, tail)) = first.effects.pop() else {
            panic!("missing first delay")
        };
        assert!(first.effects.is_empty());
        let mut second = skin.resume_actions(tail, 2);
        assert!(skin.meters[0].visible);
        let Some(SkinEffect::Delay(15, tail)) = second.effects.pop() else {
            panic!("missing second delay")
        };
        assert!(second.effects.is_empty());
        skin.apply_actions("!SetVariable Variant B.ini", 3);
        let final_step = skin.resume_actions(tail, 4);
        assert!(matches!(final_step.effects.as_slice(),
            [SkinEffect::Activate { config, file: Some(path), toggle: false }] if config=="Target" && path=="B.ini"));
    }

    #[test]
    fn updates_numbered_conditions_and_dynamic_calc_after_setting_a_variable() {
        let mut skin = Skin::from_ini(
            "[Variables]\nPage=1\n\
            [PageValue]\nMeasure=Calc\nFormula=#Page#\nDynamicVariables=1\n\
            IfCondition=#Page#=1\nIfTrueAction=[!HideMeterGroup Pages][!ShowMeter First]\n\
            IfCondition2=#Page#=2\nIfTrueAction2=[!HideMeterGroup Pages][!ShowMeter Second]\n\
            [First]\nMeter=String\nText=a\nGroup=Pages\n\
            [Second]\nMeter=String\nText=b\nGroup=Pages",
        )
        .unwrap();
        skin.update(1, &clock::local());
        assert!(skin.meters[0].visible && !skin.meters[1].visible);
        skin.apply_actions("[!SetVariable Page \"(#Page#+1)\"]", 1);
        skin.update(2, &clock::local());
        assert_eq!(skin.measures[0].number(2), 2.0);
        assert!(!skin.meters[0].visible && skin.meters[1].visible);
    }

    #[test]
    fn a_pending_web_lookup_cannot_erase_a_saved_setting() {
        let mut skin = Skin::from_ini("[Net]\nMeasure=WebParser\nURL=http://127.0.0.1/\nRegExp=(.*)\n\
            [Child]\nMeasure=WebParser\nURL=[Net]\nStringIndex=1\n[Display]\nMeter=String\nText=ready").unwrap();
        let changes = skin.apply_actions(
            "[!WriteKeyValue Variables A [Net]][!WriteKeyValue Variables B [Child]]",
            1,
        );
        assert!(changes.effects.is_empty());
        let literal = skin.apply_actions("[!WriteKeyValue Variables A reset]", 1);
        assert!(matches!(
            literal.effects.as_slice(),
            [SkinEffect::WriteKey(_)]
        ));
    }

    #[test]
    fn set_option_repositions_aligned_text_and_its_relative_meters() {
        let mut skin = Skin::from_ini(
            "[Canvas]\nMeter=Image\nW=200\nH=100\n\
             [Title]\nMeter=String\nX=20\nY=10\nW=60\nH=16\nText=Title\n\
             [Badge]\nMeter=Image\nX=2R\nY=2R\nW=10\nH=10\n",
        )
        .unwrap();
        let changes = skin.apply_actions(
            "[!SetOption Title StringAlign CENTER][!SetOption Title X \"(50 + 30)\"][!SetOption Title Y 24]",
            0,
        );
        assert!(changes.drawing_changed);
        assert_eq!((skin.meters[1].left(), skin.meters[1].y), (50, 24));
        assert_eq!((skin.meters[2].x, skin.meters[2].y), (142, 42));
        assert_eq!((skin.width, skin.height), (200, 100));

        let changes = skin.apply_actions(
            "[!SetOption Title StringAlign \"#Missing#\"][!SetOption Title X \"(#Missing# * 2)\"]",
            0,
        );
        assert!(!changes.drawing_changed);
        assert_eq!(skin.meters[1].left(), 50);
    }

    #[test]
    fn relative_coordinates_use_the_previous_string_anchor() {
        let skin = Skin::from_ini(
            "[Label]\nMeter=String\nStringAlign=Center\nX=100\nW=60\nH=16\nText=Label\n\
             [Row]\nMeter=Image\nX=2r\nW=10\nH=10\n\
             [AfterLabel]\nMeter=Image\nX=2R\nW=10\nH=10\n",
        )
        .unwrap();
        assert_eq!(skin.meters[0].left(), 70);
        assert_eq!(skin.meters[1].x, 102);
        assert_eq!(skin.meters[2].x, 114);
    }

    #[test]
    fn static_text_resolves_named_measure_when_it_reads_options() {
        let skin = Skin::from_ini(
            "[Variables]\nLabel=[Month]\n[Month]\nMeasure=String\nString=December\n\
            [Title]\nMeter=String\nText=#Label# [unknown]",
        )
        .unwrap();
        assert!(
            matches!(&skin.meters[0].kind, MeterKind::Text{text,..} if text=="December [unknown]")
        );
    }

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
    fn calc_updates_references_in_skin_order_and_keeps_self_state_between_updates() {
        let mut skin = Skin::from_ini(
            "[FromLater]\nMeasure=Calc\nFormula=Timer+1\n\
             [Source]\nMeasure=String\nString=05\nSubstitute=\"05\":\"20\"\n\
             [Timer]\nMeasure=Calc\nFormula=(timer + 1) % 60\n\
             [Sum]\nMeasure=Calc\nFormula=Timer+[Source]+Source\n\
             [Screen]\nMeter=String\nMeasureName=Sum\nText=%1",
        )
        .unwrap();
        let now = clock::local();
        for tick in 1..4 {
            skin.update(tick, &now);
            assert_eq!(skin.measures[0].number(tick), tick as f64);
            assert_eq!(skin.measures[2].number(tick), tick as f64);
            assert_eq!(skin.measures[3].number(tick), 25.0 + tick as f64);
        }
    }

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
        let mut measure = parse_measure("band", &options, &HashMap::new(), Path::new(".")).unwrap();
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
    fn measures_and_renders_secondary_shapes_and_line_history() {
        let mut skin=Skin::from_ini("[Rainmeter]\nUpdate=100\n[Counter]\nMeasure=Calc\nFormula=Counter\n[M]\nMeter=Shape\nShape=Rectangle 0,0,16,12 | StrokeWidth 0\nShape2=Rectangle 0,0,104,64 | StrokeWidth 0\n[Graph]\nMeter=Line\nMeasureName=Counter\nW=5\nH=5").unwrap();
        assert_eq!((skin.width, skin.height), (104, 64));
        let sys = unsafe { std::mem::zeroed() };
        for tick in 1..=9 {
            skin.update(tick, &sys);
        }
        let MeterKind::Line(graph) = &skin.meters[1].kind else {
            panic!("missing line")
        };
        assert!(graph.snapshot().contains("samples=5"));
    }

    #[test]
    fn rejects_missing_wifi_info_type() {
        let error = Skin::from_ini("[M]\nMeasure=WiFiStatus").err().unwrap();
        assert!(error.contains("WifiInfoType"));
    }
}
