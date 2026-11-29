//! Settings of the Apeks DSX: three 256-byte blocks, each ending with its
//! CRC. Offsets from DiverLog+. The settings `dsx set` changes are the ones
//! seen changing when DiverLog+ wrote them; the others are only shown.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use super::protocol::{block_crc_ok, seal_block, SettingsBlock};

pub const MODE_CC: u8 = 0;
pub const MODE_OC: u8 = 1;
pub const MODE_SIDEMOUNT: u8 = 2;

/// GF limits DiverLog+ offers in Tech conservatism
const GF_MIN: u8 = 10;
const GF_MAX: u8 = 90;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub user: Vec<u8>,
    pub scuba: Vec<u8>,
    pub gases: Vec<u8>,
}

/// A change `dsx set` can make.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    DiveMode(u8),
    GradientFactors {
        low: u8,
        high: u8,
    },
    /// End pressure alarm of open circuit and sidemount, in bar; 0 is off
    EndPressure(u8),
    Sound(bool),
}

fn u16_le(block: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([block[offset], block[offset + 1]])
}

fn u32_le(block: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(block[offset..offset + 4].try_into().unwrap())
}

pub fn mode_name(mode: u8) -> &'static str {
    match mode {
        MODE_CC => "closed circuit",
        MODE_OC => "open circuit",
        MODE_SIDEMOUNT => "sidemount",
        3 => "sidemount gauge",
        4 => "gauge",
        _ => "unknown",
    }
}

fn gas_name(o2: u8, he: u8) -> String {
    match (o2, he) {
        (21, 0) => "air".to_string(),
        (o2, 0) => format!("EAN{o2}"),
        (o2, he) => format!("{o2}/{he}"),
    }
}

impl Settings {
    pub fn block(&self, block: SettingsBlock) -> &[u8] {
        match block {
            SettingsBlock::User => &self.user,
            SettingsBlock::Scuba => &self.scuba,
            SettingsBlock::Gases => &self.gases,
        }
    }

    fn block_mut(&mut self, block: SettingsBlock) -> &mut Vec<u8> {
        match block {
            SettingsBlock::User => &mut self.user,
            SettingsBlock::Scuba => &mut self.scuba,
            SettingsBlock::Gases => &mut self.gases,
        }
    }

    /// General settings 16 (17 holds it again)
    pub fn dive_mode(&self) -> u8 {
        self.user[16]
    }

    /// General settings 28-31: bit 0 sound, 1 vibration, 14 metric units
    fn flags(&self) -> u32 {
        u32_le(&self.user, 28)
    }

    pub fn sound(&self) -> bool {
        self.flags() & 1 != 0
    }

    pub fn vibration(&self) -> bool {
        self.flags() & 2 != 0
    }

    pub fn metric(&self) -> bool {
        self.flags() & (1 << 14) != 0
    }

    /// Dive settings 5, low nibble: 0 for Tech, where GF low and high are
    /// set one by one; otherwise one of the Sport presets.
    pub fn tech_conservatism(&self) -> bool {
        self.scuba[5] & 0x0F == 0
    }

    /// Dive settings 100, 101
    pub fn gradient_factors(&self) -> (u8, u8) {
        (self.scuba[100], self.scuba[101])
    }

    /// Dive settings 89 / 93: turn and end pressure alarms of open circuit
    /// and sidemount, in bar (90-91 / 94-95 hold them in psi)
    pub fn end_pressure_bar(&self) -> u8 {
        self.scuba[93]
    }

    /// Transmitter serial number and whether it is on, for tanks 1-6
    /// (dive settings 116 onwards and 140)
    pub fn transmitters(&self) -> Vec<(u32, bool)> {
        (0..6)
            .map(|tank| {
                (
                    u32_le(&self.scuba, 116 + tank * 4),
                    self.scuba[140] & (1 << tank) != 0,
                )
            })
            .collect()
    }

