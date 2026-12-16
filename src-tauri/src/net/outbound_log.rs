use crate::types::{OutboundDomainEntry, OutboundRequestEvent};
use crate::utils::now_ms;
use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, OnceLock};
use url::Url;

const MAX_HOSTS: usize = 500;
const MAX_EVENTS: usize = 3000;

const MULTI_PART_SUFFIX: &[&str] = &[
    "com.cn", "net.cn", "org.cn", "gov.cn", "edu.cn", "co.uk", "org.uk", "gov.uk", "co.jp",
    "com.hk", "com.tw", "com.sg",
];

#[derive(Default)]
struct OutboundState {
    domains: HashMap<String, OutboundDomainEntry>,
    events: VecDeque<OutboundRequestEvent>,
}

static STATE: OnceLock<Mutex<OutboundState>> = OnceLock::new();

fn state() -> &'static Mutex<OutboundState> {
    STATE.get_or_init(|| Mutex::new(OutboundState::default()))
}

fn apex_of(host: &str) -> String {
    let labels: Vec<&str> = host.split('.').filter(|s| !s.is_empty()).collect();
    if labels.len() <= 2 {
        return host.to_string();
    }
    let last2 = format!("{}.{}", labels[labels.len() - 2], labels[labels.len() - 1]);
    if MULTI_PART_SUFFIX.contains(&last2.as_str()) && labels.len() >= 3 {
        return format!(
            "{}.{}.{}",
            labels[labels.len() - 3],
            labels[labels.len() - 2],
            labels[labels.len() - 1]
        );
    }
    last2
}

fn is_loopback(host: &str) -> bool {
    host == "localhost"
        || host == "127.0.0.1"
        || host == "::1"
        || host == "[::1]"
        || host.ends_with(".localhost")
}

pub fn record_outbound(url_or_host: &str) {
    let trimmed = url_or_host.trim();
    if trimmed.is_empty() {
        return;
    }

    let (host, sample) = if let Ok(u) = Url::parse(trimmed) {
        if let Some(h) = u.host_str() {
            let host_port = match u.port() {
                Some(p) => format!("{h}:{p}"),
                None => h.to_string(),
            };
            let s = format!("{}://{}{}", u.scheme(), host_port, u.path());
            (h.to_string(), s)
        } else {
            return;
        }
    } else {
        let host = trimmed
            .rsplit_once(':')
            .and_then(|(h, p)| {
                if p.chars().all(|c| c.is_ascii_digit()) {
                    Some(h)
                } else {
                    None
                }
            })
            .unwrap_or(trimmed)
            .to_string();
        (host, trimmed.to_string())
    };

    if host.is_empty() || is_loopback(&host) {
        return;
    }

    let now = now_ms();
    let mut g = state().lock().unwrap();

    if g.events.len() >= MAX_EVENTS {
        g.events.pop_front();
    }
    g.events.push_back(OutboundRequestEvent {
        at: now,
        host: host.clone(),
        url: sample.clone(),
    });

    if let Some(existing) = g.domains.get_mut(&host) {
        existing.count += 1;
        existing.last_at = now;
        existing.sample = sample;
        return;
    }

    if g.domains.len() >= MAX_HOSTS {
        if let Some(oldest_key) = g
            .domains
            .iter()
            .min_by_key(|(_, v)| v.last_at)
            .map(|(k, _)| k.clone())
        {
            g.domains.remove(&oldest_key);
        }
    }

    g.domains.insert(
        host.clone(),
        OutboundDomainEntry {
            host: host.clone(),
            apex: apex_of(&host),
            count: 1,
            first_at: now,
            last_at: now,
            sample,
        },
    );
}

pub fn list_outbound_domains() -> Vec<OutboundDomainEntry> {
    let g = state().lock().unwrap();
    let mut list: Vec<OutboundDomainEntry> = g.domains.values().cloned().collect();
    list.sort_by(|a, b| b.last_at.cmp(&a.last_at));
    list
}

pub fn list_outbound_events(host: Option<&str>) -> Vec<OutboundRequestEvent> {
    let g = state().lock().unwrap();
    g.events
        .iter()
        .rev()
        .filter(|e| host.map(|h| e.host == h).unwrap_or(true))
        .cloned()
        .collect()
}

pub fn clear_outbound_domains() {
    let mut g = state().lock().unwrap();
    g.domains.clear();
    g.events.clear();
}
