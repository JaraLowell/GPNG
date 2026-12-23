//! Decoder for classic `ICONS.GP` (Graphic Packet ≥ 1.50 icon library).
//!
//! Format documented in `docs/ICONS.md`. Stock libraries hold seventeen
//! 70×40 VGA icons in Borland-style row-interleaved 4-bitplane form.

use std::fs;
use std::path::{Path, PathBuf};

use thiserror::Error;

/// Standard VGA / EGA 16-colour palette (6-bit style expanded to 8-bit).
#[allow(dead_code)] // used by PNG exporters / future pixel UI
pub const VGA16_RGB: [(u8, u8, u8); 16] = [
    (0, 0, 0),
    (0, 0, 170),
    (0, 170, 0),
    (0, 170, 170),
    (170, 0, 0),
    (170, 0, 170),
    (170, 85, 0),
    (170, 170, 170),
    (85, 85, 85),
    (85, 85, 255),
    (85, 255, 85),
    (85, 255, 255),
    (255, 85, 85),
    (255, 85, 255),
    (255, 255, 85),
    (255, 255, 255),
];

pub const ICON_WIDTH: usize = 70;
pub const ICON_HEIGHT: usize = 40;
const ICON_RECORD: usize = 1482;
const ICON_PAYLOAD: usize = 4 + ICON_HEIGHT * 9 * 4; // header + planes
const DATA_BASE: usize = 0x82; // 130 decimal — after banner + u16 fingerprint

#[derive(Debug, Error)]
pub enum IconError {
    #[error("I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("not an ICONS.GP library: {0}")]
    Format(&'static str),
}

/// One decoded icon as VGA colour indices `0..15`, row-major.
#[derive(Debug, Clone)]
pub struct GpIcon {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>, // len = width*height
}

impl GpIcon {
    pub fn rgb_pixels(&self) -> Vec<(u8, u8, u8)> {
        self.pixels
            .iter()
            .map(|&i| VGA16_RGB[(i & 15) as usize])
            .collect()
    }

    /// RGBA8 buffer for egui / GPU upload.
    pub fn rgba8(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.pixels.len() * 4);
        for &idx in &self.pixels {
            let (r, g, b) = VGA16_RGB[(idx & 15) as usize];
            out.extend_from_slice(&[r, g, b, 255]);
        }
        out
    }
}

/// Full icon library.
#[derive(Debug, Clone)]
pub struct IconLibrary {
    pub fingerprint: u16,
    pub icons: Vec<GpIcon>,
}

impl IconLibrary {
    pub fn load(path: impl AsRef<Path>) -> Result<Self, IconError> {
        Self::parse(&fs::read(path)?)
    }

    /// Put these pixels back into an existing library. Banner, fingerprint, and
    /// record padding stay as they were.
    pub fn write_pixels(raw: &mut [u8], icons: &[GpIcon]) -> Result<(), IconError> {
        if raw.len() < DATA_BASE + ICON_RECORD || !raw.starts_with(b"Graphic Packet  Icon Libary") {
            return Err(IconError::Format("not an icon library"));
        }
        let available = (raw.len() - DATA_BASE) / ICON_RECORD;
        if icons.len() != available {
            return Err(IconError::Format("icon count does not match the file"));
        }
        for (i, icon) in icons.iter().enumerate() {
            let off = DATA_BASE + i * ICON_RECORD;
            encode_record(&mut raw[off..off + ICON_RECORD], icon)?;
        }
        Ok(())
    }

    pub fn parse(raw: &[u8]) -> Result<Self, IconError> {
        if raw.len() < DATA_BASE + ICON_RECORD {
            return Err(IconError::Format("file too small"));
        }
        if !raw.starts_with(b"Graphic Packet  Icon Libary") {
            return Err(IconError::Format("missing banner"));
        }
        let fingerprint = u16::from_le_bytes([raw[0x80], raw[0x81]]);
        let available = (raw.len() - DATA_BASE) / ICON_RECORD;
        if available == 0 {
            return Err(IconError::Format("no icon records"));
        }
        let mut icons = Vec::with_capacity(available);
        for i in 0..available {
            let off = DATA_BASE + i * ICON_RECORD;
            icons.push(decode_record(&raw[off..off + ICON_RECORD])?);
        }
        Ok(Self { fingerprint, icons })
    }
}

/// One library open in the icon editor.
#[derive(Debug, Clone)]
pub struct IconEdit {
    pub path: PathBuf,
    pub raw: Vec<u8>,
    pub icons: Vec<GpIcon>,
    pub index: usize,
    pub color: u8,
    pub right_color: u8,
}