    /// The six gases of a mode: O2 %, He %, on, transmitter number
    pub fn gases(&self, mode: u8) -> Vec<(u8, u8, bool, u8)> {
        let table = mode as usize * 16;
        (0..6)
            .map(|gas| {
                (
                    self.gases[table + 9 + gas],
                    self.gases[table + 89 + gas],
                    self.gases[table + 15] & (1 << gas) != 0,
                    self.gases[table + 81 + gas],
                )
            })
            .collect()
    }

    /// What the settings say, one line each.
    pub fn describe(&self) -> Vec<String> {
        let s = &self.scuba;
        let metric = self.metric();
        let depth = |feet: u16, metres: u8| {
            if metric {
                format!("{metres} m")
            } else {
                format!("{feet} ft")
            }
        };
        let pressure = |psi: u16, bar: u8| match (metric, bar, psi) {
            (true, 0, _) | (false, _, 0) => "off".to_string(),
            (true, bar, _) => format!("{bar} bar"),
            (false, _, psi) => format!("{psi} psi"),
        };
        let on_off = |on: bool| if on { "on" } else { "off" };

        let mode = self.dive_mode();
        let (low, high) = self.gradient_factors();
        let gf = if self.tech_conservatism() {
            format!("{low}/{high}")
        } else {
            format!(
                "Sport preset {} (Tech GF {low}/{high} not in use)",
                s[5] & 0x0F
            )
        };
        let (turn, end) = if mode == MODE_CC {
            (
                pressure(u16_le(s, 82), s[81]),
                pressure(u16_le(s, 86), s[85]),
            )
        } else {
            (
                pressure(u16_le(s, 90), s[89]),
                pressure(u16_le(s, 94), self.end_pressure_bar()),
            )
        };

        let mut lines = vec![
            format!("Dive mode:        {}", mode_name(mode)),
            format!("Gradient factors: {gf}"),
            format!("Last stop:        {}", depth(s[30] as u16, s[31])),
            format!(
                "Safety stop:      {} min at {}",
                s[9],
                depth(s[10] as u16, s[11])
            ),
            format!(
                "PO2:              max {:.2}, deco {:.2}, min {:.2}",
                s[77] as f64 / 100.0,
                s[78] as f64 / 100.0,
                s[76] as f64 / 100.0
            ),
            format!("Pressure alarms:  turn {turn}, end {end}"),
            format!("Depth alarm:      {}", depth(u16_le(s, 12), s[14])),
            format!(
                "Sound:            {}, vibration {}",
                on_off(self.sound()),
                on_off(self.vibration())
            ),
            format!(
                "Units:            {}",
                if metric { "metric" } else { "imperial" }
            ),
        ];

        let transmitters: Vec<String> = self
            .transmitters()
            .iter()
            .enumerate()
            .filter(|(_, (_, on))| *on)
            .map(|(tank, (serial, _))| format!("T{} {serial}", tank + 1))
            .collect();
        lines.push(format!(
            "Transmitters:     {}",
            if transmitters.is_empty() {
                "none on".to_string()
            } else {
                transmitters.join(", ")
            }
        ));

        if mode <= MODE_SIDEMOUNT {
            let gases: Vec<String> = self
                .gases(mode)
                .iter()
                .enumerate()
                .filter(|(_, (_, _, on, _))| *on)
                .map(|(gas, &(o2, he, _, transmitter))| {
                    let name = gas_name(o2, he);
                    match transmitter {
                        0 => format!("{} {name}", gas + 1),
                        t => format!("{} {name} on T{t}", gas + 1),
                    }
                })
                .collect();
            lines.push(format!(
                "Gases:            {}",
                if gases.is_empty() {
                    "none on".to_string()
                } else {
                    gases.join(", ")
                }
            ));
        }
        lines
    }

