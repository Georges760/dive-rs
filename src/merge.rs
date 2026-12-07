//! A dive logged by two computers becomes one entry with the best of both:
//! the profile of the one that samples more often, and from the other
//! whatever that one does not have, such as tank pressure. The deco comes
//! whole from one of them.

use crate::types::*;

/// Farthest apart two computers can start the same dive
const MAX_START_GAP_S: i64 = 600;
/// Farthest apart their profiles are searched for the same moment
const MAX_SHIFT_S: i64 = 120;
/// Samples below this depth say little about when things happened
const MIN_DEPTH_M: f64 = 1.0;
const MIN_POINTS: usize = 10;
const TANK_LOST_LINK: &str = "tank_lost_link";

/// Add downloaded dives to the logbook, into the entry of the same dive if
/// another computer logged it. Returns how many went into an existing entry.
pub fn add_dives(dives: &mut Vec<DiveLog>, new: Vec<DiveLog>) -> usize {
    let mut merged = 0;
    for dive in new {
        let same = dives
            .iter()
            .enumerate()
            .filter(|(_, existing)| same_dive(existing, &dive))
            .min_by_key(|(_, existing)| (existing.datetime - dive.datetime).num_seconds().abs())
            .map(|(index, _)| index);
        match same {
            Some(index) => {
                dives[index] = merge(std::mem::take(&mut dives[index]), dive);
                merged += 1;
            }
            None => dives.push(dive),
        }
    }
    dives.sort_by_key(|dive| (dive.datetime, dive.sirius_number));
    merged
}

/// Whether two entries are one dive: they share most of their time and about
/// the same depth, and do not come from the same computer.
fn same_dive(a: &DiveLog, b: &DiveLog) -> bool {
    if a.dive_mode == DiveMode::Freedive || b.dive_mode == DiveMode::Freedive {
        return false;
    }
    let both = |number: fn(&DiveLog) -> Option<u32>| number(a).is_some() && number(b).is_some();
    if both(|dive| dive.sirius_number) || both(|dive| dive.dsx_number) {
        return false;
    }
    if (a.datetime - b.datetime).num_seconds().abs() > MAX_START_GAP_S {
        return false;
    }

    let end =
        |dive: &DiveLog| dive.datetime + chrono::Duration::seconds(dive.duration_seconds as i64);
    let shared = (end(a).min(end(b)) - a.datetime.max(b.datetime)).num_seconds();
    let shorter = a.duration_seconds.min(b.duration_seconds) as i64;
    let deepest = a.max_depth_m.max(b.max_depth_m);
    shorter > 0
        && shared * 2 >= shorter
        && (a.max_depth_m - b.max_depth_m).abs() <= (deepest * 0.2).max(3.0)
}

/// Seconds between samples, as most of them are.
fn interval(dive: &DiveLog) -> Option<u32> {
    let mut steps: Vec<u32> = dive
        .samples
        .windows(2)
        .map(|pair| pair[1].time_s.saturating_sub(pair[0].time_s))
        .collect();
    steps.sort_unstable();
    steps.get(steps.len() / 2).copied()
}

