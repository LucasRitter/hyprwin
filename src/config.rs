use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    error::Error,
    fmt, fs,
    io::{self, Write},
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use mlua::{Lua, Table, Value};
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS};
use windows::Win32::Storage::FileSystem::MoveFileW;
use windows::core::HSTRING;

use crate::{animation::Easing, layout::Direction};

const MOD_ALT: u32 = 1;
const MOD_CONTROL: u32 = 2;
const MOD_SHIFT: u32 = 4;
const MOD_WIN: u32 = 8;
const MAX_ANIMATION_MS: u64 = 10_000;
pub const DEFINITIONS: &str = include_str!("../examples/config/hyprwin.d.lua");

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum Action {
    Focus(Direction),
    Swap(Direction),
    Workspace(u8),
    MoveToWorkspace(u8),
    Float,
    Fullscreen,
    Exit,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct Binding {
    pub modifiers: u32,
    pub key: u32,
    pub action: Action,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Edge {
    Top,
    Bottom,
    Left,
    Right,
}

#[derive(Clone, Debug)]
pub struct StickyRule {
    pub exe: String,
    pub class: Option<String>,
    pub edge: Edge,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub inner_gap: i32,
    pub outer_gap: i32,
    pub animation_duration: Duration,
    pub easing: Easing,
    pub bindings: Vec<Binding>,
    pub float_rules: Vec<String>,
    pub sticky_rules: Vec<StickyRule>,
}

type FileContents = Result<Vec<u8>, io::ErrorKind>;
type ConfigFiles = Rc<RefCell<HashMap<PathBuf, FileContents>>>;

pub struct ConfigWatch {
    path: PathBuf,
    directory: bool,
    files: ConfigFiles,
}

impl ConfigWatch {
    pub fn new(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            directory: path.is_dir(),
            files: ConfigFiles::default(),
        }
    }

    pub fn changed(&self) -> bool {
        self.files
            .borrow()
            .iter()
            .any(|(path, contents)| fs::read(path).map_err(|error| error.kind()) != *contents)
    }

    pub fn load(&mut self) -> Result<Config, Box<dyn Error>> {
        self.files.borrow_mut().clear();
        let mut entries = if self.directory {
            vec![self.path.join("init.lua"), self.path.join("hyprwin.lua")]
        } else {
            vec![self.path.clone()]
        }
        .into_iter();
        let mut entry = entries.next().unwrap();
        let mut source = read_config_file(&self.files, &entry);
        if matches!(&source, Err(error) if error.kind() == io::ErrorKind::NotFound)
            && let Some(legacy) = entries.next()
        {
            let legacy_source = read_config_file(&self.files, &legacy);
            if !matches!(&legacy_source, Err(error) if error.kind() == io::ErrorKind::NotFound) {
                source = legacy_source;
                entry = legacy;
            }
        }
        let source =
            source.map_err(|error| config_error(format!("{}: {error}", entry.display())))?;
        let lua = Lua::new();
        set_module_searcher(
            &lua,
            entry.parent().unwrap_or(&entry).to_path_buf(),
            Rc::clone(&self.files),
        )?;
        let table = lua
            .load(&source)
            .set_name(format!("@{}", entry.display()))
            .eval()?;
        Config::parse_table(table)
    }
}

fn read_config_file(files: &ConfigFiles, path: &Path) -> io::Result<String> {
    let bytes = fs::read(path);
    files.borrow_mut().insert(
        path.to_owned(),
        bytes.as_ref().map(Clone::clone).map_err(io::Error::kind),
    );
    String::from_utf8(bytes?).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

impl Config {
    #[cfg(test)]
    pub fn load(path: &Path) -> Result<Self, Box<dyn Error>> {
        ConfigWatch::new(&std::path::absolute(path)?).load()
    }

    #[cfg(test)]
    pub fn load_or_create_default(folder: &Path) -> Result<Self, Box<dyn Error>> {
        Self::ensure_default(folder)?;
        Self::load(folder)
    }

    pub fn ensure_default(folder: &Path) -> Result<(), Box<dyn Error>> {
        for name in ["init.lua", "hyprwin.lua"] {
            if folder.join(name).try_exists()? {
                return Ok(());
            }
        }

        fs::create_dir_all(folder)
            .map_err(|error| config_error(format!("{}: {error}", folder.display())))?;
        let folder = fs::canonicalize(folder)?;
        // Install the entry file last, after its modules are ready.
        for (name, source) in [
            ("bar.lua", include_str!("../examples/config/bar.lua")),
            ("bsp.lua", include_str!("../examples/config/bsp.lua")),
            (
                "constants.lua",
                include_str!("../examples/config/constants.lua"),
            ),
            ("hyprwin.d.lua", DEFINITIONS),
            ("init.lua", include_str!("../examples/config/init.lua")),
        ] {
            let path = folder.join(name);
            install_default_file(&path, source)
                .map_err(|error| config_error(format!("{}: {error}", path.display())))?;
        }
        Ok(())
    }

    #[cfg(test)]
    fn parse_source(source: &str, name: &str) -> Result<Self, Box<dyn Error>> {
        let lua = Lua::new();
        Self::parse_table(lua.load(source).set_name(name).eval()?)
    }

    fn parse_table(config: Table) -> Result<Self, Box<dyn Error>> {
        let layout = optional_string(&config, "layout")?.unwrap_or_else(|| "bsp".to_owned());
        if layout != "bsp" {
            return Err(config_error(format!(
                "layout must be 'bsp', got '{layout}'"
            )));
        }

        let inner_gap = optional_nonnegative_i32(&config, "inner_gap")?.unwrap_or(8);
        let outer_gap = optional_nonnegative_i32(&config, "outer_gap")?.unwrap_or(8);
        let duration_ms =
            optional_nonnegative_u64(&config, "animation_duration_ms")?.unwrap_or(180);
        if duration_ms > MAX_ANIMATION_MS {
            return Err(config_error(format!(
                "animation_duration_ms must be at most {MAX_ANIMATION_MS}"
            )));
        }
        let easing = match config.get::<Value>("easing")? {
            Value::Nil => Easing::EaseOutCubic,
            Value::String(value) => match value.to_str()?.as_ref() {
                "linear" => Easing::Linear,
                "ease_in_out_cubic" => Easing::EaseInOutCubic,
                "ease_out_cubic" => Easing::EaseOutCubic,
                value => {
                    return Err(config_error(format!(
                        "easing must be 'linear', 'ease_in_out_cubic', 'ease_out_cubic', or a four-number Bézier array, got '{value}'"
                    )));
                }
            },
            Value::Table(table) => parse_bezier_easing(table)?,
            _ => {
                return Err(config_error(
                    "easing must be a string or a four-number Bézier array".to_owned(),
                ));
            }
        };
        let bindings = match config.get::<Value>("bindings")? {
            Value::Nil => default_bindings(),
            Value::Table(table) => parse_bindings(table)?,
            _ => return Err(config_error("bindings must be a table".to_owned())),
        };
        let float_rules = match config.get::<Value>("float_rules")? {
            Value::Nil => Vec::new(),
            Value::Table(table) => parse_float_rules(table)?,
            _ => {
                return Err(config_error(
                    "float_rules must be an array of executable names".to_owned(),
                ));
            }
        };
        let sticky_rules = match config.get::<Value>("sticky_rules")? {
            Value::Nil => Vec::new(),
            Value::Table(table) => parse_sticky_rules(table)?,
            _ => {
                return Err(config_error(
                    "sticky_rules must be an array of tables".to_owned(),
                ));
            }
        };

        Ok(Self {
            inner_gap,
            outer_gap,
            animation_duration: Duration::from_millis(duration_ms),
            easing,
            bindings,
            float_rules,
            sticky_rules,
        })
    }

    pub fn default() -> Self {
        Self {
            inner_gap: 8,
            outer_gap: 8,
            animation_duration: Duration::from_millis(180),
            easing: Easing::EaseOutCubic,
            bindings: default_bindings(),
            float_rules: Vec::new(),
            sticky_rules: Vec::new(),
        }
    }

    pub fn floats(&self, exe: &str) -> bool {
        self.float_rules
            .iter()
            .any(|rule| rule.eq_ignore_ascii_case(exe))
    }
}

fn install_default_file(path: &Path, source: &str) -> Result<(), Box<dyn Error>> {
    if path.try_exists()? {
        return Ok(());
    }
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let temporary = path.with_extension(format!("{}.{}.tmp", std::process::id(), stamp));
    let mut file = fs::File::create_new(&temporary)?;
    let written = file.write_all(source.as_bytes());
    drop(file);
    let result = written.map_err(Box::<dyn Error>::from).and_then(|()| {
        // Publish the complete file without replacing a file created during startup.
        let moved = unsafe {
            MoveFileW(
                &HSTRING::from(temporary.as_os_str()),
                &HSTRING::from(path.as_os_str()),
            )
        };
        match moved {
            Ok(()) => Ok(()),
            Err(error)
                if error.code() == ERROR_FILE_EXISTS.to_hresult()
                    || error.code() == ERROR_ALREADY_EXISTS.to_hresult() =>
            {
                Ok(())
            }
            Err(error) => Err(error.into()),
        }
    });
    let _ = fs::remove_file(temporary);
    result
}

fn set_module_searcher(lua: &Lua, folder: PathBuf, files: ConfigFiles) -> mlua::Result<()> {
    let package: Table = lua.globals().get("package")?;
    let searchers: Table = package.get("searchers")?;
    let search = lua.create_function(move |lua, name: String| {
        let segments = name.split('.');
        if segments.clone().any(|segment| {
            segment.is_empty()
                || !segment
                    .chars()
                    .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '-'))
        }) {
            return Err(mlua::Error::runtime(format!(
                "invalid config module name '{name}'"
            )));
        }
        let module = segments.fold(folder.clone(), |path, segment| path.join(segment));
        let candidates = [module.with_extension("lua"), module.join("init.lua")];
        for path in &candidates {
            match read_config_file(&files, path) {
                Ok(source) => {
                    let chunk = lua
                        .load(source)
                        .set_name(format!("@{}", path.display()))
                        .into_function()?;
                    let filename = lua.create_string(path.to_string_lossy().as_bytes())?;
                    return Ok((Value::Function(chunk), Value::String(filename)));
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(mlua::Error::runtime(format!("{}: {error}", path.display())));
                }
            }
        }
        let message = format!(
            "\n\tno config module at '{}' or '{}'",
            candidates[0].display(),
            candidates[1].display()
        );
        Ok((Value::String(lua.create_string(message)?), Value::Nil))
    })?;
    searchers.raw_set(2, search)
}

