//! Low-priority maintenance for disposable Chromium profile caches.
//!
//! Only a fixed allow-list of cache directories below
//! `<app-data>/profiles/<id>/EBWebView` is considered. Cookies, storage,
//! IndexedDB, local/session storage, network state, preferences and the
//! database are never touched. Failures (for example a cache file currently
//! held open by WebView2) are ignored and retried after the next maintenance
//! window.

use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, SystemTime};

const CACHE_SWEEP_MIN_AGE: Duration = Duration::from_secs(3 * 24 * 60 * 60);
const CACHE_CHECK_PERIOD: Duration = Duration::from_secs(6 * 60 * 60);
const INITIAL_DELAY: Duration = Duration::from_secs(10 * 60);
const CACHE_SWEEP_MARKER: &str = ".webview2-cache-sweep-v1";

/// Directories verified to contain only regenerable Chromium cache material.
/// Keep this list narrow: never add Network, Local Storage, IndexedDB,
/// Session Storage or other profile state here.
const RECLAIMABLE_CACHE_DIRS: &[&str] = &[
  "Default/Cache",
  "Default/Code Cache",
  "Default/GPUCache",
  "Default/DawnWebGPUCache",
  "Default/DawnGraphiteCache",
  "component_crx_cache",
  "GPUPersistentCache",
  "BrowserMetrics",
  "ShaderCache",
];

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CacheSweepStats {
  pub(crate) removed: usize,
  pub(crate) failed: usize,
}

/// Start the desktop maintenance worker. It deliberately sleeps before the
/// first pass so application startup is never delayed by disk activity.
pub(crate) fn start_background_maintenance(app_data_dir: PathBuf) {
  let _ = thread::Builder::new()
    .name("webview-cache-maintenance".into())
    .spawn(move || {
      thread::sleep(INITIAL_DELAY);
      loop {
        let root = app_data_dir.clone();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
          let _ = sweep_if_due(&root, SystemTime::now(), CACHE_SWEEP_MIN_AGE);
        }));
        thread::sleep(CACHE_CHECK_PERIOD);
      }
    });
}

fn is_plain_directory(path: &Path) -> bool {
  let Ok(meta) = fs::symlink_metadata(path) else {
    return false;
  };
  if !meta.is_dir() || meta.file_type().is_symlink() {
    return false;
  }
  #[cfg(windows)]
  {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
      return false;
    }
  }
  true
}

/// Remove only allow-listed cache directories beneath profile roots.
/// Non-directories, junctions/symlinks and unexpected layouts are skipped.
pub(crate) fn sweep_reclaimable_caches(app_data_dir: &Path) -> CacheSweepStats {
  let mut stats = CacheSweepStats::default();
  let profiles = app_data_dir.join("profiles");
  let Ok(entries) = fs::read_dir(&profiles) else {
    return stats;
  };
  for entry in entries.flatten() {
    let profile = entry.path();
    if !is_plain_directory(&profile) {
      continue;
    }
    let webview_root = profile.join("EBWebView");
    if !is_plain_directory(&webview_root) {
      continue;
    }
    for rel in RECLAIMABLE_CACHE_DIRS {
      let cache = webview_root.join(rel);
      if !is_plain_directory(&cache) {
        continue;
      }
      match fs::remove_dir_all(&cache) {
        Ok(()) => stats.removed += 1,
        Err(_) => stats.failed += 1,
      }
    }
  }
  stats
}

/// Run at most once per `min_age`, tracked by a marker in the data directory.
/// An absent marker means a sweep is due. A failed sweep still advances the
/// marker so opening/closing the app cannot trigger repeated disk churn.
fn sweep_if_due(app_data_dir: &Path, now: SystemTime, min_age: Duration) -> std::io::Result<bool> {
  let marker = app_data_dir.join(CACHE_SWEEP_MARKER);
  if let Ok(meta) = fs::metadata(&marker) {
    if let Ok(modified) = meta.modified() {
      if now
        .duration_since(modified)
        .map(|elapsed| elapsed < min_age)
        .unwrap_or(false)
      {
        return Ok(false);
      }
    }
  }
  let _ = sweep_reclaimable_caches(app_data_dir);
  fs::write(&marker, b"v1\n")?;
  Ok(true)
}

#[cfg(test)]
mod tests {
  use super::*;

  fn scratch(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("maam-{name}-{}", std::process::id()))
  }

  #[test]
  fn sweep_is_narrow_and_interval_is_respected() {
    let root = scratch("cache-sweep");
    let _ = fs::remove_dir_all(&root);
    let webview = root.join("profiles").join("account-1").join("EBWebView");
    fs::create_dir_all(webview.join("Default/Cache/Cache_Data")).unwrap();
    fs::create_dir_all(webview.join("component_crx_cache")).unwrap();
    fs::create_dir_all(webview.join("Default/Network")).unwrap();
    fs::create_dir_all(webview.join("Default/IndexedDB")).unwrap();
    fs::write(webview.join("Default/Cache/Cache_Data/blob"), b"disposable").unwrap();
    fs::write(webview.join("component_crx_cache/blob"), b"disposable").unwrap();
    fs::write(webview.join("Default/Network/Cookies"), b"account-session").unwrap();
    fs::write(webview.join("Default/IndexedDB/data"), b"account-data").unwrap();

    let now = SystemTime::now();
    assert!(sweep_if_due(&root, now, CACHE_SWEEP_MIN_AGE).unwrap());
    assert!(!webview.join("Default/Cache").exists());
    assert!(!webview.join("component_crx_cache").exists());
    assert!(webview.join("Default/Network/Cookies").exists());
    assert!(webview.join("Default/IndexedDB/data").exists());
    assert!(root.join(CACHE_SWEEP_MARKER).exists());

    fs::create_dir_all(webview.join("Default/Cache")).unwrap();
    assert!(!sweep_if_due(&root, now + Duration::from_secs(3600), CACHE_SWEEP_MIN_AGE).unwrap());
    assert!(webview.join("Default/Cache").exists());
    assert!(sweep_if_due(&root, now + CACHE_SWEEP_MIN_AGE + Duration::from_secs(60), CACHE_SWEEP_MIN_AGE).unwrap());
    assert!(!webview.join("Default/Cache").exists());
    let _ = fs::remove_dir_all(&root);
  }
}
