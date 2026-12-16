use crate::ipc::accounts::reveal_or_open_dir;
use crate::kiro::machine_id::{
    get_machine_id_status, machine_id_location_file, reset_machine_id, restore_machine_id,
};
use crate::kiro::permissions::{
    disable_shell_auto_approve, enable_shell_auto_approve, get_shell_auto_approve_status,
    shell_approve_target_path,
};
use crate::net::outbound_log::{
    clear_outbound_domains, list_outbound_domains, list_outbound_events,
};
use crate::tools::network_check::{get_ip_info, test_site};
use crate::types::{
    ok_empty, IpInfo, IpcEmpty, IpcResult, MachineIdActionResult, MachineIdStatus,
    OutboundDomainEntry, OutboundRequestEvent, ShellAutoApproveStatus, SiteTestResult,
};
use std::path::Path;
use tauri::AppHandle;

#[tauri::command]
pub async fn tools_shell_approve_status() -> IpcResult<ShellAutoApproveStatus> {
    IpcResult::ok(get_shell_auto_approve_status().await)
}

#[tauri::command]
pub async fn tools_shell_approve_enable() -> IpcResult<ShellAutoApproveStatus> {
    match enable_shell_auto_approve().await {
        Ok(s) => IpcResult::ok(s),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn tools_shell_approve_disable() -> IpcResult<ShellAutoApproveStatus> {
    match disable_shell_auto_approve().await {
        Ok(s) => IpcResult::ok(s),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub fn tools_shell_approve_reveal(app: AppHandle, kind: String) -> IpcEmpty {
    let target = shell_approve_target_path(&kind);
    reveal_or_open_dir(&app, &target);
    ok_empty()
}

#[tauri::command]
pub async fn tools_machine_id_status() -> IpcResult<MachineIdStatus> {
    IpcResult::ok(get_machine_id_status().await)
}

#[tauri::command]
pub async fn tools_machine_id_reset() -> IpcResult<MachineIdActionResult> {
    match reset_machine_id().await {
        Ok(r) => IpcResult::ok(r),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn tools_machine_id_restore() -> IpcResult<MachineIdActionResult> {
    match restore_machine_id().await {
        Ok(r) => IpcResult::ok(r),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub fn tools_machine_id_reveal(app: AppHandle, field: String) -> IpcEmpty {
    let Some(target) = machine_id_location_file(&field) else {
        return IpcResult::err("该项存放在注册表中，没有对应的文件");
    };
    reveal_or_open_dir(&app, Path::new(&target));
    ok_empty()
}

#[tauri::command]
pub async fn tools_ip_info() -> IpcResult<IpInfo> {
    match get_ip_info().await {
        Ok(info) => IpcResult::ok(info),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn tools_site_test(id: String) -> IpcResult<SiteTestResult> {
    match test_site(&id).await {
        Ok(res) => IpcResult::ok(res),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub fn tools_outbound_domains() -> IpcResult<Vec<OutboundDomainEntry>> {
    IpcResult::ok(list_outbound_domains())
}

#[tauri::command]
pub fn tools_outbound_events(host: Option<String>) -> IpcResult<Vec<OutboundRequestEvent>> {
    let filter = host.as_deref().filter(|s| !s.is_empty());
    IpcResult::ok(list_outbound_events(filter))
}

#[tauri::command]
pub fn tools_outbound_clear() -> IpcEmpty {
    clear_outbound_domains();
    ok_empty()
}