fn merge(mut existing: DiveLog, mut incoming: DiveLog) -> DiveLog {
    without_transmitter(&mut existing);
    without_transmitter(&mut incoming);
    let incoming_is_finer = match (interval(&existing), interval(&incoming)) {
        (None, Some(_)) => true,
        (Some(old), Some(new)) => new < old,
        _ => false,
    };
    let (mut base, other) = if incoming_is_finer {
        (incoming, existing)
    } else {
        (existing, incoming)
    };

    base.sirius_number = base.sirius_number.or(other.sirius_number);
    if base.dsx_number.is_none() {
        base.dsx_number = other.dsx_number;
        base.dsx_serial = other.dsx_serial;
    }
    base.ignored |= other.ignored;
    base.sidemount |= other.sidemount;

    macro_rules! or_other {
        ($($field:ident),* $(,)?) => {
            $(base.$field = base.$field.take().or(other.$field.clone());)*
        };
    }
    or_other!(
        end_datetime,
        avg_depth_m,
        min_temp_c,
        max_temp_c,
        water,
        atmospheric_mbar,
        surface_interval_s,
        cns_start_pct,
        cns_end_pct,
        otu_start,
        otu_end,
        max_ascent_speed_m_min,
        battery_start_pct,
        battery_end_pct,
        start_position,
        end_position,
        site,
        country,
        utc_offset,
        buddy,
    );
    macro_rules! if_empty {
        ($($field:ident),* $(,)?) => {
            $(if base.$field.is_empty() {
                base.$field = other.$field.clone();
            })*
        };
    }
    if_empty!(tissue_n2_mbar, tissue_he_mbar, dips);
    for alarm in &other.alarms {
        if !base.alarms.contains(alarm) {
            base.alarms.push(alarm.clone());
        }
    }

    // The gases come from the computer that knows the tanks
    let has_tank = |dive: &DiveLog| dive.gas_mixes.iter().any(|gas| gas.tank.is_some());
    let other_gases = base.gas_mixes.is_empty() || (has_tank(&other) && !has_tank(&base));
    if other_gases {
        base.gas_mixes = other.gas_mixes.clone();
        base.dive_mode = other.dive_mode;
    }

    // Each computer works out its own deco: the no-deco times, stops and
    // gradient factors of the profile all come from one of them, or it would
    // read a no-deco time of 99 next to a stop at 6 m. The one that logs its
    // gradient factors wins, as they go with its stops.
    let deco_from_other =
        has_deco(&other) && (!has_deco(&base) || (has_gf(&other) && !has_gf(&base)));
    // The settings that deco was worked out with go with it
    if base.gradient_factors.is_empty() || (deco_from_other && !other.gradient_factors.is_empty()) {
        base.gradient_factors = other.gradient_factors.clone();
    }

    fill_samples(
        &mut base.samples,
        &other.samples,
        other_gases,
        deco_from_other,
        interval(&other),
    );
    base
}

/// Whether a profile has the no-deco times or stops of its computer.
fn has_deco(dive: &DiveLog) -> bool {
    dive.samples
        .iter()
        .any(|sample| sample.ndl_min.is_some() || sample.deco_time_min.is_some())
}

/// Whether a profile has the gradient factors of its computer.
fn has_gf(dive: &DiveLog) -> bool {
    dive.samples
        .iter()
        .any(|sample| sample.gf_pct.is_some() || sample.surface_gf_pct.is_some())
}

/// Give a sample the deco a computer worked out at that moment.
fn copy_deco(to: &mut Sample, from: &Sample) {
    to.ndl_min = from.ndl_min;
    to.deco_time_min = from.deco_time_min;
    to.deco_stop_m = from.deco_stop_m;
    to.gf_pct = from.gf_pct;
    to.surface_gf_pct = from.surface_gf_pct;
    to.gf_set = from.gf_set;
    to.safety_stop = from.safety_stop;
}

/// Depth at a moment of a profile, between its samples.
fn depth_at(samples: &[Sample], time_s: f64) -> Option<f64> {
    let after = samples.partition_point(|sample| (sample.time_s as f64) < time_s);
    let next = samples.get(after)?;
    if next.time_s as f64 == time_s {
        return Some(next.depth_m);
    }
    let previous = samples.get(after.checked_sub(1)?)?;
    let part = (time_s - previous.time_s as f64) / (next.time_s - previous.time_s) as f64;
    Some(previous.depth_m + part * (next.depth_m - previous.depth_m))
}

