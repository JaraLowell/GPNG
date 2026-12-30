# Graphic Packet - Next Generation (GPNG)

GPNG is a modern, cross-platform continuation of **Graphic Packet (GP)**, the
classic MS-DOS packet terminal by Ulf Saran (DH1DAE). It is for licensed
amateur-radio operators who want to make AX.25 packet contacts using a serial
TNC or a software TNC over TCP. You can run it as a normal windowed program;
the optional text screen is available with `--tui`.

The program is still under active development. KISS is being tested. WA8DED
has not yet been proved on a real TNC2, and TFPCX (more than one modem on
the same station) has not yet been proved on the air. Read the hardware
notes below before connecting a transmitter.

Ready to try it? Jump to [Getting GPNG running](#getting-gpng-running) for
release downloads or build instructions, then follow the [quick start](#quick-start)
to set up your station.

![afbeelding](https://i.gyazo.com/d8bde765d19db1ee5ba339240dbeb1f7.jpg)

Link Together TNC Radio's or TNC2 Modems or Lora via AXLora or MQTT GNPG iNET, call to each other over AX.25
![afbeelding](https://raw.githubusercontent.com/JaraLowell/GPNG/refs/heads/main/GPNGInfo.jpg)

Use **Radio setup** when GPNG starts to enter your call sign and choose the
TNC: KISS, TAPR TNC-2 WA8DED, Baycom, or TFPCX. TFPCX is for a station with
more than one modem. Select a serial port and speed, or the TCP address and
port for a software TNC such as Soundmodem or Direwolf.
Press **Use this** to open the link and save the settings. During a session,
**ALT-U** or **SETUP** opens the parameters for the active window. Most routine
settings are saved for next time; `Config.toml` remains available for the
settings that are not on a menu.

Connect and disconnect, packet chat, Shift-F macros, MHeard, DieBox
BBS-Menu, UI-frame Subscription, `//` remote commands, and AutoBin file transfer are
available. Some of the old GP functions are still being worked on. Mail is
currently a simple “leave a note” service (`*.GPM`), not a full BBS. The
remaining compatibility work is listed in `docs/GAPS.md`.

Build with ![Language](https://img.shields.io/badge/language-RUST-dea584.svg) Rust version 1.100.1

## Layout

| Path | Role |
|------|------|
| `src/config.rs` | Typed `Config` + `Config.toml` persistence; maps legacy `CONFIG.GP` keys. Operators change most values from Radio setup and ALT-U |
| `src/tnc/` | Modem drivers — WA8DED / TFPCX / KISS serial or TCP / experimental FT232R BayCom (selected in Radio setup, stored as `[tnc] protocol`) |
| `src/ui/` | Pixel UI (egui): startup Radio setup, ALT-U Program parameters, session chrome. `--tui` is the thinner text UI |
| `docs/LAYOUT.md` | Pane map from V1.63 screenshot + docs |
| `docs/ICONS.md` | Decoded `ICONS.GP` format (70×40 planar VGA, 17 icons) |
| `src/ui/icons.rs` | Runtime decoder for the icon library |
| `data/` | Runtime tree beside the exe (or the crate, while developing) |
| `data/ICONS.GP` | Toolbar icons |
| `data/NAMES.GP` | Station list for Connect, `%N`, and `//Name` |
| `data/*.GPI` | Connect texts. `//Info` prefers `<mycall>.GPI` (your base call); a release ships `INFO.GPI` as the fallback example |
| `data/LOCALES/*.toml` | UI Setup labels + remote `//Help` (ISO: `en`, `nl`, `de`, `fr`, `pl`, `sl`, `cs`, `hu`, `es`, `no`, `bg`, `pt`, `ru`). Config `language = "en"`; change in Setup or `//Language` |
| `data/*.GPW` | Sysop password. `DB0IZ-9` is `DB0IZ9.GPW` |
| `data/USER` | `//` catalog, read, write, and delete. 7Plus autosave writes here too. Browsing stays inside this folder |
| `data/EXTERNAL` | `//RUN` programs: Python, PHP, Perl, Ruby, Node, Lua, or Java. `FREE` reports memory. 300 seconds with no input and no new output closes a run. The command cannot name a file outside this folder |
| `data/mail` | `{CALL}.GPM` for the linked station. Not listed by `//` catalog |
| `data/log/gpng.log` | Shell and debug log. A release build has no console |
| `data/log/<CALL>.GPL` | Station journal when `log = true` or `LOG=ON`. One file per base call, not per SSID |
| `data/log/pads/` | Saved monitor, channel, spy, BBS, and box pads |
| `data/SAVE`, `data/TEMP` | Intended 7Plus join and split folders. Not wired to the channel yet |
| `docs/COMPATIBILITY.md` | `//` remotes + `%` macros recovered from historic help packs / docs / EXE strings |
| `src/remote/` | Abbreviation-aware command parser, GPI macros, USER jail, EXTERNAL programs, and mail |
| `docs/TRANSFER.md` | AutoBin `#BIN#` + 7Plus Code-AutoSave (≠ 7-Zip) for DOS GP interop |
| `src/transfer/` | `#BIN#` state machine, CCITT CRC, `go_7+.` / `stop_7+.` sniffer, and `sevenplus_codec` |
| `src/main.rs` | Tokio entry. Default window is the pixel UI; `--tui` selects the text UI |
| `Config.toml` | Local settings created from `Config.example.toml` on first launch; the menus write back here. Optional `CONFIG.GP` beside it overlays recognised keys on load |
| `Config.example.toml` | Safe starter template copied to `Config.toml` on first launch |

### GUI strategy (no EGAVGA.BGI)

Classic GP used Borland graphics (EGA 640×350 / VGA 640×480). We recreate the
**documented** operator layout (menu tabs, status, RX/connect, split monitor,
input, icon strip) in a native window. Prefer docs + `CONFIG.GP` colour
regions over reverse-engineering `GP2862K.EXE` drawing code.

### Station names and routes

Click **Name** on a channel's session bar (or press **Alt-N**) to edit
`data/NAMES.GP`. The button shows **Name: {known name}** while connected to a
named station; otherwise it stays grey and clickable, including while
disconnected. Select an existing station or **New station**, then enter CALL,
NAME, VIA, station type, and optionally IDENT and a QRG restriction.
**Remove selected station** deletes only the selected saved entry, leaving
the same CALL's entries on other QRGs intact. The editor's dropdown fields
and options use the same 17-point menu font as SETUP, compact square 3D bevels,
and single-line labels. Row heights accommodate the font without clipping.
Long labels stay on one line and show their full text on hover if they do not fit.

VIA accepts plain digipeater calls separated by spaces or commas, or the
original typed paths such as `N>DB0ABC D>DB0XYZ T>N0CALL`. Typed paths retain
node connections, recursive routing, and `%DIGI%`. The editor preserves
unrelated lines, comments, PORT settings, DOS CP437 encoding and line endings.
Names saved by the editor are limited to 22 characters.

Choose **All QRGs**, a band preset (including **11 m - 27 MHz**),
**Current QRG**, or enter a
custom integer MHz number. IF conditions match only the number before the dot:
`<IF 145>` and legacy `<IF 145.500>` both match `145.825`, but not `144.800`.
This is an integer-MHz restriction, not the entire amateur allocation (for
example, 144 and 145 are separate choices within 2 m). Existing ELSE entries
remain editable and keep their exclusion unless their scope is changed.
Saving groups stations with the same integer QRG into one IF block, reusing
an existing block and merging older duplicate blocks. ELSE entries stay in
the ELSE branch of that shared block.
PORT / `%DIGI%` frequency matching remains exact.

In **Connect → click for NAMES.GP**, **All QRGs** is listed first, followed
by the active QRG's section (for example **27MHz List**). Entries for other
QRGs are hidden; applicable ELSE entries appear in the active section.
Selecting a station uses that exact entry's VIA path, including digipeaters
and queued node connections. A route error is reported instead of connecting
directly without its required VIA.

## Getting GPNG running

### Download a ready-to-run copy

When a release is published, download the archive for your operating system
from [GPNG Releases](https://github.com/JaraLowell/GPNG/releases). Extract the
whole archive and keep the program, `Config.example.toml`, and `data` folder
together; do not copy out just the executable.

| Computer | Release package and minimum |
|----------|-----------------------------|
| Windows PC | `GPNG-windows-x64.zip`. Windows 10 **64-bit**, version 1903 (May 2019 Update) or newer. This is the project's minimum supported Windows version. |
| Linux PC | `GPNG-linux-x64.zip`, built on Ubuntu 22.04 for 64-bit x86 Linux. Your desktop and the usual ALSA, udev, X11/Wayland system libraries must be installed; older systems may lack some of them. |
| Mac | `GPNG-macos-arm64.zip` for Apple Silicon Macs. The published package is not for Intel Macs; the minimum macOS version has not yet been established. |

These are native programs, not a DOS emulator. You do not need to install Rust
to run a release package, and Python is only needed if you want to run Python
programs from `data/EXTERNAL`. Windows release builds include the C runtime;
no separate Visual C++ runtime installer should be needed.

On Windows, open `GPNG.exe` from the extracted folder. On Linux or macOS, open
a terminal in the extracted folder and run:

```sh
./GPNG
```

The supplied `Config.example.toml` and `data` folder contain the starter
settings, help, sounds, and sample programs. On first launch, GPNG creates a
local `Config.toml` from the example. Change the call sign and radio settings
in **Radio setup** before going on the air. Select the correct
TNC driver and port; a USB serial adapter's operating-system driver may also
be required. Baycom has additional hardware and safety requirements; see
[`docs/BAYCOM.md`](docs/BAYCOM.md).

### Build from the source

Install Rust's official `rustup` toolchain from
[rust-lang.org/tools/install](https://www.rust-lang.org/tools/install). Use
the current **stable** toolchain. The build is for the computer on which you
run Cargo; the resulting program is not a universal binary for every OS.

On Linux and macOS, install Rust with the official rustup installer:

```sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

**Windows:** download and run `rustup-init.exe` from the Rust install page and
choose the 64-bit MSVC toolchain. Install Microsoft's
[Visual C++ Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/)
with the **Desktop development with C++** workload so Cargo has the linker.
In PowerShell, from the checked-out source folder:

```powershell
cargo run
cargo build --release
```

The release executable is `target\release\GPNG.exe`.

**Linux:** on Ubuntu or Debian, install the native build libraries:

```sh
sudo apt-get update
sudo apt-get install build-essential pkg-config libudev-dev libasound2-dev \
  libxkbcommon-dev libwayland-dev libx11-dev libxcb1-dev libxcursor-dev \
  libxrandr-dev libxi-dev libgl1-mesa-dev
```

Then, from the source folder:

```sh
cargo run
cargo build --release
```

Other Linux distributions need the equivalent development packages.

**macOS:** install Apple's Command Line Tools and follow the install prompt:

```sh
xcode-select --install
```

Then, from the source folder:

```sh
cargo run
cargo build --release
```

Run Cargo from the source folder on each system. `cargo run` starts the normal
windowed program; `cargo run -- --tui` starts the text interface. The optimized
executable is placed under `target/release` (with `.exe` on Windows). The
checked-out `Config.example.toml` and `data` folder are used while developing.
The first launch creates a local, ignored `Config.toml` beside the example.

## Quick start

```bash
cargo run
# Text fallback:
cargo run -- --tui
```

1. The splash shows **Radio setup**. Set **Call sign**, **Protocol**, then either
   serial **Port** / **Baud to TNC**, or (KISS + TCP) **IP address** / **TCP port**.
   Also supports Lora Kiss from https://github.com/JaraLowell/AXLoRaTNC
   For TFPCX, enable **AXLoRaTNC** separately on each KISS modem that runs
   that firmware. Once discovered, each active modem has its own radio setup
   entry; when more than one is active, entries show the radio alias or fm port.
   Do not enable discovery for other TNCs: it sends a proprietary KISS command.
2. Click **Use this** — the modem link opens and the choices are saved to
   `Config.toml`.
3. Inside the session, **ALT-U** or **SETUP** opens Program parameters for the
   active window. Colours, remote, echo, bells, beacon (on Monitor), language,
   packet length, and related rows write back when you leave with **Use these
   values**.
4. Press **ALT-A** to send the configured beacon immediately in KISS or Baycom mode,
   even when its period is zero. This does not reset the automatic timer.
   The DOS icon in the pixel UI sends the beacon too.
5. Press **ALT-S** to use the current window's **SAVE** action, including
   accepting a pending AutoBin offer on a channel.

The GPI editor saves UTF-8 without a BOM. GPI and beacon files are read as
UTF-8 (with or without a BOM), or as DOS CP437 if they are not valid UTF-8.
Some CP437 byte sequences are also valid UTF-8 and cannot be distinguished
automatically. UTF-8 GPI files may not be compatible with classic DOS GP.
File-mode beacons preserve line breaks and send one packet, truncated after
macro expansion to the configured packet payload size in bytes. Monitor displays
CR, LF, and CRLF as line breaks and shows other control bytes as hex tokens.
With TFPCX or iNET enabled, the beacon menu offers Text, File, or None for
each logical radio port and iNET. All share the beacon address and period.
Ports without their own setting inherit the existing beacon; the manual beacon
uses the same per-radio selections. Settings remain attached to port numbers
when aliases change.

The iNET setup has a **Licensed amateur** switch: on selects `GPng/HAM`,
off selects `GPng/CBR`. It defaults to off, including for existing configs;
licensed operators should enable it. Stations publish under
`GPng/{HAM or CBR}/{country or group}/{node}` and listen throughout their
selected network, or only to that country/group when **Local only** is on
(for example, `GPng/CBR/NL/#`). The two networks do not exchange iNET traffic.
Older clients using the previous `GPng/{country}/{node}` topics are not heard.
Applying a changed setting reconnects iNET if it is connected.

When iNET is connected, `//IN [number]` reports its country/group, local-only
setting, and the most recently observed station callsigns. It defaults to 10
rows; a number selects the row count. Times are local, reflect received iNET
presence or traffic (normally updated at most once per minute), and may include retained
online announcements. History is kept in `data/LOG/inet.json` for five days;
older entries without a known callsign appear after the station is seen again.

The Digipeater setup selects bidirectional UI-frame routes between KISS/BayCom
logical ports and iNET. A single radio and iNET have one on/off switch; with
more radios, a master switch and individual pairs are shown. Existing TFPCX
routes between KISS modems remain enabled until customized, while ports on the
same modem can be selected explicitly. WA8DED host-mode radios do not support
transparent routes and are shown as unsupported. Explicit AX.25 VIA forwarding
is separate from these UI-frame routes. Routes are saved by logical port number,
not alias. UI frames over 128 bytes are not repeated. A UI frame heard on iNET
is not repeated back onto iNET, whether it is a WIDE hop or a digipeater route.
Radio copies still return on the radio.

The pinned local winit backend preserves Windows Alt+numpad character input;
other platforms continue to use their native input methods.

In channel or Monitor input, Alt+27's `←` before a complete ANSI color
sequence is sent as ESC. For example, `←[1;31mNot!←[0m` sends bright red
text and then resets the color. Other arrows remain ordinary text. Channel
and Monitor ANSI color is controlled by `[session] allow_color_ansi` in
`Config.toml`. Monitor colors are interpreted independently for each frame.

You do not need to edit `Config.toml` for ordinary station / radio / session
settings. Hand-editing is still fine for paths, buffer sizes, `TNCINI` lines,
`KISS.INI` sections, and other keys the menus do not expose. An optional
classic `CONFIG.GP` beside `Config.toml` merges recognised keys on load.

For extra diagnostic detail, start a debug run with:

```sh
RUST_LOG=debug cargo run
```

In Windows PowerShell, use:

```powershell
$env:RUST_LOG = "debug"
cargo run
```

## Running external programs

GPNG can run text-only programs from `data/EXTERNAL` on behalf of a connected
station. Supported runtimes are Python, PHP, Perl, Ruby, Node.js, Lua, and
Java. Install the runtime needed by each program on the **GPNG computer** and
make it available on `PATH`; installing GPNG alone does not install these
runtimes or the program's dependencies. A script may also need packages,
configuration, and internet access. Check its instructions. Java runs
headless; shell scripts, batch files, and native executables are not supported.

The included `FREE`, `DOS`, `QSLINFO`, `SWPC`, and `WEATHER` programs use
Python 3. Python is not needed for GPNG itself.

| Sample | Additional requirements |
|--------|-------------------------|
| `FREE`, `DOS` | Python standard library |
| `QSLINFO` | Python standard library and internet access to HamDB |
| `SWPC` | `requests` and internet access; edit the script's station settings if needed |
| `WEATHER` | `requests`, internet access, and configured Weather Underground and weerlive.nl settings |

### Windows example: setting up WEATHER

1. Install Python 3 from [python.org/downloads](https://www.python.org/downloads/).
   Enable **Add python.exe to PATH** and install the `py` launcher. Open a new
   PowerShell window and change to the extracted GPNG folder, for example
   `cd "C:\GPNG"` (use your actual folder).
2. Create a dedicated Python environment and install `requests` into it:

   ```powershell
   py -3 --version
   py -3 -m venv .venv
   .\.venv\Scripts\python.exe -m pip install requests
   .\.venv\Scripts\python.exe -I -c "import sys, requests; print(sys.executable); print(requests.__version__)"
   ```

   The last command must print the environment's Python path and the
   `requests` version, not an error. If `py` or pip is missing, repair the
   Python installation and include the launcher and pip. Package installation
   needs internet access.
3. Open `data\EXTERNAL\WEATHER` in a text editor. Replace the `API_KEY` and
   `STATION_ID` placeholders with your Weather Underground personal weather
   station API key and station ID. Set `WEERLIVE_URL` to your own valid
   weerlive.nl key and location as required by that service. Save the file
   without adding `.txt`. Keep API keys private.
4. Test with the same isolated Python mode and working directory used by GPNG:

   ```powershell
   Push-Location .\data\EXTERNAL
   & ..\..\.venv\Scripts\python.exe -I -u .\WEATHER
   Pop-Location
   ```

   A report requires both services to respond successfully. `WEATHER` catches
   service errors and prints a short message rather than a traceback; check the
   keys, station ID, location, service access, and network if it reports an
   error.
5. In that same PowerShell window, put this environment first on `PATH` and
   start GPNG:

   ```powershell
   $env:Path = "$PWD\.venv\Scripts;$env:Path"
   .\GPNG.exe
   ```

   This PATH change applies only to this PowerShell window and programs
   started from it. Start GPNG this way after opening a new window, or add the
   environment's `Scripts` folder to Windows PATH ahead of other Python
   installations and restart GPNG. From a connected channel with **Remote**
   enabled, use `//RUN ?` to check detection, then `//RUN WEATHER`.

GPNG uses the first matching Python found while searching PATH directories:
`python`, `python3`, then the Windows `py` launcher within each directory.
It skips Windows Store `WindowsApps` aliases. Multiple Python installations
can therefore use different packages from `py -3`. GPNG starts Python with
`-I` (isolated mode), which excludes user site-packages and Python environment
variables. A successful ordinary `import requests` or a `pip install --user`
does not prove that GPNG can import it. Test with `-I` using the exact Python
GPNG will start, as above.

If `//RUN` reports `program failed`, run the script locally with the same
interpreter, `-I -u`, and working directory to see any Python traceback.
GPNG may show only a short error or no traceback. `No module named requests`
means the selected isolated interpreter cannot see that package; install it
into that interpreter's environment and repeat the import check. If Python is
not detected, check PATH and restart GPNG. `//RUN ?` lists detected languages,
not whether their packages or service settings are correct.

For a simpler local test on Windows, from the GPNG folder:

```powershell
.\.venv\Scripts\python.exe -I data\EXTERNAL\FREE
.\.venv\Scripts\python.exe -I data\EXTERNAL\QSLINFO N1UIR
```

### Linux and macOS

Install Python 3 and `requests` for the Python interpreter GPNG will use.
For example, Debian or Ubuntu users can install `python3` and
`python3-requests` with the distribution package manager. Alternatively, use
a virtual environment, install `requests` with that environment's
`python -m pip install requests`, and start GPNG with its `bin` directory
first on PATH. Check the import with that Python's
`-I -c "import requests"`; user-site-only installations are excluded.
Configure `WEATHER` as described above, then test it from `data/EXTERNAL`
with that same interpreter and `-I -u WEATHER`.

The report is returned as channel text. For your own script, save a `.py`
file in `data/EXTERNAL` and start it with `//RUN name.py`. A running script
can receive a line from the station; it is stopped when the link drops or
after five minutes with no new input or output. Only put scripts there that
you are prepared to let remote stations run.

## Protocol notes

Only **one** modem driver is constructed when you confirm Radio setup (stored as
`[tnc] protocol`):

| `protocol` | Driver | Notes |
|------------|--------|-------|
| `kiss` | TAPR KISS | Host builds AX.25 via the [`ax25`](https://crates.io/crates/ax25) crate; `FEND`/`FESC`; serial **or** TCP (`kiss_transport`) |
| `wa8ded` (aliases `jhost`, `hostmode`) | TAPR TNC-2 WA8DED (NORD><LINK TheFirmware) | L2 lives in the TNC; typed command/data requests, extended `G` polling with classic fallback; `WA8DED.INI` open/status/close sections |
| `baycom` | Baycom | Experimental FT232R direct USB, 1200 bit/s ser12; shared software AX.25 |
| `tfpcx` | TFPCX | Up to three modems on one station. Each is KISS (serial or TCP) or one WA8DED TNC2. GPNG sends a call on the radio where that station is heard. |

The **WA8DED TNC2** driver targets TNC2 modems running NORD><LINK/TheFirmware.
The existing `wa8ded`, `jhost`, and `hostmode` configuration names remain valid.
TNC3-specific behavior is outside this target; add a separate driver if TNC3
support is requested rather than mixing its extensions into the TNC2 driver.

The implementation follows the supplied TF2.7/TNC2 source and TF2.6 command
reference, checked against serial captures and the earlier Python implementation:

- Startup expects **terminal mode**, sends the escape/JHOST1 sequence, and
  requires a binary version reply before initialization. The GUI becomes ready
  only after successful setup; wrong baud, rejected setup, and missing replies
  are errors. After a crash that leaves the TNC in hostmode, restart the modem
  into terminal mode before reconnecting; existing RF sessions are not resumed.
- Host requests are `channel | command/data | length-minus-one | payload`.
  Command is `01`, data is `00`, and payloads contain 1..256 bytes. Success
  replies are two bytes; response types 1..5 are NUL-terminated, while 6/7 carry
  length-minus-one binary data. Serial read boundaries do not delimit replies.
- Only one request is outstanding. An ambiguous timeout stops the driver
  without replaying a possibly accepted data block. Firmware rejection is
  reported, not silently counted as delivery; rejected identity/range setup
  stops the driver before queued connections can use incorrect settings.
- Extended `FF 01 00 47` polling discovers pending logical channels, including
  monitor channel 0. Firmware rejecting extended polling falls back to `G`
  on channels 0..10. `@B` and per-channel `L` counters are queried separately;
  `@B` is the firmware's buffer count, **not free bytes of RAM**.
- Channel numbers are binary: logical channel 10 is `0A`, advertised as `0B`
  in an extended pending-channel list. The earlier field report requiring `10`
  is unresolved; this driver follows the supplied firmware, without a guessed
  remapping. Physical-radio selection is limited to port 0.
- Incoming connects are disabled during setup, then enabled by the configured
  logical-channel range after channel identities are set. Identity changes
  temporarily disable incoming connects too. Per-channel callsigns are restored after global
  `I`/`F`/`N`/`O` commands reset idle firmware link blocks. `[open]` disables
  firmware connect text (`U0`) because the application supplies it.
- Close runs `[close]` and acknowledges `JHOST0` last. If no INI exists,
  `init[]`/`deinit[]` are used; an existing INI must contain `[open]` and `[close]`.
  Missing optional `[status]` uses `F`, `@T2`, and `@T3`.

Automated tests exercise the real driver and shared session service against a
fragmenting simulated TNC: simultaneous channels 1 and 10, connect/disconnect,
binary RX, 256-byte TX, monitor header/body, counters, classic polling fallback,
and rejected initialization/identity setup. This is **not physical-modem or
on-air interoperability certification**. Hostmode RF delivery receipts for file
transfers and structured unproto/beacon requests remain unavailable.

### BayCom (experimental FT232R USB backend)

BayCom is its own modem. It is not a radio attached through TFPCX. The in-project
Rust core in `src/tnc/baycom.rs` has no Linux kernel-driver dependency. Linux
v6.6's [BayCom hardware driver](https://github.com/torvalds/linux/blob/v6.6/drivers/net/hamradio/baycom_ser_hdx.c)
and [HDLC driver](https://github.com/torvalds/linux/blob/v6.6/drivers/net/hamradio/hdlcdrv.c)
serve as behavioral references only:

- Streaming HDLC flags, bit stuffing, AX.25 FCS, and NRZI helpers.
- Bounded RX and TX buffering, with explicit corruption/overflow/full errors.
- One FIFO per physical radio shared by all logical channels, carrier sensing,
  slotted p-persistence, flag preamble/tail, PTT confirmation and RX turnaround.
- Explicit physical-transmit completion, distinct from an RF acknowledgement;
  failed active frames are reported and not automatically replayed.

The backend uses FTDI D2XX hardware-clocked GPIO, CTS clock recovery, and
buffered NRZI transmission. Select **Baycom**, the exact serial port or
`FTDI:<USB-serial-number>` device, and **1200 bit/s**. One physical radio
(port 0) supports multiple logical AX.25 connections through the same session
engine as KISS. Incoming valid frames and completed outgoing bursts reach the
normal monitor; local completion is not an RF acknowledgement.

Only full-handshake **FT232R/FT232RL RS232** adapters are targeted. PL2303,
TTL-only cables, three-wire adapters and 9600-bit/s BayCom hardware are not
supported. Generic COM-byte I/O cannot provide this interface.

Read [BayCom hardware, platform-driver setup and safe field tests](docs/BAYCOM.md)
before connecting a transmitter. The D2XX dependency targets Windows, macOS
and Linux, but validation so far is Windows x64 compilation and simulation,
**not physical-modem or on-air testing on any OS**. USB sampling gaps are not
fully observable; wiring, polarity, power, timing and driver ownership still
need bench verification. TFPCX does not drive a BayCom modem. It is the
multi-modem switch described under
[Sessions, radio ports, and channels](#sessions-radio-ports-and-channels).

### KISS transport

Pick **Connection: Serial** or **TCP** on the Radio setup card (same fields as
`kiss_transport` / `[serial]` / `kiss_tcp_*` in `Config.toml`):

| `kiss_transport` | Wire | Typical use |
|------------------|------|-------------|
| `serial` (default) | COM/tty + baud | Kenwood TM-D710 etc. — applies `KISS.INI` (`kiss_section` / `kiss_close_section`), modem-control reset where applicable, exit sequence |
| `tcp` | host:port | Soft TNC already in KISS — **UZ7HO Soundmodem** (often port `8100`), **Direwolf** (often `8001`); no `KISS.INI` |

Equivalent hand-edit for a Soundmodem lab (optional — the startup card writes the same):

```toml
[tnc]
protocol = "kiss"
kiss_transport = "tcp"
kiss_tcp_host = "127.0.0.1"
kiss_tcp_port = 8100
```

Session badge shows `TCP 127.0.0.1:8100` when the TCP path is active.

For ESP USB Serial/JTAG interfaces (`303A:1001`, including the Station G2),
the serial driver avoids manual DTR/RTS changes on open, KISS reset and close.
Those lines control chip reset/download mode, not radio flow control;
the normal modem-control sequence can leave the G2 unresponsive.
Other serial adapters retain their existing DTR/RTS handling. If an older
client left a G2 unresponsive, press RESET (not BOOT) before using updated GPNG.

TCP sockets enable OS keepalive after 120 seconds idle, with 30-second probe
intervals and five unanswered probes before declaring the peer lost.
These are TCP packets, not KISS commands or RF transmissions. A healthy
connection can remain idle for hours or days; no application ping is needed.
The driver reports EOF, resets and keepalive failures as link-down events and
uses the existing reconnect policy: retry once a minute, stop after ten
consecutive failures. Reconnecting starts a fresh KISS stream; existing AX.25
sessions are closed on link loss, and uncertain outgoing blocks are not replayed.
TCP writes are bounded to two seconds; ordinary idle reads are not treated
as disconnects.

KISS TX builds real AX.25 frames with the `ax25` crate (hostmode `I`/`C`/`D` strings are not sent raw). Monitor uses classic GP / axlisten lines, e.g. `fm NL0MSK to NL0MSK ctl SABM+`, `… ctl UA-`, `… ctl I00^ pid F0`, `… ctl RR1v`, optional `via DIGI`:

| Pane | Frame | Addresses |
|------|-------|-----------|
| Monitor (unproto) | UI | `MYCALL` → `CQ` |
| Channel connect | SABM → peer; answer SABM with **UA** (or **DM** if busy) | `MYCALL` ↔ peer |
| Channel linked | I (+ RR on RX); idle **RR poll every 5 min**, T1 from Frack (default 5 s), 10 retries | `MYCALL` ↔ peer |
| Channel hangup | DISC (+ UA on peer DISC) | |

### Sessions, radio ports, and channels

The GUI sends channel-level connect, disconnect, and data requests to a shared
session service. For KISS, that service owns AX.25 modulo-8 sequencing, queued
data, acknowledgements, busy/retry recovery, and per-channel counters. The KISS
driver only transports frames. A WA8DED TNC keeps AX.25 in the modem and
reports the same session events. A host command being accepted is **not** an
RF acknowledgement. Under TFPCX, each KISS radio uses that same host AX.25,
and a WA8DED radio still keeps AX.25 in its TNC.

KISS receive frames are sent to the monitor independently of session matching,
including traffic for other stations. Each successful data-frame write to the
modem produces a TX monitor entry, including control frames and retransmissions.
This confirms a modem write, not an over-the-air transmission. The GUI's `M`
filter still applies to decoded frames; `M IUSC` lists all supported classes,
also while connected. Undecodable AX.25 packets appear as system-coloured raw
hex diagnostics with their port. GUI system messages have a local-time
`gp HH:MM` prefix and are not saved in pad history. Malformed KISS escapes
produce warnings rather than silently disappearing. An escaped KISS frame over
8194 bytes closes the link rather than allowing an unbounded receive buffer.
The terminal UI also lists
RX and TX on its monitor, not on pads selected by radio port. Monitor history
remains bounded.

A KISS circuit is the exact **radio port + local callsign/SSID + remote
callsign/SSID**. Terminal channel numbers are separate. A pending connection
can accept a UA from another SSID of the requested station; once connected,
unmatched traffic cannot update another link's state.
Different peers can share our callsign, and the same pair can use different
radio ports independently. An additional outgoing circuit on the same port
may select an unused local source SSID, but never changes the remote endpoint.
The first incoming SABM for a source/destination pair wins across radio ports
and iNet. During `sabm_dedup_ms` (default 2000 ms) copies on other paths are
ignored; retries on the winning path receive another UA without restarting the
window. Set it to 0 to disable this filter and restart GPNG after changes.
After the window, an incoming SABM on another KISS radio is treated as a new circuit:
the next free channel gets a distinct local SSID, including in the UA sent on
that radio. A same-radio SABM retry before peer traffic reuses its handshake.
Peers must accept a UA from that changed SSID for the additional circuit to
connect. The window is a heuristic: a delayed duplicate may look like a new
connection, and a genuine second connection within the window may be ignored.
On WA8DED, the TNC owns the on-air handshake and may already have sent UA;
GPNG disconnects a detected duplicate after its connection status arrives.
GPNG can assign a distinct internal channel identity but does not change the call the TNC used.
The radio and iNet session services exchange known channel identities through
the UI; simultaneous connections from different pairs can still race for a channel
before that update.

For connected frames, GPNG digipeats only when its callsign is the next
unrepeated VIA. Direct frames and frames without this station as their next
VIA are not bridged between radio and iNET. A digipeated frame is forwarded
toward the next VIA call, or the destination once the path is complete. An
iNET next hop must be online or heard on iNET; a radio next hop must have been
heard on a local KISS/BayCom radio. Both bridges need iNET connected. For an
explicit VIA turn, an available iNET next hop is selected instead of also
repeating the frame on a radio during initial route discovery. For a connected
VIA path, the digipeater remembers the port on which it saw the connect
request and then learns the other side's port from its reply. Subsequent
traffic returns on those ports, even if a station is also known on iNET or
another radio. An unavailable established path is not automatically moved.
Routes are kept in memory until disconnect or 24 hours without traffic; if the
1,024-route limit is reached, the least recently used route is discarded.
They are not retained across a GPNG restart.

Configure radio ports in `[tnc]` and restart the radio connection:

```toml
kiss_port = 0             # Monitor, beacons, and parameter changes
channel_ports = [0, 1, 1] # Channels 1, 2, 3; missing entries use kiss_port
```

KISS ports are 0..15. Replies use the receiving circuit's port. A plain WA8DED
link uses port 0.

### TFPCX

TFPCX runs up to three modems as one Graphic Packet station. That is the same
job as the old DOS TFPCX resident driver: one terminal, more than one radio,
and the program chooses which radio a call belongs on. A usual pair is a
144 MHz TNC and a 433 MHz TNC. KISS and one WA8DED TNC2 can be mixed. BayCom
is not one of these modems.

Radio setup shows Modem 1, 2, and 3 side by side.

- **KISS** — serial (COM port and baud) or TCP (Soundmodem, Direwolf, and the
  like). Tick the radio ports that belong to that modem, from 0 through 11.
  A two-port TNC is usually 0 and 1 on the same cable. GPNG builds the AX.25
  frames, as it does for a single KISS link.
- **WA8DED** — one TNC2, serial only, and exactly one radio port. The TNC
  still runs the AX.25 link.
- A radio port can belong to only one modem. Set a modem to **Off** when
  that radio is not connected.

The monitor marks the radio on the `fm` tag. Port 0 is `fm`, port 1 is `fm1`,
port 2 is `fm2`, and so on. Traffic from each radio is local, and the tag
shows which radio carried it.

TFPCX sends a locally initiated connection, including a VIA connection, on
the radio selected for its channel. Replies and data must arrive on that same
radio; hearing the station or its digipeated traffic elsewhere does not move
the connection. A connected VIA transit path likewise keeps its original
input and output radios once learned.

TFPCX routes unproto and initial VIA transit frames as follows:

- A frame addressed to your own call, with no digipeater, stays on the port
  that channel is already using. Your own calls are never stored.
- If a digipeater in the via line is already known, that radio is used, even
  when the destination itself has not been heard.
- Otherwise a known destination is sent only on its radio.
- If neither the destination nor a digipeater is known, an initial routed
  frame goes out once on every KISS port. Forwarded probes do not move earlier
  digipeaters to the answering station's radio.
- The list is `data/LOG/TFPCX.HOSTS`. A copy still in `data/` is moved
  there the first time the switch opens. TFPCX keeps it in memory while the radios
  are open, loads it at start, and writes it when the switch closes. Each
  line is `CALL port yyyy-mm-dd HH:MM`, the local time that station was last
  heard. A beacon or any other incoming frame adds or refreshes the sending
  station. A station not heard for four days is removed. Your own calls are
  never stored.
- A call heard on the WA8DED monitor is remembered on that TNC's port. A
  station known there is not also sent on a KISS radio.

If one modem drops, the others stay on the air. TFPCX has not yet been proved
with real TNCs.

KISS uses a one-frame TX window, immediate acknowledgements, and synthetic
buffer accounting, not a measurement of modem RAM. Local self-connections
between configured endpoints are simulated inside the session service and
do not transmit invented acknowledgements over RF.

Automated tests cover link and port isolation, sequence wrap, queued data,
RR/RNR/REJ, polls, resets, disconnects, KISS framing, and monitor delivery.
A loopback TCP test covers startup RX bursts and successful TX notifications;
it does not require a physical modem. This is not hardware
certification or full AX.25 v2.2 support (extended mode/XID/SREJ are not
implemented). WA8DED and TFPCX still need hardware interoperability testing;
RF delivery receipts for their file-transfer adapters are explicitly unavailable.

- **JHOST1** — enter WA8DED binary hostmode from terminal mode  
- **JHOST0** — leave hostmode (WA8DED path)  
- Hostmode requests: `channel | command/data | length-minus-one | payload`;
  replies use response-specific framing as described above.
- `[serial] fast_poll` (`on` / `off` / `auto`) sets the poll interval for a
  WA8DED TNC, including one opened under TFPCX. KISS radios are not polled.

## Credits

**Graphic Packet** was written by Ulf Saran (DH1DAE). This repository is a new implementation of that terminal for current operating systems. It does not include the DOS binary.

**GP Paint** was written by Stefan Pfeiffer (DL1ELY). While we had no access to any source material, the concept and visual examples for Icons and how to Edit was a great aid.

**7Plus** Code-AutoSave follows the file format of 7PLUS 2.2 by Axel Bauda (DG1BBQ). The part names (`picture.p01`, a single part as `picture.7pl`, part 10 as `picture.p0a`) and the `go_7+.` / `stop_7+.` markers are taken from the C sources maintained by HB9XAR:

[https://github.com/hb9xar/7plus](https://github.com/hb9xar/7plus)

The C sources are not compiled into this crate. `transfer::sevenplus_codec` is a Rust port of the 7PLUS 2.2 codec so the same parts can be built and joined on Windows, Linux, and macOS. 7PLUS itself is free to circulate and is not for sale or commercial use. That port stays under those terms, not under the MIT / Apache-2.0 licence below. With **7+** on, a live capture is written to `data/USER`. Joined parts are intended for `data/SAVE`, and a file chosen for send is split in `data/TEMP` (`-sb` is the part size, separate from the AX.25 packet length). Those two folders are not wired to the channel yet.

**AX.25** encode/decode library for Rust by Thomas Karpiniec (VK7XT)

## License

MIT OR Apache-2.0. The original GP binaries and docs remain under their historical licence terms in the parent tree. The 7PLUS program credited above stays under its own terms.
