//! Apeks DSX support. Experimental: written from libdivecomputer and
//! DiverLog+, tried on two devices so far.

pub mod parser;
pub mod protocol;
pub mod settings;

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use btleplug::api::Peripheral as _;
use btleplug::platform::Peripheral;
use chrono::NaiveDate;

use crate::ble::{self, BleConnection};
use crate::merge;
use crate::types::{DiveData, DiveLog};

use parser::{FlashMap, LogbookEntry};
use protocol::SettingsBlock;
use settings::{Change, SavedSettings, Settings};

/// Where the access code handed out at pairing is kept, one file per device.
fn access_code_path(device_name: &str) -> Result<PathBuf> {
    device_file(device_name, "key")
}

/// Where the date the dives of a device start from is kept.
fn since_path(device_name: &str) -> Result<PathBuf> {
    device_file(device_name, "since")
}

fn device_file(device_name: &str, extension: &str) -> Result<PathBuf> {
    let base = match std::env::var_os("XDG_CONFIG_HOME") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?).join(".config"),
    };
    Ok(base
        .join("dive-rs")
        .join(format!("dsx-{device_name}.{extension}")))
}

/// Read a stored access code (32 hex digits), if there is one.
fn load_access_code(path: &Path) -> Result<Option<[u8; 16]>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("Failed to read {}", path.display())),
    };
    let text = text.trim();

    let mut code = [0u8; 16];
    if text.len() != 32 || !text.is_ascii() {
        bail!("{} does not hold a 16-byte access code", path.display());
    }
    for (i, byte) in code.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16)
            .with_context(|| format!("Invalid access code in {}", path.display()))?;
    }
    Ok(Some(code))
}

fn save_access_code(path: &Path, code: &[u8; 16]) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text: String = code.iter().map(|byte| format!("{byte:02x}")).collect();
    // Whoever has the code can read and change the DSX: for this user only
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options
        .open(path)
        .with_context(|| format!("Failed to write {}", path.display()))?;
    std::io::Write::write_all(&mut file, (text + "\n").as_bytes())
        .with_context(|| format!("Failed to write {}", path.display()))
}

/// Read the date stored for a device, if there is one.
fn load_since(path: &Path) -> Result<Option<NaiveDate>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("Failed to read {}", path.display())),
    };
    let date = text
        .trim()
        .parse()
        .with_context(|| format!("{} does not hold a date", path.display()))?;
    Ok(Some(date))
}

fn save_since(path: &Path, date: NaiveDate) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, format!("{date}\n"))
        .with_context(|| format!("Failed to write {}", path.display()))
}

fn parse_passcode(text: &str) -> Result<[u8; 6]> {
    let digits: Vec<u8> = text
        .bytes()
        .filter(u8::is_ascii_digit)
        .map(|digit| digit - b'0')
        .collect();
    if digits.len() != 6 || text.len() != 6 {
        bail!("The passcode must be 6 digits");
    }
    Ok(digits.try_into().unwrap())
}

