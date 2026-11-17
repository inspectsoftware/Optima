//! Optima.Core.Statistics: frametime maths, benchmark verdicts, and the small series helpers the
//! pages draw with. Pure functions; the numbers match 0.8.8 (tests/golden).

use std::collections::{HashMap, VecDeque};

use crate::models::{BenchmarkComparison, NetworkQualityStats, PerRunComparison, SessionRecord, SessionStats};
use crate::text;

fn mean(v: &[f64]) -> f64 {
    v.iter().sum::<f64>() / v.len() as f64
}

/// Average and percentile-low FPS and frametime percentiles. Non-positive and non-finite
/// frametimes are left out.
pub fn frametime_stats(frametimes_ms: &[f64]) -> SessionStats {
    let mut valid: Vec<f64> = frametimes_ms.iter().copied().filter(|t| *t > 0.0 && t.is_finite()).collect();
    if valid.is_empty() {
        return SessionStats::default();
    }
    valid.sort_by(f64::total_cmp);
    let avg = mean(&valid);
    SessionStats {
        sample_count: valid.len() as i32,
        average_frametime_ms: avg,
        average_fps: 1000.0 / avg,
        p95_frametime_ms: percentile(&valid, 0.95),
        p99_frametime_ms: percentile(&valid, 0.99),
        one_percent_low_fps: low_fps(&valid, 0.01),
        point_one_percent_low_fps: low_fps(&valid, 0.001),
    }
}

/// Linear interpolation between the two closest ranks.
pub fn percentile(sorted_ascending: &[f64], p: f64) -> f64 {
    match sorted_ascending {
        [] => 0.0,
        [only] => *only,
        s => {
            let rank = p * (s.len() - 1) as f64;
            let (lower, upper) = (rank.floor() as usize, rank.ceil() as usize);
            if lower == upper {
                return s[lower];
            }
            let weight = rank - lower as f64;
            s[lower] * (1.0 - weight) + s[upper] * weight
        }
    }
}

/// FPS over the slowest `fraction` of frames (at least one).
fn low_fps(sorted_ascending: &[f64], fraction: f64) -> f64 {
    let count = ((sorted_ascending.len() as f64 * fraction).floor() as usize).max(1);
    let slowest = &sorted_ascending[sorted_ascending.len() - count..];
    let avg = slowest.iter().sum::<f64>() / count as f64;
    if avg <= 0.0 { 0.0 } else { 1000.0 / avg }
}

/// Sessions' stats weighted by their sample counts.
pub fn aggregate_stats(sessions: &[SessionRecord]) -> SessionStats {
    let with_data: Vec<&SessionStats> = sessions.iter().map(|s| &s.stats).filter(|s| s.has_data()).collect();
    if with_data.is_empty() {
        return SessionStats::default();
    }
    let total: f64 = with_data.iter().map(|s| s.sample_count as f64).sum();
    let w = |f: fn(&SessionStats) -> f64| with_data.iter().map(|s| f(s) * s.sample_count as f64).sum::<f64>() / total;
    SessionStats {
        sample_count: total.min(i32::MAX as f64) as i32,
        average_fps: w(|s| s.average_fps),
        one_percent_low_fps: w(|s| s.one_percent_low_fps),
        point_one_percent_low_fps: w(|s| s.point_one_percent_low_fps),
        average_frametime_ms: w(|s| s.average_frametime_ms),
        p95_frametime_ms: w(|s| s.p95_frametime_ms),
        p99_frametime_ms: w(|s| s.p99_frametime_ms),
    }
}

fn sample_variance(v: &[f64], m: f64) -> f64 {
    v.iter().map(|x| (x - m) * (x - m)).sum::<f64>() / (v.len() - 1) as f64
}

pub fn welch_t(a: &[f64], b: &[f64]) -> f64 {
    if a.len() < 2 || b.len() < 2 {
        return 0.0;
    }
    let (ma, mb) = (mean(a), mean(b));
    let denom = (sample_variance(a, ma) / a.len() as f64 + sample_variance(b, mb) / b.len() as f64).sqrt();
    if denom == 0.0 { 0.0 } else { (ma - mb) / denom }
}

pub fn welch_satterthwaite_df(a: &[f64], b: &[f64]) -> f64 {
    if a.len() < 2 || b.len() < 2 {
        return 1.0;
    }
    let frac_a = sample_variance(a, mean(a)) / a.len() as f64;
    let frac_b = sample_variance(b, mean(b)) / b.len() as f64;
    let denominator = frac_a * frac_a / (a.len() - 1) as f64 + frac_b * frac_b / (b.len() - 1) as f64;
    if denominator == 0.0 {
        return (a.len() + b.len() - 2) as f64;
    }
    ((frac_a + frac_b) * (frac_a + frac_b) / denominator).max(1.0)
}

const T_TABLE: [f64; 30] = [
    12.706, 4.303, 3.182, 2.776, 2.571, 2.447, 2.365, 2.306, 2.262, 2.228, 2.201, 2.179, 2.160, 2.145, 2.131,
    2.120, 2.110, 2.101, 2.093, 2.086, 2.080, 2.074, 2.069, 2.064, 2.060, 2.056, 2.052, 2.048, 2.045, 2.042,
];

/// Two-sided 95 % critical t for the degrees of freedom, 1.96 past the table.
pub fn t_critical(df: f64) -> f64 {
    let index = (df.floor() as i64).max(1) as usize;
    T_TABLE.get(index - 1).copied().unwrap_or(1.96)
}

