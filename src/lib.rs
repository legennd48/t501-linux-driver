use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use evdev::Key;
use serde::Deserialize;

pub const REPORT_ID: u8 = 0x06;
pub const REPORT_LEN: usize = 64;
pub const X_MAX: u16 = 4095;
pub const Y_MAX: u16 = 4095;
pub const SOFT_KEY_Y_MIN: u16 = 61_000;
pub const PRESSURE_HOVER_RAW: u16 = 1600;
pub const PRESSURE_TOUCH_RAW_MAX: u16 = 1500;
pub const PRESSURE_MAX: u16 = 16_383;

const IDLE_BUTTON_LOW: u8 = 0xff;
const IDLE_BUTTON_HIGH: u8 = 0x33;
const SOFT_KEY_BOUNDARIES: [u16; 9] = [405, 814, 1223, 1632, 2041, 2450, 2859, 3268, 3677];

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Action {
    None,
    Keys(Vec<u16>),
    Wheel(i32),
    RightClick,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompiledConfig {
    pub buttons: BTreeMap<u16, Action>,
    pub soft_keys: [Action; 10],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Report {
    pub x: u16,
    pub y: u16,
    pub raw_pressure: u16,
    pub pen_state: u8,
    pub pressed_buttons: u16,
}

#[derive(Default)]
pub struct SoftKeyTrigger {
    contact_active: bool,
}

impl SoftKeyTrigger {
    pub fn update(&mut self, touching: bool, x: u16, y: u16) -> Option<usize> {
        let index = touching.then(|| soft_key_index(x, y)).flatten();
        if index.is_none() {
            self.contact_active = false;
            return None;
        }
        if self.contact_active {
            return None;
        }
        self.contact_active = true;
        index
    }
}

pub fn key_transitions(
    previous: &BTreeSet<u16>,
    next: &BTreeSet<u16>,
) -> (Vec<u16>, Vec<u16>) {
    let mut released = previous.difference(next).copied().collect::<Vec<_>>();
    released.sort_by_key(|key| is_modifier(*key));
    let mut pressed = next.difference(previous).copied().collect::<Vec<_>>();
    pressed.sort_by_key(|key| !is_modifier(*key));
    (released, pressed)
}

fn is_modifier(key: u16) -> bool {
    [
        Key::KEY_LEFTCTRL,
        Key::KEY_RIGHTCTRL,
        Key::KEY_LEFTALT,
        Key::KEY_RIGHTALT,
        Key::KEY_LEFTSHIFT,
        Key::KEY_RIGHTSHIFT,
        Key::KEY_LEFTMETA,
        Key::KEY_RIGHTMETA,
    ]
    .iter()
    .any(|modifier| modifier.code() == key)
}

impl Report {
    pub fn in_range(self) -> bool {
        matches!(self.pen_state, 2 | 4 | 6)
    }

    pub fn stylus_buttons(self) -> (bool, bool) {
        (self.pen_state == 4, self.pen_state == 6)
    }

    pub fn touching(self) -> bool {
        self.in_range() && self.raw_pressure < PRESSURE_TOUCH_RAW_MAX
    }

    pub fn pressure(self) -> u16 {
        let delta = PRESSURE_HOVER_RAW.saturating_sub(self.raw_pressure);
        ((u32::from(delta) * u32::from(PRESSURE_MAX)) / u32::from(PRESSURE_HOVER_RAW))
            .min(u32::from(PRESSURE_MAX)) as u16
    }
}

pub fn decode_report(bytes: &[u8]) -> Option<Report> {
    if bytes.len() < 13 || bytes[0] != REPORT_ID {
        return None;
    }

    let raw_buttons = (u16::from(bytes[12] ^ IDLE_BUTTON_HIGH) << 8)
        | u16::from(bytes[11] ^ IDLE_BUTTON_LOW);

    Some(Report {
        x: u16::from_be_bytes([bytes[1], bytes[2]]).min(X_MAX),
        y: u16::from_be_bytes([bytes[3], bytes[4]]),
        raw_pressure: u16::from_be_bytes([bytes[5], bytes[6]]),
        pen_state: bytes[9],
        pressed_buttons: raw_buttons,
    })
}

pub fn soft_key_index(x: u16, y: u16) -> Option<usize> {
    if y < SOFT_KEY_Y_MIN {
        return None;
    }
    Some(SOFT_KEY_BOUNDARIES.iter().take_while(|&&boundary| x >= boundary).count())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileConfig {
    buttons: BTreeMap<String, String>,
    soft_keys: SoftKeyConfig,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SoftKeyConfig {
    actions: Vec<String>,
}

const DEFAULT_CONFIG: &str = r#"
[soft_keys]
actions = [
  "mute",
  "volume_up",
  "volume_down",
  "music",
  "play_pause",
  "previous",
  "next",
  "home",
  "calculator",
  "screenshot",
]

[buttons]
"1" = "tab"
"2" = "space"
"4" = "alt"
"8" = "ctrl"
"16" = "scroll_down"
"32" = "scroll_up"
"64" = "left_bracket"
"128" = "ctrl_minus"
"256" = "ctrl_plus"
"512" = "e"
"1024" = "none"
"2048" = "none"
"4096" = "b"
"8192" = "right_bracket"
"#;

pub fn load_config() -> io::Result<CompiledConfig> {
    let path = config_path()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    let contents = match OpenOptions::new().write(true).create_new(true).open(&path) {
        Ok(mut file) => {
            use std::io::Write;
            file.write_all(DEFAULT_CONFIG.as_bytes())?;
            DEFAULT_CONFIG.to_owned()
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let contents = fs::read_to_string(&path)?;
            match migrate_legacy_button_mapping(&contents).map_err(|error| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("invalid configuration {}: {error}", path.display()),
                )
            })? {
                Some(upgraded) => {
                    fs::write(&path, &upgraded)?;
                    upgraded
                }
                None => contents,
            }
        }
        Err(error) => return Err(error),
    };

    compile_config(&contents).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid configuration {}: {error}", path.display()),
        )
    })
}

