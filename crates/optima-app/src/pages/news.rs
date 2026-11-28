//! NEWS (Views/NewsView.xaml, ViewModels/NewsViewModel.cs): the official Critical Ops updates
//! feed, scraped from criticalopsgame.com with local caching and live text filtering.
use std::cell::RefCell;
use std::rc::Rc;

use optima_core::news::{CopsNewsEntry, CopsNewsService};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::shell::Shell;
use crate::{MainWindow, NewsCard, NewsState};

fn entry_title(e: &CopsNewsEntry) -> String {
    if e.version.is_empty() { e.name.clone() } else { format!("{} · {}", e.name, e.version) }
}

fn entry_matches(e: &CopsNewsEntry, filter: &str) -> bool {
    if filter.is_empty() {
        return true;
    }
    let title = entry_title(e);
    optima_core::text::contains_ignore_case(&title, filter)
        || e.headlines.iter().any(|h| optima_core::text::contains_ignore_case(h, filter))
}

fn to_card(e: &CopsNewsEntry) -> NewsCard {
    NewsCard {
        title: entry_title(e).into(),
        tag: e.status.to_ascii_uppercase().into(),
        live: e.is_live(),
        headlines: ModelRc::new(VecModel::from(e.headlines.iter().cloned().map(SharedString::from).collect::<Vec<_>>())),
        url: e.notes_url.clone().into(),
    }
}

struct NewsPageState {
    ui: slint::Weak<MainWindow>,
    shell: Rc<Shell>,
    loaded: bool,
    all: Vec<CopsNewsEntry>,
    filter: String,
}

thread_local! {
    static STATE: RefCell<Option<NewsPageState>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut NewsPageState) -> R) -> Option<R> {
    STATE.with(|cell| cell.borrow_mut().as_mut().map(f))
}

fn window() -> Option<MainWindow> {
    STATE.with(|cell| cell.borrow().as_ref().and_then(|p| p.ui.upgrade()))
}

fn state(ui: &MainWindow) -> NewsState<'_> {
    ui.global::<NewsState>()
}

pub fn install(ui: &MainWindow, shell: &Rc<Shell>) {
    STATE.with(|cell| {
        *cell.borrow_mut() = Some(NewsPageState {
            ui: ui.as_weak(),
            shell: shell.clone(),
            loaded: false,
            all: Vec::new(),
            filter: String::new(),
        });
    });

    let g = state(ui);
    g.on_filter_edited(|text| {
        with(|p| p.filter = text.to_string());
        apply_filter();
    });
    g.on_refresh(|| {
        if let Some(ui) = window() {
            state(&ui).set_status("loading feed...".into());
        }
        load_news();
    });
    g.on_open_notes(|url| {
        let _ = optima_win::launchers::shell_execute(&url, None);
    });

    shell.on_page_shown("NEWS", |on_screen| {
        if let Some(ui) = window() {
            state(&ui).set_on_screen(on_screen);
        }
        if on_screen {
            let need = with(|p| {
                if !p.loaded {
                    p.loaded = true;
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
            if need {
                load_news();
            }
        }
    });
}

fn load_news() {
    let Some(shell) = with(|p| {
        p.loaded = true;
        p.shell.clone()
    }) else {
        return;
    };
    shell.background(
        |ctx| CopsNewsService::new(&ctx.paths, optima_core::net::shared()).entries(),
        |ui, entries| {
            let empty = entries.is_empty();
            with(|p| p.all = entries);
            apply_filter();
            state(ui).set_status(
                if empty {
                    "the official updates feed is unreachable right now (and nothing is cached)"
                } else {
                    ""
                }
                .into(),
            );
        },
    );
}

fn apply_filter() {
    let Some(ui) = window() else { return };
    let Some(cards) = with(|p| {
        let q = p.filter.trim();
        p.all.iter().filter(|e| entry_matches(e, q)).map(to_card).collect::<Vec<_>>()
    }) else {
        return;
    };
    state(&ui).set_news(ModelRc::new(VecModel::from(cards)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn news_filter_matches_title_version_or_headline() {
        let e = CopsNewsEntry {
            name: "Update 1.50".into(),
            version: "1.50.0".into(),
            status: "Live".into(),
            headlines: vec!["New clan ranked map".into()],
            notes_url: "https://criticalopsgame.com/news/".into(),
        };
        assert_eq!(entry_title(&e), "Update 1.50 · 1.50.0");
        assert!(entry_matches(&e, ""));
        assert!(entry_matches(&e, "1.50.0"));
        assert!(entry_matches(&e, "CLAN"));
        assert!(!entry_matches(&e, "controller"));
    }
}