async fn connect(peripheral: &Peripheral) -> Result<BleConnection> {
    let attempt = || {
        ble::connect(
            peripheral,
            Some(protocol::WRITE_UUID),
            Some(protocol::NOTIFY_UUID),
        )
    };
    let conn = match attempt().await {
        Ok(conn) => conn,
        // Right after another session, the DSX may not take a connection
        // yet. BlueZ may also stop waiting while it goes on connecting:
        // give it time to get there (calling it off makes BlueZ drop the
        // device), then try again, which keeps a connection made meanwhile.
        Err(e) => {
            eprintln!("{e:#}, trying again...");
            for _ in 0..20 {
                if peripheral.is_connected().await.unwrap_or(false) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            match attempt().await {
                Ok(conn) => conn,
                Err(e) => {
                    peripheral.disconnect().await.ok();
                    return Err(e);
                }
            }
        }
    };
    // DiverLog+ waits about this long after enabling notifications
    tokio::time::sleep(Duration::from_millis(800)).await;
    Ok(conn)
}

/// Connect, present the stored access code, wake the device up.
async fn open(peripheral: &Peripheral, name: &str) -> Result<(BleConnection, protocol::DeviceId)> {
    let code = load_access_code(&access_code_path(name)?)?.unwrap_or([0; 16]);
    let mut conn = connect(peripheral).await?;

    let session = async {
        if !protocol::request_access(&mut conn, &code).await? {
            bail!("The DSX refused access. Pair first with `dive-rs dsx pair`.");
        }
        let id = protocol::wakeup(&mut conn).await?;
        if id.model != protocol::MODEL_DSX {
            bail!("Not a DSX: model code 0x{:04X}", id.model);
        }
        Ok(id)
    }
    .await;

    match session {
        Ok(id) => Ok((conn, id)),
        Err(e) => {
            conn.disconnect().await.ok();
            Err(e)
        }
    }
}

/// Pair with the DSX: exchange a passcode for an access code and store it.
pub async fn cmd_pair(peripheral: &Peripheral, name: &str, passcode: Option<String>) -> Result<()> {
    let path = access_code_path(name)?;
    let stored = load_access_code(&path)?;
    let passcode = match passcode {
        Some(text) => parse_passcode(&text)?,
        None => protocol::generate_passcode(),
    };

    let mut conn = connect(peripheral).await?;
    let result = async {
        if let Some(code) = stored {
            if protocol::request_access(&mut conn, &code).await? {
                eprintln!("Already paired: the stored access code is accepted.");
                return Ok(());
            }
            eprintln!("The stored access code is no longer accepted, pairing again.");
        }

        // The device wants an access request before the passcode exchange
        if protocol::request_access(&mut conn, &[0; 16]).await? {
            eprintln!("This DSX asks for no passcode.");
            return save_access_code(&path, &[0; 16]);
        }

        let digits: String = passcode.iter().map(|digit| digit.to_string()).collect();
        eprintln!("Sending passcode {digits}...");
        let code = protocol::request_access_code(&mut conn, &passcode).await?;
        save_access_code(&path, &code)?;
        eprintln!("Access code saved to {}", path.display());

        if !protocol::request_access(&mut conn, &code).await? {
            bail!("The DSX rejected the access code it just handed out");
        }
        eprintln!("Paired.");
        Ok(())
    }
    .await;

    conn.disconnect().await.ok();
    result
}

/// Show what the DSX reports about itself and its logbook.
pub async fn cmd_info(peripheral: &Peripheral, name: &str) -> Result<()> {
    let (mut conn, id) = open(peripheral, name).await?;

    let result = async {
        let hw_cal = protocol::read_hw_cal(&mut conn).await?;
        let map = FlashMap::parse(&protocol::read_flash_map(&mut conn).await?)?;

        println!("Device Info:");
        println!("  Model:      Apeks DSX (0x{:04X})", id.model);
        println!("  Firmware:   {}", id.firmware);
        match parser::serial_number(&hw_cal) {
            Some(serial) => println!("  Serial:     {serial:06}"),
            None => println!("  Serial:     unknown"),
        }
        println!("  ID:         {}", crate::protocol::hex_dump(&id.raw));
        println!(
            "  Dives:      {}",
            logbook_entries(&mut conn, &map).await?.len()
        );
        println!(
            "  Logbook:    0x{:08X} .. 0x{:08X}",
            map.logbook_first, map.logbook_last
        );
        println!(
            "  Profiles:   0x{:08X} .. 0x{:08X}",
            map.profile_first, map.profile_last
        );
        Ok(())
    }
    .await;

    conn.disconnect().await.ok();
    result
}

/// Read the three blocks of settings.
async fn read_settings(conn: &mut BleConnection) -> Result<Settings> {
    Ok(Settings {
        user: protocol::read_settings(conn, SettingsBlock::User).await?,
        scuba: protocol::read_settings(conn, SettingsBlock::Scuba).await?,
        gases: protocol::read_settings(conn, SettingsBlock::Gases).await?,
    })
}

fn save_settings(path: &Path, saved: &SavedSettings) -> Result<()> {
    if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, serde_json::to_string_pretty(saved)? + "\n")
        .with_context(|| format!("Failed to write {}", path.display()))
}

/// Show the settings, and save them if asked.
pub async fn cmd_settings(
    peripheral: &Peripheral,
    name: &str,
    save: Option<PathBuf>,
) -> Result<()> {
    let (mut conn, id) = open(peripheral, name).await?;
    let result = async {
        let serial = parser::serial_number(&protocol::read_hw_cal(&mut conn).await?);
        let settings = read_settings(&mut conn).await?;
        println!("Settings of {name}, firmware {}:", id.firmware);
        for line in settings.describe() {
            println!("  {line}");
        }
        if let Some(path) = save {
            save_settings(
                &path,
                &SavedSettings::new(&settings, name, serial, id.firmware),
            )?;
            println!("Saved to {}", path.display());
        }
        Ok(())
    }
    .await;
    conn.disconnect().await.ok();
    result
}

