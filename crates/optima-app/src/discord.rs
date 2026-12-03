//! DiscordPresenceService.cs: Discord Rich Presence fed by the presence loop. The card's words come
//! from optima_core::monitoring::compose; this owns the rest: the IPC pipe to the Discord client,
//! which art the application really has, the player badge's lifetime and the throttling. Discord's
//! pipe protocol is small (a frame is an opcode, a length and JSON), so it is spoken here directly.
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use optima_core::crashes::GpgLogReader;
use optima_core::discord::{self, DiscordArtCatalog, DiscordAsset, rank_art};
use optima_core::json::unix_ticks_now;
use optima_core::models::{AppSettings, DiscordPresenceOptions, PresenceStatusDisplay};
use optima_core::monitoring::{GamePresence, MatchLogTailer, MatchPhase, PlayerSeasonBadge, PresenceCard, compose};
use optima_core::stats::{CopsApiClient, rank_ladder};
use serde_json::{Value, json};

use crate::context::AppContext;

/// How long a looked-up badge is trusted before it is read again.
const BADGE_LIFETIME: Duration = Duration::from_secs(30 * 60);
/// The housekeeping tick: a stale badge, art that failed to resolve. Identical cards are dropped
/// before they reach Discord, so an idle tick costs a string comparison.
const TICK: Duration = Duration::from_secs(5 * 60);
const MATCH_POLL: Duration = Duration::from_secs(3);
/// The asset the card prefers for its large image (upload Assets/optima-presence.png in the
/// developer portal keeping the filename), and where it points until the application has it.
const PRESENCE_ART_KEY: &str = "optima-presence";
const PRESENCE_ART_URL: &str = "https://raw.githubusercontent.com/inspectsoftware/Optima/fced0a195c518e355089c55e70de3c1b33363bf5/src/Optima.App/Assets/optima-presence.png";
const BUTTONS: [(&str, &str); 2] = [("Join Discord", "https://discord.gg/tktZe8fkmj"), ("Beta", "https://github.com/inspectsoftware/Optima/releases")];

/// One connection to the Discord client's IPC pipe.
struct Ipc {
    pipe: File,
}

impl Ipc {
    fn connect(client_id: &str) -> Option<Self> {
        let pipe = (0..10).find_map(|i| OpenOptions::new().read(true).write(true).open(format!(r"\\.\pipe\discord-ipc-{i}")).ok())?;
        let mut ipc = Self { pipe };
        ipc.send(0, &json!({ "v": 1, "client_id": client_id }))?;
        let (op, _) = ipc.receive()?;
        // 1: the READY dispatch; 2: Discord closed the handshake (an unknown application id).
        (op == 1).then_some(ipc)
    }

    fn send(&mut self, op: u32, payload: &Value) -> Option<()> {
        let body = payload.to_string();
        let mut frame = Vec::with_capacity(8 + body.len());
        frame.extend_from_slice(&op.to_le_bytes());
        frame.extend_from_slice(&(body.len() as u32).to_le_bytes());
        frame.extend_from_slice(body.as_bytes());
        self.pipe.write_all(&frame).ok()
    }

    fn receive(&mut self) -> Option<(u32, Value)> {
        let mut head = [0u8; 8];
        self.pipe.read_exact(&mut head).ok()?;
        let op = u32::from_le_bytes(head[..4].try_into().ok()?);
        let len = u32::from_le_bytes(head[4..].try_into().ok()?) as usize;
        let mut body = vec![0u8; len.min(1 << 20)];
        self.pipe.read_exact(&mut body).ok()?;
        Some((op, serde_json::from_slice(&body).unwrap_or(Value::Null)))
    }

    /// SET_ACTIVITY; `activity` null clears the card. False when the pipe is gone.
    fn set_activity(&mut self, activity: Value) -> bool {
        let nonce = format!("{:x}", unix_ticks_now());
        let command = json!({ "cmd": "SET_ACTIVITY", "args": { "pid": std::process::id(), "activity": activity }, "nonce": nonce });
        self.send(1, &command).is_some() && self.receive().is_some()
    }
}