/// Seconds to add to a moment of `base` to find it in `other`: where their
/// depths follow each other best. Neither log keeps the seconds of its start.
fn best_shift(base: &[Sample], other: &[Sample]) -> i64 {
    let points: Vec<&Sample> = other
        .iter()
        .filter(|sample| sample.depth_m > MIN_DEPTH_M)
        .collect();

    let mut best = (f64::INFINITY, 0);
    for shift in -MAX_SHIFT_S..=MAX_SHIFT_S {
        let differences: Vec<f64> = points
            .iter()
            .filter_map(|point| {
                let depth = depth_at(base, point.time_s as f64 - shift as f64)?;
                Some(depth - point.depth_m)
            })
            .collect();
        if differences.len() < MIN_POINTS {
            continue;
        }
        let mean = differences.iter().sum::<f64>() / differences.len() as f64;
        let spread = differences.iter().map(|d| (d - mean).powi(2)).sum::<f64>();
        let spread = spread / differences.len() as f64;
        if spread < best.0 || (spread == best.0 && shift.abs() < i64::abs(best.1)) {
            best = (spread, shift);
        }
    }
    best.1
}

/// Index of the sample nearest to a moment.
fn nearest(samples: &[Sample], time_s: i64) -> Option<usize> {
    let after = samples.partition_point(|sample| (sample.time_s as i64) < time_s);
    let distance = |index: usize| (samples[index].time_s as i64 - time_s).abs();
    match (
        after.checked_sub(1),
        (after < samples.len()).then_some(after),
    ) {
        (Some(before), Some(after)) if distance(before) <= distance(after) => Some(before),
        (_, Some(after)) => Some(after),
        (before, None) => before,
    }
}

/// A computer that logged no tank pressure had no transmitter on the dive,
/// only one it still expects: its alarm that the transmitter is lost would
/// read as if the transmitter of the other computer were.
fn without_transmitter(dive: &mut DiveLog) {
    let has_pressure = dive
        .samples
        .iter()
        .any(|sample| sample.pressure_bar.is_some() || sample.pressure2_bar.is_some());
    if has_pressure {
        return;
    }
    dive.alarms.retain(|alarm| alarm != TANK_LOST_LINK);
    for sample in &mut dive.samples {
        sample.alarms.retain(|alarm| alarm != TANK_LOST_LINK);
    }
}