fn migrate_legacy_button_mapping(contents: &str) -> Result<Option<String>, String> {
    let mut config: toml::Value = toml::from_str(contents).map_err(|error| error.to_string())?;
    let Some(buttons) = config.get("buttons").and_then(toml::Value::as_table) else {
        return Ok(None);
    };
    let legacy = [
        ("1024", "b"),
        ("2048", "right_bracket"),
        ("4096", "right_click"),
        ("8192", "ctrl_z"),
    ];
    if !legacy
        .iter()
        .all(|(bit, action)| buttons.get(*bit).and_then(toml::Value::as_str) == Some(*action))
    {
        return Ok(None);
    }

    let buttons = config
        .get_mut("buttons")
        .and_then(toml::Value::as_table_mut)
        .ok_or_else(|| "buttons must be a table".to_owned())?;
    for (bit, action) in [
        ("1024", "none"),
        ("2048", "none"),
        ("4096", "b"),
        ("8192", "right_bracket"),
    ] {
        buttons.insert(bit.to_owned(), toml::Value::String(action.to_owned()));
    }
    toml::to_string_pretty(&config)
        .map(Some)
        .map_err(|error| error.to_string())
}

fn config_path() -> io::Result<PathBuf> {
    let home = std::env::var_os("HOME")
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is not set"))?;
    Ok(Path::new(&home).join(".config/t501/config.toml"))
}