/// Two groups of sessions with a noise guard: meaningful only when a Welch t-test over per-second
/// FPS samples clears ~95 % AND the effect is at least 2 % of the baseline average.
pub fn compare(profile_a: &str, sessions_a: &[SessionRecord], profile_b: &str, sessions_b: &[SessionRecord]) -> BenchmarkComparison {
    let samples = |s: &[SessionRecord]| s.iter().flat_map(|r| r.fps_samples.iter().copied()).filter(|v| v.is_finite()).collect::<Vec<_>>();
    let (samples_a, samples_b) = (samples(sessions_a), samples(sessions_b));
    let (stats_a, stats_b) = (aggregate_stats(sessions_a), aggregate_stats(sessions_b));
    let delta = stats_b.average_fps - stats_a.average_fps;

    let mut meaningful = false;
    let verdict = if samples_a.len() < 30 || samples_b.len() < 30 {
        "Not enough data for a reliable comparison. Play a few minutes under each profile.".to_string()
    } else {
        let t = welch_t(&samples_a, &samples_b).abs();
        let relative = if stats_a.average_fps > 0.0 { delta.abs() / stats_a.average_fps } else { 0.0 };
        meaningful = t > 1.96 && relative >= 0.02;
        if meaningful {
            let faster = if delta > 0.0 { profile_b } else { profile_a };
            format!("{faster} is measurably faster ({:.1} FPS average difference).", delta.abs())
        } else {
            "The measured difference is within run-to-run noise, so no real advantage detected.".to_string()
        }
    };
    BenchmarkComparison {
        profile_a: profile_a.into(),
        profile_b: profile_b.into(),
        stats_a,
        stats_b,
        average_fps_delta: delta,
        is_statistically_meaningful: meaningful,
        verdict,
    }
}

/// Each completed run's average FPS is one observation; at least 3 runs per side.
pub fn compare_per_run(profile_a: &str, sessions_a: &[SessionRecord], profile_b: &str, sessions_b: &[SessionRecord]) -> PerRunComparison {
    let runs = |s: &[SessionRecord]| s.iter().filter(|r| r.stats.has_data()).map(|r| r.stats.average_fps).collect::<Vec<_>>();
    let (runs_a, runs_b) = (runs(sessions_a), runs(sessions_b));
    let mean_or_zero = |v: &[f64]| if v.is_empty() { 0.0 } else { mean(v) };
    let (mean_a, mean_b) = (mean_or_zero(&runs_a), mean_or_zero(&runs_b));
    let delta = mean_b - mean_a;
    let base = PerRunComparison {
        profile_a: profile_a.into(),
        profile_b: profile_b.into(),
        runs_a: runs_a.len() as i32,
        runs_b: runs_b.len() as i32,
        mean_fps_a: mean_a,
        mean_fps_b: mean_b,
        average_fps_delta: delta,
        ..Default::default()
    };
    if runs_a.len() < 3 || runs_b.len() < 3 {
        return PerRunComparison {
            verdict: "At least 3 completed runs per profile are needed for a per-run verdict.".into(),
            ..base
        };
    }

    let t = welch_t(&runs_a, &runs_b);
    let df = welch_satterthwaite_df(&runs_a, &runs_b);
    let relative = if mean_a > 0.0 { delta.abs() / mean_a } else { 0.0 };
    let meaningful = t.abs() > t_critical(df) && relative >= 0.02;
    let underpowered = runs_a.len() < 5 || runs_b.len() < 5;
    let mut verdict = if meaningful {
        let faster = if delta > 0.0 { profile_b } else { profile_a };
        format!(
            "{faster} is faster across runs ({:.1} FPS mean difference over {}+{} runs).",
            delta.abs(),
            runs_a.len(),
            runs_b.len()
        )
    } else {
        "The per-run difference is within run-to-run noise, so no real advantage detected.".to_string()
    };
    if underpowered {
        verdict.push_str(" Underpowered: fewer than 5 runs per side, treat this as directional only.");
    }
    PerRunComparison {
        t_statistic: t,
        degrees_of_freedom: df,
        is_statistically_meaningful: meaningful,
        is_underpowered: underpowered,
        verdict,
        ..base
    }
}

/// The middle value, or the mean of the two middle ones; none for no values.
pub fn median(values: impl IntoIterator<Item = f64>) -> Option<f64> {
    let mut sorted: Vec<f64> = values.into_iter().collect();
    sorted.sort_by(f64::total_cmp);
    let middle = sorted.len() / 2;
    match sorted.len() {
        0 => None,
        n if n % 2 == 1 => Some(sorted[middle]),
        _ => Some((sorted[middle - 1] + sorted[middle]) / 2.0),
    }
}

/// One Boost switch over the saved sessions (BoostEffectComparer.cs): the median 1% low and
/// average fps of the sessions it was working in and of those it was off in. Medians, not means:
/// one session on a bad server would pull a mean a long way.
#[derive(Debug, Clone, PartialEq)]
pub struct BoostEffect {
    pub key: &'static str,
    pub name: &'static str,
    pub sessions_on: i32,
    pub sessions_off: i32,
    pub one_percent_low_on: Option<f64>,
    pub one_percent_low_off: Option<f64>,
    pub average_fps_on: Option<f64>,
    pub average_fps_off: Option<f64>,
}

/// Sessions needed on each side before a difference is shown.
pub const BOOST_MINIMUM_SESSIONS: i32 = 3;

/// Shorter sessions are mostly menus and loading, whose frame rate says little about a match.
pub const BOOST_MINIMUM_LENGTH: std::time::Duration = std::time::Duration::from_secs(3 * 60);

impl BoostEffect {
    pub fn has_enough(&self) -> bool {
        self.sessions_on >= BOOST_MINIMUM_SESSIONS && self.sessions_off >= BOOST_MINIMUM_SESSIONS
    }