    /// The settings with a change made, CRCs updated.
    pub fn with(&self, change: Change) -> Result<Settings> {
        let mut new = self.clone();
        match change {
            Change::DiveMode(mode) => {
                if mode > MODE_SIDEMOUNT {
                    bail!("Unknown dive mode {mode}");
                }
                new.user[16] = mode;
                new.user[17] = mode;
            }
            Change::GradientFactors { low, high } => {
                if !(GF_MIN..=GF_MAX).contains(&low) || !(GF_MIN..=GF_MAX).contains(&high) {
                    bail!("Gradient factors go from {GF_MIN} to {GF_MAX}");
                }
                if low > high {
                    bail!("GF low ({low}) is above GF high ({high})");
                }
                if !self.tech_conservatism() {
                    bail!(
                        "The DSX uses a Sport conservatism preset: switch it to Tech \
                         (on the DSX or in DiverLog+) for the gradient factors to apply"
                    );
                }
                new.scuba[100] = low;
                new.scuba[101] = high;
            }
            Change::EndPressure(bar) => {
                if !self.metric() {
                    bail!("The DSX is set to imperial units: its end pressure is kept in psi");
                }
                if bar != 0 && !(20..=105).contains(&bar) {
                    bail!("The end pressure alarm goes from 20 to 105 bar, or off");
                }
                if bar % 5 != 0 {
                    bail!("The end pressure alarm goes by steps of 5 bar");
                }
                new.scuba[93] = bar;
            }
            Change::Sound(on) => {
                new.user[28] = if on {
                    new.user[28] | 1
                } else {
                    new.user[28] & !1
                };
            }
        }
        for block in SettingsBlock::ALL {
            let data = new.block_mut(block);
            if data != self.block(block) {
                seal_block(data);
            }
        }
        Ok(new)
    }

    /// The blocks that differ from `other`.
    pub fn changed_blocks(&self, other: &Settings) -> Vec<SettingsBlock> {
        SettingsBlock::ALL
            .into_iter()
            .filter(|&block| self.block(block) != other.block(block))
            .collect()
    }
}

/// Settings saved to a file, to look at or to put back.
#[derive(Debug, Serialize, Deserialize)]
pub struct SavedSettings {
    pub device: String,
    pub serial: Option<u32>,
    pub firmware: u32,
    pub saved: String,
    pub general: String,
    pub dive: String,
    pub gases: String,
}

fn to_hex(data: &[u8]) -> String {
    data.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn from_hex(text: &str) -> Result<Vec<u8>> {
    if text.len() != 512 || !text.is_ascii() {
        bail!("A settings block is 256 bytes, 512 hex digits");
    }
    (0..256)
        .map(|i| u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).context("Invalid hex digit"))
        .collect()
}

impl SavedSettings {
    pub fn new(settings: &Settings, device: &str, serial: Option<u32>, firmware: u32) -> Self {
        SavedSettings {
            device: device.to_string(),
            serial,
            firmware,
            saved: chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            general: to_hex(&settings.user),
            dive: to_hex(&settings.scuba),
            gases: to_hex(&settings.gases),
        }
    }

