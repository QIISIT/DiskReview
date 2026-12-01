use crate::maintenance::windows::powershell;
use base64::Engine as _;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::io;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Task {
    pub path: String,
    pub name: String,
    pub enabled: bool,
    pub editable: bool,
    pub delay: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Snapshot {
    pub task: Task,
    pub fingerprint: String,
    pub xml: String,
}

fn invoke<T: DeserializeOwned>(request: serde_json::Value) -> io::Result<T> {
    let encoded = base64::engine::general_purpose::STANDARD.encode(request.to_string());
    let script = format!(
        "$request = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{encoded}')) | ConvertFrom-Json;\n{}",
        include_str!("tasks.ps1")
    );
    let output = powershell(&script, Some(Duration::from_secs(30)), None)?;
    serde_json::from_str(&output).map_err(io::Error::other)
}

pub(super) fn scan() -> io::Result<Vec<Task>> {
    invoke(serde_json::json!({"mode": "scan"}))
}

pub(super) fn snapshot(task: &Task) -> io::Result<Snapshot> {
    invoke(serde_json::json!({"mode": "snapshot", "task": task}))
}

pub(super) fn change(current: &Snapshot, enabled: bool, delay: Option<&str>) -> io::Result<()> {
    invoke::<bool>(serde_json::json!({
        "mode": "change", "task": current.task, "fingerprint": current.fingerprint,
        "enabled": enabled, "delay": delay,
    }))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn startup_task_script_parses() {
        let script = include_str!("tasks.ps1").replace('\'', "''");
        let parse = format!("$null = [ScriptBlock]::Create('{script}')");
        assert!(powershell(&parse, Some(Duration::from_secs(30)), None).is_ok());
    }
}