/// Complete the samples of `base` with what the other computer logged at the
/// same moment, and with its deco instead of their own if `deco_from_other`.
/// What marks a moment, alarms and bookmarks, goes on one sample only.
fn fill_samples(
    base: &mut [Sample],
    other: &[Sample],
    other_gases: bool,
    deco_from_other: bool,
    interval: Option<u32>,
) {
    let (Some(interval), false) = (interval, base.is_empty()) else {
        return;
    };
    let shift = best_shift(base, other);

    for sample in base.iter_mut() {
        let moment = sample.time_s as i64 + shift;
        let source = nearest(other, moment)
            .map(|index| &other[index])
            .filter(|source| (source.time_s as i64 - moment).abs() <= interval as i64);
        // Past the end of the other log, no deco rather than that of the base
        if deco_from_other {
            copy_deco(sample, source.unwrap_or(&Sample::default()));
        }
        let Some(source) = source else {
            continue;
        };
        macro_rules! or_source {
            ($($field:ident),* $(,)?) => {
                $(sample.$field = sample.$field.take().or(source.$field.clone());)*
            };
        }
        or_source!(
            temp_c,
            pressure_bar,
            pressure2_bar,
            ambient_mbar,
            speed_m_min,
            gas_time_min,
            sac_l_min,
        );
        if other_gases {
            sample.gas = source.gas;
        }
    }

    for source in other {
        if source.alarms.is_empty() && source.bookmark == 0 {
            continue;
        }
        if let Some(index) = nearest(base, source.time_s as i64 - shift) {
            base[index].alarms.extend(source.alarms.iter().cloned());
            if source.bookmark != 0 {
                base[index].bookmark = source.bookmark;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn at(hour: u32, minute: u32) -> chrono::NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 11, 1)
            .unwrap()
            .and_hms_opt(hour, minute, 0)
            .unwrap()
    }

    /// A profile that cannot be mistaken at another moment.
    fn depth(time_s: f64) -> f64 {
        12.0 + 6.0 * (time_s / 97.0).sin() + 3.0 * (time_s / 31.0).cos()
    }

    /// A Sirius logs every 5 s and knows the tank. Its clock runs 3 s ahead
    /// of the other log.
    fn sirius() -> DiveLog {
        DiveLog {
            sirius_number: Some(146),
            datetime: at(9, 42),
            duration_seconds: 1800,
            max_depth_m: 21.0,
            dive_mode: DiveMode::Air,
            battery_end_pct: Some(94),
            alarms: vec!["slow_down".to_string()],
            gas_mixes: vec![GasMix {
                o2: 21,
                tank: Some(Tank {
                    start_bar: 200.0,
                    end_bar: 80.0,
                    volume_l: Some(12),
                    working_bar: Some(200),
                    estimated: false,
                }),
                ..Default::default()
            }],
            samples: (0..360)
                .map(|i| Sample {
                    time_s: i * 5,
                    depth_m: depth(i as f64 * 5.0 - 3.0),
                    pressure_bar: Some(200.0 - i as f64 / 3.0),
                    alarms: if i == 100 {
                        vec!["slow_down".to_string()]
                    } else {
                        vec![]
                    },
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    /// A DSX logs every 2 s and has a GPS, not the tank.
    fn dsx() -> DiveLog {
        DiveLog {
            dsx_number: Some(20),
            dsx_serial: Some(3475),
            datetime: at(9, 42),
            duration_seconds: 1780,
            max_depth_m: 21.2,
            dive_mode: DiveMode::Air,
            start_position: Some(Position {
                lat: 36.0175,
                lon: 14.2528,
            }),
            gas_mixes: vec![GasMix {
                o2: 21,
                ..Default::default()
            }],
            samples: (0..900)
                .map(|i| Sample {
                    time_s: i * 2,
                    depth_m: depth(i as f64 * 2.0),
                    temp_c: Some(23.0),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    fn check_merged(dive: &DiveLog) {
        assert_eq!((dive.sirius_number, dive.dsx_number), (Some(146), Some(20)));
        assert_eq!(dive.dsx_serial, Some(3475));
        // The finer profile, with the tank of the other computer on it
        assert_eq!(dive.samples.len(), 900);
        assert_eq!(dive.samples[1].time_s, 2);
        assert_eq!(dive.duration_seconds, 1780);
        let sample = &dive.samples[300]; // 600 s here, 603 s on the Sirius
        assert_eq!(sample.temp_c, Some(23.0));
        assert!((sample.pressure_bar.unwrap() - (200.0 - 121.0 / 3.0)).abs() < 1e-9);
        assert!(dive.gas_mixes[0].tank.is_some());
        // Each computer brings what it alone has
        assert!(dive.start_position.is_some());
        assert_eq!(dive.battery_end_pct, Some(94));
        assert_eq!(dive.alarms, ["slow_down"]);
        let raised: usize = dive.samples.iter().map(|sample| sample.alarms.len()).sum();
        assert_eq!(raised, 1);
    }

    #[test]
    fn the_same_dive_merges_whichever_computer_comes_first() {
        for (first, second) in [(sirius(), dsx()), (dsx(), sirius())] {
            let mut dives = vec![first];
            assert_eq!(add_dives(&mut dives, vec![second]), 1);
            assert_eq!(dives.len(), 1);
            check_merged(&dives[0]);
        }
    }

    fn lost_link(dive: &DiveLog) -> (bool, usize) {
        let lost = |alarms: &[String]| alarms.iter().any(|alarm| alarm == TANK_LOST_LINK);
        let samples = dive.samples.iter().filter(|sample| lost(&sample.alarms));
        (lost(&dive.alarms), samples.count())
    }

    #[test]
    fn a_computer_without_its_transmitter_does_not_say_it_is_lost() {
        // The Sirius expects its transmitter all dive long, the DSX has one
        let mut sirius = sirius();
        sirius.alarms.push(TANK_LOST_LINK.to_string());
        for sample in &mut sirius.samples {
            sample.pressure_bar = None;
            sample.alarms.push(TANK_LOST_LINK.to_string());
        }
        let mut dsx = dsx();
        for (i, sample) in dsx.samples.iter_mut().enumerate() {
            sample.pressure_bar = Some(72.0 - i as f64 / 30.0);
        }
        for (first, second) in [(sirius.clone(), dsx.clone()), (dsx, sirius)] {
            let mut dives = vec![first];
            add_dives(&mut dives, vec![second]);
            assert_eq!(lost_link(&dives[0]), (false, 0));
            assert_eq!(dives[0].alarms, ["slow_down"]);
        }
    }

    #[test]
    fn a_transmitter_lost_for_a_while_is_still_told() {
        let mut sirius = sirius();
        sirius.alarms.push(TANK_LOST_LINK.to_string());
        sirius.samples[200].alarms.push(TANK_LOST_LINK.to_string());
        let mut dives = vec![dsx()];
        add_dives(&mut dives, vec![sirius]);
        assert_eq!(lost_link(&dives[0]), (true, 1));
    }

    /// The Sirius with its gradient factors and a stop at 3 m from 1000 s,
    /// the DSX with a longer stop at 6 m from 800 s and minutes of log after
    /// the dive.
    fn with_deco() -> (DiveLog, DiveLog) {
        let mut sirius = sirius();
        for sample in &mut sirius.samples {
            if sample.time_s < 1000 {
                sample.ndl_min = Some(99);
            } else {
                (sample.deco_time_min, sample.deco_stop_m) = (Some(3), Some(3));
            }
            sample.surface_gf_pct = Some(50.0);
        }
        sirius.gradient_factors = vec![
            GradientFactors { low: 70, high: 80 },
            GradientFactors { low: 95, high: 95 },
        ];
        let mut dsx = dsx();
        dsx.gradient_factors = vec![GradientFactors { low: 70, high: 85 }];
        for sample in &mut dsx.samples {
            if sample.time_s < 800 {
                sample.ndl_min = Some(20);
            } else {
                (sample.deco_time_min, sample.deco_stop_m) = (Some(9), Some(6));
            }
        }
        let end = dsx.samples.last().unwrap().time_s;
        dsx.samples.extend((1..=300).map(|i| Sample {
            time_s: end + i * 2,
            deco_time_min: Some(12),
            deco_stop_m: Some(6),
            ..Default::default()
        }));
        (sirius, dsx)
    }

    #[test]
    fn the_deco_comes_from_the_computer_with_gradient_factors() {
        let (sirius, dsx) = with_deco();
        for (first, second) in [(sirius.clone(), dsx.clone()), (dsx, sirius)] {
            let mut dives = vec![first];
            add_dives(&mut dives, vec![second]);
            let samples = &dives[0].samples;
            assert_eq!(samples.len(), 1200);

            let deco = |sample: &Sample| {
                (
                    sample.ndl_min,
                    sample.deco_time_min,
                    sample.deco_stop_m,
                    sample.surface_gf_pct,
                )
            };
            // 600 s here, 603 s on the Sirius
            assert_eq!(deco(&samples[300]), (Some(99), None, None, Some(50.0)));
            // In deco for the DSX from 800 s, but not yet for the Sirius
            assert_eq!(deco(&samples[450]), (Some(99), None, None, Some(50.0)));
            assert_eq!(deco(&samples[700]), (None, Some(3), Some(3), Some(50.0)));
            // After the end of the Sirius log, no deco left
            assert_eq!(deco(samples.last().unwrap()), (None, None, None, None));
            // and the gradient factors are the ones that deco was worked out with
            assert_eq!(
                dives[0].gradient_factors[0],
                GradientFactors { low: 70, high: 80 }
            );
        }
    }

    #[test]
    fn the_deco_of_two_computers_is_not_mixed() {
        let (mut sirius, mut dsx) = with_deco();
        for sample in &mut sirius.samples {
            sample.surface_gf_pct = None;
        }
        // The DSX logs no no-deco time while there is no limit
        for sample in &mut dsx.samples[..100] {
            sample.ndl_min = None;
        }

        // Neither has gradient factors: the profile keeps its own deco
        let mut dives = vec![dsx.clone()];
        add_dives(&mut dives, vec![sirius.clone()]);
        let samples = &dives[0].samples;
        assert_eq!(samples[50].ndl_min, None);
        assert_eq!(
            (samples[700].deco_time_min, samples[700].deco_stop_m),
            (Some(9), Some(6))
        );

        // It has none at all: that of the other computer
        for sample in &mut dsx.samples {
            (sample.ndl_min, sample.deco_time_min, sample.deco_stop_m) = (None, None, None);
        }
        let mut dives = vec![dsx];
        add_dives(&mut dives, vec![sirius]);
        let samples = &dives[0].samples;
        assert_eq!(samples[50].ndl_min, Some(99));
        assert_eq!(
            (samples[700].deco_time_min, samples[700].deco_stop_m),
            (Some(3), Some(3))
        );
    }

    #[test]
    fn the_dsx_number_keeps_its_serial_number() {
        // A DSX log coarser than the Sirius one: the Sirius entry is kept
        // and takes the DSX number, with the DSX it belongs to
        let mut coarse = dsx();
        coarse.samples.retain(|sample| sample.time_s % 10 == 0);
        let mut dives = vec![sirius()];
        assert_eq!(add_dives(&mut dives, vec![coarse]), 1);
        assert_eq!(dives[0].samples.len(), 360);
        assert_eq!(
            (dives[0].dsx_number, dives[0].dsx_serial),
            (Some(20), Some(3475))
        );
    }

    #[test]
    fn profiles_are_lined_up_on_their_depths() {
        assert_eq!(best_shift(&dsx().samples, &sirius().samples), 3);
        assert_eq!(best_shift(&sirius().samples, &dsx().samples), -3);
    }

    #[test]
    fn what_was_set_by_hand_stays() {
        let mut first = sirius();
        first.site = Some("Blue Hole".to_string());
        first.country = Some("Malte".to_string());
        first.utc_offset = Some("+04:00".to_string());
        first.ignored = true;
        let mut dives = vec![first];

        add_dives(&mut dives, vec![dsx()]);
        assert_eq!(dives[0].site.as_deref(), Some("Blue Hole"));
        assert_eq!(dives[0].country.as_deref(), Some("Malte"));
        assert_eq!(dives[0].utc_offset.as_deref(), Some("+04:00"));
        assert!(dives[0].ignored);
    }

    #[test]
    fn a_logbook_entry_gets_the_profile() {
        let logbook = DiveLog {
            datetime: at(9, 42),
            duration_seconds: 1800,
            max_depth_m: 21.0,
            site: Some("Xwejni Bay".to_string()),
            ..Default::default()
        };
        assert!(logbook.is_logbook_only());
        let mut dives = vec![logbook];

        assert_eq!(add_dives(&mut dives, vec![dsx()]), 1);
        assert_eq!(dives[0].samples.len(), 900);
        assert_eq!(dives[0].site.as_deref(), Some("Xwejni Bay"));
        assert!(!dives[0].is_logbook_only());
    }

    #[test]
    fn other_dives_stay_apart() {
        let new = |change: fn(&mut DiveLog)| {
            let mut dive = dsx();
            change(&mut dive);
            let mut dives = vec![sirius()];
            (add_dives(&mut dives, vec![dive]), dives.len())
        };

        assert_eq!(new(|_| ()), (1, 1));
        // The next dive of the day
        assert_eq!(new(|dive| dive.datetime = at(13, 0)), (0, 2));
        // Not the same depth
        assert_eq!(new(|dive| dive.max_depth_m = 40.0), (0, 2));
        // A freedive session
        assert_eq!(new(|dive| dive.dive_mode = DiveMode::Freedive), (0, 2));
        // Two dives of the same computer are two dives
        assert_eq!(new(|dive| dive.sirius_number = Some(147)), (0, 2));

        // Starts within the limit, but barely shares any time
        let mut short = sirius();
        short.duration_seconds = 300;
        let mut next = dsx();
        next.datetime = at(9, 46);
        let mut dives = vec![short];
        assert_eq!(add_dives(&mut dives, vec![next]), 0);
    }
}
