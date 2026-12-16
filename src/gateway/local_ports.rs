use crate::logging::log;
use crate::types::KeyGatewayReleaseResult;
use crate::util_child_env::apply_clean_env_tokio;
use std::collections::HashSet;
use std::time::Duration;
use tokio::process::Command;

const CMD_TIMEOUT: Duration = Duration::from_secs(8);

async fn run_command(cmd: &str, args: &[&str]) -> (bool, String) {
    let mut command = Command::new(cmd);
    command.args(args);
    apply_clean_env_tokio(&mut command);
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }

    match tokio::time::timeout(CMD_TIMEOUT, command.output()).await {
        Ok(Ok(out)) => (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
        ),
        _ => (false, String::new()),
    }
}

fn parse_pids(text: &str) -> Vec<u32> {
    let self_pid = std::process::id();
    let mut seen = HashSet::new();
    let mut pids = Vec::new();
    for raw in text.lines() {
        let Ok(pid) = raw.trim().parse::<u32>() else {
            continue;
        };
        // Never kill our own process if we happen to be listening on the port.
        if pid > 1 && pid != self_pid && seen.insert(pid) {
            pids.push(pid);
        }
    }
    pids
}

#[cfg(target_os = "windows")]
fn parse_windows_pids(stdout: &str, port: u16) -> Vec<u32> {
    let self_pid = std::process::id();
    let colon_suffix = format!(":{port}");
    let dot_suffix = format!(".{port}");
    let mut seen = HashSet::new();
    let mut pids = Vec::new();

    for line in stdout.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 5 {
            continue;
        }
        let local = parts[1];
        let state = parts[3];
        let pid_text = parts[4];
        if !state.eq_ignore_ascii_case("LISTENING") {
            continue;
        }
        if !local.ends_with(&colon_suffix) && !local.ends_with(&dot_suffix) {
            continue;
        }
        if let Ok(pid) = pid_text.parse::<u32>() {
            if pid > 1 && pid != self_pid && seen.insert(pid) {
                pids.push(pid);
            }
        }
    }
    pids
}

async fn list_listening_pids(port: u16) -> Vec<u32> {
    #[cfg(target_os = "windows")]
    {
        let (_ok, stdout) = run_command("netstat", &["-ano", "-p", "tcp"]).await;
        return parse_windows_pids(&stdout, port);
    }

    #[cfg(not(target_os = "windows"))]
    {
        let port_arg = format!("-iTCP:{port}");
        let (_ok, stdout) = run_command("lsof", &["-nP", &port_arg, "-sTCP:LISTEN", "-t"]).await;
        parse_pids(&stdout)
    }
}

async fn terminate_pid(pid: u32, force: bool) {
    #[cfg(target_os = "windows")]
    {
        let pid_str = pid.to_string();
        if force {
            let _ = run_command("taskkill", &["/F", "/T", "/PID", &pid_str]).await;
        } else {
            let _ = run_command("taskkill", &["/T", "/PID", &pid_str]).await;
        }
        return;
    }

    #[cfg(not(target_os = "windows"))]
    {
        let sig = if force { "-KILL" } else { "-TERM" };
        let pid_str = pid.to_string();
        let _ = run_command("kill", &[sig, &pid_str]).await;
    }
}

/// Release a single local port by gracefully terminating then force-killing
/// any foreign listening processes.
async fn release_port(port: u16) -> KeyGatewayReleaseResult {
    let pids = list_listening_pids(port).await;
    if pids.is_empty() {
        return KeyGatewayReleaseResult {
            port,
            pids: Vec::new(),
            stopped: true,
            message: format!("端口 {port} 没有其它进程占用"),
        };
    }

    for &pid in &pids {
        terminate_pid(pid, false).await;
    }
    let mut remaining = pids.clone();
    for _ in 0..10 {
        if remaining.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        remaining = list_listening_pids(port).await;
    }

    if !remaining.is_empty() {
        for &pid in &remaining {
            terminate_pid(pid, true).await;
        }
        for _ in 0..10 {
            if remaining.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
            remaining = list_listening_pids(port).await;
        }
    }

    let stopped = remaining.is_empty();
    let pid_text: Vec<String> = pids.iter().map(|p| p.to_string()).collect();
    let message = if stopped {
        format!("端口 {port} 已释放（原进程 PID {}）", pid_text.join("、"))
    } else {
        let rem_text: Vec<String> = remaining.iter().map(|p| p.to_string()).collect();
        format!(
            "端口 {port} 仍被 PID {} 占用，可能需要手动关闭该程序",
            rem_text.join("、")
        )
    };

    KeyGatewayReleaseResult {
        port,
        pids,
        stopped,
        message,
    }
}

/// Release multiple local ports sequentially without aborting on individual failures.
pub async fn release_ports(ports: &[u16]) -> Vec<KeyGatewayReleaseResult> {
    let mut seen = HashSet::new();
    let mut results = Vec::new();
    for &port in ports {
        if !seen.insert(port) {
            continue;
        }
        let result = release_port(port).await;
        log(
            if result.stopped { "info" } else { "warn" },
            &format!("[KeyGateway] {}", result.message),
        );
        results.push(result);
    }
    results
}