impl IconEdit {
    pub fn open(path: PathBuf) -> Result<Self, IconError> {
        let raw = fs::read(&path)?;
        let lib = IconLibrary::parse(&raw)?;
        if lib.icons.is_empty() {
            return Err(IconError::Format("no icons"));
        }
        Ok(Self {
            path,
            raw,
            icons: lib.icons,
            index: 0,
            color: 0,
            right_color: 15,
        })
    }

    pub fn file_name(&self) -> String {
        self.path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| DEFAULT_ICON_FILE.to_string())
    }

    pub fn step(&mut self, delta: i32) {
        let n = self.icons.len() as i32;
        if n == 0 {
            return;
        }
        self.index = (self.index as i32 + delta).rem_euclid(n) as usize;
    }

    pub fn current_mut(&mut self) -> Option<&mut GpIcon> {
        self.icons.get_mut(self.index)
    }

    /// Write the pictures into the open file.
    pub fn save(&mut self) -> Result<(), IconError> {
        IconLibrary::write_pixels(&mut self.raw, &self.icons)?;
        fs::write(&self.path, &self.raw)?;
        Ok(())
    }
}

fn decode_record(chunk: &[u8]) -> Result<GpIcon, IconError> {
    if chunk.len() < ICON_PAYLOAD {
        return Err(IconError::Format("truncated icon record"));
    }
    let width = u16::from_le_bytes([chunk[0], chunk[1]]) as usize;
    let height = u16::from_le_bytes([chunk[2], chunk[3]]) as usize;
    if width == 0 || height == 0 || width > 128 || height > 128 {
        return Err(IconError::Format("implausible icon dimensions"));
    }
    let bpr = (width + 7) / 8;
    let need = 4 + height * bpr * 4;
    if chunk.len() < need {
        return Err(IconError::Format("icon pixel data truncated"));
    }
    let data = &chunk[4..need];
    let mut pixels = vec![0u8; width * height];
    // GP/GP-Paint stores 4 bitplanes per row as plane0..plane3 in file order, but
    // plane0 is the *MSB* (bit 3). Treating plane0 as LSB swapped LightGray↔Yellow
    // (and other pairs) vs DOSBox / GPPAINT. Verified against V1.63 screenshots.
    for y in 0..height {
        let row = &data[y * bpr * 4..(y + 1) * bpr * 4];
        for plane in 0..4 {
            let plane_bytes = &row[plane * bpr..(plane + 1) * bpr];
            let color_bit = 3 - plane;
            for x in 0..width {
                let bit = 7 - (x % 8);
                if plane_bytes[x / 8] & (1 << bit) != 0 {
                    pixels[y * width + x] |= 1 << color_bit;
                }
            }
        }
    }
    Ok(GpIcon {
        width,
        height,
        pixels,
    })
}

fn encode_record(chunk: &mut [u8], icon: &GpIcon) -> Result<(), IconError> {
    if chunk.len() < 4 {
        return Err(IconError::Format("truncated icon record"));
    }
    let width = u16::from_le_bytes([chunk[0], chunk[1]]) as usize;
    let height = u16::from_le_bytes([chunk[2], chunk[3]]) as usize;
    if icon.width != width || icon.height != height || icon.pixels.len() != width * height {
        return Err(IconError::Format("icon size does not match the file"));
    }
    let bpr = (width + 7) / 8;
    let need = 4 + height * bpr * 4;
    if chunk.len() < need {
        return Err(IconError::Format("icon pixel data truncated"));
    }
    // Bits past the width stay as they were. Stock files set some of them.
    for y in 0..height {
        for plane in 0..4 {
            let color_bit = 3 - plane;
            let plane_off = 4 + y * bpr * 4 + plane * bpr;
            for x in 0..width {
                let bit = 7 - (x % 8);
                let byte = &mut chunk[plane_off + x / 8];
                if icon.pixels[y * width + x] & (1 << color_bit) != 0 {
                    *byte |= 1 << bit;
                } else {
                    *byte &= !(1 << bit);
                }
            }
        }
    }
    Ok(())
}

/// Stock library next to `data/`. Sets in `data/ICONS` replace it.
pub const DEFAULT_ICON_FILE: &str = "ICONS.GP";

/// Name shown on the System Icons row. An empty setting is the stock library.
pub fn icon_file_label(stored: &str) -> String {
    let name = stored.trim();
    if name.is_empty() {
        return DEFAULT_ICON_FILE.to_string();
    }
    Path::new(name)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_ICON_FILE.to_string())
}

/// `ICONS.GP` in `data/`, or a file of that name in `data/ICONS`.
pub fn resolve_icon_path(stored: &str) -> std::path::PathBuf {
    let name = icon_file_label(stored);
    if name.eq_ignore_ascii_case(DEFAULT_ICON_FILE) {
        return crate::paths::data_file(DEFAULT_ICON_FILE);
    }
    let as_given = Path::new(stored.trim());
    if as_given.is_file() {
        return as_given.to_path_buf();
    }
    for dir in crate::paths::data_dirs() {
        let in_set = dir.join("ICONS").join(&name);
        if in_set.is_file() {
            return in_set;
        }
    }
    crate::paths::data_dir().join("ICONS").join(name)
}

