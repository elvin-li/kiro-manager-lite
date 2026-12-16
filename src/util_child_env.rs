use std::collections::HashMap;
use std::process::Command;

pub fn is_leaky_env_var(key: &str) -> bool {
    key.starts_with("ELECTRON_") || key.starts_with("VITE_") || key == "NODE_ENV"
}

pub fn clean_child_env_map(extra: &[(&str, &str)]) -> HashMap<String, String> {
    let mut map: HashMap<String, String> = std::env::vars()
        .filter(|(k, _)| !is_leaky_env_var(k))
        .collect();
    for (k, v) in extra {
        map.insert((*k).to_string(), (*v).to_string());
    }
    map
}

pub fn apply_clean_env(cmd: &mut Command) -> &mut Command {
    for (k, _) in std::env::vars() {
        if is_leaky_env_var(&k) {
            cmd.env_remove(k);
        }
    }
    cmd
}

pub fn apply_clean_env_tokio(cmd: &mut tokio::process::Command) -> &mut tokio::process::Command {
    for (k, _) in std::env::vars() {
        if is_leaky_env_var(&k) {
            cmd.env_remove(k);
        }
    }
    cmd
}
