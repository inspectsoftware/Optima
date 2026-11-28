//! DiscordLinkWindow + SettingsViewModel's LinkDiscord / TestTracker flows.
use std::cell::RefCell;
use std::rc::Rc;

use optima_core::linking::{self, BotLinkClaimResponse, BotLinkClient, BotLinkStatusResponse, tracker_webhook};
use optima_core::models::AppSettings;
use slint::{ComponentHandle, SharedString};

use crate::dialogs;
use crate::pages::settings::model;
use crate::shell::Shell;
use crate::{Dialogs, DiscordLinkDialog, MainWindow};

const DISCORD_INVITE: &str = "https://discord.gg/bGuJ4tvsF7";

#[derive(Default)]
struct LinkSession {
    shell: Option<Rc<Shell>>,
    base_url: String,
    account_id: Option<i64>,
    in_game_name: String,
    webhook: Option<String>,
    device_key: Option<String>,
    claiming: bool,
    result: Option<BotLinkClaimResponse>,
}

thread_local! {
    static LINK: RefCell<LinkSession> = RefCell::default();
}

pub fn install(ui: &MainWindow, shell: &Rc<Shell>) {
    LINK.with(|s| s.borrow_mut().shell = Some(shell.clone()));
    let d = ui.global::<DiscordLinkDialog>();

    let weak = ui.as_weak();
    d.on_code_edited(move |typed| {
        let boxed = model::code_box(&typed);
        if boxed != typed.as_str()
            && let Some(ui) = weak.upgrade()
        {
            ui.global::<DiscordLinkDialog>().set_code(boxed.into());
        }
    });

    let weak = ui.as_weak();
    d.on_open_discord(move || {
        if let Err(e) = optima_win::launchers::shell_execute(DISCORD_INVITE, None)
            && let Some(ui) = weak.upgrade()
        {
            ui.global::<DiscordLinkDialog>().set_status_text(format!("Discord could not be opened: {e}").into());
        }
    });

    d.on_link(claim);
}

fn claim() {
    let args = LINK.with(|s| {
        let mut s = s.borrow_mut();
        let shell = s.shell.clone()?;
        let ui = shell.ui.upgrade()?;
        if s.claiming {
            return None;
        }
        let d = ui.global::<DiscordLinkDialog>();
        let normalized = match model::check_code(&d.get_code()) {
            Ok(c) => c,
            Err(msg) => {
                d.set_status_text(msg.into());
                return None;
            }
        };
        s.claiming = true;
        d.set_claiming(true);
        d.set_link_enabled(false);
        d.set_status_text("Asking OptimaBot…".into());
        Some((shell, s.base_url.clone(), s.account_id, s.in_game_name.clone(), s.webhook.clone(), s.device_key.clone(), normalized))
    });
    let Some((shell, base_url, account_id, ign, webhook, device_key, code)) = args else { return };

    shell.background(
        move |_ctx| BotLinkClient::new(optima_core::net::shared()).claim(&base_url, &code, account_id.unwrap_or(0), &ign, webhook.as_deref(), device_key.as_deref()),
        move |ui, result| {
            let d = ui.global::<DiscordLinkDialog>();
            LINK.with(|s| s.borrow_mut().claiming = false);
            d.set_claiming(false);
            d.set_link_enabled(true);

            if result.ok
                && let Some(ref claim) = result.value
                && claim.ok
            {
                d.set_status_text(claim.message.clone().into());
                LINK.with(|s| s.borrow_mut().result = result.value);
                ui.global::<Dialogs>().invoke_answer(1);
                return;
            }

            let msg = match (result.ok, result.value) {
                (true, Some(answered)) => answered.message,
                _ => result.message,
            };
            d.set_status_text(msg.into());
            d.set_copy_visible(true);
        },
    );
}