/// Stock `ICONS.GP`, then every `*.GP` in `data/ICONS`.
pub fn list_icon_files() -> Vec<String> {
    let mut extra = Vec::new();
    for dir in crate::paths::data_dirs() {
        let folder = dir.join("ICONS");
        let Ok(rd) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.to_ascii_lowercase().ends_with(".gp") {
                continue;
            }
            if name.eq_ignore_ascii_case(DEFAULT_ICON_FILE) {
                continue;
            }
            if extra.iter().any(|n: &String| n.eq_ignore_ascii_case(&name)) {
                continue;
            }
            extra.push(name);
        }
    }
    extra.sort_by(|a, b| a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase()));
    let mut names = vec![DEFAULT_ICON_FILE.to_string()];
    names.extend(extra);
    names
}

/// Labels drawn into `ICONS.GP` slots 0..16.
pub const ICON_SLOT_LABELS: [&str; 17] = [
    "CONNECT",    // 0
    "DISCONNECT", // 1
    "DOS",        // 2
    "EDIT",       // 3
    "EXIT",       // 4
    "LOAD",       // 5
    "MONITOR",    // 6
    "MYCALL",     // 7
    "EMPTY",      // 8 — Map button on MHeard / Map strips
    "SAVE",       // 9
    "SETUP",      // 10
    "FILETRANS",  // 11
    "MHEARD",     // 12
    "SORT",       // 13
    "SPY",        // 14
    "KILL SPY",   // 15
    "FIND",       // 16
];

/// Monitor strip (V1.63 screenshot).
pub const TOOLBAR_MONITOR: &[usize] = &[12, 3, 10, 6, 2, 9, 7, 4];
/// Channel / connect strip (idle).
pub const TOOLBAR_CHANNEL: &[usize] = &[0, 3, 10, 6, 2, 9, 7, 4];
/// Channel strip while connecting or linked — DISCONNECT replaces CONNECT.
pub const TOOLBAR_CHANNEL_DISC: &[usize] = &[1, 3, 10, 6, 2, 9, 7, 4];
/// MHeard strip — EMPTY (slot 8) opens the Map; SPY + CONNECT stay.
pub const TOOLBAR_MHEARD: &[usize] = &[12, 8, 10, 6, 2, 14, 0, 4];
/// Map strip — same as MHeard; EMPTY/MAP stays lit while on the map.
pub const TOOLBAR_MAP: &[usize] = &[12, 8, 10, 6, 2, 14, 0, 4];
/// Spy strip — SAVE writes the spy pad; SPY sets the call, KILL SPY clears it.
pub const TOOLBAR_SPY: &[usize] = &[12, 3, 10, 6, 9, 14, 15, 4];
/// Editor strip.
pub const TOOLBAR_EDITOR: &[usize] = &[12, 3, 10, 6, 2, 9, 5, 4];
/// BBS-Menu strip — SAVE writes the menu pad. SORT and FIND stay.
pub const TOOLBAR_BBS_MENU: &[usize] = &[12, 3, 10, 6, 9, 13, 16, 4];
/// Subscription strip — SAVE writes the selected room. FIND is unused.
pub const TOOLBAR_BOX_LIST: &[usize] = &[12, 3, 10, 6, 2, 9, 16, 4];

/// Default / Monitor labels (kept for TUI).
pub const TOOLBAR_LABELS: &[&str] = &[
    "MHEARD", "EDIT", "SETUP", "MONITOR", "DOS", "SAVE", "MYCALL", "EXIT",
];

pub fn toolbar_for(pane: super::layout::ActivePane) -> &'static [usize] {
    use super::layout::ActivePane::*;
    match pane {
        Monitor => TOOLBAR_MONITOR,
        Channel(_) => TOOLBAR_CHANNEL,
        Mh => TOOLBAR_MHEARD,
        Map => TOOLBAR_MAP,
        Editor => TOOLBAR_EDITOR,
        Check => TOOLBAR_BBS_MENU,
        List => TOOLBAR_BOX_LIST,
        Spy(_) => TOOLBAR_SPY,
    }
}

pub fn toolbar_for_channel(busy: bool) -> &'static [usize] {
    if busy {
        TOOLBAR_CHANNEL_DISC
    } else {
        TOOLBAR_CHANNEL
    }
}

