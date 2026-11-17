//! The BOOST dial's animation as a pure function of time (BoostDialTimeline.cs), so the control
//! only draws and the timings can be tested. The gears land on whole turns at the end of every
//! run, and every turn of the drive gear is three of a small one, which is why the end of a run
//! is indistinguishable from rest.

use std::f64::consts::PI;

use super::motion::{clamp, ease_in_out, ease_out};

pub const ENABLE_MS: f64 = 2400.0;
pub const DISABLE_MS: f64 = 900.0;
/// One turn of the drive gear while engaged; the small gears turn once every third of it.
pub const STEADY_TURN_MS: f64 = 12000.0;
pub const GEARS: i32 = 6;
pub const PLATES: i32 = 9;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoostDialMode {
    Off,
    Enabling,
    On,
    Disabling,
}

/// What the nameplate on the hub reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoostDialLabel {
    Boost,
    Igniting,
    Engaged,
    Cooling,
}

/// One moment of the gear machine. `drive` is the drive gear's angle in degrees, clockwise; the
/// six small gears always turn at -3 times it, which keeps their teeth in mesh. `heat` is the
/// furnace behind the grille, `lit` how far the plates, seams and nameplate have gone from cold
/// scrap to glowing, `flare` the flash as the train locks. The shake is in the dial's 400-unit
/// square. `particle_ms` is the clock the sparks and embers run on, which carries on without a
/// jump from the spin-up into the steady run. Every level is 0 to 1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoostDialFrame {
    pub drive: f64,
    pub heat: f64,
    pub lit: f64,
    pub aura: f64,
    pub sparks: f64,
    pub embers: f64,
    pub flare: f64,
    pub shake_x: f64,
    pub shake_y: f64,
    pub particle_ms: f64,
    pub label: BoostDialLabel,
    pub label_opacity: f64,
}

/// The machine at `t` milliseconds into `mode`. A cool-down starts from wherever the steady run
/// was, so it also needs `ran_ms`: how long the machine had been engaged when it was switched off.
pub fn at(mode: BoostDialMode, t: f64, ran_ms: f64) -> BoostDialFrame {
    match mode {
        BoostDialMode::On => BoostDialFrame {
            drive: steady_drive(t),
            heat: steady_heat(t),
            lit: 1.0,
            aura: steady_aura(t),
            sparks: 1.0,
            embers: 1.0,
            flare: 0.0,
            shake_x: 0.0,
            shake_y: 0.0,
            particle_ms: ENABLE_MS + t,
            label: BoostDialLabel::Engaged,
            label_opacity: 1.0,
        },
        BoostDialMode::Enabling => {
            // Three turns, slow at both ends, so the train comes down onto its tooth grid as it locks.
            let flare = (PI * clamp((t - 2100.0) / 300.0)).sin();
            // A rattle while the plates clamp and the train winds up, and one jolt as it locks.
            let (shake_x, shake_y) = rattle(t, 1.1 * (1.0 - clamp((t - 1200.0) / 600.0)) + 1.4 * flare);
            let (label, label_opacity) = if t < 120.0 {
                (BoostDialLabel::Boost, 1.0 - clamp(t / 120.0))
            } else if t < 2200.0 {
                (BoostDialLabel::Igniting, clamp((t - 120.0) / 150.0).min(1.0 - clamp((t - 2080.0) / 120.0)))
            } else {
                (BoostDialLabel::Engaged, clamp((t - 2200.0) / 150.0))
            };
            BoostDialFrame {
                drive: 1080.0 * ease_in_out(t / ENABLE_MS),
                heat: 0.75 * ease_in_out(t / 2100.0) + 0.25 * ease_out((t - 2150.0) / 250.0),
                lit: ease_out((t - 150.0) / 600.0),
                aura: 0.8 * ease_in_out((t - 300.0) / 1800.0) + 0.2 * ease_out((t - 2150.0) / 250.0),
                sparks: clamp((t - 600.0) / 300.0),
                embers: clamp((t - 2150.0) / 250.0),
                flare,
                shake_x,
                shake_y,
                particle_ms: t,
                label,
                label_opacity,
            }
        }
        BoostDialMode::Disabling => {
            // One turn back past the last whole turn, so it always lands where rest is.
            let from = steady_drive(ran_ms);
            let (label, label_opacity) = if t < 120.0 {
                (BoostDialLabel::Engaged, 1.0 - clamp(t / 120.0))
            } else if t < 720.0 {
                (BoostDialLabel::Cooling, clamp((t - 120.0) / 120.0).min(1.0 - clamp((t - 600.0) / 120.0)))
            } else {
                (BoostDialLabel::Boost, clamp((t - 720.0) / 150.0))
            };
            BoostDialFrame {
                drive: from - (from + 360.0) * ease_out(t / DISABLE_MS),
                heat: steady_heat(ran_ms) * (1.0 - ease_out(t / 700.0)),
                lit: 1.0 - ease_out(t / 500.0),
                aura: steady_aura(ran_ms) * (1.0 - ease_out(t / 500.0)),
                sparks: 1.0 - clamp(t / 200.0),
                embers: 1.0 - clamp(t / 400.0),
                flare: 0.0,
                shake_x: 0.0,
                shake_y: 0.0,
                particle_ms: ENABLE_MS + ran_ms + t,
                label,
                label_opacity,
            }
        }
        BoostDialMode::Off => BoostDialFrame {
            drive: 0.0,
            heat: 0.0,
            lit: 0.0,
            aura: 0.0,
            sparks: 0.0,
            embers: 0.0,
            flare: 0.0,
            shake_x: 0.0,
            shake_y: 0.0,
            particle_ms: 0.0,
            label: BoostDialLabel::Boost,
            label_opacity: 1.0,
        },
    }
}

