//! ALT-U / SETUP menu. One list on every window. Each group opens the same
//! box Theme does, so a setting is in the same place from Monitor or a channel.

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
    /// How text looks and moves on every window.
    Screen,
    /// Beacon, digipeater, iNET, and the station locator.
    Station,
    /// A connected channel: remote, bell, packet length, AutoSave.
    ChannelSet,
    /// Heard-list age, station cap, and clear.
    Heard,
    /// Spy count and the two watch lists.
    SpySet,
    /// Editor wrap and backup files.
    EditorSet,
    /// BBS-Menu.
    Bbs,
    /// Subscription rooms, buffer, and repeats.
    SubSet,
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
    /// Monitor only. Configure UI frame digipeater routes.
    Digipeater,
    /// Monitor only. Broker, login, and country for the iNET radio.
    Inet,
    Language,
    /// DOS `Zoom`. Off is JetBrains Mono Regular, on is Bold.
    Zoom,
    /// Monospace size for Monitor, channel, BBS-Menu, and Subscription. Default 14.
    FontSize,
    Icons,
    PacketLen,
    AutoSave,
    WordWrap,
    EditorBak,
    RefChannel,
    /// Legacy Box-List reference channel. Unused; Subscription uses UI destinations.
    ListChannel,
    InsertFromEditor,
    /// Legacy Insert Box list. Unused.
    InsertBox,
    /// Monitor scrollback (`text_buffer[0]`).
    MonBuffer,
    /// Scrollback shared by every channel (`text_buffer[1]`).
    ChanBuffer,
    /// Spy scrollback.
    SpyBuffer,
    /// BBS-Menu scrollback.
    CheckBuffer,
    /// Subscription scrollback.
    ListBuffer,
    /// Times our Subscription chat is sent. Default 3.
    SubRepeats,
    /// Minutes between those sends. Default 10.
    SubInterval,
    /// WIDE1 or WIDE2 for UI frames, subscribed or not.
    SubWide,
    /// Highest WIDE hop we repeat. Default 2. 0 is off.
    SubHops,
    /// Most stations kept on MHeard.
    MhStations,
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
    pub fn title(self) -> String {
        let (key, english) = match self {
            Self::Input => ("setup.colors_input", "Colours of Input window"),
            Self::Monitor => ("setup.colors_monitor", "Colours of Monitor window"),
            Self::Channel => ("setup.colors_channel", "Colours of Channel window"),
            Self::Editor => ("setup.colors_editor", "Colours of Editor window"),
            Self::Check => ("setup.colors_bbs", "Colours of BBS window"),
            Self::List => ("setup.colors_list", "Colours of Subscription window"),
            Self::Mh => ("setup.colors_mheard", "Colours of MHeard window"),
            Self::Spy => ("setup.colors_spy", "Colours of Spy window"),
            Self::State => ("setup.colors_state", "Colours of State window"),
            Self::Menu => ("setup.colors_menu", "Colours of Menu window"),
            Self::Clock => ("setup.colors_clock", "Colours of Clock"),
            Self::Map => ("setup.colors_map", "Colours of Map window"),
        };
        crate::i18n::t_or(key, english)
    }
}

impl RowId {
    /// Setup row caption. The English words are used when the language file
    /// has no line for this row, so the button never shows `setup.chan_buffer`.
    pub fn label(self) -> String {
        if let Some(title) = self.color_slot().map(ColorSlot::title) {
            return title;
        }
        let Some((key, english)) = self.caption() else {
            return String::new();
        };
        crate::i18n::t_or(key, english)
    }

