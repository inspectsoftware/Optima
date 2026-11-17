//! ToastService.cs: notices over the page, whatever page is open. Optima does things by itself, and
//! a repair nobody was told about is indistinguishable from a program acting on its own: every one
//! is said here, and the ones that interrupt are said before they run, with time to stop them.
//!
//! `show` and `confirm_countdown` may be called from any thread; the list lives on the UI thread.
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use optima_core::error::Cancel;
use optima_core::health::{RepairAttempt, RepairOutcome};
use optima_core::models::error_catalog;
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};

use crate::{MainWindow, Toast, Toasts};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Ok,
    Info,
    Warn,
}

const LIFETIME: Duration = Duration::from_secs(8);
/// More than this at once is a wall, not a notice; the oldest go first.
const MAX_VISIBLE: usize = 3;

type Action = Box<dyn FnOnce() + Send>;

struct Entry {
    id: i32,
    action: Option<Action>,
    /// A countdown's answer and its clock.
    answer: Option<mpsc::Sender<bool>>,
    timer: Rc<Timer>,
}

#[derive(Default)]
struct State {
    model: Option<Rc<VecModel<Toast>>>,
    entries: Vec<Entry>,
    next_id: i32,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

/// Gives the toasts their place in the window. Once, on the UI thread.
pub fn install(ui: &MainWindow) {
    let model = Rc::new(VecModel::<Toast>::default());
    ui.global::<Toasts>().set_items(ModelRc::from(model.clone()));
    ui.global::<Toasts>().on_act(|id| {
        if let Some(entry) = remove(id) {
            if let Some(answer) = entry.answer {
                let _ = answer.send(false);
            } else if let Some(action) = entry.action {
                action();
            }
        }
    });
    ui.global::<Toasts>().on_dismiss(|id| {
        if let Some(entry) = remove(id)
            && let Some(answer) = entry.answer
        {
            let _ = answer.send(false);
        }
    });
    STATE.with(|s| s.borrow_mut().model = Some(model));
}

fn remove(id: i32) -> Option<Entry> {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        let at = s.entries.iter().position(|e| e.id == id)?;
        let entry = s.entries.remove(at);
        entry.timer.stop();
        // Kept to the next turn of the loop: this may be the timer's own callback.
        let timer = entry.timer.clone();
        Timer::single_shot(Duration::ZERO, move || drop(timer));
        if let Some(model) = &s.model
            && let Some(row) = (0..model.row_count()).find(|i| model.row_data(*i).is_some_and(|t| t.id == id))
        {
            model.remove(row);
        }
        Some(entry)
    })
}

fn add(title: &str, text: &str, kind: ToastKind, label: &str, action: Option<Action>, answer: Option<mpsc::Sender<bool>>) -> Option<(i32, Rc<Timer>)> {
    let (id, timer, dropped) = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let model = s.model.clone()?;
        s.next_id += 1;
        let id = s.next_id;
        let timer = Rc::new(Timer::default());
        model.push(Toast {
            id,
            title: title.into(),
            text: text.into(),
            kind: match kind {
                ToastKind::Ok => 0,
                ToastKind::Info => 1,
                ToastKind::Warn => 2,
            },
            action: label.into(),
        });
        s.entries.push(Entry { id, action, answer, timer: timer.clone() });
        let dropped: Vec<i32> = s.entries.iter().take(s.entries.len().saturating_sub(MAX_VISIBLE)).map(|e| e.id).collect();
        Some((id, timer, dropped))
    })?;
    for old in dropped {
        // An answer nobody can give any more is a no.
        if let Some(entry) = remove(old)
            && let Some(answer) = entry.answer
        {
            let _ = answer.send(false);
        }
    }
    Some((id, timer))
}

/// A notice that goes away by itself after a few seconds. `action` is the one thing it lets the
/// player do (its label and what it runs, on the UI thread). Safe to call from any thread.
pub fn show(title: &str, text: &str, kind: ToastKind, action: Option<(&str, Action)>) {
    let (title, text) = (title.to_string(), text.to_string());
    let (label, action) = match action {
        Some((label, run)) => (label.to_string(), Some(run)),
        None => (String::new(), None),
    };
    let _ = slint::invoke_from_event_loop(move || {
        if let Some((id, timer)) = add(&title, &text, kind, &label, action, None) {
            timer.start(TimerMode::SingleShot, LIFETIME, move || {
                remove(id);
            });
        }
    });
}