    pub fn settings(&self) -> Result<Settings> {
        let settings = Settings {
            user: from_hex(&self.general)?,
            scuba: from_hex(&self.dive)?,
            gases: from_hex(&self.gases)?,
        };
        for block in SettingsBlock::ALL {
            if !block_crc_ok(settings.block(block)) {
                bail!("The saved {} settings fail their CRC", block.name());
            }
        }
        Ok(settings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Settings as the DSX of the user had them on 2026-11-29, the fields
    /// this module reads only.
    fn settings() -> Settings {
        let mut user = vec![0u8; 256];
        user[16] = MODE_SIDEMOUNT;
        user[17] = MODE_SIDEMOUNT;
        user[28..32].copy_from_slice(&0x0400_720Bu32.to_le_bytes()); // sound, vibration, metric
        let mut scuba = vec![0u8; 256];
        scuba[5] = 0x10; // Tech
        scuba[8..12].copy_from_slice(&[1, 3, 15, 5]);
        scuba[12..15].copy_from_slice(&[150, 0, 50]);
        scuba[30..32].copy_from_slice(&[10, 3]);
        scuba[76..79].copy_from_slice(&[20, 140, 161]);
        scuba[89] = 105;
        scuba[93] = 50;
        scuba[100..102].copy_from_slice(&[60, 80]);
        scuba[116..120].copy_from_slice(&123_456u32.to_le_bytes());
        scuba[120..124].copy_from_slice(&654_321u32.to_le_bytes());
        scuba[140] = 0b01; // only T1 on
        let mut gases = vec![0u8; 256];
        gases[32 + 9..32 + 15].copy_from_slice(&[21, 21, 25, 32, 50, 100]);
        gases[32 + 89 + 2] = 35;
        gases[32 + 15] = 0b11;
        gases[32 + 81] = 1;
        let mut settings = Settings { user, scuba, gases };
        for block in SettingsBlock::ALL {
            seal_block(settings.block_mut(block));
        }
        settings
    }

    #[test]
    fn the_settings_read_as_set() {
        let lines = settings().describe();
        let line = |name: &str| {
            lines
                .iter()
                .find(|line| line.starts_with(name))
                .unwrap()
                .split_once(':')
                .unwrap()
                .1
                .trim()
                .to_string()
        };
        assert_eq!(line("Dive mode"), "sidemount");
        assert_eq!(line("Gradient factors"), "60/80");
        assert_eq!(line("Last stop"), "3 m");
        assert_eq!(line("Safety stop"), "3 min at 5 m");
        assert_eq!(line("PO2"), "max 1.40, deco 1.61, min 0.20");
        assert_eq!(line("Pressure alarms"), "turn 105 bar, end 50 bar");
        assert_eq!(line("Depth alarm"), "50 m");
        assert_eq!(line("Sound"), "on, vibration on");
        assert_eq!(line("Transmitters"), "T1 123456");
        assert_eq!(line("Gases"), "1 air on T1, 2 air");
    }

    #[test]
    fn a_change_touches_its_bytes_and_seals_the_block() {
        let before = settings();
        let after = before
            .with(Change::GradientFactors { low: 70, high: 85 })
            .unwrap();
        assert_eq!(after.gradient_factors(), (70, 85));
        assert_eq!(after.changed_blocks(&before), [SettingsBlock::Scuba]);
        assert!(block_crc_ok(&after.scuba));
        let changed: Vec<usize> = (0..254)
            .filter(|&i| after.scuba[i] != before.scuba[i])
            .collect();
        assert_eq!(changed, [100, 101]);

        let after = before.with(Change::DiveMode(MODE_OC)).unwrap();
        assert_eq!((after.user[16], after.user[17]), (MODE_OC, MODE_OC));
        assert_eq!(after.changed_blocks(&before), [SettingsBlock::User]);

        let after = before.with(Change::Sound(false)).unwrap();
        assert!(!after.sound() && after.vibration());
        assert_eq!(after.user[28], 0x0A);

        let after = before.with(Change::EndPressure(20)).unwrap();
        assert_eq!(after.end_pressure_bar(), 20);
        assert_eq!(before.with(Change::Sound(true)).unwrap(), before);
    }

    #[test]
    fn changes_out_of_range_are_refused() {
        let settings = settings();
        let gf = |low, high| settings.with(Change::GradientFactors { low, high });
        assert!(gf(80, 70).is_err());
        assert!(gf(5, 70).is_err());
        assert!(gf(30, 95).is_err());
        assert!(settings.with(Change::EndPressure(110)).is_err());
        assert!(settings.with(Change::EndPressure(22)).is_err());
        assert!(settings.with(Change::EndPressure(0)).is_ok());
        assert!(settings.with(Change::DiveMode(4)).is_err());

        let mut sport = settings.clone();
        sport.scuba[5] = 0x12;
        assert!(sport
            .with(Change::GradientFactors { low: 70, high: 85 })
            .is_err());
    }

    #[test]
    fn saved_settings_come_back() {
        let settings = settings();
        let saved = SavedSettings::new(&settings, "GA004315", Some(4315), 1017);
        let text = serde_json::to_string(&saved).unwrap();
        let back: SavedSettings = serde_json::from_str(&text).unwrap();
        assert_eq!(back.settings().unwrap(), settings);

        let mut broken = back;
        broken.dive.replace_range(0..2, "ff");
        assert!(broken.settings().is_err());
    }
}
