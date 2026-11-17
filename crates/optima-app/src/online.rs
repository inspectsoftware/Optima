//! OnlineCounterService.cs: the "N online" line in the rail. Once a minute this run tells OptimaBot
//! it is still open, with an id made up at start and never saved, and the bot answers how many runs
//! it heard from in the last few minutes. No account, name or machine id goes along. While the bot
//! cannot be reached the line hides instead of showing a stale number.
use std::sync::Arc;
use std::time::Duration;

use optima_core::error::Guid;
use optima_core::linking::{BotLinkClient, DEFAULT_BASE_URL};

use crate::context::AppContext;

const INTERVAL: Duration = Duration::from_secs(60);

/// "1,284 online" (N0: thousands separated), empty for none.
pub fn online_text(online: Option<i64>) -> String {
    let Some(n) = online else { return String::new() };
    let digits = n.to_string();
    let mut grouped = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(c);
    }
    format!("{grouped} online")
}

/// One lost ping keeps the last number (Railway restarts and Wi-Fi blips are short); two hide it.
pub fn next_count(previous: Option<i64>, answer: Option<i64>, misses: &mut u32) -> Option<i64> {
    match answer.filter(|n| *n > 0) {
        Some(n) => {
            *misses = 0;
            Some(n)
        }
        None => {
            *misses += 1;
            if *misses < 2 { previous } else { None }
        }
    }
}

/// Pings on a thread of its own until Optima leaves; `shown` gets each new line of text.
pub fn start(ctx: &Arc<AppContext>, shown: impl Fn(String) + Send + 'static) {
    let (ctx, instance) = (Arc::downgrade(ctx), random_guid());
    std::thread::Builder::new()
        .name("online-counter".into())
        .spawn(move || {
            let (mut online, mut misses) = (None, 0u32);
            loop {
                let Some(c) = ctx.upgrade() else { return };
                let url = c.settings.service.current().map(|s| s.discord_bot_url).filter(|u| !u.trim().is_empty()).unwrap_or_else(|| DEFAULT_BASE_URL.into());
                let result = BotLinkClient::new(optima_core::net::shared()).ping_online(&url, instance);
                let answer = result.value.as_ref().filter(|_| result.ok).map(|v| i64::from(v.online));
                let before = online;
                online = next_count(online, answer, &mut misses);
                if misses == 2 {
                    tracing::debug!(message = %result.message, "Online counter hidden: {}", result.message);
                }
                if online != before {
                    shown(online_text(online));
                }
                let stop = c.stopping.clone();
                drop(c);
                if !stop.sleep(INTERVAL) {
                    return;
                }
            }
        })
        .ok();
}

/// A fresh random id (Guid.NewGuid; the bot only tells runs apart by it).
fn random_guid() -> Guid {
    let mut bytes = [0u8; 16];
    // A process-unique seed is enough when the generator is missing: this id only tells runs apart.
    if getrandom(&mut bytes).is_err() {
        let seed = optima_core::json::unix_ticks_now() as u128 ^ (std::process::id() as u128) << 64;
        bytes = seed.to_le_bytes();
    }
    Guid(u128::from_le_bytes(bytes))
}

fn getrandom(bytes: &mut [u8]) -> Result<(), ()> {
    #[link(name = "advapi32")]
    unsafe extern "system" {
        #[link_name = "SystemFunction036"]
        fn rtl_gen_random(buffer: *mut u8, length: u32) -> u8;
    }
    if unsafe { rtl_gen_random(bytes.as_mut_ptr(), bytes.len() as u32) } != 0 { Ok(()) } else { Err(()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_count_reads_as_the_rail_shows_it() {
        assert_eq!(online_text(Some(1284)), "1,284 online");
        assert_eq!(online_text(Some(7)), "7 online");
        assert_eq!(online_text(Some(1_000_000)), "1,000,000 online");
        assert_eq!(online_text(None), "");
    }

    #[test]
    fn one_miss_keeps_the_number_and_two_hide_it() {
        let mut misses = 0;
        let n = next_count(None, Some(12), &mut misses);
        let n = next_count(n, None, &mut misses);
        assert_eq!(n, Some(12));
        assert_eq!(next_count(n, None, &mut misses), None);
        assert_eq!(next_count(None, Some(3), &mut misses), Some(3));
        assert_eq!(misses, 0);
    }

    #[test]
    fn ids_differ_from_run_to_run() {
        assert_ne!(random_guid(), random_guid());
    }
}