fn compile_config(contents: &str) -> Result<CompiledConfig, String> {
    let config: FileConfig = toml::from_str(contents).map_err(|error| error.to_string())?;
    let mut buttons = BTreeMap::new();
    for (bit, action) in config.buttons {
        let bit = bit
            .parse::<u16>()
            .map_err(|_| format!("button bit {bit:?} is not a decimal integer"))?;
        if bit == 0 || !bit.is_power_of_two() || bit > 8192 {
            return Err(format!("unsupported button bit {bit}"));
        }
        if buttons.insert(bit, parse_action(&action)?).is_some() {
            return Err(format!("duplicate button bit {bit}"));
        }
    }

    if config.soft_keys.actions.len() != 10 {
        return Err(format!(
            "soft_keys must contain exactly 10 actions, found {}",
            config.soft_keys.actions.len()
        ));
    }
    let actions = config
        .soft_keys
        .actions
        .iter()
        .map(|action| parse_action(action))
        .collect::<Result<Vec<_>, _>>()?;
    let soft_keys = actions
        .try_into()
        .map_err(|_| "soft_keys must contain exactly 10 actions".to_owned())?;

    Ok(CompiledConfig { buttons, soft_keys })
}

fn parse_action(action: &str) -> Result<Action, String> {
    match action {
        "none" => Ok(Action::None),
        "scroll_down" => Ok(Action::Wheel(-1)),
        "scroll_up" => Ok(Action::Wheel(1)),
        "right_click" => Ok(Action::RightClick),
        "tab" => key_action(Key::KEY_TAB),
        "space" => key_action(Key::KEY_SPACE),
        "alt" => key_action(Key::KEY_LEFTALT),
        "ctrl" => key_action(Key::KEY_LEFTCTRL),
        "left_bracket" => key_action(Key::KEY_LEFTBRACE),
        "ctrl_minus" => chord_action(&[Key::KEY_LEFTCTRL, Key::KEY_MINUS]),
        "ctrl_plus" | "ctrl_equal" => chord_action(&[
            Key::KEY_LEFTCTRL,
            Key::KEY_LEFTSHIFT,
            Key::KEY_EQUAL,
        ]),
        "e" => key_action(Key::KEY_E),
        "b" => key_action(Key::KEY_B),
        "right_bracket" => key_action(Key::KEY_RIGHTBRACE),
        "ctrl_z" => chord_action(&[Key::KEY_LEFTCTRL, Key::KEY_Z]),
        "mute" => key_action(Key::KEY_MUTE),
        "volume_up" => key_action(Key::KEY_VOLUMEUP),
        "volume_down" => key_action(Key::KEY_VOLUMEDOWN),
        "music" => key_action(Key::KEY_MEDIA),
        "play_pause" => key_action(Key::KEY_PLAYPAUSE),
        "previous" => key_action(Key::KEY_PREVIOUSSONG),
        "next" => key_action(Key::KEY_NEXTSONG),
        "home" => chord_action(&[Key::KEY_LEFTMETA, Key::KEY_D]),
        "calculator" => key_action(Key::KEY_CALC),
        "screenshot" => key_action(Key::KEY_SYSRQ),
        value if value.starts_with("key:") => {
            let key = parse_key(&value[4..])?;
            Ok(Action::Keys(vec![key]))
        }
        value if value.starts_with("chord:") => {
            let keys = value[6..]
                .split('+')
                .map(parse_key)
                .collect::<Result<Vec<_>, _>>()?;
            if keys.is_empty() {
                return Err("chord must contain at least one key".to_owned());
            }
            Ok(Action::Keys(keys))
        }
        other => Err(format!("unknown action {other:?}")),
    }
}

fn key_action(key: Key) -> Result<Action, String> {
    Ok(Action::Keys(vec![key.code()]))
}

fn chord_action(keys: &[Key]) -> Result<Action, String> {
    Ok(Action::Keys(keys.iter().map(|key| key.code()).collect()))
}