fn status_display_type(display: PresenceStatusDisplay) -> i32 {
    match display {
        PresenceStatusDisplay::State => 1,
        PresenceStatusDisplay::Details => 2,
        PresenceStatusDisplay::Name => 0,
    }
}

fn non_empty(text: &str) -> Option<&str> {
    (!text.trim().is_empty()).then_some(text)
}

/// The activity as Discord's SET_ACTIVITY takes it. `since` is unix milliseconds.
pub fn activity(card: &PresenceCard, large: &str, small: &str, since: Option<i64>) -> Value {
    let mut assets = serde_json::Map::new();
    assets.insert("large_image".into(), large.into());
    for (key, value) in [("large_text", card.large_image_text.as_str()), ("large_url", card.large_image_url.as_str())] {
        if let Some(v) = non_empty(value) {
            assets.insert(key.into(), v.into());
        }
    }
    if let Some(small) = non_empty(small) {
        assets.insert("small_image".into(), small.into());
        if let Some(text) = non_empty(&card.small_image_text) {
            assets.insert("small_text".into(), text.into());
        }
    }
    let mut activity = serde_json::Map::new();
    activity.insert("type".into(), 0.into());
    activity.insert("details".into(), card.details.clone().into());
    if let Some(state) = non_empty(&card.state) {
        activity.insert("state".into(), state.into());
    }
    if let Some(url) = non_empty(&card.details_url) {
        activity.insert("details_url".into(), url.into());
    }
    activity.insert("status_display_type".into(), status_display_type(card.status_display).into());
    if let Some(start) = since {
        activity.insert("timestamps".into(), json!({ "start": start }));
    }
    activity.insert("assets".into(), Value::Object(assets));
    activity.insert("buttons".into(), BUTTONS.iter().map(|(label, url)| json!({ "label": label, "url": url })).collect());
    Value::Object(activity)
}

#[derive(Default)]
struct State {
    enabled: bool,
    in_launcher: bool,
    options: DiscordPresenceOptions,
    application_id: String,
    player_ign: String,
    player_account_id: Option<i64>,
    launcher_visible: bool,
    /// Once the user has shown the window, the launcher card stays through a tray hide. A tray
    /// autostart that was never shown never broadcasts.
    launcher_ever_shown: bool,
    launcher_visible_since: i64,
    client: Option<Ipc>,
    assets: Vec<DiscordAsset>,
    art_resolved: bool,
    art_resolving: bool,
    art_retry_at: Option<Instant>,
    badge: Option<PlayerSeasonBadge>,
    badge_for: String,
    badge_at: Option<Instant>,
    last_signature: String,
}

pub struct DiscordPresence {
    ctx: Weak<AppContext>,
    state: Mutex<State>,
    tailer: Mutex<MatchLogTailer>,
    polling: AtomicBool,
}

fn badge_key(ign: &str, account_id: Option<i64>) -> String {
    format!("{ign}|{}", account_id.map(|i| i.to_string()).unwrap_or_default())
}

fn unix_ms(ticks: i64) -> i64 {
    ticks / 10_000
}

