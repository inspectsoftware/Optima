//! Digests over the session history (TrackedPlayerDigest.cs): the SESSIONS weekly card and the CSV
//! export.

use std::time::Duration;

use crate::json::Stamp;
use crate::models::SessionRecord;

const WEEK_TICKS: i64 = 7 * 86_400 * 10_000_000;

/// Aggregates for the SESSIONS weekly digest.
#[derive(Debug, Clone, PartialEq)]
pub struct WeeklyDigest {
    pub week_start: Stamp,
    pub session_count: i32,
    pub total_playtime: Duration,
    pub decided_matches: i32,
    pub wins: i32,
    pub losses: i32,
    pub average_fps: Option<f64>,
    pub one_percent_low: Option<f64>,
}

impl WeeklyDigest {
    pub fn headline(&self) -> String {
        if self.session_count == 0 {
            return "no sessions this week".into();
        }
        let seconds = self.total_playtime.as_secs();
        let mut text = format!(
            "{} session{} · {}h {}m",
            self.session_count,
            if self.session_count == 1 { "" } else { "s" },
            seconds / 3600,
            seconds % 3600 / 60
        );
        if self.decided_matches > 0 {
            text.push_str(&format!(" · {}W-{}L", self.wins, self.losses));
        }
        if let Some(fps) = self.average_fps {
            text.push_str(&format!(" · {fps:.0} fps avg"));
        }
        text
    }

    // shortcut: always "75%"; .NET's P0 followed the Windows culture ("75 %" in some). Upgrade with the app's culture.
    pub fn win_rate_text(&self) -> String {
        if self.decided_matches == 0 {
            return "-".into();
        }
        format!("{:.0}%", self.wins as f64 / self.decided_matches as f64 * 100.0)
    }
}

/// Sessions started within the seven days before `now` (100 ns ticks since 1970), aggregated.
pub fn build_weekly(sessions: &[SessionRecord], now_unix_ticks: i64) -> WeeklyDigest {
    let week_start = now_unix_ticks - WEEK_TICKS;
    let week: Vec<&SessionRecord> =
        sessions.iter().filter(|s| s.started_at.as_ref().and_then(Stamp::unix_ticks).is_some_and(|t| t >= week_start)).collect();
    let with_stats: Vec<&&SessionRecord> = week.iter().filter(|s| s.stats.has_data()).collect();
    let average = |f: fn(&SessionRecord) -> f64| {
        (!with_stats.is_empty()).then(|| with_stats.iter().map(|s| f(s)).sum::<f64>() / with_stats.len() as f64)
    };
    let ranked = week.iter().filter_map(|s| s.stats_delta.map(|d| d.ranked));
    let (wins, losses) = ranked.fold((0, 0), |(w, l), r| (w + r.wins, l + r.losses));
    WeeklyDigest {
        week_start: Stamp::from_unix_ticks(week_start),
        session_count: week.len() as i32,
        total_playtime: week.iter().map(|s| s.duration).sum(),
        decided_matches: (wins + losses) as i32,
        wins: wins as i32,
        losses: losses as i32,
        average_fps: average(|s| s.stats.average_fps),
        one_percent_low: average(|s| s.stats.one_percent_low_fps),
    }
}

// shortcut: numbers with a '.' decimal point; .NET wrote the Windows culture's separator. Upgrade with the app's culture.
/// The full history as CSV (Excel-safe quoting; semicolons for EU locales; CRLF lines as .NET wrote).
pub fn to_csv(sessions: &[SessionRecord]) -> String {
    let mut csv = String::from(
        "started_at;profile;kind;duration_seconds;avg_fps;one_percent_low;p99_frametime_ms;avg_ping_ms;loss_pct;ranked_k;ranked_d;ranked_w;ranked_l\r\n",
    );
    for s in sessions {
        // The local wall time the stamp was written in, as "yyyy-MM-dd HH:mm:ss" formats it.
        let started = s.started_at.as_ref().and_then(|t| t.0.get(..19)).unwrap_or("0001-01-01T00:00:00").replace('T', " ");
        let stats = s.stats.has_data().then_some(s.stats);
        let ranked = s.stats_delta.map(|d| d.ranked).unwrap_or_default();
        let fields = [
            escape(&started),
            escape(&s.profile_name),
            escape(s.launch_kind.name()),
            s.duration.as_secs().to_string(),
            stats.map(|t| format!("{:.1}", t.average_fps)).unwrap_or_default(),
            stats.map(|t| format!("{:.1}", t.one_percent_low_fps)).unwrap_or_default(),
            stats.map(|t| format!("{:.2}", t.p99_frametime_ms)).unwrap_or_default(),
            s.network.map(|n| format!("{:.0}", n.average_ping_ms)).unwrap_or_default(),
            s.network.map(|n| format!("{:.1}", n.packet_loss_pct)).unwrap_or_default(),
            ranked.kills.to_string(),
            ranked.deaths.to_string(),
            ranked.wins.to_string(),
            ranked.losses.to_string(),
        ];
        csv.push_str(&fields.join(";"));
        csv.push_str("\r\n");
    }
    csv
}

fn escape(value: &str) -> String {
    if value.contains([';', '"', '\n']) { format!("\"{}\"", value.replace('"', "\"\"")) } else { value.to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::SessionStats;
    use crate::stats::{CopsModeStats, CopsProfileDelta};

    const HOUR: i64 = 3600 * 10_000_000;

    fn session(profile: &str, started_hours_ago: i64, now: i64, wins: i64) -> SessionRecord {
        SessionRecord {
            started_at: Some(Stamp::from_unix_ticks(now - started_hours_ago * HOUR)),
            duration: Duration::from_secs(5400),
            stats: SessionStats { average_fps: 240.0, one_percent_low_fps: 120.0, sample_count: 10, ..Default::default() },
            stats_delta: Some(CopsProfileDelta { ranked: CopsModeStats { kills: 9, wins, losses: 1, ..Default::default() }, ..Default::default() }),
            ..SessionRecord::new(profile, "com.criticalforce.criticalops")
        }
    }

    #[test]
    fn the_week_counts_only_the_last_seven_days() {
        let now = Stamp("2026-11-17T12:00:00+00:00".into()).unix_ticks().unwrap();
        let sessions = [session("A", 1, now, 2), session("B", 24 * 8, now, 5)];
        let digest = build_weekly(&sessions, now);
        assert_eq!(digest.headline(), "1 session · 1h 30m · 2W-1L · 240 fps avg");
        assert_eq!(digest.win_rate_text(), "67%");
        assert_eq!(build_weekly(&[], now).headline(), "no sessions this week");
    }

    #[test]
    fn the_csv_quotes_what_excel_would_split() {
        let now = Stamp("2026-11-17T12:00:00+00:00".into()).unix_ticks().unwrap();
        let csv = to_csv(&[session("Fast; \"low\"", 2, now, 1)]);
        let row = csv.lines().nth(1).unwrap();
        assert_eq!(row, "2026-11-17 10:00:00;\"Fast; \"\"low\"\"\";Play;5400;240.0;120.0;0.00;;;9;0;1;1");
        assert!(csv.ends_with("\r\n"));
    }
}
