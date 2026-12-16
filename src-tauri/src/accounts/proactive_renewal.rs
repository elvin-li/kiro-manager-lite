use crate::accounts::refresh_account_token;
use crate::logging::log;
use crate::store::{get_account_data, get_settings, set_account_data};
use crate::types::ProactiveRenewalPayload;
use crate::utils::now_ms;
use std::sync::{Mutex, OnceLock};
use tauri::{AppHandle, Emitter};
use tokio_util::sync::CancellationToken;

const LEAD_MS: i64 = 15 * 60 * 1000;

static APP_HANDLE: OnceLock<Mutex<Option<AppHandle>>> = OnceLock::new();
static TIMER_TOKEN: OnceLock<Mutex<Option<CancellationToken>>> = OnceLock::new();

fn app_lock() -> &'static Mutex<Option<AppHandle>> {
    APP_HANDLE.get_or_init(|| Mutex::new(None))
}

fn timer_lock() -> &'static Mutex<Option<CancellationToken>> {
    TIMER_TOKEN.get_or_init(|| Mutex::new(None))
}

pub fn init_proactive_renewal(app: AppHandle) {
    *app_lock().lock().unwrap() = Some(app);
}

pub fn clear_proactive_renewal(reason: Option<&str>) {
    let prev = timer_lock().lock().unwrap().take();
    if let Some(tok) = prev {
        tok.cancel();
        if let Some(r) = reason {
            log("info", &format!("[ProactiveRenewal] Timer cleared: {r}"));
        }
    }
}

pub fn schedule_proactive_renewal(account_id: &str, expires_at_ms: i64) {
    clear_proactive_renewal(None);
    if !get_settings().proactive_renewal_enabled {
        return;
    }
    if account_id.is_empty() || expires_at_ms <= 0 {
        return;
    }

    let delay_ms = (expires_at_ms - now_ms() - LEAD_MS).max(0) as u64;
    let iso = chrono::DateTime::from_timestamp_millis(expires_at_ms)
        .map(|dt| dt.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .unwrap_or_default();
    log(
        "info",
        &format!(
            "[ProactiveRenewal] Scheduled in {}s for account {} (token expiresAt {iso})",
            delay_ms / 1000,
            account_id
        ),
    );

    let cancel = CancellationToken::new();
    *timer_lock().lock().unwrap() = Some(cancel.clone());
    let id = account_id.to_string();

    let fut = async move {
        tokio::select! {
            _ = cancel.cancelled() => return,
            _ = tokio::time::sleep(std::time::Duration::from_millis(delay_ms)) => {}
        }
        {
            let mut g = timer_lock().lock().unwrap();
            if g.as_ref().map(|t| t.is_cancelled()).unwrap_or(true) {
                return;
            }
            *g = None;
        }
        run_proactive_renewal(&id).await;
    };

    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(fut);
    } else {
        tauri::async_runtime::spawn(fut);
    }
}

pub fn schedule_for_active_account() {
    clear_proactive_renewal(None);
    if !get_settings().proactive_renewal_enabled {
        return;
    }
    let data = get_account_data();
    let Some(active_id) = data.active_account_id else {
        log(
            "info",
            "[ProactiveRenewal] No active account recorded, will schedule after next switch",
        );
        return;
    };
    let expires_at = data
        .accounts
        .iter()
        .find(|a| a.id == active_id)
        .map(|a| a.credentials.expires_at)
        .unwrap_or(0);

    if expires_at > 0 {
        schedule_proactive_renewal(&active_id, expires_at);
    } else {
        log(
            "info",
            "[ProactiveRenewal] Active account has no valid expiresAt, skip until next refresh",
        );
    }
}

async fn run_proactive_renewal(account_id: &str) {
    if !get_settings().proactive_renewal_enabled {
        return;
    }
    let mut data = get_account_data();
    let Some(index) = data.accounts.iter().position(|a| a.id == account_id) else {
        log(
            "info",
            &format!("[ProactiveRenewal] Account {account_id} no longer exists, stop"),
        );
        return;
    };
    let account = data.accounts[index].clone();
    if account.credentials.refresh_token.is_empty() {
        log(
            "info",
            &format!("[ProactiveRenewal] Account {account_id} has no refreshToken, stop"),
        );
        return;
    }

    let label = if account.email.is_empty() {
        account_id
    } else {
        account.email.as_str()
    };
    log(
        "info",
        &format!("[ProactiveRenewal] Renewing token for IDE active account {label}..."),
    );

    let result = match refresh_account_token(&account).await {
        Ok(r) => r,
        Err(e) => {
            log(
                "warn",
                &format!("[ProactiveRenewal] refresh threw, stop scheduling; IDE will fall back: {e}"),
            );
            return;
        }
    };

    let new_expires_at = now_ms() + result.expires_in * 1000;
    {
        let target = &mut data.accounts[index];
        target.credentials.access_token = result.access_token.clone();
        target.credentials.refresh_token = result.refresh_token.clone();
        target.credentials.expires_at = new_expires_at;
        if !result.synced_to_ide {
            target.is_active = false;
        }
        target.status = "active".to_string();
        target.last_error = None;
    }
    set_account_data(data);

    let app_opt = app_lock().lock().unwrap().clone();
    if let Some(app) = app_opt {
        let payload = ProactiveRenewalPayload {
            account_id: account_id.to_string(),
            access_token: result.access_token.clone(),
            refresh_token: result.refresh_token.clone(),
            expires_in: result.expires_in,
            synced_to_ide: result.synced_to_ide,
        };
        let _ = app.emit("proactive-renewal:done", payload);
    }

    if !result.synced_to_ide {
        log(
            "info",
            &format!(
                "[ProactiveRenewal] Skipped disk sync ({}), stop scheduling",
                result.sync_skip_reason.as_deref().unwrap_or("not active")
            ),
        );
        return;
    }

    let next_mins = (result.expires_in - LEAD_MS / 1000) / 60;
    log(
        "info",
        &format!("[ProactiveRenewal] Renewed OK for {label}, next in {next_mins}min"),
    );

    schedule_proactive_renewal(account_id, new_expires_at);
}
