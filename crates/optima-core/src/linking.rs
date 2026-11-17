//! The desktop app's side of the OptimaBot link API (BotLinkClient.cs, BotLinkContracts.cs).
//!
//! Linking is deliberately not OAuth: the user runs `/link` in Discord, the bot mints a short-lived
//! single-use code and DMs it back, and the app redeems that code with the Critical Ops account id it
//! already knows. The bot is the only party that ever sees both identities. The JSON shapes are the
//! bot's contract: camelCase, and a request leaves out what it does not carry.

use std::net::IpAddr;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use ureq::http::{Request, Uri};

use crate::error::Guid;
use crate::json::{self, Stamp};
use crate::net::{self, Transport};
use crate::text;

/// Where Optima's community bot answers. Settings is prefilled with it, so linking works without
/// anyone typing an address; a self-hosted bot's address replaces it there.
pub const DEFAULT_BASE_URL: &str = crate::models::DEFAULT_BOT_URL;
const TIMEOUT: Duration = Duration::from_secs(15);

/// What the app sends when it claims a link code. The code is the proof: minted inside Discord for
/// one user, single use and expiring, so the app never holds a Discord credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BotLinkClaimRequest {
    pub code: String,
    pub account_id: i64,
    pub in_game_name: String,
    pub client_version: String,
    /// The tracker webhook the app copied out of Discord, for match and rank posts after linking.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub webhook_url: Option<String>,
    /// This PC's protected play key (base64 SubjectPublicKeyInfo, ECDSA P-256), as Optima Shield
    /// prints it. The code proves the Discord identity, so this is the one moment a key can be bound.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_public_key: Option<String>,
}

/// The bot's answer to a claim: whether the link was written, and what to tell the user.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BotLinkClaimResponse {
    pub ok: bool,
    pub message: String,
    pub discord_tag: Option<String>,
    pub player_name: Option<String>,
    pub account_id: Option<i64>,
    pub linked_at: Option<Stamp>,
}

/// Whether an account is linked, and to whom.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BotLinkStatusResponse {
    pub linked: bool,
    pub discord_tag: Option<String>,
    pub player_name: Option<String>,
    pub account_id: Option<i64>,
    pub linked_at: Option<Stamp>,
    /// Whether the link carries a device key, so Settings can say when a relink is needed.
    pub protection_ready: bool,
}

/// The tracker test: the bot draws a sample report and delivers it to this webhook.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BotTrackerTestRequest {
    pub webhook_url: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BotTrackerTestResponse {
    pub ok: bool,
    pub message: String,
}

/// The once-a-minute ping for the online counter. The id is made up at start and never saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BotOnlinePing {
    pub instance_id: Guid,
}

/// How many copies of Optima pinged the bot in the last few minutes, the asking one included.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BotOnlineResponse {
    pub online: i32,
}

/// Outcome of one call against the bot, so the UI can say what happened rather than fail silently.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotLinkCallResult<T> {
    pub ok: bool,
    pub value: Option<T>,
    pub message: String,
}

impl<T> BotLinkCallResult<T> {
    pub fn fail(message: impl Into<String>) -> Self {
        Self { ok: false, value: None, message: message.into() }
    }

    pub fn success(value: T, message: impl Into<String>) -> Self {
        Self { ok: true, value: Some(value), message: message.into() }
    }
}

const NOT_A_URL: &str = "The OptimaBot address in config.json does not look like a URL.";
const TOO_SLOW: &str = "OptimaBot did not answer in time. Try again in a moment.";

pub struct BotLinkClient<'a> {
    http: &'a dyn Transport,
}

impl<'a> BotLinkClient<'a> {
    /// Production passes `net::shared()`.
    pub fn new(http: &'a dyn Transport) -> Self {
        Self { http }
    }

