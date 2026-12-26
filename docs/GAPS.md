# GPNG vs DOS Graphic Packet — remaining gaps

Compared to classic **Graphic Packet** (Ulf Saran / DH1DAE; manual in
`docs/manual-en.pdf` / `docs/GP.DOC`). Judged on the **pixel UI** (`cargo run`).
`--tui` is thinner and is not tracked here.

This file lists **what is still missing or incomplete**. Features that already
work are not catalogued here — see the code, `docs/COMPATIBILITY.md` (`//` /
macros), and `docs/TRANSFER.md` (AutoBin / 7Plus).

| Word | Meaning |
|------|---------|
| **Partial** | Present, but not full DOS behaviour |
| **Missing** | Not implemented |
| **DOS-only** | MS-DOS / BGI / UART hardware — not a port target |

---

## Still open (priority)

### Transfers and files

| Gap | Status | Notes |
|-----|--------|-------|
| ALT-T send menu (text / raw / AutoBin / editor) | **Missing** | AutoBin and 7+ already run via session bar / `//RPrg` / `//WPrg` / `//Read` |
| Transfer resume after quit | **Missing** | Progress strip is live; resume is not |
| Continuous channel save | **Missing** | ALT-S invokes the current window's SAVE action instead |
| ALT-F send file (channel) | **Missing** | On BBS-Menu ALT-F finds |
| Marked QSO → editor (Ctrl-K / drag-select) | **Missing** | |
| Print to LPT / DefaultPrint | **Missing** | Keys parsed in legacy config only |
| DieBox `(BIN)` mail via AutoBin on READ | **Partial** | Channel AutoBin works; CHECK `(BIN)` titles are not special-cased |

### Mailbox lists (BBS-Menu)

DieBox `CHECK` on the BBS reference channel: **done** (mark, READ,
find, sort, replace/append). The old Box-List pane is now **Subscription**:
UI frames (APRS or packet) whose **destination** matches a room. Still open:

| Gap | Status | Notes |
|-----|--------|-------|
| F6FBB / LinBPQ list rows (`L` / `LM` / …, read by msg#) | **Missing** | Best offline shape: `fbb-7.0.15`; lab: stock LinBPQ + TCP KISS |
| OpenBCM / BayCom CHECK·LIST | **Missing** | Likely successor to DieBox board-mail; capture a live dump before parsing |
| DK5SG, DB0IE | **Missing** | Need sample dumps |
| CHECK rubric section chrome | **Missing** | Manual 6.1 |
| Unknown formats | **Missing** | Same ongoing job as DOS GP |

### Remotes and routing

| Gap | Status | Notes |
|-----|--------|-------|
| `//RTt`, `//C`, chat `#` | **Missing** | Parsed, then refused |
| `REMOTE=` / `NOREMOTE=` call allow-lists | **Partial** | Loaded; not enforced. Per-channel **Remote** bit is the live gate |
| `NAMES.GP` type `B` blocks remotes | **Missing** | Type stored; remotes still run |
| `PORTx` / multiport radio switch | **Partial** | `%DIGI%` / `PORTx` QRG match in paths; no TNC/radio port change |
| `NoName` salutation | **Partial** | Stored; `%N` falls back to the callsign |
| Full UI string localization | **Partial** | `data/LOCALES/*.toml` + Setup labels + `//Help`; most pad/status chrome still English |

### Spy / AutoSpy

| Gap | Status | Notes |
|-----|--------|-------|
| Pair QSO pick from MHeard (“please select QSO”) | **Missing** | Slot watches one call; no pair / N(S) chrome |
| Auto-close spy on DISC / DM / UA | **Missing** | AutoSpy open + `CALL.NNN` files exist |
| `AutoSpyMinimumSave` | **Missing** | |
| `MaxSpy` limits the UI | **Partial** | Stored; pixel UI still offers the configured spy set |

### Editor and compose

| Gap | Status | Notes |
|-----|--------|-------|
| Insert vs overwrite | **Missing** | |
| Hard word-wrap / 80-column save rules | **Partial** | Toggle stored; editor does not hard-wrap |
| Input-columns wrap / auto-send full line | **Partial** | Stored; compose does not enforce |
| Unread-channel menu colour | **Missing** | |

### Hostmode / hardware

| Gap | Status | Notes |
|-----|--------|-------|
| WA8DED / TFPCX on a real TNC | **Partial** | Drivers exist; not proven on hardware |
| Ctrl+PrintScreen TNC-Statistics | **Missing** | Hostmode / soft-TNC only (not KISS) |
| Hostmode beacon TX | **Partial** | Values saved; no invented TNC beacon command |
| `TNCINI` Date/Time → TNC clock | **Partial** | Lines applied; GP password → clock cmds not translated |
| `TNCDOS` while a shell is open | **DOS-only** | ALT-O minimises; no shell / TNC rewrite |
| Resync / V24 error UI | **Missing** | USB-serial replaces the DOS UART path |
| Screensaver / PopUpTime | **Partial** | Stored, unused |
| `BINDATA.GP` / `CSTAT.GPB` | **Missing** | Settings go to `Config.toml` |
| CONFIG.GP `<IF>` / `%TFPCX200` | **Missing** | Flat `KEY = value` overlay only |

### Sysop / DieBox polish

| Gap | Status | Notes |
|-----|--------|-------|
| DieBox / FALCon 60×27 PRIV grid | **Partial** | Recognised; not calculated (PWLIST algorithm known — see Research) |
| DieBox CHECK 50-line paging | **Partial** | First page works; `CHECK 50-` not automated |

### Keyboard leftovers

| Gap | Status |
|-----|--------|
| ALT + numpad ASCII 1–31 | **DOS-only** |
| DOS shell / `/e` `/v` `/NOXMS` … | **DOS-only** |

ALT-Z toggles Theme **Zoom** (JetBrains Mono bold on/off), same as Setup → Theme Setup → Zoom.

---

## Stub `//` remotes

Everything else in the remote catalogue runs. These still return
“not implemented” after parse:

- `//RTt`
- `//C` (remote connect)
- chat `#` (and `#` tokens inside `REMOTE=`)

`//Activity` reports idle time from last egui key/mouse input
(`The last sysop activity was N second(s)|minute(s)|hour(s) ago.`).
`%A` uses the same timer: under 5 min → `Sysop is at Keyboard`; else
`Sysop not at keyboard, last seen N minute(s)|hour(s)|day(s) ago`.

Full command / macro table: `docs/COMPATIBILITY.md`.

---

## Recent behaviour (so agents do not re-open closed work)

- **InsertMonLine** — ON inserts a blank monitor row before each new `fm …` header.
- **ALT-Z / Theme Zoom** — bold console font on/off (not DOS VGA zoom).
- **Session chrome bits** — umlaut, softscroll, echo, bell, 7+, remote are
  per-slot bit masks in `[session.chrome]`. Monitor toggles set every bit that
  setting uses; a channel / spy / BBS / Subscription toggle flips only that slot.
  7+ and remote apply to QSO channels only.
- **7Plus / AutoBin / Transfer80** — live on KISS with DOS GP; see `docs/TRANSFER.md`.
- **DieBox BBS-Menu** — live client for `CHECK` on the BBS reference channel.
- **Subscription** — UI destinations (`CQ`, APRS tocalls) in `[subscriptions]`.
  An empty room list starts as `GLOBAL` and `GPNG`.
  Setup has its own Subscription menu under BBS: buffer, repeats, interval,
  and max hops (default 2, at most 8). The path is `WIDEx-y`: `x` is the hops
  requested and `y` is the hops still left. Any UI frame whose next hop is
  `WIDEx-y` with `x` at most our max is counted down and our call is inserted,
  including destinations we are not subscribed to. `WIDE2-2` becomes
  `MYCALL*,WIDE2-1`. A path that already carries our call
  is shown on the Monitor and not sent again. The same from and payload is
  relayed once, even if the hop count comes back lower.
  WIDE frames are repeated whether or not the digipeater is on. A frame that
  already carries our call is shown on the Monitor and not sent again.
  A WIDE frame heard on iNET is repeated on the radios only. Every iNET
  station already heard that copy, so it is not published back to iNET.
  A WIDE frame heard on a radio still goes back on the radio and, while
  iNET is up, onto iNET. The transparent digipeater already leaves the
  receive port out, so a UI frame heard on iNET is not sent back to iNET.
  A UI frame we already sent stays in memory for 1 minute. A later copy with
  the same from and payload is not sent again, even when our call is not in
  the path. That stops a second relay when another iNET station put the frame
  back on the radio.
  With the digipeater on, UI frames that have no WIDE hop are repeated as well
  and our call is added. Off, those frames are not repeated, unless a route
  names the radio. The digipeater also leaves a frame that already carries our call.
  Room names are stored and sent in capitals: `global` becomes `GLOBAL`.
  A received line is uppercased before its destination is compared with a room.
  ADD Sub / DEL Sub / Clear sit in the left room column so the chat starts at the top.
  Clear empties the selected room.
  Room buttons blink on unread. The log uses Monitor colours: green
  `{date} {time} {from}`, inverse payload, left-aligned. Each room keeps
  `buffer` lines (default 512). Our chat goes out as UI to the selected dest,
  with the configured APRS path `WIDE{n}-{n}` (`WIDE2-2` at the default).
  `0` hops sends with no via. The same path is used for the
  repeats (`repeats`, default 3) every `interval_minutes` (default 10, at most 15).
  Only the last 5 lines stay queued for those repeats. A newer line drops
  the oldest, so a conversation does not pile up a long backlog.
  A later copy with the same from and payload is not shown again while that
  line is still in the room log, even if other messages arrived in between
  or the resend comes 10 or 15 minutes later.
  Rooms and the repeat queue survive a reload. A `//` line in a room is chat;
  those commands run on a QSO channel only.

---

## Research — mailbox formats (keep short)

GPNG is a **client** only. Prefer live dumps over guessing.

| Source | Role |
|--------|------|
| `D:\GPDos\MB19` | DieBox 1.9 authority (`CHECK` / `LIST`, PRIV / PWLIST) — **legacy** path already in `bbs.rs` |
| `D:\GPDos\fbb-7.0.15` | F6FBB list row macros — draft FBB/BPQ BBS-Menu parser |
| Stock **LinBPQ** + TCP KISS ↔ GPNG | Best lab for FBB-style `LM`/`LL` fixtures |
| **OpenBCM** (Linux/WSL) | Living board-mail successor; capture `CHECK`/`LIST` before writing a parser |
| `bbs_spec.*` / hierarchical HLOC | S&F / routing docs — **not** list-pane layouts |
| `linbpq-light` | No BBS — do not use for mail lists |

**Direction:** DieBox = compatibility. Prefer OpenBCM for board-mail and
LinBPQ/FBB for bulletin BBS-Menu. DK5SG / DB0IE stay blocked without dumps.

DieBox PRIV (if ever needed): PWLIST 1620 chars (60×27); four chars from
`row = (min+day) mod 60`, `offset = row*27 + hour`.

---

## Suggested next slices

1. F6FBB/BPQ BBS-Menu parser (LinBPQ TCP KISS capture → fixtures).
2. OpenBCM CHECK/LIST capture → parser or confirm DieBox match.
3. ALT-T / continuous channel save / ALT-F / transfer resume.
4. Stub remotes (`//RTt`, `//C`) or drop from the help packs.
5. `REMOTE=` allow-list + type `B` remote block.
6. Hostmode hardware pass + Ctrl+PrintScreen TNC-Statistics.