/// How far scrap plate `plate` sits out from the rim: 1 loosened, 0 clamped on (a little below 0
/// as it slams in). They clamp one after another and come loose in reverse.
pub fn plate_out(mode: BoostDialMode, t: f64, plate: i32) -> f64 {
    match mode {
        BoostDialMode::On => 0.0,
        BoostDialMode::Enabling => 1.0 - back_out((t - 60.0 * plate as f64) / 550.0),
        BoostDialMode::Disabling => cube(clamp((t - 40.0 * (PLATES - 1 - plate) as f64) / 560.0)),
        BoostDialMode::Off => 1.0,
    }
}

/// How far small gear `gear` has gone from steel to hot brass, if its feature is ticked. The heat
/// runs round the ring from the top on the way up and drains back the other way.
pub fn gear_heat(mode: BoostDialMode, t: f64, gear: i32) -> f64 {
    match mode {
        BoostDialMode::On => 1.0,
        BoostDialMode::Enabling => ease_out((t - 250.0 - 260.0 * gear as f64) / 300.0),
        BoostDialMode::Disabling => 1.0 - ease_out((t - 60.0 * (GEARS - 1 - gear) as f64) / 500.0),
        BoostDialMode::Off => 0.0,
    }
}

fn steady_drive(t: f64) -> f64 {
    360.0 * t / STEADY_TURN_MS % 360.0
}

/// The furnace flickers under full heat; both waves start at their top, where the spin-up leaves it.
fn steady_heat(t: f64) -> f64 {
    1.0 - 0.16 * (0.6 * (1.0 - (2.0 * PI * t / 2600.0).cos()) / 2.0 + 0.4 * (1.0 - (2.0 * PI * t / 730.0).cos()) / 2.0)
}

fn steady_aura(t: f64) -> f64 {
    0.8 + 0.2 * (2.0 * PI * t / 3400.0).cos()
}

fn rattle(t: f64, amplitude: f64) -> (f64, f64) {
    (amplitude * (2.0 * PI * t / 120.0).sin(), amplitude * (2.0 * PI * t / 87.0 + 1.1).sin())
}

/// Past the target by about a tenth and back: a plate slamming home.
fn back_out(x: f64) -> f64 {
    let u = clamp(x) - 1.0;
    1.0 + 2.70158 * u * u * u + 1.70158 * u * u
}

fn cube(x: f64) -> f64 {
    x * x * x
}

#[cfg(test)]
mod tests {
    use super::BoostDialMode::*;
    use super::*;
    use crate::models::AppSettings;

    fn near(a: f64, b: f64) -> bool {
        (a - b).abs() < 5e-7
    }

    // The gears turn with their brushed metal, so only a whole turn looks the same again; a small
    // gear turns -3 times the drive gear, so a whole turn of the drive gear is whole turns for all.
    fn is_whole_turn(degrees: f64) -> bool {
        // Math.IEEERemainder(degrees, 360)
        (degrees - 360.0 * (degrees / 360.0).round_ties_even()).abs() < 1e-6
    }

    fn assert_same_look(expected: BoostDialFrame, actual: BoostDialFrame) {
        assert!(is_whole_turn(actual.drive - expected.drive), "drive {} against {}", actual.drive, expected.drive);
        assert!(near(expected.heat, actual.heat));
        assert!(near(expected.lit, actual.lit));
        assert!(near(expected.aura, actual.aura));
        assert!(near(expected.sparks, actual.sparks));
        assert!(near(expected.embers, actual.embers));
        assert!(near(0.0, actual.flare));
        assert!(near(0.0, actual.shake_x));
        assert!(near(0.0, actual.shake_y));
        assert_eq!(expected.label, actual.label);
        assert!(near(1.0, actual.label_opacity));
    }

