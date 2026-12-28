//! Subprocess plugin execution for the gateway.

use std::path::Path;
use std::process::Stdio;

use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::config::PluginConfig;

const MAX_STDOUT_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone)]
pub struct PluginResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
    pub language: Option<String>,
}

#[derive(serde::Deserialize)]
struct PluginOutput {
    #[serde(default)]
    results: Vec<RawResult>,
}

#[derive(serde::Deserialize)]
struct RawResult {
    title: String,
    url: String,
    snippet: String,
    #[serde(default)]
    language: Option<String>,
}

/// Run one plugin. Returns its results on success; logs stderr at warn. Any failure
/// (non-zero exit, timeout, oversize output, bad JSON) yields `Err(())`.
pub async fn execute(
    plugin: &PluginConfig,
    plugin_dir: Option<&Path>,
    query: &str,
) -> Result<Vec<PluginResult>, ()> {
    let command = resolve_command(plugin, plugin_dir);
    if command.is_empty() {
        tracing::warn!(plugin = %plugin.name, "plugin has no command");
        return Err(());
    }
    let input = serde_json::json!({"query": query});
    let input = serde_json::to_vec(&input).map_err(|_| ())?;

    let mut cmd = Command::new(&command[0]);
    for arg in &command[1..] {
        cmd.arg(arg);
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            tracing::warn!(plugin = %plugin.name, "plugin could not be spawned: {err}");
            return Err(());
        }
    };

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(&input).await;
        drop(stdin);
    }

    let timeout = std::time::Duration::from_millis(plugin.timeout_ms);
    let output = match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(err)) => {
            tracing::warn!(plugin = %plugin.name, "plugin I/O failed: {err}");
            return Err(());
        }
        Err(_) => {
            tracing::warn!(plugin = %plugin.name, "plugin timed out");
            return Err(());
        }
    };

    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stderr.trim().is_empty() {
        tracing::warn!(plugin = %plugin.name, "plugin stderr: {}", stderr.trim());
    }

    if !output.status.success() {
        tracing::warn!(plugin = %plugin.name, "plugin exited with {}", output.status);
        return Err(());
    }

    if output.stdout.len() > MAX_STDOUT_BYTES {
        tracing::warn!(
            plugin = %plugin.name,
            "plugin stdout exceeded the cap ({} bytes)",
            output.stdout.len()
        );
        return Err(());
    }

    let parsed: PluginOutput = match serde_json::from_slice(&output.stdout) {
        Ok(parsed) => parsed,
        Err(err) => {
            tracing::warn!(plugin = %plugin.name, "plugin stdout was not valid JSON: {err}");
            return Err(());
        }
    };

    Ok(parsed
        .results
        .into_iter()
        .map(|raw| PluginResult {
            title: raw.title,
            url: raw.url,
            snippet: raw.snippet,
            language: raw.language,
        })
        .collect())
}

fn resolve_command(plugin: &PluginConfig, plugin_dir: Option<&Path>) -> Vec<String> {
    let Some(dir) = plugin_dir else {
        return plugin.command.clone();
    };
    plugin
        .command
        .iter()
        .map(|arg| {
            let path = std::path::Path::new(arg);
            if path.is_absolute() {
                return arg.clone();
            }
            // Treat a relative path-looking argument as a script location and resolve
            // it under plugin_dir, using only its file name so a "plugins/x.py" entry
            // does not double the directory.
            if arg.contains('/') || arg.ends_with(".py") || arg.ends_with(".sh") {
                return dir
                    .join(path.file_name().unwrap_or(path.as_os_str()))
                    .to_string_lossy()
                    .to_string();
            }
            arg.clone()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn write_script(dir: &TempDir, name: &str, body: &str) -> std::path::PathBuf {
        let path = dir.path().join(name);
        std::fs::write(&path, body).unwrap();
        path
    }

    #[tokio::test]
    async fn success_returns_results() {
        let dir = TempDir::new().unwrap();
        let script = write_script(
            &dir,
            "ok.py",
            r#"
import json, sys
data = json.load(sys.stdin)
print(json.dumps({"results": [{"title": "T", "url": "U", "snippet": "S"}]}))
"#,
        );
        let plugin = PluginConfig {
            name: "mock".into(),
            command: vec!["python3".into(), script.to_string_lossy().into_owned()],
            enabled: true,
            timeout_ms: 5000,
            rate_per_plugin: "10,10".into(),
            rate: (
                std::num::NonZeroU32::new(10).unwrap(),
                std::num::NonZeroU32::new(10).unwrap(),
            ),
            max_results: 10,
            rank_weight: 1.0,
            language_bias: vec![],
        };
        let res = execute(&plugin, None, "hello").await.unwrap();
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].title, "T");
    }

    #[tokio::test]
    async fn timeout_fails() {
        let dir = TempDir::new().unwrap();
        let script = write_script(
            &dir,
            "slow.py",
            r#"
import json, sys, time
json.load(sys.stdin)
time.sleep(5)
print(json.dumps({"results": []}))
"#,
        );
        let plugin = PluginConfig {
            name: "mock".into(),
            command: vec!["python3".into(), script.to_string_lossy().into_owned()],
            enabled: true,
            timeout_ms: 100,
            rate_per_plugin: "10,10".into(),
            rate: (
                std::num::NonZeroU32::new(10).unwrap(),
                std::num::NonZeroU32::new(10).unwrap(),
            ),
            max_results: 10,
            rank_weight: 1.0,
            language_bias: vec![],
        };
        assert!(execute(&plugin, None, "hello").await.is_err());
    }

    #[tokio::test]
    async fn oversize_stdout_fails() {
        let dir = TempDir::new().unwrap();
        let script = write_script(
            &dir,
            "big.py",
            r#"
import json, sys
json.load(sys.stdin)
print(json.dumps({"results": [{"title": "x"* (2*1024*1024), "url":"u","snippet":"s"}]}))
"#,
        );
        let plugin = PluginConfig {
            name: "mock".into(),
            command: vec!["python3".into(), script.to_string_lossy().into_owned()],
            enabled: true,
            timeout_ms: 5000,
            rate_per_plugin: "10,10".into(),
            rate: (
                std::num::NonZeroU32::new(10).unwrap(),
                std::num::NonZeroU32::new(10).unwrap(),
            ),
            max_results: 10,
            rank_weight: 1.0,
            language_bias: vec![],
        };
        assert!(execute(&plugin, None, "hello").await.is_err());
    }

    #[tokio::test]
    async fn nonzero_exit_fails() {
        let dir = TempDir::new().unwrap();
        let script = write_script(
            &dir,
            "fail.py",
            r#"
import sys
sys.exit(1)
"#,
        );
        let plugin = PluginConfig {
            name: "mock".into(),
            command: vec!["python3".into(), script.to_string_lossy().into_owned()],
            enabled: true,
            timeout_ms: 5000,
            rate_per_plugin: "10,10".into(),
            rate: (
                std::num::NonZeroU32::new(10).unwrap(),
                std::num::NonZeroU32::new(10).unwrap(),
            ),
            max_results: 10,
            rank_weight: 1.0,
            language_bias: vec![],
        };
        assert!(execute(&plugin, None, "hello").await.is_err());
    }
}
