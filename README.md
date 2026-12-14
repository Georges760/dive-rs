# dive-rs

Rust CLI tool that extracts dive logs from dive computers via Bluetooth Low Energy (BLE). It currently supports the Mares GENIUS family, tested with the Sirius, and experimentally the Apeks DSX. It reverse-engineers the proprietary ECOP protocol (CANopen SDO over BLE) used by Mares GENIUS-family devices.

![TUI dive log viewer](screenshot.png)

## Features

- **Scan** for nearby dive computers over BLE
- **Download** dive logs over BLE (incremental — skips already-downloaded dives)
- **Merge** a dive logged by two computers into one entry, with the best of both
- **Correlate** with SSI dive log CSV exports to import dive site, country, and buddy info
- **View** dive logs in an interactive TUI or in a window, with depth/temperature/pressure charts
- **Export** dives as FIT activities, for apps that overlay Garmin Descent dive data on video

## Supported Devices

Any Mares GENIUS-family dive computer should work, including:

Sirius, Genius, Quad, Quad Air, Quad Ci, Quad2, Horizon, Smart Air, Puck Pro, Puck 2, Puck 4, Puck Air 2, Nemo Wide 2, Icon HD, Icon AIR

Tested with the **Mares Sirius**.

## Requirements

- Linux with BlueZ (BLE stack)
- Rust toolchain
- For the window of `gui`: Wayland, or macOS. On NixOS it loads `libwayland-client`, `libxkbcommon` and `libfontconfig` at run time, so they must be on `LD_LIBRARY_PATH`

## Build

```bash
cd dive-rs
cargo build --release
```

## Usage

### Scan for devices

```bash
dive-rs scan
dive-rs scan --enumerate   # also list GATT services
```

### Download dive logs

```bash
dive-rs sirius download                       # saves to dives.json
dive-rs sirius download -o my_dives.json      # custom output path
dive-rs sirius download --save-raw raw_data/  # also save raw binary data
dive-rs sirius download -n 1                  # only the most recent dive
dive-rs sirius info                           # model, serial, firmware

dive-rs dsx download                          # the same from an Apeks DSX
dive-rs dsx download --since 2026-11-01       # leave out older dives, of a former owner
dive-rs dsx info
```

Re-running a download is incremental — only new dives are fetched. With `-n N`, on either computer, it stops after the N most recent dives, new or already downloaded, instead of reading every header. The date given to `--since` is remembered for that DSX. Each DSX numbers its dives on its own, so a DSX dive is known by its number and the serial number of the DSX: a second or replacement DSX downloads into the same file.

In sidemount the DSX shows both tanks but logs only the pressure of the one selected on it. Switch tanks on the DSX with each change of regulator: each tank then gets its own pressure, which holds while the other is in use.

### DSX settings

```bash
dive-rs dsx settings                          # dive mode, GF, stops, alarms, transmitters, gases
dive-rs dsx settings --save dsx.json          # also keep a copy
dive-rs dsx clock                             # set its clock to this computer's
dive-rs dsx set --gf 70/85 --dry-run          # show what would change
dive-rs dsx set --mode sm --gf 70/85          # change settings
dive-rs dsx restore dsx.json                  # put a copy back
```

`dsx set` changes the dive mode (`oc`, `sm`, `cc`), the gradient factors (with the Tech conservatism), the end pressure alarm of open circuit and sidemount (`--end-pressure`, in bar) and the sound of the alarms. It saves the settings as they were to `~/.config/dive-rs/` before writing, and reads back what it wrote. These are the settings seen changing when DiverLog+ writes them; the others are only shown. The DSX is a dive computer: check its settings on the device after changing them.

### Two computers, one dive

All dives go to `dives.json`. A dive already there from another computer, at the same time and about the same depth, becomes one entry whichever computer is downloaded first:

- The profile comes from the computer that samples more often, 2 s on a DSX against 5 s on a Sirius, with its depths, temperatures and dive time.
- The other computer fills in what that one lacks, sample by sample once the two profiles are lined up: tank pressure from a transmitter, no-deco time, alarms. So do its dive figures, such as battery levels and gradient factors.
- Gases come from the computer that knows the tanks.
- A computer that logged no tank pressure, such as a Sirius whose transmitter stayed ashore, leaves out its alarm that the transmitter is lost.
- The site, country, buddy and everything else set by hand stay.

Dives more than 10 minutes apart at the start stay separate, so the clocks of both computers must be about right. The originals are not kept apart in the file.

### Advanced

Commands for working on the protocols, not for everyday use:

```bash
dive-rs advanced parse --raw-dir raw_data/    # parse saved raw data offline
dive-rs advanced debug                        # test ECOP SDO communication
dive-rs advanced sdo 0x2000:4                 # read raw SDO objects
```

### Correlate with SSI exports

Import dive site, country, and buddy information from the CSV exports of the SSI dive log. my.DiveSSI.com exports a logbook for each kind of dive, scuba and extended range: give them all.

```bash
dive-rs correlate --ssi logbook-scuba-2026-12-14.csv logbook-xr-2026-12-14.csv
dive-rs correlate --ssi "my.DiveSSI.com - mydivelog.csv" --json dives.json  # older export, one file
```

Dives are matched by exact date and time (minute-level).

An SSI entry with no dive at its minute is a dive the watch never handed over: it is imported as a dive of its own, with the date, duration, depth, site and buddy of the logbook, and no profile. An entry that overlaps a dive of the watch is taken for that dive under another start time and left out.

The buddies of a dive are written with commas between them, then the SSI pro, then the dive center. The older export, with the whole logbook in one file, glued the buddies to one another: they are told apart from the rest of the logbook, where each shows on its own or next to others.

### Interactive viewer

```bash
dive-rs view
```

Navigate with `j`/`k` or arrow keys. Toggle overlays with `d` (depth), `t` (temperature), `p` (pressure). Quit with `q`.

Dives are listed by date and numbered as the SSI logbook numbers them: in that order, scuba dives and freedive sessions each on their own, ignored dives not counted. The number a dive has on each computer shows next to its title. `fit` names dives by the same logbook number. In the list the number is yellow, or cyan for a freedive session.

Press `s` for a page of statistics over the whole logbook: totals and records, dives per year and per month of the year with a colour per country, time under water, depths, and the air used per minute at the surface month after month. That last figure, also shown with each dive, is the gas gone from the tank over the dive time and the mean pressure; it needs a transmitter and is only as right as the tank size the watch was given.

Press `i` to ignore the selected dive, an accidental one for instance. It leaves the list but stays in `dives.json`, marked as ignored, so the next download does not bring it back. `a` lists the ignored dives again, and `i` on one of them takes it back. The `fit` and `correlate` commands leave ignored dives out.

### In a window

```bash
dive-rs gui
```

The same as `view`, in a window, with the same keys and the mouse besides: click a dive to select it, point at the chart to read the values at that moment, and use the buttons, each showing the key that does the same. Ignoring a dive writes `dives.json` as `view` does.

### Export to FIT

Write each dive as a FIT activity file laid out like a dive from a Garmin Descent (sport `diving`, depth in the records, tank pressure as `tank_update` messages, a `dive_summary`). The Insta360 app can import such files for its stats dashboard. What else the watch logs goes in where FIT has a place for it: no-deco time, deco stops, ascent rate, gas time and consumption in the records; gradient factors and water type as `dive_settings`; CNS, OTU and surface interval in the summary; alarms and gas switches as events.

```bash
dive-rs fit                               # every dive of dives.json, into fit/
dive-rs fit -d 2026-10-05                 # the dives of one day
dive-rs fit -n 143 --utc-offset +03:00 --offset 20
```

FIT timestamps are in UTC, while the dive log is in the local time of the dive computer. Its clock is taken to be on the time of the country of the dive, as `correlate` fills it in (France, Malta, Egypt, Croatia, Spain and India are known so far), or on the time of this machine for a dive with no country. `--utc-offset` gives another time zone for a run. To set one for a dive for good, add `"utc_offset": "+03:00"` to it in `dives.json`: it overrules the country. `--offset` adds seconds to the start time, which the log only keeps to the minute.

The profile is interpolated to one record per second, as a Descent logs it; `--interval 0` writes the samples as logged. The files name a Garmin Descent Mk3i as their source.

## Protocol

Key points of the Mares ECOP protocol:

- Communication happens over two GATT characteristics (write + notify) on a custom BLE service
- Commands use 2-byte headers `[cmd, cmd ^ 0xA5]`, responses are framed with `ACK (0xAA)` ... `END (0xEA)`
- Dive data is read via CANopen SDO segmented transfers
- Dive headers are 200 bytes at SDO index `0x3000+i` sub 4
- Profile data uses tagged records: `DSTR`, `TISS`, `DPRS`, `AIRS`, `DEND`
- Depth/temperature samples are at 5-second intervals in `DPRS` records

## License

MIT — see [LICENSE](LICENSE).

This project is not affiliated with Mares. Protocol details were reverse-engineered for personal use.
