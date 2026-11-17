//! The dialog host: dialogs are overlays in the main window, one on screen at a time and the rest
//! queued behind it (C# stacked modal windows; here a second question waits for the first).
//!
//! A dialog is a view keyed by name (ui/shell/dialog-layer.slint). `show(key, answered)` puts it on
//! screen and calls `answered` with the index the view passed to `Dialogs.answer` (-1 when it was
//! closed with the X or Esc). Before `show`, set the dialog's own global; after the answer, read
//! back whatever else it holds (a ticked box). GlassDialog, the generic question and notice, has
//! `ask`, `confirm` and `notice`; from a worker thread, `ask_blocking` posts it and waits.
//!
//! Opening a dialog brings the main window up first: a question asked from the tray (the exit
//! question, the recovery prompt of a tray start) needs a window to be asked in.
use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::mpsc;

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::{Dialogs, GlassDialog, MainWindow};

#[allow(dead_code, reason = "the pages' half of the shell's API: their agents call it")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Neutral,
    Warning,
    Danger,
}

type Setup = Box<dyn FnOnce(&MainWindow)>;
type Answered = Box<dyn FnOnce(i32)>;

struct Pending {
    key: &'static str,
    setup: Setup,
    answered: Answered,
}

#[derive(Default)]
struct Host {
    ui: Option<slint::Weak<MainWindow>>,
    open: Option<Answered>,
    queue: VecDeque<Pending>,
}

thread_local! {
    static HOST: RefCell<Host> = RefCell::default();
}

/// Wires the host into the window. Once, on the UI thread.
pub fn install(ui: &MainWindow) {
    HOST.with(|h| h.borrow_mut().ui = Some(ui.as_weak()));
    ui.global::<Dialogs>().on_answer(|answer| {
        let answered = HOST.with(|h| h.borrow_mut().open.take());
        // The next one goes up before this answer runs: an answer that asks another question
        // queues behind whatever was already waiting.
        next();
        if let Some(answered) = answered {
            answered(answer);
        }
    });
}

fn next() {
    let (ui, pending) = HOST.with(|h| {
        let mut h = h.borrow_mut();
        let ui = h.ui.as_ref().and_then(|w| w.upgrade());
        let pending = if h.open.is_none() { h.queue.pop_front() } else { None };
        (ui, pending)
    });
    let Some(ui) = ui else { return };
    match pending {
        Some(p) => {
            (p.setup)(&ui);
            HOST.with(|h| h.borrow_mut().open = Some(p.answered));
            ui.global::<Dialogs>().set_open(SharedString::from(p.key));
            crate::shell::bring_up();
        }
        None if HOST.with(|h| h.borrow().open.is_none()) => ui.global::<Dialogs>().set_open(SharedString::new()),
        None => {}
    }
}

/// Puts the dialog `key` on screen (or behind the one that is), running `setup` on the window
/// just before it shows. UI thread only.
pub fn show_with(key: &'static str, setup: impl FnOnce(&MainWindow) + 'static, answered: impl FnOnce(i32) + 'static) {
    HOST.with(|h| h.borrow_mut().queue.push_back(Pending { key, setup: Box::new(setup), answered: Box::new(answered) }));
    next();
}

pub fn show(key: &'static str, answered: impl FnOnce(i32) + 'static) {
    show_with(key, |_| {}, answered);
}

/// The dialog on screen, if any.
#[allow(dead_code, reason = "the pages' half of the shell's API: their agents call it")]
pub fn is_open() -> bool {
    HOST.with(|h| h.borrow().open.is_some())
}

/// GlassDialog.Ask: a heading, a paragraph and buttons; the answer is the button's index (-1:
/// closed). The last button is the default, the first of several the cancel.
pub fn ask(heading: &str, body: &str, tone: Tone, buttons: &[&str], answered: impl FnOnce(i32) + 'static) {
    let (heading, body) = (SharedString::from(heading), SharedString::from(body));
    let buttons: Vec<SharedString> = buttons.iter().map(|b| SharedString::from(*b)).collect();
    show_with(
        "glass",
        move |ui| {
            let g = ui.global::<GlassDialog>();
            g.set_heading(heading);
            g.set_body(body);
            g.set_kicker(kicker(tone).into());
            g.set_tone(match tone {
                Tone::Neutral => 0,
                Tone::Warning => 1,
                Tone::Danger => 2,
            });
            g.set_buttons(ModelRc::new(VecModel::from(buttons)));
        },
        answered,
    );
}

pub fn kicker(tone: Tone) -> &'static str {
    match tone {
        Tone::Warning => "OPTIMA · ATTENTION",
        Tone::Danger => "OPTIMA · CONFIRM",
        Tone::Neutral => "OPTIMA",
    }
}

/// GlassDialog.Confirm: true when the second button was chosen.
#[allow(dead_code, reason = "the pages' half of the shell's API: their agents call it")]
pub fn confirm(heading: &str, body: &str, cancel: &str, confirm: &str, tone: Tone, answered: impl FnOnce(bool) + 'static) {
    ask(heading, body, tone, &[cancel, confirm], move |answer| answered(answer == 1));
}

/// GlassDialog.Notice: one OK.
pub fn notice(heading: &str, body: &str, tone: Tone) {
    ask(heading, body, tone, &["OK"], |_| {});
}

/// `ask` from a worker thread: posts the dialog and waits for its answer (-1 when the app went
/// away first). Never from the UI thread, which would wait on itself.
pub fn ask_blocking(heading: &str, body: &str, tone: Tone, buttons: &[&str]) -> i32 {
    let (tx, rx) = mpsc::channel();
    let (heading, body) = (heading.to_string(), body.to_string());
    let buttons: Vec<String> = buttons.iter().map(|b| b.to_string()).collect();
    let posted = slint::invoke_from_event_loop(move || {
        let names: Vec<&str> = buttons.iter().map(String::as_str).collect();
        ask(&heading, &body, tone, &names, move |answer| {
            let _ = tx.send(answer);
        });
    });
    if posted.is_err() {
        return -1;
    }
    rx.recv().unwrap_or(-1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_kicker_says_the_tone() {
        assert_eq!(kicker(Tone::Neutral), "OPTIMA");
        assert_eq!(kicker(Tone::Warning), "OPTIMA · ATTENTION");
        assert_eq!(kicker(Tone::Danger), "OPTIMA · CONFIRM");
    }
}