/// Says what is about to happen and waits: true when the time ran out with nobody objecting, false
/// when the player pressed cancel (or `cancel` was set). With no window to say it in, nobody can
/// object, so the answer is no. Blocks: call from a worker, never the UI thread.
pub fn confirm_countdown(title: &str, text: &str, delay: Duration, cancel: &Cancel) -> bool {
    let (tx, rx) = mpsc::channel::<bool>();
    let (title, text) = (title.to_string(), text.to_string());
    let seconds = delay.as_secs().max(1) as i32;
    let (id_tx, id_rx) = mpsc::channel::<i32>();
    let posted = slint::invoke_from_event_loop(move || {
        let label = format!("cancel ({seconds})");
        let Some((id, timer)) = add(&title, &text, ToastKind::Warn, &label, None, Some(tx.clone())) else {
            let _ = tx.send(false);
            return;
        };
        let _ = id_tx.send(id);
        let remaining = std::cell::Cell::new(seconds);
        timer.start(TimerMode::Repeated, Duration::from_secs(1), move || {
            remaining.set(remaining.get() - 1);
            if remaining.get() <= 0 {
                if let Some(entry) = remove(id)
                    && let Some(answer) = entry.answer
                {
                    let _ = answer.send(true);
                }
                return;
            }
            relabel(id, &format!("cancel ({})", remaining.get()));
        });
    });
    if posted.is_err() {
        return false;
    }
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(answer) => return answer,
            Err(mpsc::RecvTimeoutError::Disconnected) => return false,
            Err(mpsc::RecvTimeoutError::Timeout) if cancel.is_cancelled() => {
                if let Ok(id) = id_rx.try_recv() {
                    let _ = slint::invoke_from_event_loop(move || {
                        remove(id);
                    });
                }
                return false;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

fn relabel(id: i32, label: &str) {
    STATE.with(|s| {
        let s = s.borrow();
        if let Some(model) = &s.model
            && let Some(row) = (0..model.row_count()).find(|i| model.row_data(*i).is_some_and(|t| t.id == id))
            && let Some(mut toast) = model.row_data(row)
        {
            toast.action = SharedString::from(label);
            model.set_row_data(row, toast);
        }
    });
}

/// RepairNotice: what a repair was about, as the error guide titles its code.
pub fn repair_about(attempt: &RepairAttempt) -> String {
    let code = attempt.issue_key.split('|').next().unwrap_or_default();
    error_catalog::find(code).map_or_else(|| code.to_string(), |g| g.title.to_string())
}

/// A repair that ran, in the few words a notice has room for.
pub fn describe_repair(attempt: &RepairAttempt) -> (String, String, ToastKind) {
    let about = repair_about(attempt);
    let summary = attempt.summary.clone();
    match attempt.outcome {
        RepairOutcome::Fixed => (format!("Optima repaired: {about}"), summary, ToastKind::Ok),
        RepairOutcome::NotNeeded => (format!("Nothing needed repairing: {about}"), summary, ToastKind::Info),
        RepairOutcome::NeedsUser => (format!("A repair needs you: {about}"), summary, ToastKind::Warn),
        RepairOutcome::Failed => (format!("A repair did not work: {about}"), summary, ToastKind::Warn),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use optima_core::health::{RepairTier, RepairTrigger};
    use optima_core::json::Stamp;

    #[test]
    fn a_repair_notice_names_the_guide_title_and_the_outcome() {
        let attempt = RepairAttempt {
            issue_key: "NO_SUCH_CODE|x".into(),
            repair_id: "restart-platform".into(),
            tier: RepairTier::Disruptive,
            trigger: RepairTrigger::Background,
            at: Stamp("2026-11-17T12:00:00+02:00".into()),
            outcome: RepairOutcome::Fixed,
            summary: "restarted".into(),
        };
        let (title, text, kind) = describe_repair(&attempt);
        assert_eq!((title.as_str(), text.as_str(), kind), ("Optima repaired: NO_SUCH_CODE", "restarted", ToastKind::Ok));
        let failed = RepairAttempt { outcome: RepairOutcome::Failed, ..attempt };
        assert_eq!(describe_repair(&failed).0, "A repair did not work: NO_SUCH_CODE");
    }
}