/// The pane's eight icons, with the swapped ones kept when the strip is wider.
///
/// Eight is the narrow bar: a channel shows Connect or Disconnect instead of
/// MHEARD, and MHeard shows the world map instead of Edit. From nine icons
/// upward, MHEARD and Connect both stay, including on MHeard and the map.
/// Disconnect replaces Connect only on a channel that is up or connecting.
/// A spare slot also keeps MYCALL, as on the monitor. Ten also keeps the
/// world map and Edit.
pub fn toolbar_fitted(
    pane: super::layout::ActivePane,
    channel_busy: bool,
    slots: usize,
) -> Vec<usize> {
    let base = match pane {
        super::layout::ActivePane::Channel(_) => toolbar_for_channel(channel_busy),
        other => toolbar_for(other),
    };
    let mut icons = base.to_vec();
    if slots < 9 {
        return icons;
    }
    if !icons.contains(&12) {
        icons.insert(0, 12);
    }
    let link = if matches!(pane, super::layout::ActivePane::Channel(_)) && channel_busy {
        1
    } else {
        0
    };
    icons.retain(|icon| *icon != 0 && *icon != 1);
    let at = icons.iter().position(|icon| *icon == 12).unwrap_or(0);
    icons.insert(at + 1, link);
    if slots >= 10 {
        pin_pair(&mut icons, 8, 3);
    }
    // Monitor keeps MYCALL beside EXIT. With a spare slot, MHeard and the
    // map keep it too.
    if !icons.contains(&7) && icons.len() < slots {
        let at = icons
            .iter()
            .position(|icon| *icon == 4)
            .unwrap_or(icons.len());
        icons.insert(at, 7);
    }
    icons
}

/// `lead` is placed immediately before `follow` when one of them was missing.
fn pin_pair(icons: &mut Vec<usize>, lead: usize, follow: usize) {
    match (
        icons.iter().position(|icon| *icon == lead),
        icons.iter().position(|icon| *icon == follow),
    ) {
        (Some(_), Some(_)) => {}
        (None, Some(at)) => icons.insert(at, lead),
        (Some(at), None) => icons.insert(at + 1, follow),
        (None, None) => {
            icons.insert(0, follow);
            icons.insert(0, lead);
        }
    }
}

#[cfg(test)]
mod fitted_toolbar {
    use super::super::layout::ActivePane;
    use super::toolbar_fitted;

    fn labels(icons: &[usize]) -> Vec<&'static str> {
        icons
            .iter()
            .map(|icon| super::ICON_SLOT_LABELS[*icon])
            .collect()
    }

    #[test]
    fn wider_strip_keeps_mheard_then_the_map() {
        let channel = ActivePane::Channel(1);
        assert_eq!(
            labels(&toolbar_fitted(channel, false, 8)),
            ["CONNECT", "EDIT", "SETUP", "MONITOR", "DOS", "SAVE", "MYCALL", "EXIT"]
        );
        assert_eq!(
            labels(&toolbar_fitted(channel, true, 9))[..2],
            ["MHEARD", "DISCONNECT"]
        );
        assert!(!labels(&toolbar_fitted(channel, true, 9)).contains(&"CONNECT"));
        assert_eq!(
            labels(&toolbar_fitted(channel, false, 10))[..4],
            ["MHEARD", "CONNECT", "EMPTY", "EDIT"]
        );
        assert_eq!(
            labels(&toolbar_fitted(channel, true, 10))[..4],
            ["MHEARD", "DISCONNECT", "EMPTY", "EDIT"]
        );

        assert_eq!(
            labels(&toolbar_fitted(ActivePane::Monitor, false, 8))[0],
            "MHEARD"
        );
        assert_eq!(
            labels(&toolbar_fitted(ActivePane::Monitor, false, 9))[..3],
            ["MHEARD", "CONNECT", "EDIT"]
        );
        assert_eq!(
            labels(&toolbar_fitted(ActivePane::Monitor, false, 10))[..4],
            ["MHEARD", "CONNECT", "EMPTY", "EDIT"]
        );

        let heard = labels(&toolbar_fitted(ActivePane::Mh, false, 9));
        assert_eq!(&heard[..3], ["MHEARD", "CONNECT", "EMPTY"]);
        assert_eq!(&heard[heard.len() - 2..], ["MYCALL", "EXIT"]);
        assert!(!heard.contains(&"DISCONNECT"));
        assert!(!heard.contains(&"EDIT"));
        let heard_wide = labels(&toolbar_fitted(ActivePane::Mh, false, 10));
        assert_eq!(&heard_wide[..4], ["MHEARD", "CONNECT", "EMPTY", "EDIT"]);
        assert_eq!(&heard_wide[heard_wide.len() - 2..], ["MYCALL", "EXIT"]);
        assert_eq!(
            labels(&toolbar_fitted(ActivePane::Map, false, 10)),
            heard_wide
        );
        assert_eq!(
            labels(&toolbar_fitted(channel, false, 8))[0],
            "CONNECT",
            "narrowing drops MHEARD back to the channel swap"
        );
    }
}