fn default_bindings() -> Vec<Binding> {
    let mut bindings = vec![
        binding(MOD_WIN | MOD_ALT, 0x20, Action::Float),
        binding(MOD_WIN, b'F' as u32, Action::Fullscreen),
        binding(MOD_WIN | MOD_CONTROL, b'Q' as u32, Action::Exit),
    ];
    for (key, direction) in [
        (0x25, Direction::Left),
        (0x26, Direction::Up),
        (0x27, Direction::Right),
        (0x28, Direction::Down),
    ] {
        bindings.push(binding(MOD_WIN | MOD_ALT, key, Action::Focus(direction)));
        bindings.push(binding(
            MOD_WIN | MOD_ALT | MOD_SHIFT,
            key,
            Action::Swap(direction),
        ));
    }
    for workspace in 1..=9 {
        let key = b'0' as u32 + u32::from(workspace);
        bindings.push(binding(
            MOD_WIN | MOD_CONTROL,
            key,
            Action::Workspace(workspace),
        ));
        bindings.push(binding(
            MOD_WIN | MOD_CONTROL | MOD_SHIFT,
            key,
            Action::MoveToWorkspace(workspace),
        ));
    }
    bindings
}

fn binding(modifiers: u32, key: u32, action: Action) -> Binding {
    Binding {
        modifiers,
        key,
        action,
    }
}