    pub fn one_percent_low_delta(&self) -> Option<f64> {
        if self.has_enough() { Some(self.one_percent_low_on? - self.one_percent_low_off?) } else { None }
    }

    pub fn average_fps_delta(&self) -> Option<f64> {
        if self.has_enough() { Some(self.average_fps_on? - self.average_fps_off?) } else { None }
    }
}

/// One row per Boost switch, in the BOOST page's order, for the Sessions page's "what helps"
/// panel: a hint, not a measurement. A session counts as "on" for a switch that was working in it
/// and "off" for one that was off; on-but-never-worked counts as neither. Sessions without a Boost
/// record, of another player (any of `players`, see `boost::player_keys`), without fps data or no
/// longer than `BOOST_MINIMUM_LENGTH` are left out.
pub fn boost_effects(sessions: &[SessionRecord], players: &[&str]) -> Vec<BoostEffect> {
    let usable: Vec<(&SessionStats, &crate::boost::BoostSessionRecord)> = sessions
        .iter()
        .filter(|s| s.duration > BOOST_MINIMUM_LENGTH && s.stats.has_data())
        .filter_map(|s| Some((&s.stats, s.boost.as_ref()?)))
        .filter(|(_, b)| players.iter().any(|p| text::eq_ignore_case(p, &b.player)))
        .collect();
    crate::boost::ALL_FEATURES
        .iter()
        .map(|feature| {
            let has = |keys: &[String]| keys.iter().any(|k| k == feature.key);
            let on: Vec<&SessionStats> = usable.iter().filter(|(_, b)| has(&b.applied)).map(|(s, _)| *s).collect();
            let off: Vec<&SessionStats> = usable.iter().filter(|(_, b)| !has(&b.on)).map(|(s, _)| *s).collect();
            BoostEffect {
                key: feature.key,
                name: feature.name,
                sessions_on: on.len() as i32,
                sessions_off: off.len() as i32,
                one_percent_low_on: median(on.iter().map(|s| s.one_percent_low_fps)),
                one_percent_low_off: median(off.iter().map(|s| s.one_percent_low_fps)),
                average_fps_on: median(on.iter().map(|s| s.average_fps)),
                average_fps_off: median(off.iter().map(|s| s.average_fps)),
            }
        })
        .collect()
}

const LEVELS: [char; 8] =['\u{2581}', '\u{2582}', '\u{2583}', '\u{2584}', '\u{2585}', '\u{2586}', '\u{2587}', '\u{2588}'];

fn level(v: f64, min: f64, range: f64) -> char {
    if range <= f64::from_bits(1) {
        LEVELS[LEVELS.len() / 2]
    } else {
        LEVELS[(((v - min) / range * LEVELS.len() as f64) as usize).min(LEVELS.len() - 1)]
    }
}

fn min_max(v: &[f64]) -> (f64, f64) {
    v.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), x| (lo.min(*x), hi.max(*x)))
}

/// A block-character sparkline, bucket-averaged down to `width` characters when longer.
pub fn ascii_sparkline(values: &[f64], width: usize) -> String {
    if values.is_empty() || width == 0 {
        return String::new();
    }
    let samples: Vec<f64> = if values.len() <= width {
        values.to_vec()
    } else {
        (0..width)
            .map(|b| {
                let start = b * values.len() / width;
                let end = ((b + 1) * values.len() / width).max(start + 1);
                values[start..end].iter().sum::<f64>() / (end - start) as f64
            })
            .collect()
    };
    let (min, max) = min_max(&samples);
    samples.iter().map(|v| level(*v, min, max - min)).collect()
}

/// The whole series in lines of `width`, all on one scale.
pub fn ascii_sparkline_wrapped(values: &[f64], width: usize) -> Vec<String> {
    if values.is_empty() || width == 0 {
        return Vec::new();
    }
    let (min, max) = min_max(values);
    values.chunks(width).map(|line| line.iter().map(|v| level(*v, min, max - min)).collect()).collect()
}

/// The indices to draw a long series with: per column its lowest and highest sample (spikes
/// survive), plus both ends. A series that fits is drawn whole.
pub fn series_envelope(values: &[f64], columns: usize, indices: &mut Vec<usize>) {
    indices.clear();
    if columns < 1 || values.len() <= 2 * columns {
        indices.extend(0..values.len());
        return;
    }
    let add = |indices: &mut Vec<usize>, i: usize| {
        if indices.last() != Some(&i) {
            indices.push(i);
        }
    };
    indices.push(0);
    for column in 0..columns {
        let start = column * values.len() / columns;
        let end = (column + 1) * values.len() / columns;
        let (mut low, mut high) = (start, start);
        for i in start + 1..end {
            if values[i] < values[low] {
                low = i;
            }
            if values[i] > values[high] {
                high = i;
            }
        }
        add(indices, low.min(high));
        add(indices, low.max(high));
    }
    add(indices, values.len() - 1);
}

/// One point of the Sessions trend, flagged when the profile or tweaks changed since the one before.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionTrendPoint {
    pub session: SessionRecord,
    pub config_changed: bool,
}

/// Up to `take` of the newest sessions with data, oldest first.
pub fn session_trend(sessions_newest_first: &[SessionRecord], take: usize) -> Vec<SessionTrendPoint> {
    let mut chronological: Vec<&SessionRecord> = sessions_newest_first.iter().filter(|s| s.stats.has_data()).take(take).collect();
    chronological.reverse();
    let mut previous: Option<&SessionRecord> = None;
    chronological
        .into_iter()
        .map(|session| {
            let changed = previous.is_some_and(|p| p.profile_hash != session.profile_hash || p.tweak_ids != session.tweak_ids);
            previous = Some(session);
            SessionTrendPoint { session: session.clone(), config_changed: changed }
        })
        .collect()
}