    /// Language-file key and the English button name.
    fn caption(self) -> Option<(&'static str, &'static str)> {
        Some(match self {
            Self::Theme => ("setup.theme", "Theme Setup"),
            Self::Screen => ("setup.screen", "Screen"),
            Self::Station => ("setup.station", "Station"),
            Self::ChannelSet => ("setup.channel", "Channel"),
            Self::Heard => ("setup.mheard", "MHeard"),
            Self::SpySet => ("setup.spy", "Spy"),
            Self::EditorSet => ("setup.editor", "Editor"),
            Self::Bbs => ("setup.bbs", "BBS"),
            Self::SubSet => ("setup.subscriptions", "Subscription"),
            Self::Prompt => ("setup.prompt", "Remote control prompt"),
            Self::Remote => ("setup.remote", "Remote control"),
            Self::Backup => ("setup.backup", "Backup text buffers"),
            Self::Echo => ("setup.echo", "Echo"),
            Self::RxClick => ("setup.rx_click", "RX-Click"),
            Self::ConnectBell => ("setup.connect_bell", "Connect Bell"),
            Self::Umlaut => ("setup.umlaut", "Umlaut conversion"),
            Self::InputColumns => ("setup.input_columns", "Input columns"),
            Self::InsertMon => ("setup.insert_mon", "InsertMonLine"),
            Self::Softscroll => ("setup.softscroll", "Softscroll"),
            Self::Beacon => ("setup.beacon", "Beacon parameters"),
            Self::Digipeater => ("setup.digipeater", "Digipeater"),
            Self::Inet => ("setup.inet", "iNET"),
            Self::Language => ("setup.language", "System language"),
            Self::Zoom => ("setup.zoom", "Zoom"),
            Self::FontSize => ("setup.font_size", "Font size"),
            Self::Icons => ("setup.icons", "System Icons"),
            Self::PacketLen => ("setup.packet_len", "Packet length"),
            Self::AutoSave => ("setup.auto_save", "Code-AutoSave"),
            Self::WordWrap => ("setup.word_wrap", "Word wrapping"),
            Self::EditorBak => ("setup.editor_bak", "Create *.BAK File"),
            Self::RefChannel => ("setup.ref_channel", "BBS reference"),
            Self::ListChannel => ("setup.box_channel", "Box reference"),
            Self::InsertFromEditor => ("setup.insert_from_editor", "Insert BBS list"),
            Self::InsertBox => ("setup.insert_box", "Insert Box list"),
            Self::MonBuffer => ("setup.mon_buffer", "Monitor buffer"),
            Self::ChanBuffer => ("setup.chan_buffer", "Channel buffer"),
            Self::SpyBuffer => ("setup.spy_buffer", "Spy buffer"),
            Self::CheckBuffer => ("setup.bbs_buffer", "BBS buffer"),
            Self::ListBuffer => ("setup.box_buffer", "Subscriptions buffer"),
            Self::SubRepeats => ("setup.sub_repeats", "Subscription repeats"),
            Self::SubInterval => ("setup.sub_interval", "Repeat interval"),
            Self::SubWide => ("setup.sub_wide", "WIDE alias"),
            Self::SubHops => ("setup.sub_hops", "Max WIDE hops"),
            Self::MhStations => ("setup.mh_stations", "Max stations"),
            Self::FileDrawer => ("setup.file_drawer", "File drawer"),
            Self::AutoSpy => ("setup.auto_spy", "Auto Spy"),
            Self::SpyAutoIgnore => ("setup.spy_auto_ignore", "Spy Auto Ignore"),
            Self::MaxSpy => ("setup.max_spy", "Number of spies"),
            Self::MheardClean => ("setup.mheard_clean", "Clear MHeard older than (days)"),
            Self::MheardClear => ("setup.mheard_clear", "Clear MHeard List"),
            Self::Locator => ("setup.locator", "Own locator (Maidenhead)"),
            Self::Use => ("setup.use", "Use these values"),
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
            | Self::ColorsMap => return None,
        })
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

/// Where an edit box returns. Beacon text goes back to the beacon box.
/// A group edit goes back to that group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditBack {
    Main,
    Beacon,
    Group(Group),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
    Digipeater,
    /// One group from the main list. The same boxes from every window.
    Group {
        which: Group,
        cursor: usize,
    },
    Edit {
        kind: EditKind,
        text: String,
        back: EditBack,
    },
    /// Broker connection and network selection.
    Inet {
        host: String,
        port: String,
        username: String,
        password: String,
        country: String,
        licensed_amateur: bool,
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

/// The same main list from Monitor, a channel, the editor, and the rest.
pub fn main_rows() -> Vec<Row> {
    rows(&[
        (RowId::Theme, RowKind::Submenu),
        (RowId::Screen, RowKind::Submenu),
        (RowId::Station, RowKind::Submenu),
        (RowId::ChannelSet, RowKind::Submenu),
        (RowId::Heard, RowKind::Submenu),
        (RowId::SpySet, RowKind::Submenu),
        (RowId::EditorSet, RowKind::Submenu),
        (RowId::Bbs, RowKind::Submenu),
        (RowId::SubSet, RowKind::Submenu),
        (RowId::Use, RowKind::Exit),
    ])
}

/// Which box a main-list row opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Screen,
    Station,
    Channel,
    Mheard,
    Spy,
    Editor,
    Bbs,
    Subscriptions,
}

impl Group {
    pub const ALL: [Self; 8] = [
        Self::Screen,
        Self::Station,
        Self::Channel,
        Self::Mheard,
        Self::Spy,
        Self::Editor,
        Self::Bbs,
        Self::Subscriptions,
    ];

    pub fn row(self) -> RowId {
        match self {
            Self::Screen => RowId::Screen,
            Self::Station => RowId::Station,
            Self::Channel => RowId::ChannelSet,
            Self::Mheard => RowId::Heard,
            Self::Spy => RowId::SpySet,
            Self::Editor => RowId::EditorSet,
            Self::Bbs => RowId::Bbs,
            Self::Subscriptions => RowId::SubSet,
        }
    }
}

pub fn group_rows(which: Group) -> Vec<Row> {
    match which {
        Group::Screen => rows(&[
            (RowId::Backup, RowKind::Toggle),
            (RowId::RxClick, RowKind::Number),
            (RowId::Softscroll, RowKind::Toggle),
            (RowId::Echo, RowKind::Toggle),
            (RowId::Umlaut, RowKind::Toggle),
            (RowId::InputColumns, RowKind::Number),
            (RowId::InsertMon, RowKind::Toggle),
            (RowId::MonBuffer, RowKind::Number),
            (RowId::Language, RowKind::Number),
        ]),
        Group::Station => rows(&[
            (RowId::Beacon, RowKind::Submenu),
            (RowId::Digipeater, RowKind::Submenu),
            (RowId::Inet, RowKind::Submenu),
            (RowId::Locator, RowKind::Submenu),
        ]),
        Group::Channel => rows(&[
            (RowId::Remote, RowKind::Toggle),
            (RowId::Prompt, RowKind::Submenu),
            (RowId::ConnectBell, RowKind::Number),
            (RowId::PacketLen, RowKind::Number),
            (RowId::AutoSave, RowKind::Toggle),
            (RowId::ChanBuffer, RowKind::Number),
        ]),
        Group::Mheard => rows(&[
            (RowId::MheardClean, RowKind::Number),
            (RowId::MhStations, RowKind::Number),
            (RowId::MheardClear, RowKind::Action),
        ]),
        Group::Spy => rows(&[
            (RowId::MaxSpy, RowKind::Number),
            (RowId::AutoSpy, RowKind::Submenu),
            (RowId::SpyAutoIgnore, RowKind::Submenu),
            (RowId::SpyBuffer, RowKind::Number),
        ]),
        Group::Editor => rows(&[
            (RowId::WordWrap, RowKind::Number),
            (RowId::EditorBak, RowKind::Toggle),
        ]),
        Group::Bbs => rows(&[
            (RowId::RefChannel, RowKind::Number),
            (RowId::FileDrawer, RowKind::Submenu),
            (RowId::InsertFromEditor, RowKind::Action),
            (RowId::CheckBuffer, RowKind::Number),
        ]),
        Group::Subscriptions => rows(&[
            (RowId::ListBuffer, RowKind::Number),
            (RowId::SubRepeats, RowKind::Number),
            (RowId::SubInterval, RowKind::Number),
            (RowId::SubWide, RowKind::Toggle),
            (RowId::SubHops, RowKind::Number),
        ]),
    }
}

/// Row to highlight when a box closes back into its group.
pub fn row_index(which: Group, id: RowId) -> usize {
    group_rows(which)
        .iter()
        .position(|row| row.id == id)
        .unwrap_or(0)
}

fn rows(items: &[(RowId, RowKind)]) -> Vec<Row> {
    items
        .iter()
        .copied()
        .map(|(id, kind)| Row { id, kind })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{group_rows, main_rows, theme_rows, Group};

    #[test]
    fn every_group_fits_in_the_theme_box() {
        let theme = theme_rows().len();
        assert!(main_rows().len() <= theme);
        for group in Group::ALL {
            assert!(group_rows(group).len() <= theme);
            assert!(!group_rows(group).is_empty());
        }
    }

    #[test]
    fn setup_buttons_show_words() {
        use super::RowId;
        let rows = [
            RowId::MonBuffer,
            RowId::ChanBuffer,
            RowId::SpyBuffer,
            RowId::CheckBuffer,
            RowId::ListBuffer,
            RowId::MhStations,
            RowId::ChannelSet,
            RowId::Screen,
        ];
        for id in rows {
            let label = id.label();
            assert!(!label.starts_with("setup."), "{label}");
            assert!(!label.contains('_'), "{label}");
        }
        assert_eq!(RowId::ChanBuffer.label(), "Channel buffer");
        assert_eq!(RowId::MhStations.label(), "Max stations");
        assert_eq!(RowId::Screen.label(), "Screen");
        assert_eq!(RowId::Theme.label(), "Theme Setup");
        assert!(!RowId::Screen.label().contains('_'));
    }
}