    /// Redeems a link code with this machine's player identity. The webhook, when there is one, is
    /// where the bot posts that account's matches and rank changes afterwards.
    pub fn claim(
        &self,
        base_url: &str,
        code: &str,
        account_id: i64,
        in_game_name: &str,
        webhook_url: Option<&str>,
        device_public_key: Option<&str>,
    ) -> BotLinkCallResult<BotLinkClaimResponse> {
        let body = BotLinkClaimRequest {
            code: code.into(),
            account_id,
            in_game_name: in_game_name.into(),
            client_version: crate::updates::current_version().three(),
            webhook_url: webhook_url.map(String::from),
            device_public_key: device_public_key.map(String::from),
        };
        self.post(base_url, "v1/link/claim", &body)
    }

    /// Asks the bot to send a sample tracker report to this webhook: the same path a real match post
    /// takes, rather than proving only that the URL exists.
    pub fn test_tracker(&self, base_url: &str, webhook_url: &str) -> BotLinkCallResult<BotTrackerTestResponse> {
        self.post(base_url, "v1/tracker/test", &BotTrackerTestRequest { webhook_url: webhook_url.into() })
    }

    /// Tells the bot this run of Optima is open and reads back how many are.
    pub fn ping_online(&self, base_url: &str, instance_id: Guid) -> BotLinkCallResult<BotOnlineResponse> {
        self.post(base_url, "v1/online", &BotOnlinePing { instance_id })
    }

    /// Asks the bot who, if anyone, this Critical Ops account is linked to.
    pub fn status(&self, base_url: &str, account_id: i64) -> BotLinkCallResult<BotLinkStatusResponse> {
        let Some(request) = build_url(base_url, &format!("v1/link/status?accountId={account_id}")).and_then(|u| net::get(&u)) else {
            return BotLinkCallResult::fail(NOT_A_URL);
        };
        self.call(base_url, request)
    }

    fn post<B: Serialize, T: DeserializeOwned>(&self, base_url: &str, relative: &str, body: &B) -> BotLinkCallResult<T> {
        let request = build_url(base_url, relative)
            .and_then(|url| Request::post(url).header("Content-Type", "application/json; charset=utf-8").body(json::to_compact(body)).ok());
        match request {
            Some(request) => self.call(base_url, request),
            None => BotLinkCallResult::fail(NOT_A_URL),
        }
    }

    fn call<T: DeserializeOwned>(&self, base_url: &str, request: Request<Vec<u8>>) -> BotLinkCallResult<T> {
        let answer = self.http.send(request, TIMEOUT).and_then(|mut response| {
            let text = response.body_mut().read_to_string()?;
            Ok((response.status().as_u16(), text))
        });
        let (status, body) = match answer {
            Ok(answer) => answer,
            Err(e) if net::is_timeout(&e) => return BotLinkCallResult::fail(TOO_SLOW),
            Err(e) => {
                tracing::debug!("Bot link call failed: {e}");
                return BotLinkCallResult::fail(unreachable(base_url));
            }
        };
        // The bot answers 4xx with the same JSON body as a success, so the message it wrote for the
        // user is what the UI shows; only a body that is not a payload at all falls back to the code.
        // A reverse proxy, a captive portal or a crash page answers HTML; an empty body is not JSON
        // either. Neither is a reason to fail louder than that sentence.
        match read_payload(&body) {
            Some(payload) => BotLinkCallResult::success(payload, ""),
            None if status == 404 => BotLinkCallResult::fail("OptimaBot did not recognise the request. It may be updating; try again in a minute."),
            None => BotLinkCallResult::fail(format!("OptimaBot answered HTTP {status} with no detail.")),
        }
    }
}

/// The payload, read with property names in any case as .NET read them; none when it is not one.
// shortcut: only the first letter's case is folded (camelCase and PascalCase), not every letter. Fold fully if a bot ever answers otherwise.
fn read_payload<T: DeserializeOwned>(body: &str) -> Option<T> {
    let serde_json::Value::Object(fields) = serde_json::from_str(body).ok()? else { return None };
    let folded = fields
        .into_iter()
        .map(|(key, value)| {
            let mut chars = key.chars();
            let first = chars.next().map(|c| c.to_lowercase().collect::<String>()).unwrap_or_default();
            (first + chars.as_str(), value)
        })
        .collect();
    serde_json::from_value(serde_json::Value::Object(folded)).ok()
}

