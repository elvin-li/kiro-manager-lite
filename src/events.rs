use crate::types::{
    BackupScheduleStatus, ChatTestChunk, KeyGatewayStatus, ProactiveRenewalPayload, ProxyLogEntry,
    ProxyStatus, RefreshTaskLog, RelayLogEntry, RelayServerStatus, SocialCallbackPayload,
    UpdateProgress,
};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, OnceLock};

const MAX_EVENTS: usize = 512;

#[derive(Debug, Clone)]
pub enum AppEvent {
    LogAppended(usize),
    AccountsChanged,
    RefreshLogUpdated(Option<RefreshTaskLog>),
    SchedulerTick,
    ProactiveRenewalDone(ProactiveRenewalPayload),
    KeyGatewayChanged(KeyGatewayStatus),
    ProxyStatusChanged(ProxyStatus),
    ProxyLogUpdated(Option<ProxyLogEntry>),
    ProxyClientProgress { target: String, line: String },
    RelayStatusChanged(RelayServerStatus),
    RelayLogUpdated(Option<RelayLogEntry>),
    LanguageChanged(String),
    BackupStatusChanged(BackupScheduleStatus),
    UpdateProgress(UpdateProgress),
    SocialCallback(SocialCallbackPayload),
    ChatChunk(ChatTestChunk),
    KeyChatChunk(ChatTestChunk),
    TrayAction(String),
    Navigate(String),
    ShowMainWindow,
    HideToTray,
    ConfirmQuit,
    ConfirmClose,
    Toast { level: String, message: String },
}

type RepaintFn = Arc<dyn Fn() + Send + Sync>;

struct EventBus {
    queue: VecDeque<AppEvent>,
    repaint: Option<RepaintFn>,
}

static BUS: OnceLock<Mutex<EventBus>> = OnceLock::new();

fn bus() -> &'static Mutex<EventBus> {
    BUS.get_or_init(|| {
        Mutex::new(EventBus {
            queue: VecDeque::with_capacity(64),
            repaint: None,
        })
    })
}

pub fn register_repaint(cb: RepaintFn) {
    bus().lock().unwrap().repaint = Some(cb);
}

pub fn clear_repaint() {
    bus().lock().unwrap().repaint = None;
}

pub fn requeue(events: Vec<AppEvent>) {
    if events.is_empty() {
        return;
    }
    let mut g = bus().lock().unwrap();
    for ev in events.into_iter().rev() {
        if g.queue.len() >= MAX_EVENTS {
            g.queue.pop_back();
        }
        g.queue.push_front(ev);
    }
}

pub fn repaint() {
    let cb = bus().lock().unwrap().repaint.clone();
    if let Some(cb) = cb {
        cb();
    }
}

pub fn emit(event: AppEvent) {
    let repaint = {
        let mut g = bus().lock().unwrap();
        if g.queue.len() >= MAX_EVENTS {
            g.queue.pop_front();
        }
        g.queue.push_back(event);
        g.repaint.clone()
    };
    if let Some(cb) = repaint {
        cb();
    }
}

pub fn toast(level: &str, message: impl Into<String>) {
    emit(AppEvent::Toast {
        level: level.to_string(),
        message: message.into(),
    });
}

pub fn drain() -> Vec<AppEvent> {
    let mut g = bus().lock().unwrap();
    g.queue.drain(..).collect()
}
