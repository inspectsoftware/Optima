//! Which cores the game's emulator (crosvm, whose virtual processors are ordinary threads) runs on
//! (CorePlacement.cs). In order: the performance cores on a hybrid processor with enough of them;
//! the cores under the largest cache when the caches differ (the V-Cache die of a dual-die X3D),
//! or else the die with the fastest core; then the fastest cores by Windows' ranking, leaving out
//! the core that holds processor 0 (where most interrupts land) and the slowest, never going below
//! `MIN_CORES`. Both threads of a core always go together.

/// One logical processor as Windows' CPU set table describes it. `scheduling_class` is Windows'
/// own ranking of the cores (higher is faster); `l3_bytes` is the last-level cache it shares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogicalCpu {
    pub id: u32,
    pub group: u16,
    pub logical_index: u8,
    pub core: u8,
    pub last_level_cache: u8,
    pub efficiency_class: u8,
    pub scheduling_class: u8,
    pub reserved: bool,
    pub l3_bytes: i64,
}

/// The CPU sets the game is given, the logical processors they are, how many physical cores that
/// is out of all and why; and the CPU sets left to everything else (where held-back programs go).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorePlacementPlan {
    pub cpu_set_ids: Vec<u32>,
    pub logical_processors: Vec<i32>,
    pub cores: i32,
    pub total_cores: i32,
    pub reason: String,
    pub spare_cpu_set_ids: Vec<u32>,
}

impl CorePlacementPlan {
    /// True when the plan leaves some core to everything else; a plan of every core changes nothing.
    pub fn narrows(&self) -> bool {
        self.cores < self.total_cores
    }
}

/// The game is never placed on fewer physical cores than this.
pub const MIN_CORES: usize = 6;

/// At most this many cores are left to Windows and the rest.
pub const SPARED_CORES: usize = 2;

fn cores_in(cpus: &[LogicalCpu]) -> usize {
    let mut cores: Vec<u8> = cpus.iter().map(|c| c.core).collect();
    cores.sort_unstable();
    cores.dedup();
    cores.len()
}

/// LINQ's GroupBy: groups in the order their key first appears, items in input order.
fn group_by<K: PartialEq>(cpus: &[LogicalCpu], key: impl Fn(&LogicalCpu) -> K) -> Vec<(K, Vec<LogicalCpu>)> {
    let mut groups: Vec<(K, Vec<LogicalCpu>)> = Vec::new();
    for cpu in cpus {
        let k = key(cpu);
        match groups.iter_mut().find(|(g, _)| *g == k) {
            Some((_, items)) => items.push(*cpu),
            None => groups.push((k, vec![*cpu])),
        }
    }
    groups
}

fn max_of(cpus: &[LogicalCpu], f: impl Fn(&LogicalCpu) -> i64) -> i64 {
    cpus.iter().map(f).max().unwrap_or(0)
}