    #[test]
    fn the_end_of_ignition_looks_exactly_like_the_steady_run_starting() {
        let end = ENABLE_MS;
        let on = at(On, 0.0, 0.0);

        assert_same_look(on, at(Enabling, end, 0.0));
        assert!(near(at(Enabling, end, 0.0).drive, 1080.0));
        // The sparks and embers carry on mid-flight instead of starting over.
        assert!(near(at(Enabling, end, 0.0).particle_ms, on.particle_ms));
        for k in 0..PLATES {
            assert!(near(plate_out(Enabling, end, k), 0.0));
        }
        for k in 0..GEARS {
            assert!(near(gear_heat(Enabling, end, k), 1.0));
        }
    }

    #[test]
    fn the_end_of_cool_down_looks_exactly_like_rest_wherever_the_steady_run_was() {
        for ran_ms in [0.0, 2_500.0, 11_999.0, 97_321.0] {
            let end = DISABLE_MS;
            assert_same_look(at(Off, 0.0, 0.0), at(Disabling, end, ran_ms));
            for k in 0..PLATES {
                assert!(near(plate_out(Disabling, end, k), 1.0));
            }
            for k in 0..GEARS {
                assert!(near(gear_heat(Disabling, end, k), 0.0));
            }
        }
    }

    #[test]
    fn the_cool_down_starts_where_the_steady_run_was() {
        for ran_ms in [0.0, 4_100.0, 25_000.0] {
            let on = at(On, ran_ms, 0.0);
            let start = at(Disabling, 0.0, ran_ms);

            assert!(near(on.drive, start.drive));
            assert!(near(on.heat, start.heat));
            assert!(near(on.aura, start.aura));
            assert!(near(on.particle_ms, start.particle_ms));
            // And it unwinds backwards, a turn and a bit.
            assert!(at(Disabling, 300.0, ran_ms).drive < start.drive);
        }
    }

    #[test]
    fn engaged_the_drive_gear_turns_once_every_twelve_seconds_the_small_ones_once_every_four() {
        assert!(near(at(On, 4_000.0, 0.0).drive, 120.0));
        assert!(is_whole_turn(at(On, 12_000.0, 0.0).drive));
        assert!((0.8..=1.0).contains(&at(On, 30_000.0, 0.0).heat));
    }

    #[test]
    fn ignition_spins_three_turns_slow_at_both_ends_and_shakes_until_it_locks() {
        let early = at(Enabling, 200.0, 0.0);
        let mid = at(Enabling, 1_200.0, 0.0);

        assert!((0.0..=20.0).contains(&early.drive));
        assert!(near(mid.drive, 540.0));
        assert_eq!(mid.label, BoostDialLabel::Igniting);
        assert!((0..20).any(|i| at(Enabling, 300.0 + i as f64 * 13.0, 0.0).shake_x.abs() > 0.5));
    }

    #[test]
    fn the_plates_clamp_one_after_another_and_slam_only_a_little_past_the_rim() {
        assert!(plate_out(Enabling, 200.0, 0) < plate_out(Enabling, 200.0, 8));

        let travel: Vec<f64> = (0..241).map(|i| plate_out(Enabling, i as f64 * 10.0, 4)).collect();
        assert!(travel.iter().all(|p| (-0.15..=1.0).contains(p)));
        assert!(travel.iter().cloned().fold(f64::INFINITY, f64::min) < -0.05);
    }

    #[test]
    fn the_gears_heat_up_round_the_ring_from_the_top() {
        let heat: Vec<f64> = (0..GEARS).map(|k| gear_heat(Enabling, 900.0, k)).collect();

        assert!(heat.windows(2).all(|w| w[0] >= w[1]));
        assert!(heat[0] > 0.9 && heat[5] == 0.0);
    }

    #[test]
    fn the_master_switch_off_switches_every_feature_off_without_forgetting_the_ticks() {
        let ticked = AppSettings {
            boost_priority_guard_enabled: true,
            boost_standby_cleaner_enabled: true,
            boost_timer_resolution_enabled: true,
            boost_demote_background_enabled: true,
            boost_keep_cores_awake: true,
            boost_gpu_high_performance: true,
            boost_power_floor: true,
            ..AppSettings::default()
        };

        let off = ticked.boost_effective();
        assert!(!(off.boost_priority_guard_enabled || off.boost_standby_cleaner_enabled || off.boost_timer_resolution_enabled
            || off.boost_demote_background_enabled || off.boost_keep_cores_awake || off.boost_gpu_high_performance
            || off.boost_power_floor));
        assert!(ticked.boost_standby_cleaner_enabled);

        let on = AppSettings { boost_enabled: true, ..ticked }.boost_effective();
        assert!(on.boost_priority_guard_enabled && on.boost_standby_cleaner_enabled && on.boost_timer_resolution_enabled
            && on.boost_demote_background_enabled && on.boost_keep_cores_awake && on.boost_gpu_high_performance
            && on.boost_power_floor);
    }
}