/// Set the clock of the DSX to the local time of this computer.
pub async fn cmd_clock(peripheral: &Peripheral, name: &str) -> Result<()> {
    let (mut conn, _) = open(peripheral, name).await?;
    let now = chrono::Local::now().naive_local();
    let result = protocol::set_clock(&mut conn, now).await;
    conn.disconnect().await.ok();
    result?;
    println!("Clock set to {}", now.format("%Y-%m-%d %H:%M:%S"));
    Ok(())
}

/// Change some settings: show what changes, save the settings as they were,
/// write the blocks that change and read them back.
pub async fn cmd_set(
    peripheral: &Peripheral,
    name: &str,
    changes: Vec<Change>,
    dry_run: bool,
) -> Result<()> {
    if changes.is_empty() {
        bail!("Nothing to set: give --mode, --gf, --end-pressure or --sound");
    }
    let (mut conn, id) = open(peripheral, name).await?;
    let result = async {
        let serial = parser::serial_number(&protocol::read_hw_cal(&mut conn).await?);
        let current = read_settings(&mut conn).await?;
        let mut wanted = current.clone();
        for change in changes {
            wanted = wanted.with(change)?;
        }
        apply(
            &mut conn,
            name,
            serial,
            id.firmware,
            &current,
            &wanted,
            dry_run,
        )
        .await
    }
    .await;
    conn.disconnect().await.ok();
    result
}

/// Put back settings saved before, on the same DSX.
pub async fn cmd_restore(
    peripheral: &Peripheral,
    name: &str,
    file: PathBuf,
    dry_run: bool,
) -> Result<()> {
    let text = std::fs::read_to_string(&file)
        .with_context(|| format!("Failed to read {}", file.display()))?;
    let saved: SavedSettings = serde_json::from_str(&text)
        .with_context(|| format!("Failed to parse {}", file.display()))?;
    let wanted = saved.settings()?;

    let (mut conn, id) = open(peripheral, name).await?;
    let result = async {
        let serial = parser::serial_number(&protocol::read_hw_cal(&mut conn).await?);
        if saved.serial.is_some() && serial.is_some() && saved.serial != serial {
            bail!(
                "{} holds the settings of {}, not of this DSX ({name})",
                file.display(),
                saved.device
            );
        }
        println!("Settings of {} saved on {}", saved.device, saved.saved);
        let current = read_settings(&mut conn).await?;
        apply(
            &mut conn,
            name,
            serial,
            id.firmware,
            &current,
            &wanted,
            dry_run,
        )
        .await
    }
    .await;
    conn.disconnect().await.ok();
    result
}

async fn apply(
    conn: &mut BleConnection,
    name: &str,
    serial: Option<u32>,
    firmware: u32,
    current: &Settings,
    wanted: &Settings,
    dry_run: bool,
) -> Result<()> {
    let blocks = wanted.changed_blocks(current);
    if blocks.is_empty() {
        println!("Nothing to change.");
        return Ok(());
    }
    let (before, after) = (current.describe(), wanted.describe());
    for (old, new) in before.iter().zip(&after) {
        if old != new {
            let (label, old_value) = old.split_once(':').unwrap_or((old, ""));
            let new_value = new.split_once(':').map_or(new.as_str(), |(_, value)| value);
            println!("  {label}: {} -> {}", old_value.trim(), new_value.trim());
        }
    }
    if before.iter().zip(&after).all(|(old, new)| old == new) {
        let names: Vec<&str> = blocks.iter().map(|block| block.name()).collect();
        println!(
            "  (settings not shown above change in the {} block)",
            names.join(", ")
        );
    }
    if dry_run {
        println!("Dry run: nothing written.");
        return Ok(());
    }

    let backup = device_file(
        name,
        &format!(
            "settings-{}.json",
            chrono::Local::now().format("%Y%m%d-%H%M%S")
        ),
    )?;
    save_settings(
        &backup,
        &SavedSettings::new(current, name, serial, firmware),
    )?;
    println!("Settings before the change saved to {}", backup.display());

    for &block in &blocks {
        protocol::write_settings(conn, block, wanted.block(block))
            .await
            .with_context(|| {
                format!(
                    "Writing the {} settings failed; to put back the settings of before: \
                     dive-rs dsx restore {}",
                    block.name(),
                    backup.display()
                )
            })?;
    }
    for &block in &blocks {
        if protocol::read_settings(conn, block).await? != wanted.block(block) {
            bail!(
                "The {} settings read back differ from what was written; to put back the \
                 settings of before: dive-rs dsx restore {}",
                block.name(),
                backup.display()
            );
        }
    }
    println!("Written and read back.");
    Ok(())
}