pub fn choose(cpus: &[LogicalCpu]) -> Option<CorePlacementPlan> {
    let mut usable: Vec<LogicalCpu> = cpus.iter().filter(|c| !c.reserved).copied().collect();
    let all = usable.clone();
    // shortcut: one processor group only. Over 64 logical processors a process default CPU set is
    // ignored for threads in another group; per-thread sets per group would be the upgrade.
    if usable.is_empty() || usable.iter().any(|c| c.group != usable[0].group) {
        return None;
    }
    let total = cores_in(&usable);
    let mut reasons: Vec<&str> = Vec::new();

    // A laptop with two or four performance cores keeps the efficiency cores as well: the
    // emulator's threads on four logical processors would cost more than slower cores do.
    let fastest = usable.iter().map(|c| c.efficiency_class).max().unwrap_or(0);
    let performance: Vec<LogicalCpu> = usable.iter().filter(|c| c.efficiency_class == fastest).copied().collect();
    if performance.len() < usable.len() && cores_in(&performance) >= MIN_CORES {
        usable = performance;
        reasons.push("performance cores only");
    }

    let dies = group_by(&usable, |c| c.last_level_cache);
    if dies.len() > 1 {
        let l3 = |d: &[LogicalCpu]| max_of(d, |c| c.l3_bytes);
        let largest = dies.iter().map(|(_, d)| l3(d)).max().unwrap_or(0);
        let caches_differ = dies.iter().any(|(_, d)| l3(d) != largest);
        let die = if caches_differ {
            dies.iter().find(|(_, d)| l3(d) == largest)
        } else {
            // OrderByDescending(...).First(): the first die holding the fastest core.
            let best = dies.iter().map(|(_, d)| max_of(d, |c| c.scheduling_class as i64)).max().unwrap_or(0);
            dies.iter().find(|(_, d)| max_of(d, |c| c.scheduling_class as i64) == best)
        };
        if let Some((_, die)) = die
            && cores_in(die) >= MIN_CORES
        {
            reasons.push(if caches_differ { "the die with the larger cache" } else { "one die, the one with the fastest core" });
            usable = die.clone();
        }
    }

    // Physical cores, best first: Windows' ranking, then the lower core number. The core of
    // processor 0 is the first to go, then the slowest.
    let mut cores = group_by(&usable, |c| c.core);
    cores.sort_by(|(ka, a), (kb, b)| {
        max_of(b, |c| c.scheduling_class as i64).cmp(&max_of(a, |c| c.scheduling_class as i64)).then(ka.cmp(kb))
    });
    let spare = cores.len().saturating_sub(MIN_CORES).min(SPARED_CORES);
    let mut left_out: Vec<u8> = Vec::new();
    if spare > 0
        && let Some((first, _)) = cores.iter().find(|(_, g)| g.iter().any(|c| c.logical_index == 0))
    {
        left_out.push(*first);
        reasons.push("core 0 left to Windows");
    }
    for (core, _) in cores.iter().rev() {
        if left_out.len() >= spare {
            break;
        }
        if !left_out.contains(core) {
            left_out.push(*core);
            reasons.push("the slowest core left to the rest");
        }
    }
    let kept: Vec<&(u8, Vec<LogicalCpu>)> = cores.iter().filter(|(k, _)| !left_out.contains(k)).collect();
    if !kept.is_empty() && usable.iter().any(|c| c.scheduling_class != usable[0].scheduling_class) {
        reasons.push("fastest cores first by Windows' ranking");
    }

    let mut chosen: Vec<LogicalCpu> = kept.iter().flat_map(|(_, g)| g.iter().copied()).collect();
    chosen.sort_by_key(|c| c.id);
    let mut distinct: Vec<&str> = Vec::new();
    for r in reasons {
        if !distinct.contains(&r) {
            distinct.push(r);
        }
    }
    let mut spare_ids: Vec<u32> = all.iter().map(|c| c.id).filter(|id| !chosen.iter().any(|c| c.id == *id)).collect();
    spare_ids.sort_unstable();
    spare_ids.dedup();
    Some(CorePlacementPlan {
        cpu_set_ids: chosen.iter().map(|c| c.id).collect(),
        logical_processors: chosen.iter().map(|c| c.logical_index as i32).collect(),
        cores: kept.len() as i32,
        total_cores: total as i32,
        reason: if distinct.is_empty() { "every core is alike".into() } else { distinct.join(", ") },
        spare_cpu_set_ids: spare_ids,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: i64 = 1 << 20;

    /// Two threads per core; ranks[i] is core i's place in Windows' ranking.
    fn cores(ranks: &[u8], die: u8, l3: i64, efficiency: u8, first_core: usize) -> Vec<LogicalCpu> {
        ranks
            .iter()
            .enumerate()
            .flat_map(|(i, &rank)| {
                (0..2).map(move |t| {
                    let logical = (first_core + i) * 2 + t;
                    LogicalCpu {
                        id: 256 + logical as u32,
                        group: 0,
                        logical_index: logical as u8,
                        core: ((first_core + i) * 2) as u8,
                        last_level_cache: die,
                        efficiency_class: efficiency,
                        scheduling_class: rank,
                        reserved: false,
                        l3_bytes: l3,
                    }
                })
            })
            .collect()
    }

    fn simple(ranks: &[u8]) -> Vec<LogicalCpu> {
        cores(ranks, 0, 16 * MB, 0, 0)
    }

    #[test]
    fn on_one_die_the_core_of_processor_zero_and_the_slowest_are_left_out() {
        // The 7735HS this was written on: cores 3 and 5 rank highest, core 7 lowest.
        let plan = choose(&simple(&[4, 1, 5, 6, 3, 6, 2, 0])).unwrap();
        assert_eq!((plan.cores, plan.total_cores), (6, 8));
        assert!(plan.narrows());
        assert!(!plan.logical_processors.contains(&0));
        assert!(!plan.logical_processors.contains(&14));
        assert!(plan.logical_processors.contains(&6) && plan.logical_processors.contains(&7));
        assert_eq!(plan.spare_cpu_set_ids, [256, 257, 270, 271]);
    }

    #[test]
    fn both_threads_of_a_core_go_together() {
        let plan = choose(&simple(&[4, 1, 5, 6, 3, 6, 2, 0])).unwrap();
        assert!(plan.logical_processors.iter().all(|l| plan.logical_processors.contains(&(l ^ 1))));
    }

    #[test]
    fn six_cores_or_fewer_are_all_kept() {
        let plan = choose(&simple(&[0, 1, 2, 3, 4, 5])).unwrap();
        assert!(!plan.narrows());
        assert_eq!(plan.cpu_set_ids.len(), 12);
    }

    #[test]
    fn on_a_hybrid_processor_only_performance_cores_are_used() {
        let mut cpus = cores(&[1; 8], 0, 16 * MB, 1, 0);
        cpus.extend(cores(&[0; 4], 0, 16 * MB, 0, 8));
        let plan = choose(&cpus).unwrap();
        assert!(plan.logical_processors.iter().all(|l| *l < 16));
        assert!(plan.reason.contains("performance cores"));
    }

    #[test]
    fn a_laptop_with_two_performance_cores_keeps_its_efficiency_cores() {
        // An i5-1235U: two performance cores with two threads each, eight efficiency cores.
        let mut cpus = cores(&[5, 5], 0, 16 * MB, 1, 0);
        cpus.extend((0..8u8).map(|i| LogicalCpu {
            id: 260 + i as u32,
            group: 0,
            logical_index: 4 + i,
            core: 4 + i,
            last_level_cache: 0,
            efficiency_class: 0,
            scheduling_class: 1,
            reserved: false,
            l3_bytes: 12 * MB,
        }));
        let plan = choose(&cpus).unwrap();
        assert!(!plan.reason.contains("performance cores"));
        assert!(plan.cores >= MIN_CORES as i32);
    }

    #[test]
    fn on_a_dual_die_x3d_the_die_with_the_larger_cache_is_used_even_when_the_other_clocks_higher() {
        let mut cpus = cores(&[1; 8], 0, 96 * MB, 0, 0);
        cpus.extend(cores(&[9; 8], 1, 32 * MB, 0, 8));
        let plan = choose(&cpus).unwrap();
        assert!(plan.logical_processors.iter().all(|l| *l < 16));
        assert!(plan.reason.contains("larger cache"));
        assert_eq!(plan.total_cores, 16);
    }

    #[test]
    fn on_two_alike_dies_the_one_with_the_fastest_core_is_used() {
        let mut cpus = cores(&[1; 8], 0, 16 * MB, 0, 0);
        cpus.extend(cores(&[2; 8], 1, 16 * MB, 0, 8));
        let plan = choose(&cpus).unwrap();
        assert!(plan.logical_processors.iter().all(|l| *l >= 16));
    }

    #[test]
    fn a_die_too_small_for_the_game_is_not_narrowed_to() {
        let mut cpus = cores(&[1; 4], 0, 96 * MB, 0, 0);
        cpus.extend(cores(&[1; 4], 1, 32 * MB, 0, 4));
        let plan = choose(&cpus).unwrap();
        assert_eq!(plan.cores, 6);
        assert!(!plan.reason.contains("cache"));
    }

    #[test]
    fn reserved_processors_are_never_chosen() {
        let mut cpus = simple(&[4, 1, 5, 6, 3, 6, 2, 0]);
        cpus[6].reserved = true;
        let plan = choose(&cpus).unwrap();
        assert!(!plan.cpu_set_ids.contains(&cpus[6].id));
    }

    #[test]
    fn more_than_one_processor_group_is_not_placed() {
        let mut cpus = simple(&[1; 8]);
        cpus[15].group = 1;
        assert_eq!(choose(&cpus), None);
    }
}
