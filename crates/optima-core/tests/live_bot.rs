use optima_core::error::Guid;
use optima_core::linking::{BotLinkClient, DEFAULT_BASE_URL};
use optima_core::net;

fn client() -> BotLinkClient<'static> {
    BotLinkClient::new(net::shared())
}

#[test]
#[ignore = "calls the live OptimaBot; run with --ignored"]
fn the_live_bot_counts_this_instance_online() {
    let answer = client().ping_online(DEFAULT_BASE_URL, Guid(0x0971_0000_0000_4000_8000_0000_0000_0001));
    assert!(answer.ok, "{}", answer.message);
    assert!(answer.value.unwrap().online >= 1);
}

#[test]
#[ignore = "calls the live OptimaBot; run with --ignored"]
fn the_live_bot_reports_an_unknown_account_as_unlinked() {
    let answer = client().status(DEFAULT_BASE_URL, 1);
    assert!(answer.ok, "{}", answer.message);
    assert!(!answer.value.unwrap().linked);
}

#[test]
#[ignore = "calls the live OptimaBot; run with --ignored"]
fn the_live_bot_refuses_a_spent_code_with_a_message() {
    let answer = client().claim(DEFAULT_BASE_URL, "OPT-ZZZZZ", 1, "live-test", None, None);
    assert!(answer.ok, "{}", answer.message);
    let claim = answer.value.unwrap();
    assert!(!claim.ok);
    assert!(!claim.message.is_empty());
}

#[test]
#[ignore = "calls the live OptimaBot; run with --ignored"]
fn the_live_bot_reports_a_dead_tracker_webhook() {
    let answer = client().test_tracker(DEFAULT_BASE_URL, "https://discord.com/api/webhooks/1/t");
    assert!(answer.ok, "{}", answer.message);
    let test = answer.value.unwrap();
    assert!(!test.ok);
    assert!(!test.message.is_empty());
}