fn parse_bindings(table: Table) -> Result<Vec<Binding>, Box<dyn Error>> {
    let mut bindings = Vec::new();
    let mut keys = HashSet::new();
    for (index, value) in table.sequence_values::<Table>().enumerate() {
        let entry = value?;
        let modifiers = parse_modifiers(entry.get::<Table>("modifiers")?)?;
        let key_name = entry.get::<String>("key")?;
        let key = parse_key(&key_name).ok_or_else(|| {
            config_error(format!(
                "bindings[{}].key is unsupported: '{key_name}'",
                index + 1
            ))
        })?;
        let action = parse_action(&entry, index + 1)?;
        if !keys.insert((modifiers, key)) {
            return Err(config_error(format!(
                "duplicate hotkey at bindings[{}]",
                index + 1
            )));
        }
        bindings.push(binding(modifiers, key, action));
    }
    if bindings.is_empty() {
        return Err(config_error(
            "bindings must contain at least one binding".to_owned(),
        ));
    }
    Ok(bindings)
}

fn parse_modifiers(table: Table) -> Result<u32, Box<dyn Error>> {
    let mut modifiers = 0;
    for value in table.sequence_values::<String>() {
        let modifier = match value?.to_ascii_lowercase().as_str() {
            "alt" => MOD_ALT,
            "ctrl" | "control" => MOD_CONTROL,
            "shift" => MOD_SHIFT,
            "win" | "windows" => MOD_WIN,
            other => return Err(config_error(format!("unsupported modifier '{other}'"))),
        };
        if modifiers & modifier != 0 {
            return Err(config_error("duplicate modifier in hotkey".to_owned()));
        }
        modifiers |= modifier;
    }
    Ok(modifiers)
}