/// Addresses of the logbook entries, newest first. Equal pointers mean an
/// empty logbook or a full one: the newest entry tells which.
async fn logbook_entries(conn: &mut BleConnection, map: &FlashMap) -> Result<Vec<u32>> {
    let entries = map.logbook_entries()?;
    if map.logbook_first == map.logbook_last {
        if let Some(&newest) = entries.first() {
            let entry = protocol::read_flash(conn, newest, parser::LOGBOOK_ENTRY).await?;
            if LogbookEntry::parse(&entry)?.is_none() {
                return Ok(Vec::new());
            }
        }
    }
    Ok(entries)
}

/// Whether `dives` already hold dive `number` of the DSX with this serial
/// number. A dive saved without a serial number matches on its number alone.
fn already_downloaded(dives: &[DiveLog], serial: Option<u32>, number: u32) -> bool {
    dives.iter().any(|dive| {
        dive.dsx_number == Some(number)
            && (dive.dsx_serial.is_none() || serial.is_none() || dive.dsx_serial == serial)
    })
}

/// Download the dives that are not yet in `output`.
pub async fn cmd_download(
    peripheral: &Peripheral,
    name: &str,
    output: PathBuf,
    save_raw: Option<PathBuf>,
    since: Option<NaiveDate>,
    last: Option<u16>,
) -> Result<()> {
    // A used DSX still holds the dives of its former owner: the date stays
    // with the device, so that they do not come back on the next download
    let since_file = since_path(name)?;
    if let Some(date) = since {
        save_since(&since_file, date)?;
    }
    let since = match since {
        Some(date) => Some(date),
        None => load_since(&since_file)?,
    };

    let mut existing_dives: Vec<DiveLog> = Vec::new();
    if output.exists() {
        let contents = std::fs::read_to_string(&output)
            .with_context(|| format!("Failed to read {}", output.display()))?;
        let data: DiveData = serde_json::from_str(&contents)
            .with_context(|| format!("Failed to parse {}", output.display()))?;
        eprintln!(
            "Loaded {} existing dive(s) from {}",
            data.dives.len(),
            output.display()
        );
        existing_dives = data.dives;
    }
    let (mut conn, id) = open(peripheral, name).await?;
    eprintln!("Connected to Apeks DSX, firmware {}", id.firmware);

    let mut new_dives = Vec::new();
    let mut skipped = 0u32;
    let mut left_out = 0u32;

    // An error part-way through must not lose the dives fetched so far
    let result: Result<()> = async {
        let hw_cal = protocol::read_hw_cal(&mut conn).await?;
        let flash_map = protocol::read_flash_map(&mut conn).await?;
        if let Some(ref raw_dir) = save_raw {
            std::fs::create_dir_all(raw_dir)?;
            std::fs::write(raw_dir.join("hw_cal.bin"), &hw_cal)?;
            std::fs::write(raw_dir.join("flash_map.bin"), &flash_map)?;
        }

        let serial = parser::serial_number(&hw_cal);
        let mut entries = logbook_entries(&mut conn, &FlashMap::parse(&flash_map)?).await?;
        eprintln!("Found {} logbook entr(ies)", entries.len());
        // Newest first: --last keeps to the most recent ones
        if let Some(last) = last.filter(|&last| (last as usize) < entries.len()) {
            entries.truncate(last as usize);
            eprintln!("Checking the {last} most recent dive(s)");
        }

        for (i, &address) in entries.iter().enumerate() {
            eprint!("\rChecking dive {}/{}...", i + 1, entries.len());
            let raw_entry = protocol::read_flash(&mut conn, address, parser::LOGBOOK_ENTRY).await?;

            let entry = match LogbookEntry::parse(&raw_entry) {
                // Entries are read newest first: nothing older than an unused slot
                Ok(None) => break,
                Ok(Some(entry)) => entry,
                Err(e) => {
                    eprintln!("\r  Logbook entry at 0x{address:08X}: {e}");
                    continue;
                }
            };

            if since.is_some_and(|date| entry.datetime.date() < date) {
                left_out += 1;
                continue;
            }

            if already_downloaded(&existing_dives, serial, entry.number) {
                skipped += 1;
                continue;
            }

            eprint!("\rDownloading dive {}/{}...", i + 1, entries.len());
            let ranges = match entry.profile_ranges() {
                Ok(ranges) => ranges,
                Err(e) => {
                    eprintln!("\r  Dive #{}: {e}, skipping", entry.number);
                    continue;
                }
            };
            let mut profile = Vec::new();
            for (start, size) in ranges {
                if size > 0 {
                    profile.extend(protocol::read_flash(&mut conn, start, size).await?);
                }
            }

            if let Some(ref raw_dir) = save_raw {
                let stem = format!(
                    "dive_{:03}_{}",
                    entry.number,
                    entry.datetime.format("%Y%m%d_%H%M")
                );
                std::fs::write(raw_dir.join(format!("{stem}_logbook.bin")), &raw_entry)?;
                std::fs::write(raw_dir.join(format!("{stem}_profile.bin")), &profile)?;
            }

            match parser::parse_dive(&entry, &profile) {
                Ok(mut dive) => {
                    dive.dsx_serial = serial;
                    eprintln!(
                        "\r  Dive #{}: {} | {:.1}m | {}s | {} samples",
                        entry.number,
                        dive.datetime.format("%Y-%m-%d %H:%M"),
                        dive.max_depth_m,
                        dive.duration_seconds,
                        dive.samples.len(),
                    );
                    new_dives.push(dive);
                }
                Err(e) => eprintln!("\r  Dive #{}: parse error: {e}", entry.number),
            }
        }
        Ok(())
    }
    .await;
    eprintln!();

    if let Err(e) = &result {
        eprintln!("Download interrupted: {e:#}");
    }
    conn.disconnect().await.ok();

    if skipped > 0 {
        eprintln!("Skipped {skipped} already-downloaded dive(s)");
    }
    if let (true, Some(date)) = (left_out > 0, since) {
        eprintln!("Left out {left_out} dive(s) from before {date}");
    }
    if new_dives.is_empty() {
        eprintln!("No new dives.");
        return result;
    }
    eprintln!("Downloaded {} new dive(s)", new_dives.len());

    let mut all_dives = existing_dives;
    let merged = merge::add_dives(&mut all_dives, new_dives);
    if merged > 0 {
        eprintln!("Merged {merged} into the entry another computer had for the same dive");
    }

    let data = DiveData { dives: all_dives };
    std::fs::write(&output, serde_json::to_string_pretty(&data)?)?;
    eprintln!(
        "Dive data saved to {} ({} dives)",
        output.display(),
        data.dives.len()
    );

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn logged(serial: Option<u32>, number: u32) -> DiveLog {
        DiveLog {
            dsx_number: Some(number),
            dsx_serial: serial,
            ..Default::default()
        }
    }

    #[test]
    fn a_dive_is_known_by_its_dsx_and_its_number() {
        let dives = [logged(Some(3475), 20), logged(Some(3475), 21)];
        assert!(already_downloaded(&dives, Some(3475), 20));
        assert!(!already_downloaded(&dives, Some(3475), 22));
        // Another DSX counts from 1 on its own
        assert!(!already_downloaded(&dives, Some(4315), 20));
        // A DSX whose serial number could not be read
        assert!(already_downloaded(&dives, None, 21));
    }

    #[test]
    fn a_dive_saved_without_serial_matches_on_its_number() {
        let dives = [logged(None, 20)];
        assert!(already_downloaded(&dives, Some(4315), 20));
        assert!(!already_downloaded(&dives, Some(4315), 1));
    }

    #[test]
    fn the_access_code_is_kept_for_its_owner_only() {
        let dir = std::env::temp_dir().join(format!("dive-rs-key-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("dsx-GA000001.key");
        let code = [0xA5u8; 16];
        save_access_code(&path, &code).unwrap();
        assert_eq!(load_access_code(&path).unwrap(), Some(code));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn since_date_is_remembered() {
        let dir = std::env::temp_dir().join(format!("dive-rs-since-{}", std::process::id()));
        let path = dir.join("dsx-GA000001.since");

        assert_eq!(load_since(&path).unwrap(), None);
        let date = NaiveDate::from_ymd_opt(2026, 11, 1).unwrap();
        save_since(&path, date).unwrap();
        assert_eq!(load_since(&path).unwrap(), Some(date));

        std::fs::write(&path, "soon\n").unwrap();
        assert!(load_since(&path).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