/// What the user typed for the bot's address as a base URL, or none when it cannot be one. A bare
/// host or "host:port" is taken as plain http, which is what a self-hosted bot on the same machine
/// or LAN answers on.
pub fn normalize_base_url(typed: &str) -> Option<String> {
    if typed.trim().is_empty() {
        return None;
    }
    let mut value = typed.trim().trim_end_matches('/').to_string();
    if !value.contains("://") {
        value = format!("http://{value}");
    }
    let uri = value.parse::<Uri>().ok()?;
    let web = uri.scheme_str().is_some_and(|s| s.eq_ignore_ascii_case("http") || s.eq_ignore_ascii_case("https"));
    (web && uri.host().is_some_and(|h| !h.is_empty())).then_some(value)
}

fn build_url(base_url: &str, relative: &str) -> Option<String> {
    normalize_base_url(base_url).map(|root| format!("{root}/{relative}"))
}

fn unreachable(base_url: &str) -> String {
    if is_on_this_machine(base_url) {
        format!("Nothing answered at {base_url}. Is OptimaBot running, and is that address right? If you use the community bot instead, its address is {DEFAULT_BASE_URL}.")
    } else {
        format!("Nothing answered at {base_url}. Is OptimaBot running, and is that address right?")
    }
}

/// Whether the address points at this machine. A claim that cannot reach a loopback address is a
/// self-hoster whose bot is not running or a copy of the app still carrying the old local default,
/// and only the second wants the community bot's address named.
fn is_on_this_machine(base_url: &str) -> bool {
    let address = normalize_base_url(base_url).unwrap_or_else(|| base_url.to_string());
    let Ok(uri) = address.parse::<Uri>() else { return false };
    let Some(host) = uri.host() else { return false };
    host.eq_ignore_ascii_case("localhost") || host.trim_matches(['[', ']']).parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// The link code's shape, shared with the bot that mints codes. The alphabet leaves out I, O, 0 and
/// 1: a code is read off a Discord message and typed by hand.
pub mod link_code {
    pub const PREFIX: &str = "OPT-";
    /// Characters a code body may use (Crockford-style: no I, O, 0 or 1).
    pub const ALPHABET: &str = "ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    /// The shortest code body, what the bot mints unless told otherwise.
    pub const BODY_LENGTH: usize = 5;
    /// The longest code body. Five characters are 33 million codes, which a caller with many
    /// addresses can search; eight are a trillion. Both are read, so the bot can move to the longer one.
    pub const MAX_BODY_LENGTH: usize = 8;

    /// What the user typed in the canonical uppercase form, or none when it cannot be a code. Dashes,
    /// spaces and underscores are ignored, so "opt 7f3kq" and "OPT-7F3KQ" are the same code.
    pub fn normalize(typed: &str) -> Option<String> {
        let compact: String = typed.trim().to_uppercase().chars().filter(|c| !matches!(c, '-' | ' ' | '_')).collect();
        // The prefix is dropped when it is there, which is unambiguous: O cannot appear in a code
        // body, so nothing that is only a body can look like a prefixed code. Users type both.
        let body = compact.strip_prefix("OPT").unwrap_or(&compact);
        let length = body.chars().count();
        ((BODY_LENGTH..=MAX_BODY_LENGTH).contains(&length) && body.chars().all(|c| ALPHABET.contains(c))).then(|| format!("{PREFIX}{body}"))
    }
}

/// The shape of a Discord webhook URL, shared with the bot so the two never disagree about what a
/// tracker webhook is.
pub mod tracker_webhook {
    use super::{Uri, text};

    /// The hosts a Discord webhook URL can live on, legacy discordapp.com included.
    const HOSTS: [&str; 4] = ["discord.com", "discordapp.com", "canary.discord.com", "ptb.discord.com"];

    /// A typed URL trimmed into the form the bot stores, or none when it cannot be a Discord webhook.
    /// Empty is none too: no webhook means linking without tracking, which is allowed.
    pub fn normalize(typed: &str) -> Option<String> {
        if typed.trim().is_empty() {
            return None;
        }
        let value = typed.trim().trim_end_matches('/');
        let uri = value.parse::<Uri>().ok()?;
        let https = uri.scheme_str().is_some_and(|s| s.eq_ignore_ascii_case("https"));
        if !https || !uri.host().is_some_and(|h| HOSTS.iter().any(|known| text::eq_ignore_case(known, h))) {
            return None;
        }
        // A webhook path is an id and a token, both non-empty; anything else is a 404 in waiting.
        let rest = uri.path().strip_prefix("/api/webhooks/")?;
        (rest.split('/').filter(|p| !p.is_empty()).count() >= 2).then(|| value.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::tests::Fake;

    const LINKED_JSON: &str = r#"{"ok":true,"message":"Linked.","discordTag":"woozy","playerName":"woozy","accountId":246001782}"#;
    const REFUSED_JSON: &str = r#"{"ok":false,"message":"That code has expired. Run /link again for a new one."}"#;
    const WEBHOOK: &str = "https://discord.com/api/webhooks/123456789012345678/tracker-token";

    #[test]
    fn an_address_that_cannot_be_a_bot_is_rejected() {
        for typed in ["", "   ", "ftp://bot.example", "not a url"] {
            assert_eq!(normalize_base_url(typed), None, "{typed:?}");
        }
    }

    #[test]
    fn a_bare_host_is_assumed_to_speak_plain_http() {
        for (typed, expected) in [
            ("127.0.0.1:5099", "http://127.0.0.1:5099"),
            ("bot.example", "http://bot.example"),
            ("https://bot.example/", "https://bot.example"),
            ("  http://192.168.0.4:5099/  ", "http://192.168.0.4:5099"),
        ] {
            assert_eq!(normalize_base_url(typed).as_deref(), Some(expected), "{typed:?}");
        }
    }

    #[test]
    fn a_claim_puts_the_whole_contract_on_the_wire() {
        let fake = Fake::answering(200, LINKED_JSON);
        let result = BotLinkClient::new(&fake).claim("http://127.0.0.1:5099/", "OPT-7F3KQ", 246001782, "woozy", Some(WEBHOOK), None);

        assert_eq!(fake.last_url().unwrap(), "http://127.0.0.1:5099/v1/link/claim");
        let body = fake.last_body().unwrap();
        assert!(body.contains(r#""code":"OPT-7F3KQ""#), "{body}");
        assert!(body.contains(r#""accountId":246001782"#));
        assert!(body.contains(r#""inGameName":"woozy""#));
        // The tracker webhook travels with the claim: the bot cannot watch anything until it has it.
        assert!(body.contains(&format!(r#""webhookUrl":"{WEBHOOK}""#)), "{body}");
        // The bot records which client version asked, so it has to carry a real version.
        assert!(regex::Regex::new(r#""clientVersion":"[0-9]+\.[0-9]+\.[0-9]+""#).unwrap().is_match(&body));

        assert!(result.ok);
        let value = result.value.unwrap();
        assert!(value.ok);
        assert_eq!((value.discord_tag.as_deref(), value.account_id), (Some("woozy"), Some(246001782)));
    }

    #[test]
    fn a_claim_without_a_tracker_webhook_leaves_it_off_the_wire() {
        // Linking without tracking is the default, and the bot's request shape has to stay compatible
        // with an app that never sets the field.
        let fake = Fake::answering(200, LINKED_JSON);
        BotLinkClient::new(&fake).claim("http://127.0.0.1:5099", "OPT-7F3KQ", 246001782, "woozy", None, None);
        assert!(!fake.last_body().unwrap().contains("webhookUrl"));
    }

    #[test]
    fn a_refused_claim_arrives_as_a_payload_the_ui_can_show() {
        // The bot answers a refused code with 200 and ok:false: the two "ok" flags mean different things.
        let fake = Fake::answering(200, REFUSED_JSON);
        let result = BotLinkClient::new(&fake).claim("http://127.0.0.1:5099", "OPT-ZZZZZ", 246001782, "woozy", None, None);
        assert!(result.ok);
        let value = result.value.unwrap();
        assert!(!value.ok);
        assert_eq!(value.message, "That code has expired. Run /link again for a new one.");
    }

    #[test]
    fn a_tracker_test_names_the_webhook_and_reads_the_bots_answer() {
        let fake = Fake::answering(200, r#"{"ok":true,"message":"Test image sent."}"#);
        let result = BotLinkClient::new(&fake).test_tracker("https://bot.example", WEBHOOK);

        assert_eq!(fake.last_url().unwrap(), "https://bot.example/v1/tracker/test");
        assert!(fake.last_body().unwrap().contains(&format!(r#""webhookUrl":"{WEBHOOK}""#)));
        assert!(result.ok);
        let value = result.value.unwrap();
        assert!(value.ok);
        assert_eq!(value.message, "Test image sent.");
    }

    #[test]
    fn a_refused_tracker_test_arrives_as_a_payload_the_ui_can_show() {
        let fake = Fake::answering(200, r#"{"ok":false,"message":"That does not look like a Discord webhook URL."}"#);
        let result = BotLinkClient::new(&fake).test_tracker("http://127.0.0.1:5099", "not-a-webhook");
        assert!(result.ok);
        let value = result.value.unwrap();
        assert!(!value.ok);
        assert!(value.message.contains("Discord webhook URL"));
    }

    #[test]
    fn the_status_call_names_the_account_it_asks_about() {
        let fake = Fake::answering(200, r#"{"linked":true,"discordTag":"woozy","playerName":"woozy","accountId":246001782}"#);
        let result = BotLinkClient::new(&fake).status("https://bot.example", 246001782);

        assert_eq!(fake.last_url().unwrap(), "https://bot.example/v1/link/status?accountId=246001782");
        assert!(result.ok);
        let value = result.value.unwrap();
        assert!(value.linked);
        assert_eq!(value.player_name.as_deref(), Some("woozy"));
    }

    #[test]
    fn an_unlinked_account_is_an_answer_not_a_failure() {
        let fake = Fake::answering(200, r#"{"linked":false}"#);
        let result = BotLinkClient::new(&fake).status("http://127.0.0.1:5099", 246001782);
        assert!(result.ok);
        assert!(!result.value.unwrap().linked);
    }

    #[test]
    fn a_nothing_there_address_is_worded_for_the_user() {
        // The bot is not running yet, or the address in Settings is stale: the message says both.
        let fake = Fake::always_throws();
        let client = BotLinkClient::new(&fake);
        let claim = client.claim("http://127.0.0.1:5099", "OPT-7F3KQ", 246001782, "woozy", None, None);
        let status = client.status("http://127.0.0.1:5099", 246001782);

        assert!(!claim.ok);
        assert!(claim.message.contains("Nothing answered at http://127.0.0.1:5099"));
        assert!(!status.ok);
        assert!(status.message.contains("Nothing answered at http://127.0.0.1:5099"));
        // A dead local address is the one case where naming the community bot helps.
        assert!(claim.message.contains(DEFAULT_BASE_URL));
    }

    #[test]
    fn an_unreachable_host_is_not_told_about_the_community_bot() {
        let fake = Fake::always_throws();
        let claim = BotLinkClient::new(&fake).claim("https://bot.example", "OPT-7F3KQ", 246001782, "woozy", None, None);
        assert!(!claim.ok);
        assert!(claim.message.contains("Nothing answered at https://bot.example"));
        assert!(!claim.message.contains(DEFAULT_BASE_URL));
    }

    #[test]
    fn a_slow_bot_is_worded_as_slow() {
        let fake = Fake::new(|_| Err(ureq::Error::Io(std::io::Error::from(std::io::ErrorKind::TimedOut))));
        let status = BotLinkClient::new(&fake).status("https://bot.example", 1);
        assert_eq!(status.message, TOO_SLOW);
    }

    #[test]
    fn an_address_that_is_not_optima_bot_is_worded_for_the_user() {
        // A reverse proxy, a captive portal or a typo answers HTML with a status code.
        let fake = Fake::answering(404, "<html><body>404 Not Found</body></html>");
        let result = BotLinkClient::new(&fake).status("https://example.com", 246001782);
        assert!(!result.ok);
        assert!(result.message.contains("did not recognise the request"));
    }

    #[test]
    fn an_empty_answer_still_says_what_the_status_was() {
        let fake = Fake::answering(500, "");
        let result = BotLinkClient::new(&fake).claim("http://127.0.0.1:5099", "OPT-7F3KQ", 246001782, "woozy", None, None);
        assert!(!result.ok);
        assert!(result.message.contains("HTTP 500"));
    }

    #[test]
    fn a_claim_carries_the_device_key_when_there_is_one() {
        let fake = Fake::answering(200, LINKED_JSON);
        BotLinkClient::new(&fake).claim("http://127.0.0.1:5099", "OPT-7F3KQ", 246001782, "woozy", None, Some("a2V5"));
        assert!(fake.last_body().unwrap().contains(r#""devicePublicKey":"a2V5""#));
    }

    #[test]
    fn the_online_ping_sends_the_instance_id() {
        let fake = Fake::answering(200, r#"{"Online":3}"#);
        let id = Guid::parse("8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c").unwrap();
        let result = BotLinkClient::new(&fake).ping_online("https://bot.example", id);
        assert_eq!(fake.last_body().unwrap(), r#"{"instanceId":"8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c"}"#);
        // .NET read property names in any case.
        assert_eq!(result.value.unwrap().online, 3);
    }

    // LinkCodeTests
    #[test]
    fn a_code_is_five_to_eight_characters_of_the_alphabet() {
        for (typed, expected) in [
            ("OPT-7F3KQ", Some("OPT-7F3KQ")),
            ("opt 7f3kq", Some("OPT-7F3KQ")),
            ("7F3KQ", Some("OPT-7F3KQ")),
            // The bot can mint longer codes; an app that refused them could not link once it does.
            ("OPT-7F3KQ2AB", Some("OPT-7F3KQ2AB")),
            ("OPT-7F3K", None),
            ("OPT-7F3KQ2ABC", None),
            ("OPT-7F3K0", None),
            ("", None),
        ] {
            assert_eq!(link_code::normalize(typed).as_deref(), expected, "{typed:?}");
        }
    }

    #[test]
    fn the_helper_is_asked_to_start_the_module_by_name() {
        use crate::ipc::{IpcCommand, IpcRequest};
        let request = IpcRequest::new(IpcCommand::LaunchShield).arg("mode", "play");
        let json = String::from_utf8(crate::json::to_compact(&request)).unwrap();
        assert!(json.contains(r#""command":"LaunchShield""#), "{json}");
        let back: IpcRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(back.command, IpcCommand::LaunchShield);
    }

    #[test]
    fn a_tracker_webhook_is_a_discord_webhook_with_an_id_and_a_token() {
        assert_eq!(tracker_webhook::normalize(&format!(" {WEBHOOK}/ ")).as_deref(), Some(WEBHOOK));
        assert!(tracker_webhook::normalize("https://PTB.discord.com/api/webhooks/1/t").is_some());
        for typed in ["", "http://discord.com/api/webhooks/1/t", "https://example.com/api/webhooks/1/t", "https://discord.com/api/webhooks/1", "https://discord.com/x/1/t"] {
            assert_eq!(tracker_webhook::normalize(typed), None, "{typed:?}");
        }
    }
}