fn parse_action(entry: &Table, index: usize) -> Result<Action, Box<dyn Error>> {
    let name = entry.get::<String>("action")?;
    let action = match name.as_str() {
        "float" => Action::Float,
        "fullscreen" => Action::Fullscreen,
        "exit" => Action::Exit,
        "focus" => Action::Focus(parse_direction(entry, index)?),
        "swap" => Action::Swap(parse_direction(entry, index)?),
        "workspace" => Action::Workspace(parse_workspace(entry, index)?),
        "move_to_workspace" => Action::MoveToWorkspace(parse_workspace(entry, index)?),
        _ => {
            return Err(config_error(format!(
                "bindings[{index}].action is unsupported: '{name}'"
            )));
        }
    };
    Ok(action)
}

fn parse_direction(entry: &Table, index: usize) -> Result<Direction, Box<dyn Error>> {
    let direction = entry.get::<String>("direction")?;
    match direction.as_str() {
        "left" => Ok(Direction::Left),
        "right" => Ok(Direction::Right),
        "up" => Ok(Direction::Up),
        "down" => Ok(Direction::Down),
        _ => Err(config_error(format!(
            "bindings[{index}].direction must be left, right, up, or down"
        ))),
    }
}

fn parse_workspace(entry: &Table, index: usize) -> Result<u8, Box<dyn Error>> {
    let workspace = entry.get::<i64>("workspace")?;
    u8::try_from(workspace)
        .ok()
        .filter(|workspace| (1..=9).contains(workspace))
        .ok_or_else(|| config_error(format!("bindings[{index}].workspace must be from 1 to 9")))
}

fn parse_float_rules(table: Table) -> Result<Vec<String>, Box<dyn Error>> {
    let mut rules = Vec::new();
    for (index, value) in table.sequence_values::<String>().enumerate() {
        let rule = value?;
        if rule.is_empty() || rule.contains(['*', '?']) {
            return Err(config_error(format!(
                "float_rules[{}] must be a literal executable name",
                index + 1
            )));
        }
        rules.push(rule);
    }
    Ok(rules)
}