/// Starts the full Link Discord workflow from Settings. Returns `Err(msg)` synchronously if the
/// webhook box contains a malformed URL so Settings can highlight it on the save bar.
pub fn start_link(
    shell: &Rc<Shell>,
    bot_url: &str,
    webhook_typed: &str,
    tracked_ign: &str,
    tracked_id: Option<i64>,
    on_linked: impl FnOnce(&MainWindow, String, String, String, String) + Send + 'static,
) -> Result<(), &'static str> {
    let webhook = tracker_webhook::normalize(webhook_typed);
    if !webhook_typed.trim().is_empty() && webhook.is_none() {
        return Err(model::WEBHOOK_TYPO_LINK);
    }

    let base_url = linking::normalize_base_url(bot_url).unwrap_or_else(|| linking::DEFAULT_BASE_URL.into());
    let ign = tracked_ign.to_string();
    let base_bg = base_url.clone();

    shell.background(
        move |ctx| {
            let status: Option<BotLinkStatusResponse> = tracked_id.and_then(|id| {
                let lookup = BotLinkClient::new(optima_core::net::shared()).status(&base_bg, id);
                if lookup.ok { lookup.value } else { None }
            });
            let device_key = ctx.shield.public_key();
            (status, device_key)
        },
        move |_ui, (status, device_key)| {
            let has_device_key = device_key.is_some();
            let open_dialog = move || {
                let base_for_answer = base_url.clone();
                let webhook_for_answer = webhook.clone();
                let device_for_answer = device_key.clone();

                let setup_ign = ign.clone();
                let setup_webhook = webhook.clone();
                let setup_base = base_url.clone();
                let setup_device = device_key.clone();
                let setup_status = status.clone();

                dialogs::show_with(
                    "discord-link",
                    move |ui| {
                        LINK.with(|s| {
                            let mut s = s.borrow_mut();
                            s.base_url = setup_base;
                            s.account_id = tracked_id;
                            s.in_game_name = setup_ign.clone();
                            s.webhook = setup_webhook.clone();
                            s.device_key = setup_device;
                            s.claiming = false;
                            s.result = None;
                        });
                        let d = ui.global::<DiscordLinkDialog>();
                        d.set_code(SharedString::new());
                        d.set_claiming(false);
                        d.set_tracker_text(model::link_tracker_text(setup_webhook.is_some()).into());
                        d.set_identity_text(model::link_identity_text(tracked_id, &setup_ign).into());
                        if let Some(st) = setup_status.filter(|st| st.linked) {
                            let player = st.player_name.as_deref().unwrap_or_default();
                            let tag = st.discord_tag.as_deref().unwrap_or_default();
                            d.set_status_text(model::already_linked_text(player, tag).into());
                            d.set_copy_visible(true);
                            d.set_link_enabled(true);
                        } else if tracked_id.is_none() && setup_ign.is_empty() {
                            d.set_status_text(SharedString::new());
                            d.set_copy_visible(false);
                            d.set_link_enabled(false);
                        } else {
                            d.set_status_text(SharedString::new());
                            d.set_copy_visible(false);
                            d.set_link_enabled(true);
                        }
                    },
                    move |answer| {
                        if answer != 1 {
                            return;
                        }
                        let Some(shell) = crate::shell::get() else { return };
                        let Some(claim) = LINK.with(|s| s.borrow_mut().result.take()) else { return };
                        let tag = claim.discord_tag.clone().unwrap_or_default();
                        let player = claim.player_name.clone().unwrap_or_default();
                        let linked_at = claim.linked_at.clone();
                        let linked_id = claim.account_id;
                        let webhook_str = webhook_for_answer.clone().unwrap_or_default();

                        let base_bg = base_for_answer.clone();
                        let webhook_bg = webhook_str.clone();
                        let tag_bg = tag.clone();
                        let player_bg = player.clone();

                        shell.background(
                            move |ctx| {
                                let after = if device_for_answer.is_some() {
                                    linked_id.map(|id| BotLinkClient::new(optima_core::net::shared()).status(&base_bg, id))
                                } else {
                                    None
                                };
                                let enrolled = matches!(&after, Some(r) if !r.ok || r.value.as_ref().is_some_and(|v| v.protection_ready));
                                if enrolled && let Some(id) = linked_id {
                                    if let Err(e) = ctx.shield.write_link(id, Some(&base_bg)) {
                                        tracing::warn!(error = %e, "Writing shield-link.json failed");
                                    }
                                } else {
                                    ctx.shield.remove_link();
                                }
                                let _ = ctx.settings.update(|s| AppSettings {
                                    discord_bot_url: base_bg.clone(),
                                    discord_bot_webhook_url: webhook_bg.clone(),
                                    discord_bot_link_tag: tag_bg.clone(),
                                    discord_bot_linked_player: player_bg.clone(),
                                    discord_bot_linked_at: linked_at,
                                    discord_bot_link_enrolled: enrolled,
                                    ..s
                                });
                            },
                            move |ui, ()| on_linked(ui, base_for_answer, webhook_str, tag, player),
                        );
                    },
                );
            };

            if has_device_key {
                dialogs::show("protected-play", move |ans| {
                    if ans == 1 {
                        open_dialog();
                    }
                });
            } else {
                open_dialog();
            }
        },
    );
    Ok(())
}

/// Sends a sample tracker report image through OptimaBot to verify the webhook box as typed.
pub fn test_tracker(shell: &Rc<Shell>, bot_url: &str, webhook_typed: &str, on_bar: impl Fn(&MainWindow, &str, &str) + Send + 'static) {
    let Some(ui) = shell.ui.upgrade() else { return };
    let typed = webhook_typed.trim();
    if typed.is_empty() {
        on_bar(&ui, "[ ! ]", model::WEBHOOK_MISSING);
        return;
    }
    let Some(webhook) = tracker_webhook::normalize(typed) else {
        on_bar(&ui, "[ ! ]", model::WEBHOOK_TYPO_TEST);
        return;
    };
    let base_url = linking::normalize_base_url(bot_url).unwrap_or_else(|| linking::DEFAULT_BASE_URL.into());
    on_bar(&ui, "[ … ]", "Sending a sample report to the webhook...");

    shell.background(
        move |_ctx| BotLinkClient::new(optima_core::net::shared()).test_tracker(&base_url, &webhook),
        move |ui, result| match result.value {
            Some(answer) if answer.ok => {
                let text = if answer.message.is_empty() { "Test image sent. Check the channel for the sample report." } else { &answer.message };
                on_bar(ui, "[ OK ]", text);
            }
            Some(answer) if !answer.message.is_empty() => on_bar(ui, "[ ! ]", &answer.message),
            _ => on_bar(ui, "[ ! ]", &result.message),
        },
    );
}
