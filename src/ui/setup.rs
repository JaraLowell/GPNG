//! ALT-U / SETUP menu. The rows follow the DOS screenshots and change with
//! the window that was open when the menu started.

use super::layout::ActivePane;

pub const VGA_NAMES: &[&str] = &[
    "Black",
    "Blue",
    "Green",
    "DarkGreen",
    "Cyan",
    "Red",
    "Magenta",
    "Orange",
    "Brown",
    "LightGray",
    "DarkGray",
    "LightBlue",
    "LightGreen",
    "LightCyan",
    "LightRed",
    "LightMagenta",
    "Yellow",
    "White",
];

pub const LANGUAGES: &[&str] = crate::i18n::CODES;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowId {
    /// Opens the shared colour, zoom, and icon list.
    Theme,
    ColorsInput,
    ColorsMonitor,
    ColorsChannel,
    ColorsEditor,
    ColorsCheck,
    ColorsList,
    ColorsMh,
    ColorsSpy,
    ColorsState,
    ColorsMenu,
    ColorsClock,
    Prompt,
    Remote,
    Backup,
    Echo,
    RxClick,
    ConnectBell,
    Umlaut,
    InputColumns,
    InsertMon,
    Softscroll,
    Beacon,
    /// Monitor only. Repeat a heard beacon onto the other TFPCX radios.
    Digipeater,
    /// Monitor only. Broker, login, and country for the iNET radio.
    Inet,
    Language,
    /// DOS `Zoom`. Off is JetBrains Mono Regular, on is Bold.
    Zoom,
    /// Monospace size for Monitor, channel, BBS-Menu, and Box-List. Default 14.
    FontSize,
    Icons,
    PacketLen,
    AutoSave,
    WordWrap,
    EditorBak,
    RefChannel,
    InsertFromEditor,
    FileDrawer,
    /// Comma list of monitor substrings that start a spy (`AutoSpy=`).
    AutoSpy,
    /// Comma list of monitor substrings that block AutoSpy (`NoAutoSpy=`).
    SpyAutoIgnore,
    /// `MAXSPY`, 1..=8. Default 1.
    MaxSpy,
    /// MHeard only. Drop stations last heard more than this many days ago.
    /// `0` is off, `365` is a year. The label says days so the number is obvious.
    MheardClean,
    /// MHeard only. Drop every station on the list.
    MheardClear,
    /// Own 6-character Maidenhead QTH (`StationConfig.locator`).
    Locator,
    /// Map pane colours (Theme submenu).
    ColorsMap,
    Use,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowKind {
    /// Yellow row that opens another box.
    Submenu,
    Toggle,
    Number,
    /// Yellow row that runs once.
    Action,
    Exit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Row {
    pub id: RowId,
    pub kind: RowKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorSlot {
    Input,
    /// Monitor text (`monitor_*`), including Info / Error.
    Monitor,
    /// Connected channel text (`connect_*`).
    Channel,
    Editor,
    /// BBS-Menu (`check_*`).
    Check,
    List,
    Mh,
    Spy,
    State,
    Menu,
    /// Monitor clock. Background only (`clock_background`).
    Clock,
    /// Map pane (`map_*`).
    Map,
}

impl ColorSlot {
    pub fn title(self) -> &'static str {
        match self {
            Self::Input => "Colours of Input window",
            Self::Monitor => "Colours of Monitor window",
            Self::Channel => "Colours of Channel window",
            Self::Editor => "Colours of Editor window",
            Self::Check => "Colours of BBS window",
            Self::List => "Colours of Box-List window",
            Self::Mh => "Colours of MHeard window",
            Self::Spy => "Colours of Spy window",
            Self::State => "Colours of State window",
            Self::Menu => "Colours of Menu window",
            Self::Clock => "Colours of Clock",
            Self::Map => "Colours of Map window",
        }
    }
}

impl RowId {
    /// Setup row caption (localized via `data/LOCALES/*.toml` `[setup]`).
    pub fn label(self) -> String {
        if let Some(title) = self.color_slot().map(ColorSlot::title) {
            return title.to_string();
        }
        let key = match self {
            Self::Theme => "setup.theme",
            Self::Prompt => "setup.prompt",
            Self::Remote => "setup.remote",
            Self::Backup => "setup.backup",
            Self::Echo => "setup.echo",
            Self::RxClick => "setup.rx_click",
            Self::ConnectBell => "setup.connect_bell",
            Self::Umlaut => "setup.umlaut",
            Self::InputColumns => "setup.input_columns",
            Self::InsertMon => "setup.insert_mon",
            Self::Softscroll => "setup.softscroll",
            Self::Beacon => "setup.beacon",
            Self::Digipeater => "setup.digipeater",
            Self::Inet => "setup.inet",
            Self::Language => "setup.language",
            Self::Zoom => "setup.zoom",
            Self::FontSize => "setup.font_size",
            Self::Icons => "setup.icons",
            Self::PacketLen => "setup.packet_len",
            Self::AutoSave => "setup.auto_save",
            Self::WordWrap => "setup.word_wrap",
            Self::EditorBak => "setup.editor_bak",
            Self::RefChannel => "setup.ref_channel",
            Self::InsertFromEditor => "setup.insert_from_editor",
            Self::FileDrawer => "setup.file_drawer",
            Self::AutoSpy => "setup.auto_spy",
            Self::SpyAutoIgnore => "setup.spy_auto_ignore",
            Self::MaxSpy => "setup.max_spy",
            Self::MheardClean => "setup.mheard_clean",
            Self::MheardClear => "setup.mheard_clear",
            Self::Locator => "setup.locator",
            Self::Use => "setup.use",
            Self::ColorsInput
            | Self::ColorsMonitor
            | Self::ColorsChannel
            | Self::ColorsEditor
            | Self::ColorsCheck
            | Self::ColorsList
            | Self::ColorsMh
            | Self::ColorsSpy
            | Self::ColorsState
            | Self::ColorsMenu
            | Self::ColorsClock
            | Self::ColorsMap => return String::new(),
        };
        crate::i18n::t(key)
    }

    pub fn color_slot(self) -> Option<ColorSlot> {
        match self {
            Self::ColorsInput => Some(ColorSlot::Input),
            Self::ColorsMonitor => Some(ColorSlot::Monitor),
            Self::ColorsChannel => Some(ColorSlot::Channel),
            Self::ColorsEditor => Some(ColorSlot::Editor),
            Self::ColorsCheck => Some(ColorSlot::Check),
            Self::ColorsList => Some(ColorSlot::List),
            Self::ColorsMh => Some(ColorSlot::Mh),
            Self::ColorsSpy => Some(ColorSlot::Spy),
            Self::ColorsState => Some(ColorSlot::State),
            Self::ColorsMenu => Some(ColorSlot::Menu),
            Self::ColorsClock => Some(ColorSlot::Clock),
            Self::ColorsMap => Some(ColorSlot::Map),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditKind {
    Prompt,
    BeaconAddress,
    BeaconText,
    FileDrawer,
    AutoSpy,
    SpyAutoIgnore,
    /// Own QTH Maidenhead (6 characters).
    Locator,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum View {
    Main,
    /// Colours, zoom, and icons. The same list from every window.
    Theme {
        cursor: usize,
    },
    Colors {
        slot: ColorSlot,
        cursor: usize,
        draft: [String; 3],
        saved: [String; 3],
        /// Monitor window only. Info / Error (`monitor_infoerror`).
        info: Option<String>,
        /// Row to highlight again when this box closes.
        theme_cursor: usize,
    },
    Beacon {
        cursor: usize,
        /// Minutes as typed. `0` is off, `1440` is once a day.
        period: String,
    },
    Edit {
        kind: EditKind,
        text: String,
        parent_beacon: bool,
    },
    /// Broker host, port, username, password, country, and local only.
    Inet {
        host: String,
        port: String,
        username: String,
        password: String,
        country: String,
        local_only: bool,
    },
}

pub fn next_name(names: &[&str], current: &str, step: i32) -> String {
    if names.is_empty() {
        return current.to_string();
    }
    let idx = names
        .iter()
        .position(|n| n.eq_ignore_ascii_case(current))
        .unwrap_or(0);
    let len = names.len() as i32;
    let next = (idx as i32 + step).rem_euclid(len) as usize;
    names[next].to_string()
}

/// Colours, zoom, and icons. Identical from Monitor, Spy, MHeard, and the rest.
pub fn theme_rows() -> Vec<Row> {
    rows(&[
        (RowId::ColorsInput, RowKind::Submenu),
        (RowId::ColorsMonitor, RowKind::Submenu),
        (RowId::ColorsChannel, RowKind::Submenu),
        (RowId::ColorsEditor, RowKind::Submenu),
        (RowId::ColorsCheck, RowKind::Submenu),
        (RowId::ColorsList, RowKind::Submenu),
        (RowId::ColorsMh, RowKind::Submenu),
        (RowId::ColorsSpy, RowKind::Submenu),
        (RowId::ColorsState, RowKind::Submenu),
        (RowId::ColorsMenu, RowKind::Submenu),
        (RowId::ColorsClock, RowKind::Submenu),
        (RowId::ColorsMap, RowKind::Submenu),
        (RowId::Zoom, RowKind::Toggle),
        (RowId::FontSize, RowKind::Number),
        (RowId::Icons, RowKind::Submenu),
    ])
}

pub fn rows_for(pane: ActivePane) -> Vec<Row> {
    match pane {
        ActivePane::Channel(_) => rows(&[
            (RowId::Theme, RowKind::Submenu),
            (RowId::Prompt, RowKind::Submenu),
            (RowId::Remote, RowKind::Toggle),
            (RowId::Backup, RowKind::Toggle),
            (RowId::Echo, RowKind::Toggle),
            (RowId::RxClick, RowKind::Number),
            (RowId::ConnectBell, RowKind::Number),
            (RowId::Umlaut, RowKind::Toggle),
            (RowId::InputColumns, RowKind::Number),
            (RowId::Softscroll, RowKind::Toggle),
            (RowId::PacketLen, RowKind::Number),
            (RowId::AutoSave, RowKind::Toggle),
            (RowId::Language, RowKind::Number),
            (RowId::Use, RowKind::Exit),
        ]),
        ActivePane::Editor => rows(&[
            (RowId::Theme, RowKind::Submenu),
            (RowId::Backup, RowKind::Toggle),
            (RowId::RxClick, RowKind::Number),
            (RowId::Softscroll, RowKind::Toggle),
            (RowId::EditorBak, RowKind::Toggle),
            (RowId::WordWrap, RowKind::Number),
            (RowId::Language, RowKind::Number),
            (RowId::Use, RowKind::Exit),
        ]),
        ActivePane::Check => list_rows(false),
        ActivePane::List => list_rows(true),
        ActivePane::Mh => rows(&[
            (RowId::Theme, RowKind::Submenu),
            (RowId::Backup, RowKind::Toggle),
            (RowId::RxClick, RowKind::Number),
            (RowId::Softscroll, RowKind::Toggle),
            (RowId::Locator, RowKind::Submenu),
            (RowId::Language, RowKind::Number),
            (RowId::MheardClean, RowKind::Number),
            (RowId::MheardClear, RowKind::Action),
            (RowId::Use, RowKind::Exit),
        ]),
        ActivePane::Map => rows(&[
            (RowId::Theme, RowKind::Submenu),
            (RowId::Locator, RowKind::Submenu),
            (RowId::Backup, RowKind::Toggle),
            (RowId::RxClick, RowKind::Number),
            (RowId::Softscroll, RowKind::Toggle),
            (RowId::Language, RowKind::Number),
            (RowId::Use, RowKind::Exit),
        ]),
        ActivePane::Spy(_) => rows(&[
            (RowId::Theme, RowKind::Submenu),
            (RowId::Backup, RowKind::Toggle),
            (RowId::RxClick, RowKind::Number),
            (RowId::Softscroll, RowKind::Toggle),
            (RowId::MaxSpy, RowKind::Number),
            (RowId::AutoSpy, RowKind::Submenu),
            (RowId::SpyAutoIgnore, RowKind::Submenu),
            (RowId::Language, RowKind::Number),
            (RowId::Use, RowKind::Exit),
        ]),
        _ => rows(&[
            (RowId::Theme, RowKind::Submenu),
            (RowId::Backup, RowKind::Toggle),
            (RowId::Echo, RowKind::Toggle),
            (RowId::RxClick, RowKind::Number),
            (RowId::Umlaut, RowKind::Toggle),
            (RowId::InputColumns, RowKind::Number),
            (RowId::InsertMon, RowKind::Toggle),
            (RowId::Softscroll, RowKind::Toggle),
            (RowId::Beacon, RowKind::Submenu),
            (RowId::Digipeater, RowKind::Toggle),
            (RowId::Inet, RowKind::Submenu),
            (RowId::Language, RowKind::Number),
            (RowId::Use, RowKind::Exit),
        ]),
    }
}

fn list_rows(file_drawer: bool) -> Vec<Row> {
    let mut items = vec![
        (RowId::Theme, RowKind::Submenu),
        (RowId::Backup, RowKind::Toggle),
        (RowId::RxClick, RowKind::Number),
        (RowId::Softscroll, RowKind::Toggle),
        (RowId::RefChannel, RowKind::Number),
    ];
    if file_drawer {
        items.push((RowId::FileDrawer, RowKind::Submenu));
    }
    items.push((RowId::InsertFromEditor, RowKind::Action));
    items.push((RowId::Language, RowKind::Number));
    items.push((RowId::Use, RowKind::Exit));
    rows(&items)
}

fn rows(items: &[(RowId, RowKind)]) -> Vec<Row> {
    items
        .iter()
        .copied()
        .map(|(id, kind)| Row { id, kind })
        .collect()
}