fn parse_sticky_rules(table: Table) -> Result<Vec<StickyRule>, Box<dyn Error>> {
    let mut entries = Vec::new();
    for entry in table.pairs::<Value, Table>() {
        let (key, rule) = entry.map_err(|error| {
            config_error(format!("sticky_rules must be an array of tables: {error}"))
        })?;
        let Value::Integer(index) = key else {
            return Err(config_error(
                "sticky_rules must use integer indices".to_owned(),
            ));
        };
        entries.push((index, rule));
    }
    entries.sort_unstable_by_key(|(index, _)| *index);
    let mut rules = Vec::with_capacity(entries.len());
    for (offset, (index, rule)) in entries.into_iter().enumerate() {
        if usize::try_from(index).ok() != Some(offset + 1) {
            return Err(config_error(
                "sticky_rules must be an array without holes".to_owned(),
            ));
        }
        let field = |key| {
            optional_string(&rule, key)
                .map_err(|error| config_error(format!("sticky_rules[{index}]: {error}")))
        };
        let exe = field("exe")?
            .filter(|exe| !exe.trim().is_empty() && !exe.contains(['/', '\\', ':', '*', '?', '\0']))
            .ok_or_else(|| {
                config_error(format!(
                    "sticky_rules[{index}].exe must be a literal executable name"
                ))
            })?;
        let class = field("class")?;
        if class
            .as_ref()
            .is_some_and(|class| class.trim().is_empty() || class.contains('\0'))
        {
            return Err(config_error(format!(
                "sticky_rules[{index}].class must be a nonempty window class"
            )));
        }
        let edge = match field("edge")?.as_deref() {
            Some("top") => Edge::Top,
            Some("bottom") => Edge::Bottom,
            Some("left") => Edge::Left,
            Some("right") => Edge::Right,
            _ => {
                return Err(config_error(format!(
                    "sticky_rules[{index}].edge must be 'top', 'bottom', 'left', or 'right'"
                )));
            }
        };
        rules.push(StickyRule { exe, class, edge });
    }
    Ok(rules)
}

fn parse_bezier_easing(table: Table) -> Result<Easing, Box<dyn Error>> {
    let mut controls = [None; 4];
    for pair in table.clone().pairs::<Value, Value>() {
        let (key, value) = pair.map_err(|_| {
            config_error("easing Bézier array must contain exactly four numeric values".to_owned())
        })?;
        let Value::Integer(index) = key else {
            return Err(config_error(
                "easing Bézier array must contain only indices 1 through 4".to_owned(),
            ));
        };
        if !(1..=4).contains(&index) {
            return Err(config_error(
                "easing Bézier array must contain only indices 1 through 4".to_owned(),
            ));
        }
        let value = match value {
            Value::Integer(number) => number as f64,
            Value::Number(number) => number,
            _ => {
                return Err(config_error(
                    "easing Bézier controls must be finite numbers from 0 to 1".to_owned(),
                ));
            }
        };
        if !value.is_finite() || !(0.0..=1.0).contains(&value) {
            return Err(config_error(
                "easing Bézier controls must be finite numbers from 0 to 1".to_owned(),
            ));
        }
        controls[(index - 1) as usize] = Some(value);
    }
    let [Some(x1), Some(y1), Some(x2), Some(y2)] = controls else {
        return Err(config_error(
            "easing Bézier array must contain exactly four numeric values with no holes".to_owned(),
        ));
    };
    Ok(Easing::CubicBezier { x1, y1, x2, y2 })
}

fn parse_key(key: &str) -> Option<u32> {
    let key = key.to_ascii_uppercase();
    match key.as_str() {
        "SPACE" => Some(0x20),
        "LEFT" => Some(0x25),
        "UP" => Some(0x26),
        "RIGHT" => Some(0x27),
        "DOWN" => Some(0x28),
        _ if key.len() == 1 && key.as_bytes()[0].is_ascii_alphanumeric() => {
            Some(u32::from(key.as_bytes()[0]))
        }
        _ if key.strip_prefix('F').is_some_and(|n| {
            n.parse::<u8>()
                .is_ok_and(|number| (1..=12).contains(&number))
        }) =>
        {
            key[1..].parse::<u32>().ok().map(|number| 0x70 + number - 1)
        }
        _ => None,
    }
}

fn optional_string(table: &Table, key: &str) -> Result<Option<String>, Box<dyn Error>> {
    match table.get::<Value>(key)? {
        Value::Nil => Ok(None),
        Value::String(value) => Ok(Some(value.to_str()?.to_owned())),
        _ => Err(config_error(format!("{key} must be a string"))),
    }
}