/// Rolling ping statistics over the last `window_size` probes, plus whole-session totals.
pub struct NetworkQualityCalculator {
    window_size: usize,
    window: VecDeque<Option<f64>>,
    total_sent: i32,
    total_lost: i32,
    total_rtt_sum: f64,
    total_jitter_sum: f64,
    total_jitter_count: i32,
    last_rtt: Option<f64>,
}

impl Default for NetworkQualityCalculator {
    fn default() -> Self {
        Self::new(30)
    }
}

impl NetworkQualityCalculator {
    pub fn new(window_size: usize) -> Self {
        Self {
            window_size,
            window: VecDeque::new(),
            total_sent: 0,
            total_lost: 0,
            total_rtt_sum: 0.0,
            total_jitter_sum: 0.0,
            total_jitter_count: 0,
            last_rtt: None,
        }
    }

    /// One probe: its round trip, or none for a timeout.
    pub fn add_result(&mut self, rtt_ms: Option<f64>) {
        self.window.push_back(rtt_ms);
        while self.window.len() > self.window_size {
            self.window.pop_front();
        }
        self.total_sent += 1;
        let Some(rtt) = rtt_ms else {
            self.total_lost += 1;
            return;
        };
        self.total_rtt_sum += rtt;
        if let Some(last) = self.last_rtt {
            self.total_jitter_sum += (rtt - last).abs();
            self.total_jitter_count += 1;
        }
        self.last_rtt = Some(rtt);
    }

    fn successes(&self) -> Vec<f64> {
        self.window.iter().flatten().copied().collect()
    }

    pub fn average_ping_ms(&self) -> f64 {
        let s = self.successes();
        if s.is_empty() { 0.0 } else { mean(&s) }
    }

    /// Mean absolute difference between successive successful pings.
    pub fn jitter_ms(&self) -> f64 {
        let s = self.successes();
        if s.len() < 2 {
            return 0.0;
        }
        s.windows(2).map(|w| (w[1] - w[0]).abs()).sum::<f64>() / (s.len() - 1) as f64
    }

    pub fn packet_loss_pct(&self) -> f64 {
        if self.window.is_empty() {
            return 0.0;
        }
        100.0 * self.window.iter().filter(|r| r.is_none()).count() as f64 / self.window.len() as f64
    }