fn parse_key(name: &str) -> Result<u16, String> {
    let key = match name {
        "KEY_A" => Key::KEY_A,
        "KEY_B" => Key::KEY_B,
        "KEY_C" => Key::KEY_C,
        "KEY_D" => Key::KEY_D,
        "KEY_E" => Key::KEY_E,
        "KEY_F" => Key::KEY_F,
        "KEY_G" => Key::KEY_G,
        "KEY_H" => Key::KEY_H,
        "KEY_I" => Key::KEY_I,
        "KEY_J" => Key::KEY_J,
        "KEY_K" => Key::KEY_K,
        "KEY_L" => Key::KEY_L,
        "KEY_M" => Key::KEY_M,
        "KEY_N" => Key::KEY_N,
        "KEY_O" => Key::KEY_O,
        "KEY_P" => Key::KEY_P,
        "KEY_Q" => Key::KEY_Q,
        "KEY_R" => Key::KEY_R,
        "KEY_S" => Key::KEY_S,
        "KEY_T" => Key::KEY_T,
        "KEY_U" => Key::KEY_U,
        "KEY_V" => Key::KEY_V,
        "KEY_W" => Key::KEY_W,
        "KEY_X" => Key::KEY_X,
        "KEY_Y" => Key::KEY_Y,
        "KEY_Z" => Key::KEY_Z,
        "KEY_0" => Key::KEY_0,
        "KEY_1" => Key::KEY_1,
        "KEY_2" => Key::KEY_2,
        "KEY_3" => Key::KEY_3,
        "KEY_4" => Key::KEY_4,
        "KEY_5" => Key::KEY_5,
        "KEY_6" => Key::KEY_6,
        "KEY_7" => Key::KEY_7,
        "KEY_8" => Key::KEY_8,
        "KEY_9" => Key::KEY_9,
        "KEY_LEFTCTRL" => Key::KEY_LEFTCTRL,
        "KEY_LEFTALT" => Key::KEY_LEFTALT,
        "KEY_LEFTSHIFT" => Key::KEY_LEFTSHIFT,
        "KEY_LEFTMETA" => Key::KEY_LEFTMETA,
        "KEY_MEDIA" => Key::KEY_MEDIA,
        "KEY_RIGHTCTRL" => Key::KEY_RIGHTCTRL,
        "KEY_RIGHTALT" => Key::KEY_RIGHTALT,
        "KEY_RIGHTSHIFT" => Key::KEY_RIGHTSHIFT,
        "KEY_RIGHTMETA" => Key::KEY_RIGHTMETA,
        "KEY_TAB" => Key::KEY_TAB,
        "KEY_SPACE" => Key::KEY_SPACE,
        "KEY_MINUS" => Key::KEY_MINUS,
        "KEY_EQUAL" => Key::KEY_EQUAL,
        "KEY_LEFTBRACE" => Key::KEY_LEFTBRACE,
        "KEY_RIGHTBRACE" => Key::KEY_RIGHTBRACE,
        "KEY_MUTE" => Key::KEY_MUTE,
        "KEY_VOLUMEUP" => Key::KEY_VOLUMEUP,
        "KEY_VOLUMEDOWN" => Key::KEY_VOLUMEDOWN,
        "KEY_CONFIG" => Key::KEY_CONFIG,
        "KEY_PLAYPAUSE" => Key::KEY_PLAYPAUSE,
        "KEY_PREVIOUSSONG" => Key::KEY_PREVIOUSSONG,
        "KEY_NEXTSONG" => Key::KEY_NEXTSONG,
        "KEY_HOMEPAGE" => Key::KEY_HOMEPAGE,
        "KEY_CALC" => Key::KEY_CALC,
        "KEY_SYSRQ" => Key::KEY_SYSRQ,
        _ => return Err(format!("unsupported key name {name:?}")),
    };
    Ok(key.code())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn captured_report() -> [u8; REPORT_LEN] {
        [
            0x06, 0x0f, 0xff, 0x0f, 0xbc, 0x06, 0x00, 0x06, 0x2e, 0x02, 0x05, 0xff, 0x33,
            0x00, 0x00, 0x62, 0x62, 0x00, 0xff, 0xff, 0x0d, 0x0a, 0x79, 0xaa, 0x00, 0x00, 0x06,
            0xf0, 0x82, 0xa9, 0x02, 0x0f, 0x21, 0x00, 0x21, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff,
            0x0d, 0x0a, 0x79, 0x8b, 0x00, 0x00, 0x06, 0xf1, 0x82, 0x8b, 0x02, 0x0f, 0x21, 0x00,
            0x21, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0x0d, 0x00,
        ]
    }

    #[test]
    fn decodes_captured_report_and_ignores_invalid_inputs() {
        let bytes = captured_report();
        let report = decode_report(&bytes).expect("captured report should decode");
        assert_eq!((report.x, report.y, report.raw_pressure), (4095, 4028, 1536));
        assert_eq!(report.pressed_buttons, 0);
        assert_eq!(report.pen_state, 2);
        assert!(decode_report(&bytes[..12]).is_none());
        let mut unknown = bytes;
        unknown[0] = 0x05;
        assert!(decode_report(&unknown).is_none());
    }

    #[test]
    fn preserves_soft_key_y_without_expanding_the_drawing_axis() {
        let mut bytes = captured_report();
        bytes[3..5].copy_from_slice(&61_440u16.to_be_bytes());
        let report = decode_report(&bytes).unwrap();
        assert_eq!(report.y, 61_440);
        assert_eq!(soft_key_index(report.x, report.y), Some(9));
        assert_eq!(Y_MAX, 4095);
    }

    #[test]
    fn decodes_active_low_button_bits_relative_to_idle_pattern() {
        let mut bytes = captured_report();
        bytes[11] = 0xff;
        bytes[12] = 0x23;
        assert_eq!(decode_report(&bytes).unwrap().pressed_buttons, 4096);

        bytes[12] = 0x13;
        assert_eq!(decode_report(&bytes).unwrap().pressed_buttons, 8192);

        bytes[11] = 0x7f;
        bytes[12] = 0x33;
        assert_eq!(decode_report(&bytes).unwrap().pressed_buttons, 128);
    }

    #[test]
    fn classifies_soft_key_bands_at_captured_centers_and_boundaries() {
        for (index, x) in [200, 609, 1018, 1427, 1836, 2245, 2654, 3063, 3472, 3881]
            .into_iter()
            .enumerate()
        {
            assert_eq!(soft_key_index(x, 61_440), Some(index));
        }
        assert_eq!(soft_key_index(404, 61_000), Some(0));
        assert_eq!(soft_key_index(405, 61_000), Some(1));
        assert_eq!(soft_key_index(200, 60_999), None);
    }

    #[test]
    fn compiles_captured_physical_mapping_and_gnome_soft_key_actions() {
        let config = compile_config(DEFAULT_CONFIG).expect("default config should parse");
        assert_eq!(config.buttons[&4096], Action::Keys(vec![Key::KEY_B.code()]));
        assert_eq!(
            config.buttons[&256],
            Action::Keys(vec![
                Key::KEY_LEFTCTRL.code(),
                Key::KEY_LEFTSHIFT.code(),
                Key::KEY_EQUAL.code()
            ])
        );
        assert_eq!(parse_action("ctrl_equal").unwrap(), config.buttons[&256]);
        assert_eq!(
            config.buttons[&8192],
            Action::Keys(vec![Key::KEY_RIGHTBRACE.code()])
        );
        assert_eq!(config.buttons[&1024], Action::None);
        assert_eq!(config.buttons[&2048], Action::None);
        assert_eq!(config.soft_keys[3], Action::Keys(vec![Key::KEY_MEDIA.code()]));
        assert_eq!(
            config.soft_keys[7],
            Action::Keys(vec![Key::KEY_LEFTMETA.code(), Key::KEY_D.code()])
        );
        assert_eq!(config.soft_keys.len(), 10);
    }

    #[test]
    fn migrates_only_the_previous_unmodified_button_defaults() {
        let legacy = DEFAULT_CONFIG
            .replace("\"1024\" = \"none\"", "\"1024\" = \"b\"")
            .replace("\"2048\" = \"none\"", "\"2048\" = \"right_bracket\"")
            .replace("\"4096\" = \"b\"", "\"4096\" = \"right_click\"")
            .replace("\"8192\" = \"right_bracket\"", "\"8192\" = \"ctrl_z\"");
        let upgraded = migrate_legacy_button_mapping(&legacy)
            .unwrap()
            .expect("legacy defaults should be upgraded");
        let config = compile_config(&upgraded).expect("upgraded config should parse");
        assert_eq!(config.buttons[&4096], Action::Keys(vec![Key::KEY_B.code()]));
        assert_eq!(
            config.buttons[&8192],
            Action::Keys(vec![Key::KEY_RIGHTBRACE.code()])
        );

        let customized = legacy.replace("\"4096\" = \"right_click\"", "\"4096\" = \"none\"");
        assert_eq!(migrate_legacy_button_mapping(&customized).unwrap(), None);
    }

    #[test]
    fn key_transitions_press_modifiers_first_and_release_them_last() {
        let previous = BTreeSet::new();
        let next = [
            Key::KEY_LEFTCTRL.code(),
            Key::KEY_MINUS.code(),
        ]
        .into_iter()
        .collect();
        assert_eq!(
            key_transitions(&previous, &next),
            (
                Vec::new(),
                vec![Key::KEY_LEFTCTRL.code(), Key::KEY_MINUS.code()]
            )
        );
        assert_eq!(key_transitions(&next, &next), (Vec::new(), Vec::new()));
        assert_eq!(
            key_transitions(&next, &BTreeSet::new()),
            (
                vec![Key::KEY_MINUS.code(), Key::KEY_LEFTCTRL.code()],
                Vec::new()
            )
        );

        let plus = [
            Key::KEY_LEFTCTRL.code(),
            Key::KEY_LEFTSHIFT.code(),
            Key::KEY_EQUAL.code(),
        ]
        .into_iter()
        .collect();
        assert_eq!(
            key_transitions(&BTreeSet::new(), &plus).1,
            vec![
                Key::KEY_LEFTCTRL.code(),
                Key::KEY_LEFTSHIFT.code(),
                Key::KEY_EQUAL.code()
            ]
        );
        assert_eq!(
            key_transitions(&plus, &BTreeSet::new()).0,
            vec![
                Key::KEY_EQUAL.code(),
                Key::KEY_LEFTCTRL.code(),
                Key::KEY_LEFTSHIFT.code()
            ]
        );
    }

    #[test]
    fn soft_key_trigger_fires_once_per_contact_and_rearms_after_release() {
        let mut trigger = SoftKeyTrigger::default();
        assert_eq!(trigger.update(true, 200, 61_440), Some(0));
        assert_eq!(trigger.update(true, 609, 61_440), None);
        assert_eq!(trigger.update(false, 609, 61_440), None);
        assert_eq!(trigger.update(true, 609, 61_440), Some(1));
    }

    #[test]
    fn clamps_pressure_and_identifies_contact_from_calibration() {
        let mut bytes = captured_report();
        bytes[5..7].copy_from_slice(&1605u16.to_be_bytes());
        let hover = decode_report(&bytes).unwrap();
        assert!(!hover.touching());
        assert_eq!(hover.pressure(), 0);

        bytes[5..7].copy_from_slice(&1375u16.to_be_bytes());
        let light_touch = decode_report(&bytes).unwrap();
        assert!(light_touch.touching());
        assert!(light_touch.pressure() > 0);

        bytes[5..7].copy_from_slice(&1100u16.to_be_bytes());
        let firm = decode_report(&bytes).unwrap();
        assert!(firm.pressure() > light_touch.pressure());

        bytes[5..7].copy_from_slice(&0u16.to_be_bytes());
        assert_eq!(decode_report(&bytes).unwrap().pressure(), PRESSURE_MAX);
    }
}