fn optional_nonnegative_i32(table: &Table, key: &str) -> Result<Option<i32>, Box<dyn Error>> {
    match table.get::<Value>(key)? {
        Value::Nil => Ok(None),
        Value::Integer(value) if (0..=i64::from(i32::MAX)).contains(&value) => {
            Ok(Some(value as i32))
        }
        _ => Err(config_error(format!("{key} must be a nonnegative integer"))),
    }
}

fn optional_nonnegative_u64(table: &Table, key: &str) -> Result<Option<u64>, Box<dyn Error>> {
    match table.get::<Value>(key)? {
        Value::Nil => Ok(None),
        Value::Integer(value) if value >= 0 => Ok(Some(value as u64)),
        _ => Err(config_error(format!("{key} must be a nonnegative integer"))),
    }
}

#[derive(Debug)]
struct ConfigError(String);

impl fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl Error for ConfigError {}

fn config_error(message: String) -> Box<dyn Error> {
    Box::new(ConfigError(message))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_missing_defaults_and_preserves_existing_config() {
        let folder = std::env::temp_dir().join(format!(
            "HyprWin default config test {}",
            std::process::id()
        ));
        let default = Config::load_or_create_default(&folder).unwrap();
        assert_eq!(default.inner_gap, Config::default().inner_gap);
        assert_eq!(default.bindings.len(), Config::default().bindings.len());
        assert_eq!(
            fs::read_to_string(folder.join("hyprwin.d.lua")).unwrap(),
            DEFINITIONS
        );

        fs::write(folder.join("constants.lua"), "return { gap = 19 }").unwrap();
        fs::remove_file(folder.join("init.lua")).unwrap();
        let repaired = Config::load_or_create_default(&folder).unwrap();
        assert_eq!(repaired.inner_gap, 19);

        fs::remove_file(folder.join("init.lua")).unwrap();
        fs::write(folder.join("hyprwin.lua"), "return { inner_gap = 23 }").unwrap();
        let legacy = Config::load_or_create_default(&folder).unwrap();
        assert_eq!(legacy.inner_gap, 23);
        assert!(!folder.join("init.lua").exists());
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn loads_folder_modules_and_keeps_legacy_entry_compatible() {
        let folder =
            std::env::temp_dir().join(format!("HyprWin config test {}", std::process::id()));
        fs::create_dir(&folder).unwrap();
        let init = folder.join("init.lua");
        let legacy = folder.join("hyprwin.lua");
        let module = folder.join("constants.lua");
        fs::write(&legacy, "return { inner_gap = 12 }").unwrap();
        fs::write(&module, "return { gap = 13 }").unwrap();

        let mut watch = ConfigWatch::new(&folder);
        let fallback = watch.load();
        assert!(!watch.changed());
        fs::write(&init, "return { inner_gap = require('constants').gap }").unwrap();
        assert!(watch.changed());
        let folder_config = watch.load();
        let legacy_config = Config::load(&legacy);
        assert!(!watch.changed());
        fs::remove_file(&module).unwrap();
        assert!(watch.changed());
        let missing = watch.load();
        assert!(!watch.changed());
        fs::write(&module, "return { gap = 22 }").unwrap();
        assert!(watch.changed());
        assert_eq!(watch.load().unwrap().inner_gap, 22);
        fs::remove_file(module).unwrap();
        fs::remove_file(init).unwrap();
        fs::remove_file(legacy).unwrap();
        fs::remove_dir(folder).unwrap();

        assert_eq!(fallback.unwrap().inner_gap, 12);
        assert_eq!(folder_config.unwrap().inner_gap, 13);
        assert_eq!(legacy_config.unwrap().inner_gap, 12);
        let message = missing.unwrap_err().to_string();
        assert!(message.contains("constants.lua"), "{message}");
        assert!(message.contains("init.lua"), "{message}");
        let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/config");
        assert_eq!(Config::load(&example).unwrap().inner_gap, 8);
    }

    #[test]
    fn parses_custom_values_and_matches_literal_executable_names_without_case() {
        let config = Config::parse_source(
            r#"
                return {
                    layout = "bsp",
                    inner_gap = 12,
                    outer_gap = 4,
                    animation_duration_ms = 250,
                    easing = "linear",
                    bindings = {
                        { modifiers = { "win", "alt" }, key = "space", action = "float" },
                    },
                    float_rules = { "dialog.exe" },
                }
            "#,
            "test config",
        )
        .unwrap();

        assert_eq!(config.inner_gap, 12);
        assert_eq!(config.outer_gap, 4);
        assert_eq!(config.animation_duration, Duration::from_millis(250));
        assert_eq!(config.easing, Easing::Linear);
        assert!(config.floats("DIALOG.EXE"));
        assert!(!config.floats("dialog.exe.backup"));
    }

    #[test]
    fn rejects_unsupported_layouts_and_duplicate_hotkeys() {
        let layout = Config::parse_source("return { layout = 'grid' }", "test config")
            .unwrap_err()
            .to_string();
        assert!(layout.contains("layout"));

        let collision = Config::parse_source(
            r#"
                return { bindings = {
                    { modifiers = { "win" }, key = "a", action = "float" },
                    { modifiers = { "win" }, key = "A", action = "exit" },
                } }
            "#,
            "test config",
        )
        .unwrap_err()
        .to_string();
        assert!(collision.contains("duplicate hotkey"));
    }

    #[test]
    fn parses_legacy_and_custom_bezier_easing() {
        for (source, expected) in [
            ("return { easing = 'linear' }", Easing::Linear),
            (
                "return { easing = 'ease_in_out_cubic' }",
                Easing::EaseInOutCubic,
            ),
            (
                "return { easing = { 0.2, 0.3, 0.8, 0.9 } }",
                Easing::CubicBezier {
                    x1: 0.2,
                    y1: 0.3,
                    x2: 0.8,
                    y2: 0.9,
                },
            ),
        ] {
            assert_eq!(
                Config::parse_source(source, "test config").unwrap().easing,
                expected
            );
        }
    }

    #[test]
    fn rejects_malformed_bezier_easing() {
        for source in [
            "return { easing = { 0.1, 0.2, 0.3 } }",
            "return { easing = { 0.1, 0.2, 0.3, 0.4, 0.5 } }",
            "return { easing = { [1] = 0.1, [3] = 0.3, [4] = 0.4 } }",
            "return { easing = { 0.1, 0.2, 0.3, 0.4, extra = 1 } }",
            "return { easing = { 0.1, 0.2, '0.3', 0.4 } }",
            "return { easing = { -0.1, 0.2, 0.3, 0.4 } }",
            "return { easing = { 0.1, 0.2, 1.1, 0.4 } }",
            "return { easing = { 0 / 0, 0.2, 0.3, 0.4 } }",
        ] {
            assert!(
                Config::parse_source(source, "test config").is_err(),
                "accepted {source}"
            );
        }
    }
    #[test]
    fn parses_sticky_rules_and_reports_invalid_fields() {
        let config = Config::parse_source(
            "return { sticky_rules = { { exe = 'Bar.exe', class = 'BarWindow', edge = 'top' }, { exe = 'Dock.exe', edge = 'right' } } }",
            "test config",
        ).unwrap();
        assert_eq!(config.sticky_rules[0].exe, "Bar.exe");
        assert_eq!(config.sticky_rules[0].class.as_deref(), Some("BarWindow"));
        assert_eq!(config.sticky_rules[0].edge, Edge::Top);
        assert_eq!(config.sticky_rules[1].edge, Edge::Right);

        for invalid in [
            "{ { exe = 'Bar.exe', edge = 'center' } }",
            "{ { exe = '*', edge = 'top' } }",
            "{ { exe = 'Bar.exe', edge = 'top', class = '' } }",
            "{ [2] = { exe = 'Bar.exe', edge = 'top' } }",
            "{ ['1'] = { exe = 'Bar.exe', edge = 'top' } }",
        ] {
            let error = Config::parse_source(
                &format!("return {{ sticky_rules = {invalid} }}"),
                "test config",
            )
            .unwrap_err();
            assert!(error.to_string().contains("sticky_rules"));
        }
    }
}