    pub fn session_aggregate(&self) -> NetworkQualityStats {
        let received = self.total_sent - self.total_lost;
        NetworkQualityStats {
            average_ping_ms: if received == 0 { 0.0 } else { self.total_rtt_sum / received as f64 },
            jitter_ms: if self.total_jitter_count == 0 { 0.0 } else { self.total_jitter_sum / self.total_jitter_count as f64 },
            packet_loss_pct: if self.total_sent == 0 { 0.0 } else { 100.0 * self.total_lost as f64 / self.total_sent as f64 },
            sample_count: self.total_sent,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PresentWindowSample {
    pub fps: f64,
    pub average_frametime_ms: f64,
    pub process_id: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PresentCaptureResult {
    pub frametimes_ms: Vec<f64>,
    pub fps_samples: Vec<f64>,
    /// 0 when no candidate presented at all.
    pub dominant_process_id: u32,
}

#[derive(Default)]
struct PidState {
    last_present_ms: Option<f64>,
    presents_in_window: u32,
    frametime_sum_in_window: f64,
    total_presents: u64,
    /// Floats: a long session is a million frames and more, and a float still holds a frametime to
    /// well under a microsecond.
    frametimes_ms: Vec<f32>,
}

/// Present events of the candidate processes, folded into one FPS sample per window from whichever
/// candidate presented most in it.
pub struct PresentWindowAggregator {
    /// In the order the candidates were given: ties go to the first, as in C#.
    candidates: Vec<(u32, PidState)>,
    index: HashMap<u32, usize>,
    interval_ms: f64,
    fps_samples: Vec<f64>,
}

impl PresentWindowAggregator {
    const MIN_DELTA_MS: f64 = 0.05;
    const MAX_DELTA_MS: f64 = 2000.0;

    /// Panics without a candidate: there is nothing to capture then.
    pub fn new(candidate_process_ids: &[u32], interval_ms: f64) -> Self {
        assert!(!candidate_process_ids.is_empty(), "at least one candidate process id is required");
        let mut candidates = Vec::new();
        let mut index = HashMap::new();
        for pid in candidate_process_ids {
            index.entry(*pid).or_insert_with(|| {
                candidates.push((*pid, PidState::default()));
                candidates.len() - 1
            });
        }
        Self { candidates, index, interval_ms, fps_samples: Vec::new() }
    }

    pub fn record_present(&mut self, process_id: u32, timestamp_ms: f64) {
        let Some(&i) = self.index.get(&process_id) else { return };
        let state = &mut self.candidates[i].1;
        if let Some(last) = state.last_present_ms {
            let delta = timestamp_ms - last;
            if delta > Self::MIN_DELTA_MS && delta < Self::MAX_DELTA_MS {
                state.frametimes_ms.push(delta as f32);
                state.presents_in_window += 1;
                state.frametime_sum_in_window += delta;
                state.total_presents += 1;
            }
        }
        state.last_present_ms = Some(timestamp_ms);
    }

    pub fn complete_window(&mut self) -> Option<PresentWindowSample> {
        let mut best: Option<(u32, &PidState)> = None;
        for (pid, state) in &self.candidates {
            if state.presents_in_window > best.map_or(0, |b| b.1.presents_in_window) {
                best = Some((*pid, state));
            }
        }
        let sample = best.map(|(pid, s)| PresentWindowSample {
            fps: s.presents_in_window as f64 * 1000.0 / self.interval_ms,
            average_frametime_ms: s.frametime_sum_in_window / s.presents_in_window as f64,
            process_id: pid,
        });
        if let Some(s) = sample {
            self.fps_samples.push(s.fps);
        }
        for (_, state) in &mut self.candidates {
            state.presents_in_window = 0;
            state.frametime_sum_in_window = 0.0;
        }
        sample
    }

    pub fn complete(&self) -> PresentCaptureResult {
        // The first of the candidates with the most presents (OrderByDescending is stable).
        let (pid, dominant) = self
            .candidates
            .iter()
            .fold(&self.candidates[0], |best, c| if c.1.total_presents > best.1.total_presents { c } else { best });
        PresentCaptureResult {
            frametimes_ms: dominant.frametimes_ms.iter().map(|t| *t as f64).collect(),
            fps_samples: self.fps_samples.clone(),
            dominant_process_id: if dominant.total_presents > 0 { *pid } else { 0 },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BenchmarkPlanState {
    AwaitingNextRun,
    Running,
    Completed,
    Aborted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BenchmarkRunOutcome {
    Accepted,
    Retry,
    Aborted,
}

/// A guided A/B benchmark: runs alternate A, B, A, B...; a failed run or one without data is run
/// again, up to four extra attempts in all; any change to the tweaks or either profile aborts it.
pub struct GuidedBenchmarkPlan {
    pub profile_a: String,
    pub profile_b: String,
    pub state: BenchmarkPlanState,
    run_order: Vec<String>,
    accepted_a: Vec<i64>,
    accepted_b: Vec<i64>,
    baseline_tweak_ids: Vec<String>,
    baseline_hash_a: String,
    baseline_hash_b: String,
    attempts: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BenchmarkDrift {
    pub has_drift: bool,
    pub message: String,
}

impl GuidedBenchmarkPlan {
    const EXTRA_ATTEMPT_ALLOWANCE: usize = 4;

    /// Panics for zero runs per profile.
    pub fn new(profile_a: &str, profile_b: &str, runs_per_profile: usize) -> Self {
        assert!(runs_per_profile >= 1, "runs_per_profile");
        Self {
            profile_a: profile_a.into(),
            profile_b: profile_b.into(),
            state: BenchmarkPlanState::AwaitingNextRun,
            run_order: (0..runs_per_profile).flat_map(|_| [profile_a.to_string(), profile_b.to_string()]).collect(),
            accepted_a: Vec::new(),
            accepted_b: Vec::new(),
            baseline_tweak_ids: Vec::new(),
            baseline_hash_a: String::new(),
            baseline_hash_b: String::new(),
            attempts: 0,
        }
    }

    pub fn total_runs(&self) -> usize {
        self.run_order.len()
    }

    pub fn completed_runs(&self) -> usize {
        self.accepted_a.len() + self.accepted_b.len()
    }

    pub fn accepted_session_ids_a(&self) -> &[i64] {
        &self.accepted_a
    }

    pub fn accepted_session_ids_b(&self) -> &[i64] {
        &self.accepted_b
    }

    pub fn next_profile_name(&self) -> Option<&str> {
        match self.state {
            BenchmarkPlanState::Completed | BenchmarkPlanState::Aborted => None,
            _ => Some(&self.run_order[self.completed_runs()]),
        }
    }

    pub fn progress(&self) -> String {
        let (n, total, next) = (self.completed_runs() + 1, self.total_runs(), self.next_profile_name().unwrap_or(""));
        match self.state {
            BenchmarkPlanState::Completed => format!("all {total} runs complete"),
            BenchmarkPlanState::Aborted => "plan aborted".into(),
            BenchmarkPlanState::Running => format!("run {n} of {total} in progress \u{b7} profile {next}"),
            BenchmarkPlanState::AwaitingNextRun => format!("run {n} of {total} \u{b7} next: {next}"),
        }
    }

    pub fn set_baseline(&mut self, enabled_tweak_ids: &[String], profile_hash_a: &str, profile_hash_b: &str) {
        self.baseline_tweak_ids = enabled_tweak_ids.to_vec();
        self.baseline_hash_a = profile_hash_a.into();
        self.baseline_hash_b = profile_hash_b.into();
    }

    pub fn check_drift(&self, enabled_tweak_ids: &[String], profile_hash_a: &str, profile_hash_b: &str) -> BenchmarkDrift {
        let drift = |message: String| BenchmarkDrift { has_drift: true, message };
        if self.baseline_tweak_ids != enabled_tweak_ids {
            // Except() is a set difference: each changed id once, baseline's first.
            let mut changed: Vec<&String> = Vec::new();
            for id in self.baseline_tweak_ids.iter().filter(|t| !enabled_tweak_ids.contains(t))
                .chain(enabled_tweak_ids.iter().filter(|t| !self.baseline_tweak_ids.contains(t)))
            {
                if !changed.contains(&id) {
                    changed.push(id);
                }
            }
            let list = changed.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ");
            return drift(format!("tweak state changed: {list} \u{b7} benchmark aborted"));
        }
        if self.baseline_hash_a != profile_hash_a {
            return drift(format!("profile '{}' was edited mid-plan \u{b7} benchmark aborted", self.profile_a));
        }
        if self.baseline_hash_b != profile_hash_b {
            return drift(format!("profile '{}' was edited mid-plan \u{b7} benchmark aborted", self.profile_b));
        }
        BenchmarkDrift { has_drift: false, message: String::new() }
    }

    /// Panics unless a run is awaited: a programming error in the caller.
    pub fn begin_run(&mut self) {
        assert_eq!(self.state, BenchmarkPlanState::AwaitingNextRun, "cannot begin a run in state {:?}", self.state);
        self.state = BenchmarkPlanState::Running;
    }

    /// Panics unless a run is in progress.
    pub fn report_result(&mut self, success: bool, has_data: bool, session_id: i64) -> BenchmarkRunOutcome {
        assert_eq!(self.state, BenchmarkPlanState::Running, "no run is in progress (state {:?})", self.state);
        self.attempts += 1;
        if success && has_data {
            let profile = &self.run_order[self.completed_runs()];
            if text::eq_ignore_case(profile, &self.profile_a) {
                self.accepted_a.push(session_id);
            } else {
                self.accepted_b.push(session_id);
            }
            self.state = if self.completed_runs() >= self.total_runs() {
                BenchmarkPlanState::Completed
            } else {
                BenchmarkPlanState::AwaitingNextRun
            };
            return BenchmarkRunOutcome::Accepted;
        }
        if self.attempts >= self.total_runs() + Self::EXTRA_ATTEMPT_ALLOWANCE {
            self.state = BenchmarkPlanState::Aborted;
            return BenchmarkRunOutcome::Aborted;
        }
        self.state = BenchmarkPlanState::AwaitingNextRun;
        BenchmarkRunOutcome::Retry
    }

    pub fn abort(&mut self) {
        self.state = BenchmarkPlanState::Aborted;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-3
    }

    #[test]
    fn sparkline() {
        assert_eq!(ascii_sparkline(&[], 20), "");
        assert!(ascii_sparkline_wrapped(&[], 20).is_empty());
        assert_eq!(ascii_sparkline(&[1.0, 2.0, 3.0], 0), "");
        let s: Vec<char> = ascii_sparkline(&[0.0, 50.0, 100.0], 20).chars().collect();
        assert_eq!((s.len(), s[0], s[2]), (3, '\u{2581}', '\u{2588}'));
        let rising: Vec<char> = ascii_sparkline(&(0..10).map(f64::from).collect::<Vec<_>>(), 10).chars().collect();
        assert!(rising.windows(2).all(|w| w[1] >= w[0]));
        assert_eq!(ascii_sparkline(&(0..500).map(f64::from).collect::<Vec<_>>(), 40).chars().count(), 40);
        assert!(ascii_sparkline(&[60.0, 60.0, 60.0], 10).chars().all(|c| c == '\u{2585}'));
        let values: Vec<f64> = std::iter::repeat_n(10.0, 120).chain(std::iter::repeat_n(100.0, 130)).collect();
        let lines = ascii_sparkline_wrapped(&values, 120);
        assert_eq!(lines.len(), 3);
        assert!(!lines[0].contains('\u{2588}') && lines[1].contains('\u{2588}'));
    }

    fn plan(runs: usize) -> GuidedBenchmarkPlan {
        let mut p = GuidedBenchmarkPlan::new("A", "B", runs);
        p.set_baseline(&["game-dvr-off".into()], "hashA", "hashB");
        p
    }

    fn run(p: &mut GuidedBenchmarkPlan, success: bool, has_data: bool, id: i64) -> BenchmarkRunOutcome {
        p.begin_run();
        p.report_result(success, has_data, id)
    }

    #[test]
    fn guided_plan_alternates_retries_and_aborts() {
        let mut p = plan(2);
        assert_eq!(p.progress(), "run 1 of 4 \u{b7} next: A");
        for (id, next) in [(1, "B"), (2, "A"), (3, "B")] {
            run(&mut p, true, true, id);
            assert_eq!(p.next_profile_name(), Some(next));
        }
        run(&mut p, true, true, 4);
        assert_eq!((p.state, p.next_profile_name()), (BenchmarkPlanState::Completed, None));
        assert_eq!((p.accepted_session_ids_a(), p.accepted_session_ids_b()), (&[1i64, 3][..], &[2i64, 4][..]));

        let mut p = plan(2);
        assert_eq!(run(&mut p, false, true, 1), BenchmarkRunOutcome::Retry);
        assert_eq!(run(&mut p, true, false, 1), BenchmarkRunOutcome::Retry);
        assert_eq!((p.next_profile_name(), p.completed_runs()), (Some("A"), 0));
        p.begin_run();
        assert_eq!(p.progress(), "run 1 of 4 in progress \u{b7} profile A");

        let mut p = plan(1);
        for _ in 0..5 {
            assert_eq!(run(&mut p, false, true, 1), BenchmarkRunOutcome::Retry);
        }
        assert_eq!(run(&mut p, false, true, 1), BenchmarkRunOutcome::Aborted);
        assert_eq!(p.state, BenchmarkPlanState::Aborted);
    }

    #[test]
    fn guided_plan_drift() {
        let p = plan(2);
        let d = p.check_drift(&["game-dvr-off".into(), "hags-on".into()], "hashA", "hashB");
        assert!(d.has_drift && d.message.contains("hags-on"));
        let d = p.check_drift(&["game-dvr-off".into()], "hashA", "DIFFERENT");
        assert!(d.has_drift && d.message.contains("'B'"));
        assert!(!p.check_drift(&["game-dvr-off".into()], "hashA", "hashB").has_drift);
    }

    #[test]
    #[should_panic]
    fn begin_run_twice_panics() {
        let mut p = plan(2);
        p.begin_run();
        p.begin_run();
    }

    #[test]
    fn network_quality() {
        let c = NetworkQualityCalculator::default();
        assert_eq!((c.average_ping_ms(), c.jitter_ms(), c.packet_loss_pct()), (0.0, 0.0, 0.0));
        assert!(!c.session_aggregate().has_data());

        let mut c = NetworkQualityCalculator::default();
        for r in [20.0, 30.0, 24.0] {
            c.add_result(Some(r));
        }
        assert!(close(c.average_ping_ms(), 74.0 / 3.0) && close(c.jitter_ms(), 8.0));

        let mut c = NetworkQualityCalculator::default();
        for r in [Some(20.0), None, Some(20.0), None] {
            c.add_result(r);
        }
        assert!(close(c.packet_loss_pct(), 50.0));

        let mut c = NetworkQualityCalculator::new(3);
        for r in [None, Some(10.0), Some(10.0), Some(10.0)] {
            c.add_result(r);
        }
        assert!(close(c.packet_loss_pct(), 0.0) && close(c.session_aggregate().packet_loss_pct, 25.0));

        let mut c = NetworkQualityCalculator::new(2);
        for r in [Some(10.0), Some(20.0), Some(30.0), None] {
            c.add_result(r);
        }
        let a = c.session_aggregate();
        assert_eq!(a.sample_count, 4);
        assert!(close(a.average_ping_ms, 20.0) && close(a.jitter_ms, 10.0) && close(a.packet_loss_pct, 25.0));
    }

    fn present(a: &mut PresentWindowAggregator, pid: u32, start: f64, delta: f64, frames: u32) {
        for i in 0..=frames {
            a.record_present(pid, start + i as f64 * delta);
        }
    }

    #[test]
    fn present_windows() {
        let mut a = PresentWindowAggregator::new(&[100], 1000.0);
        assert_eq!(a.complete_window(), None);
        a.record_present(100, 5.0);
        present(&mut a, 999, 0.0, 10.0, 50);
        assert_eq!(a.complete_window(), None);

        let mut a = PresentWindowAggregator::new(&[100, 200], 1000.0);
        present(&mut a, 100, 0.0, 10.0, 30);
        present(&mut a, 200, 0.0, 5.0, 120);
        let s = a.complete_window().unwrap();
        assert!(s.process_id == 200 && close(s.fps, 120.0) && close(s.average_frametime_ms, 5.0));
        assert_eq!(a.complete_window(), None);

        let mut a = PresentWindowAggregator::new(&[100], 500.0);
        present(&mut a, 100, 0.0, 5.0, 60);
        assert!(close(a.complete_window().unwrap().fps, 120.0));

        let mut a = PresentWindowAggregator::new(&[100], 1000.0);
        for t in [0.0, 0.01, 2500.0] {
            a.record_present(100, t);
        }
        assert_eq!(a.complete_window(), None);

        let mut a = PresentWindowAggregator::new(&[1, 2], 1000.0);
        present(&mut a, 1, 0.0, 10.0, 5);
        present(&mut a, 2, 0.0, 5.0, 100);
        a.complete_window();
        let r = a.complete();
        assert_eq!((r.dominant_process_id, r.frametimes_ms.len(), r.fps_samples.len()), (2, 100, 1));
        assert!(r.frametimes_ms.iter().all(|d| close(*d, 5.0)));
        let r = PresentWindowAggregator::new(&[1, 2], 1000.0).complete();
        assert!(r.dominant_process_id == 0 && r.frametimes_ms.is_empty() && r.fps_samples.is_empty());
    }

    #[test]
    fn envelope() {
        let mut idx = vec![99];
        series_envelope(&(0..120).map(f64::from).collect::<Vec<_>>(), 60, &mut idx);
        assert_eq!(idx, (0..120).collect::<Vec<_>>());
        series_envelope(&[1.0, 2.0, 3.0], 0, &mut idx);
        assert_eq!(idx, [0, 1, 2]);

        let mut values: Vec<f64> = (0..3600).map(|i| 120.0 + (i as f64 / 40.0).sin()).collect();
        values[1234] = 5.0;
        values[2500] = 400.0;
        series_envelope(&values, 300, &mut idx);
        assert!((300..=602).contains(&idx.len()));
        assert!(idx[0] == 0 && *idx.last().unwrap() == 3599 && idx.contains(&1234) && idx.contains(&2500));
        assert!(idx.windows(2).all(|w| w[0] < w[1]));
    }

    fn session(id: i64, hash: &str, tweaks: &[&str], samples: i32) -> SessionRecord {
        SessionRecord {
            id,
            stats: SessionStats { average_fps: 200.0, sample_count: samples, ..Default::default() },
            profile_hash: hash.into(),
            tweak_ids: tweaks.iter().map(|t| t.to_string()).collect(),
            ..SessionRecord::new("P", "com.example")
        }
    }

    #[test]
    fn trend() {
        let ids = |p: &[SessionTrendPoint]| p.iter().map(|x| x.session.id).collect::<Vec<_>>();
        let p = session_trend(&[session(3, "h1", &[], 100), session(2, "h1", &[], 0), session(1, "h1", &[], 100)], 20);
        assert_eq!(ids(&p), [1, 3]);
        let p = session_trend(&[session(2, "h2", &[], 100), session(1, "h1", &[], 100)], 20);
        assert!(!p[0].config_changed && p[1].config_changed);
        let p = session_trend(&[session(2, "h1", &["game-dvr-off"], 100), session(1, "h1", &[], 100)], 20);
        assert!(p[1].config_changed);
        let p = session_trend(&[session(2, "h1", &["a"], 100), session(1, "h1", &["a"], 100)], 20);
        assert!(!p[1].config_changed);
        let newest_first: Vec<_> = (1..=30).rev().map(|i| session(i, "h1", &[], 100)).collect();
        let p = session_trend(&newest_first, 20);
        assert_eq!((p.len(), p[0].session.id, p[19].session.id), (20, 11, 30));
    }

    // BoostEffectComparerTests
    mod boost_effects {
        use super::super::*;
        use crate::boost::{ALL_FEATURES, BoostSessionRecord, features::TIMER};

        fn session(low: f64, average: f64, boost: Option<BoostSessionRecord>, minutes: u64, samples: i32) -> SessionRecord {
            SessionRecord {
                duration: std::time::Duration::from_secs(minutes * 60),
                stats: SessionStats { one_percent_low_fps: low, average_fps: average, sample_count: samples, ..Default::default() },
                boost,
                ..SessionRecord::new("Default", "com.example")
            }
        }

        fn s(low: f64, average: f64, boost: BoostSessionRecord) -> SessionRecord {
            session(low, average, Some(boost), 20, 100)
        }

        fn working(player: &str) -> BoostSessionRecord {
            BoostSessionRecord { player: player.into(), on: vec![TIMER.into()], applied: vec![TIMER.into()] }
        }

        fn off(player: &str) -> BoostSessionRecord {
            BoostSessionRecord { player: player.into(), ..Default::default() }
        }

        fn timer(sessions: &[SessionRecord], players: &[&str]) -> BoostEffect {
            boost_effects(sessions, players).into_iter().find(|e| e.key == TIMER).unwrap()
        }

        #[test]
        fn three_sessions_each_way_show_the_medians_and_their_difference() {
            let e = timer(
                &[
                    s(90.0, 200.0, working("me")),
                    s(100.0, 210.0, working("me")),
                    s(200.0, 400.0, working("me")),
                    s(80.0, 190.0, off("me")),
                    s(85.0, 195.0, off("me")),
                    s(60.0, 150.0, off("me")),
                    s(88.0, 199.0, off("me")),
                ],
                &["me"],
            );
            assert!(e.has_enough());
            assert_eq!((e.sessions_on, e.sessions_off), (3, 4));
            assert_eq!((e.one_percent_low_on, e.one_percent_low_off, e.one_percent_low_delta()), (Some(100.0), Some(82.5), Some(17.5)));
            assert_eq!((e.average_fps_on, e.average_fps_off, e.average_fps_delta()), (Some(210.0), Some(192.5), Some(17.5)));
        }

        #[test]
        fn sessions_under_every_key_the_player_carries_are_counted_together() {
            let sessions = [
                s(90.0, 200.0, working("someone")),
                s(100.0, 210.0, working("123")),
                s(200.0, 400.0, working("123")),
                s(80.0, 190.0, off("someone")),
                s(85.0, 195.0, off("123")),
                s(60.0, 150.0, off("123")),
            ];
            let e = timer(&sessions, &["123", "someone"]);
            assert_eq!((e.sessions_on, e.sessions_off), (3, 3));
            assert_eq!(timer(&sessions, &["123"]).sessions_on, 2);
        }

        #[test]
        fn fewer_than_three_on_either_side_is_too_few_and_shows_no_difference() {
            let e = timer(
                &[
                    s(90.0, 200.0, working("me")),
                    s(100.0, 210.0, working("me")),
                    s(80.0, 190.0, off("me")),
                    s(85.0, 195.0, off("me")),
                    s(60.0, 150.0, off("me")),
                ],
                &["me"],
            );
            assert!(!e.has_enough());
            assert_eq!((e.one_percent_low_delta(), e.average_fps_delta()), (None, None));
        }

        #[test]
        fn older_sessions_another_player_short_sessions_and_ones_without_fps_are_left_out() {
            let e = timer(
                &[
                    session(90.0, 200.0, None, 20, 100),
                    s(90.0, 200.0, working("someone else")),
                    session(90.0, 200.0, Some(working("me")), 3, 100),
                    session(90.0, 200.0, Some(working("me")), 20, 0),
                    s(80.0, 190.0, off("me")),
                ],
                &["me"],
            );
            assert_eq!((e.sessions_on, e.sessions_off), (0, 1));
        }

        #[test]
        fn the_same_player_is_matched_whatever_the_case() {
            assert_eq!(timer(&[s(90.0, 200.0, working("ME"))], &["me"]).sessions_on, 1);
        }

        #[test]
        fn a_switch_that_was_on_but_never_worked_counts_as_neither_on_nor_off() {
            let record = BoostSessionRecord { player: "me".into(), on: vec![TIMER.into()], applied: vec![] };
            let e = timer(&[s(90.0, 200.0, record)], &["me"]);
            assert_eq!((e.sessions_on, e.sessions_off, e.one_percent_low_on), (0, 0, None));
        }

        #[test]
        fn every_switch_has_a_row_in_the_boost_pages_order() {
            let keys: Vec<&str> = boost_effects(&[], &["me"]).iter().map(|e| e.key).collect();
            assert_eq!(keys, ALL_FEATURES.iter().map(|f| f.key).collect::<Vec<_>>());
        }

        #[test]
        fn the_median_of_an_odd_count_is_the_middle_of_an_even_count_the_mean_of_the_two_and_of_nothing_none() {
            assert_eq!(median([3.0, 1.0, 2.0]), Some(2.0));
            assert_eq!(median([4.0, 1.0, 2.0, 3.0]), Some(2.5));
            assert_eq!(median([]), None);
        }
    }
}
