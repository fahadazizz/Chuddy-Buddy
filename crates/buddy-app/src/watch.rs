//! Reloads buddy.toml when it changes. An invalid edit is logged and ignored:
//! the settings in force stay until the file is valid again.

use std::path::Path;
use std::time::Duration;

use buddy_core::{Config, ConfigError};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::mpsc;

/// Editors save in several steps; wait for the file to settle before reading it.
const SETTLE: Duration = Duration::from_millis(250);

/// Watches the folder (editors often replace the file) and wakes `changes` for
/// events that touch the config file. Keep the returned watcher alive.
pub fn watch(path: &Path) -> notify::Result<(RecommendedWatcher, mpsc::UnboundedReceiver<()>)> {
    let (tx, rx) = mpsc::unbounded_channel();
    let file = path.to_owned();
    let name = path.file_name().map(ToOwned::to_owned);
    let mut watcher =
        notify::recommended_watcher(move |event: notify::Result<notify::Event>| match event {
            Ok(event)
                if event
                    .paths
                    .iter()
                    .any(|p| p == &file || p.file_name() == name.as_deref()) =>
            {
                let _ = tx.send(());
            }
            Ok(_) => {}
            Err(e) => tracing::warn!("config watcher: {e}"),
        })?;
    let folder = path.parent().unwrap_or(Path::new("."));
    watcher.watch(folder, RecursiveMode::NonRecursive)?;
    Ok((watcher, rx))
}

/// Waits for the next settled change and returns the new config, or `None`
/// when the watcher is gone. Invalid or missing files are logged and skipped.
pub async fn next_valid(path: &Path, changes: &mut mpsc::UnboundedReceiver<()>) -> Option<Config> {
    loop {
        changes.recv().await?;
        tokio::time::sleep(SETTLE).await;
        while changes.try_recv().is_ok() {}
        match Config::load(path) {
            Ok(config) => return Some(config),
            Err(ConfigError::NotFound(_)) => {
                tracing::warn!(
                    "{} was removed; keeping the current settings",
                    path.display()
                );
            }
            Err(e) => tracing::error!("{e}; keeping the current settings"),
        }
    }
}