impl DiscordPresence {
    pub fn new(ctx: &Arc<AppContext>) -> Arc<Self> {
        Arc::new(Self {
            ctx: Arc::downgrade(ctx),
            state: Mutex::new(State { launcher_visible_since: unix_ticks_now(), ..Default::default() }),
            tailer: Mutex::new(MatchLogTailer::new(GpgLogReader::for_current_user().serial_log_path(), 256 * 1024)),
            polling: AtomicBool::new(false),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Reads the settings, listens to them and to the presence edges, and starts the tick.
    pub fn start(self: &Arc<Self>) {
        let Some(ctx) = self.ctx.upgrade() else { return };
        self.apply_settings(&ctx.settings.get());
        let me = Arc::downgrade(self);
        ctx.settings.on_changed(move |s| {
            if let Some(me) = me.upgrade() {
                let s = s.clone();
                std::thread::spawn(move || me.apply_settings(&s));
            }
        });
        let me = Arc::downgrade(self);
        ctx.presence.add_presence_handler(Box::new(move |_| {
            if let Some(me) = me.upgrade() {
                // The art may be asked for again: a lookup that failed as the game started would
                // otherwise keep the fallback until the tick after next.
                me.lock().art_retry_at = None;
                std::thread::spawn(move || {
                    me.sync_match_polling();
                    me.update();
                });
            }
        }));
        let (me, stop) = (Arc::downgrade(self), ctx.stopping.clone());
        std::thread::spawn(move || {
            while stop.sleep(TICK) {
                match me.upgrade() {
                    Some(me) => me.update(),
                    None => return,
                }
            }
        });
        self.sync_match_polling();
    }

    /// The window was shown or hidden (AttachLauncherWindow). Call off the UI thread: the first
    /// show of a tray start is what builds the client.
    pub fn launcher_visible(&self, visible: bool) {
        {
            let mut s = self.lock();
            if visible && !s.launcher_visible {
                // A new browsing stint: the elapsed time restarts, tray time does not count.
                s.launcher_visible_since = unix_ticks_now();
                s.launcher_ever_shown = true;
            }
            s.launcher_visible = visible;
        }
        self.update();
    }

    fn apply_settings(&self, settings: &AppSettings) {
        let enabled = {
            let mut s = self.lock();
            s.player_ign = settings.player_ign.clone();
            s.player_account_id = settings.player_account_id;
            s.enabled = settings.discord_presence_enabled;
            s.in_launcher = settings.discord_presence_in_launcher;
            s.options = settings.effective_presence_options();
            let id = settings.discord_application_id.trim().to_string();
            if id != s.application_id {
                // A different application has its own assets.
                s.application_id = id;
                s.art_resolved = false;
                s.art_retry_at = None;
                s.assets.clear();
                s.client = None;
                s.last_signature.clear();
            }
            // A new identity invalidates the badge rather than showing the previous player's rank.
            if s.badge_for != badge_key(&s.player_ign, s.player_account_id) {
                s.badge = None;
                s.badge_at = None;
            }
            if !s.enabled && let Some(client) = s.client.as_mut() {
                client.set_activity(Value::Null);
                s.last_signature.clear();
            }
            s.enabled
        };
        if enabled {
            self.update();
        }
    }

    /// GPG's logcat is read only while the game runs: it says a match started (and where) or ended.
    fn sync_match_polling(self: &Arc<Self>) {
        let Some(ctx) = self.ctx.upgrade() else { return };
        if ctx.presence.current() == GamePresence::InGame {
            if !self.polling.swap(true, Ordering::SeqCst) {
                let (me, stop) = (Arc::downgrade(self), ctx.stopping.clone());
                std::thread::spawn(move || {
                    loop {
                        let Some(me) = me.upgrade() else { return };
                        if !me.polling.load(Ordering::SeqCst) {
                            return;
                        }
                        let enabled = me.lock().enabled;
                        let changed = enabled && me.tailer.lock().unwrap_or_else(|e| e.into_inner()).poll(unix_ticks_now());
                        if changed {
                            me.update();
                        }
                        drop(me);
                        if !stop.sleep(MATCH_POLL) {
                            return;
                        }
                    }
                });
            }
        } else if self.polling.swap(false, Ordering::SeqCst) {
            // Forgets the position: the next run starts from the end of the file.
            self.tailer.lock().unwrap_or_else(|e| e.into_inner()).reset();
        }
    }

    /// The card for now and when its clock starts (unix ms), or none when nothing should show.
    fn build_card(&self, s: &State, ctx: &AppContext) -> Option<(PresenceCard, Option<i64>)> {
        match ctx.presence.current() {
            GamePresence::InGame => {
                let tailer = self.tailer.lock().unwrap_or_else(|e| e.into_inner());
                let state = tailer.state();
                let since = match (state.phase, state.since) {
                    (MatchPhase::InMatch, Some(start)) => start,
                    _ => ctx.presence.in_game_since().unwrap_or_else(unix_ticks_now),
                };
                let card = compose(GamePresence::InGame, s.badge.as_ref(), &s.options, Some(state));
                Some((card, s.options.show_elapsed_time.then(|| unix_ms(since))))
            }
            GamePresence::Starting => Some((compose(GamePresence::Starting, s.badge.as_ref(), &s.options, None), None)),
            GamePresence::NotRunning if s.in_launcher && s.launcher_ever_shown => Some((
                compose(GamePresence::NotRunning, s.badge.as_ref(), &s.options, None),
                s.options.show_elapsed_time.then(|| unix_ms(s.launcher_visible_since)),
            )),
            GamePresence::NotRunning => None,
        }
    }

    fn update(&self) {
        let Some(ctx) = self.ctx.upgrade() else { return };
        let (need_art, need_badge) = {
            let mut s = self.lock();
            if !s.enabled {
                return;
            }
            // Nothing to show and nothing shown: a launcher never opened stays off Discord's pipe.
            let card = self.build_card(&s, &ctx);
            if s.client.is_none() && card.is_none() {
                return;
            }
            if s.client.is_none() {
                if s.application_id.is_empty() || s.application_id.parse::<u64>().is_err() {
                    return;
                }
                match Ipc::connect(&s.application_id) {
                    Some(ipc) => {
                        tracing::info!("Discord rich presence connected (app {})", s.application_id);
                        s.client = Some(ipc);
                        s.last_signature.clear();
                    }
                    None => {
                        tracing::debug!("Discord is not running; presence retries on the next change");
                        return;
                    }
                }
            }
            let need_art = !s.art_resolved && !s.art_resolving && s.art_retry_at.is_none_or(|at| Instant::now() >= at);
            if need_art {
                s.art_resolving = true;
                // An empty or failed answer is asked again a tick later, not by every update.
                s.art_retry_at = Some(Instant::now() + TICK);
            }
            let need_badge = s.badge_at.is_none_or(|at| at.elapsed() > BADGE_LIFETIME);
            if need_badge {
                s.badge_at = Some(Instant::now());
                s.badge_for = badge_key(&s.player_ign, s.player_account_id);
            }

            match card {
                None => {
                    if s.last_signature != "clear" {
                        let cleared = s.client.as_mut().is_some_and(|c| c.set_activity(Value::Null));
                        s.last_signature = if cleared { "clear".into() } else { String::new() };
                        if !cleared {
                            s.client = None;
                        }
                    }
                }
                Some((card, since)) => {
                    let large = discord::pick(&s.assets, PRESENCE_ART_KEY).unwrap_or_else(|| PRESENCE_ART_URL.into());
                    let small = match rank_art::slug_for_tier(card.rank_tier) {
                        Some(slug) => discord::matched(&s.assets, &rank_art::uploaded_key(slug)).unwrap_or_else(|| rank_art::public_url_for_tier(card.rank_tier)),
                        None => String::new(),
                    };
                    // Everything that reaches Discord, the resolved art included.
                    let signature = format!("{large}|{small}|{}|{}", since.map(|s| (s / 1000).to_string()).unwrap_or_default(), card.signature());
                    if signature != s.last_signature {
                        let sent = s.client.as_mut().is_some_and(|c| c.set_activity(activity(&card, &large, &small, since)));
                        if sent {
                            s.last_signature = signature;
                        } else {
                            // Discord went away; the next change connects again and sends the card.
                            s.client = None;
                            s.last_signature.clear();
                        }
                    }
                }
            }
            (need_art.then(|| s.application_id.clone()), need_badge.then(|| (s.player_ign.clone(), s.player_account_id)))
        };
        if let Some(id) = need_art {
            self.resolve_art(&id);
        }
        if let Some((ign, account_id)) = need_badge {
            self.refresh_badge(&ign, account_id);
        }
    }

    fn resolve_art(&self, application_id: &str) {
        let assets = DiscordArtCatalog::new(optima_core::net::shared()).find_assets(application_id);
        let resolved = {
            let mut s = self.lock();
            s.art_resolving = false;
            if assets.is_empty() {
                false
            } else {
                s.assets = assets;
                s.art_resolved = true;
                true
            }
        };
        if resolved {
            tracing::info!("Discord presence art resolved against {} uploaded asset(s)", self.lock().assets.len());
            self.update();
        } else {
            tracing::info!(
                "The Discord application has no art assets uploaded, so the presence card uses the public artwork; upload optima-presence.png in the developer portal to use the app's own mark"
            );
        }
    }

    /// The player's ranked record and rank for the card. A failure keeps what the card had.
    fn refresh_badge(&self, ign: &str, account_id: Option<i64>) {
        if ign.is_empty() && !account_id.is_some_and(|id| id > 0) {
            return;
        }
        let lookup = CopsApiClient::new(optima_core::net::shared()).lookup_player(ign, account_id);
        let badge = match lookup.profile {
            Some(profile) if !optima_core::stats::looks_like_placeholder_profile(&profile) => profile.current_season().map(|season| {
                // Rank and rating only mean something together; a rating of 0 is nothing placed yet.
                let ranked = profile.mmr.is_some_and(|m| m > 0);
                PlayerSeasonBadge {
                    name: profile.name.clone(),
                    ranked_wins: season.ranked.wins,
                    ranked_losses: season.ranked.losses,
                    rank_label: if ranked { rank_ladder::label(profile.rank, profile.mmr) } else { String::new() },
                    rank_tier: if ranked { rank_ladder::resolve(profile.rank, profile.mmr).map(|r| r.tier) } else { None },
                    mmr: if ranked { profile.mmr } else { None },
                }
            }),
            _ => None,
        };
        {
            let mut s = self.lock();
            // A slow answer for the player tracked before a switch is not this player's badge.
            if s.badge_for != badge_key(ign, account_id) {
                return;
            }
            s.badge = badge;
        }
        self.update();
    }

    /// The end of the run: the card goes with Optima.
    pub fn stop(&self) {
        let mut s = self.lock();
        if let Some(client) = s.client.as_mut() {
            client.set_activity(Value::Null);
        }
        s.client = None;
        self.polling.store(false, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card() -> PresenceCard {
        PresenceCard {
            details: "Playing Critical Ops".into(),
            state: "frosty · Gold III".into(),
            details_url: "https://example.com".into(),
            large_image_text: "Optima".into(),
            large_image_url: String::new(),
            small_image_text: "Gold".into(),
            status_display: PresenceStatusDisplay::Details,
            rank_tier: Some(4),
        }
    }

    #[test]
    fn the_activity_carries_the_card_the_art_and_the_buttons() {
        let a = activity(&card(), "optima-presence", "https://art/gold.png", Some(1_763_000_000_000));
        assert_eq!(a["details"], "Playing Critical Ops");
        assert_eq!(a["state"], "frosty · Gold III");
        assert_eq!(a["status_display_type"], 2);
        assert_eq!(a["timestamps"]["start"], 1_763_000_000_000i64);
        assert_eq!(a["assets"]["large_image"], "optima-presence");
        assert_eq!(a["assets"]["small_text"], "Gold");
        assert!(a["assets"].get("large_url").is_none());
        assert_eq!(a["buttons"][0]["label"], "Join Discord");
        assert_eq!(a["buttons"][1]["url"], "https://github.com/inspectsoftware/Optima/releases");
    }

    #[test]
    fn no_rank_art_means_no_small_image_and_no_caption() {
        let a = activity(&card(), "x", "", None);
        assert!(a["assets"].get("small_image").is_none() && a["assets"].get("small_text").is_none());
        assert!(a.get("timestamps").is_none());
    }

    #[test]
    fn a_badge_belongs_to_one_identity() {
        assert_ne!(badge_key("", Some(1)), badge_key("", Some(2)));
        assert_eq!(badge_key("frosty", None), "frosty|");
    }
}
