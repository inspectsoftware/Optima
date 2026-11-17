//! The arithmetic behind the BOOST page's live readout (BoostReadout.cs). The inputs come from
//! different places at slightly different moments, so every split clamps rather than trusting
//! them to agree: a bar whose parts add up to 103% is worse than one that is a percent off.

/// The processor as the resource bar splits it, in percent of the whole machine; the four add up to 100.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ProcessorShares {
    pub game: f64,
    pub held_back: f64,
    pub other: f64,
    pub idle: f64,
}

/// Physical memory as the resource bar splits it, in percent of the total; the five add up to 100.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct MemoryShares {
    pub game: f64,
    pub other: f64,
    pub standby: f64,
    pub freed: f64,
    pub free: f64,
}

/// Windows' default timer tick, 64 to the second.
pub const WINDOWS_TICK_MS: f64 = 15.625;

/// A process's share of the whole processor over an interval, both in TimeSpan ticks (signed: a
/// counter can go backwards). One busy thread on eight logical processors is 12.5%, as Task Manager counts it.
pub fn cpu_percent(cpu_ticks: i64, elapsed_ticks: i64, logical_processors: i32) -> f64 {
    if elapsed_ticks <= 0 || logical_processors <= 0 {
        return 0.0;
    }
    (100.0 * cpu_ticks as f64 / (elapsed_ticks as f64 * logical_processors as f64)).clamp(0.0, 100.0)
}

/// How many times finer than Windows' default a timer resolution is: 1.0 ms is 15.6 times.
pub fn finer_by(resolution_ms: f64) -> f64 {
    if resolution_ms > 0.0 { WINDOWS_TICK_MS / resolution_ms } else { 1.0 }
}

/// The tick the page shows as Optima's: what Optima holds when it holds one, Windows' clock where
/// requests reach every program, otherwise Windows' default (the clock is often another program's).
pub fn timer_tick_ms(holding: bool, requested_ms: f64, clock_ms: f64, reaches_every_program: bool) -> f64 {
    if holding {
        requested_ms
    } else if reaches_every_program && clock_ms > 0.0 {
        clock_ms
    } else {
        WINDOWS_TICK_MS
    }
}

/// The game's share is taken first and the held-back share from what is left, so neither can push
/// the bar past the processor's total.
pub fn split_processor(busy_percent: f64, game_percent: f64, held_back_percent: f64) -> ProcessorShares {
    let busy = busy_percent.clamp(0.0, 100.0);
    let game = game_percent.clamp(0.0, busy);
    let held_back = held_back_percent.clamp(0.0, busy - game);
    ProcessorShares { game, held_back, other: busy - game - held_back, idle: 100.0 - busy }
}

/// The standby list is only known from the helper's readout; without it (None) everything not in
/// use counts as free. `freed_mb` is carved out of free memory and never more than there is of it.
pub fn split_memory(total_bytes: u64, used_bytes: u64, game_bytes: u64, standby_mb: Option<i64>, freed_mb: i64) -> MemoryShares {
    if total_bytes == 0 {
        return MemoryShares::default();
    }
    const MB: f64 = 1024.0 * 1024.0;
    let total = total_bytes as f64 / MB;
    let used = (used_bytes as f64 / MB).min(total);
    let game = (game_bytes as f64 / MB).min(used);
    let available = total - used;
    let standby = (standby_mb.unwrap_or(0) as f64).clamp(0.0, available);
    let mut free = available - standby;
    let freed = (freed_mb as f64).clamp(0.0, free);
    free -= freed;
    MemoryShares {
        game: 100.0 * game / total,
        other: 100.0 * (used - game) / total,
        standby: 100.0 * standby / total,
        freed: 100.0 * freed / total,
        free: 100.0 * free / total,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    #[test]
    fn cpu_share_is_processor_time_over_elapsed_times_processors() {
        let ms = |v: i64| v * 10_000;
        for (cpu, elapsed, processors, expected) in [
            (1000, 1000, 8, 12.5), // one busy thread on eight logical processors
            (4000, 1000, 4, 100.0), // every processor busy
            (250, 500, 2, 25.0),
            (9000, 1000, 4, 100.0), // a late sample cannot claim more than the machine
            (-50, 1000, 4, 0.0),    // a counter that went backwards is not negative load
            (100, 0, 4, 0.0),       // no time passed, nothing to divide by
            (100, 1000, 0, 0.0),
        ] {
            assert!(close(cpu_percent(ms(cpu), ms(elapsed), processors), expected), "{cpu} {elapsed} {processors}");
        }
    }

    #[test]
    fn timer_factor_is_against_windows_default_tick() {
        for (ms, expected) in [(1.0, 15.625), (0.5, 31.25), (15.625, 1.0), (0.0, 1.0)] {
            assert!(close(finer_by(ms), expected), "{ms}");
        }
    }

    #[test]
    fn the_timer_tick_shown_is_optimas_own_not_windows_clock() {
        for (holding, requested, clock, reaches, expected) in [
            (false, 1.0, 0.5, false, 15.625), // another program's 0.5 ms is not Optima's tick
            (false, 1.0, 0.5, true, 0.5),     // where every program gets the finest request, it is
            (true, 1.0, 0.5, false, 1.0),     // holding, it is what Optima asked for, not the clock
            (true, 1.0, 0.5, true, 1.0),
            (false, 1.0, 0.0, true, 15.625), // the clock not read yet
        ] {
            assert!(close(timer_tick_ms(holding, requested, clock, reaches), expected));
        }
    }

    #[test]
    fn processor_shares_add_up_to_the_whole_machine() {
        assert_eq!(split_processor(60.0, 35.0, 5.0), ProcessorShares { game: 35.0, held_back: 5.0, other: 20.0, idle: 40.0 });
    }

    #[test]
    fn processor_shares_readings_that_disagree_are_clamped_rather_than_overflowing() {
        // The game's sample says more than the whole-machine sample taken a moment apart.
        let shares = split_processor(30.0, 34.0, 3.0);
        assert_eq!(shares, ProcessorShares { game: 30.0, held_back: 0.0, other: 0.0, idle: 70.0 });
        assert!(close(shares.game + shares.held_back + shares.other + shares.idle, 100.0));
    }

    const GB: u64 = 1024 * 1024 * 1024;

    #[test]
    fn memory_shares_with_the_helpers_readout_split_standby_freed_and_free() {
        let s = split_memory(16 * GB, 8 * GB, 2 * GB, Some(4096), 1024);
        assert!(close(s.game, 12.5) && close(s.other, 37.5) && close(s.standby, 25.0) && close(s.freed, 6.25) && close(s.free, 18.75), "{s:?}");
    }

    #[test]
    fn memory_shares_without_the_readout_everything_not_in_use_is_free_and_freed_never_exceeds_it() {
        let s = split_memory(8 * GB, 7 * GB, 9 * GB, None, 4096);
        assert!(close(s.game, 87.5) && close(s.other, 0.0) && close(s.standby, 0.0) && close(s.freed, 12.5) && close(s.free, 0.0), "{s:?}");
    }

    #[test]
    fn memory_shares_unknown_total_is_empty() {
        assert_eq!(split_memory(0, 0, 0, None, 0), MemoryShares::default());
    }
}
