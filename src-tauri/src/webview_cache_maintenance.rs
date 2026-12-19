//! Low-priority maintenance for disposable Chromium profile caches.
//!
//! Only a fixed allow-list of cache directories below
//! `<app-data>/profiles/<id>/EBWebView` is considered. Cookies, storage,
//! IndexedDB, local/session storage, network state, preferences and the
//! database are never touched. Maintenance is serialized, records each
//! profile's result, skips live/recently-active profiles and retries a held
//! directory with bounded exponential backoff.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock, TryLockError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const CACHE_SWEEP_MIN_AGE: Duration = Duration::from_secs(3 * 24 * 60 * 60);
const CACHE_CHECK_PERIOD: Duration = Duration::from_secs(6 * 60 * 60);
const INITIAL_DELAY: Duration = Duration::from_secs(10 * 60);
const CACHE_SWEEP_MARKER: &str = ".webview2-cache-sweep-v1";
const MAINTENANCE_STATE_FILE: &str = ".webview2-cache-maintenance-v2.json";
const CACHE_ACTIVITY_GRACE: Duration = Duration::from_secs(15 * 60);
const FAILURE_RETRY_BASE: Duration = Duration::from_secs(6 * 60 * 60);
const FAILURE_RETRY_MAX: Duration = Duration::from_secs(3 * 24 * 60 * 60);
const STATUS_CACHE_TTL: Duration = Duration::from_secs(15);
/// Automatic sweeps leave a profile alone while its reclaimable cache is
/// small. The manual action always works above this threshold-independent
/// floor, so users can still clear a few megabytes on demand.
const AUTO_CLEAN_PROFILE_THRESHOLD_BYTES: u64 = 8 * 1024 * 1024;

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
  // Downloaded subresource-filter ruleset/rule storage. Chromium refreshes
  // this from its component updater; it is not browsing or login state.
  "Subresource Filter",
];

/// Manual cleanup and the background worker share one process-wide gate.
static MAINTENANCE_GATE: Mutex<()> = Mutex::new(());
/// The settings dialog can ask for status repeatedly. Keep the last scan for
/// a short TTL and invalidate it whenever a maintenance pass changes disk.
static STATUS_CACHE: OnceLock<Mutex<Option<(PathBuf, Instant, WebviewCacheStatus)>>> = OnceLock::new();

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CacheSweepStats {
  pub(crate) removed: usize,
  pub(crate) failed: usize,
  pub(crate) freed_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WebviewCacheStatus {
  pub(crate) cache_bytes: u64,
  pub(crate) cache_dir_count: usize,
  pub(crate) profile_count: usize,
  pub(crate) last_cleaned_at_ms: Option<u64>,
  pub(crate) auto_clean_days: u64,
  pub(crate) auto_clean_threshold_bytes: u64,
  pub(crate) pending_retry_dirs: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WebviewCacheClearResult {
  pub(crate) freed_bytes: u64,
  pub(crate) removed: usize,
  pub(crate) failed: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct CacheEntryState {
  last_success_ms: Option<u64>,
  failures: u32,
  retry_after_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct MaintenanceState {
  version: u32,
  last_attempt_ms: u64,
  last_success_ms: Option<u64>,
  entries: BTreeMap<String, CacheEntryState>,
  #[serde(skip)]
  legacy_success_ms: Option<u64>,
}

impl Default for MaintenanceState {
  fn default() -> Self {
    Self {
      version: 2,
      last_attempt_ms: 0,
      last_success_ms: None,
      entries: BTreeMap::new(),
      legacy_success_ms: None,
    }
  }
}

struct CacheFolder {
  profile: String,
  relative: &'static str,
  path: PathBuf,
}

fn ms(duration: Duration) -> u64 {
  u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn now_ms() -> u64 {
  SystemTime::now()
    .duration_since(UNIX_EPOCH)
    .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
    .unwrap_or_default()
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
  mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn try_lock_unpoisoned<T>(mutex: &Mutex<T>) -> Option<MutexGuard<'_, T>> {
  match mutex.try_lock() {
    Ok(guard) => Some(guard),
    Err(TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
    Err(TryLockError::WouldBlock) => None,
  }
}

fn status_cache() -> &'static Mutex<Option<(PathBuf, Instant, WebviewCacheStatus)>> {
  STATUS_CACHE.get_or_init(|| Mutex::new(None))
}

fn invalidate_status_cache() {
  *lock_unpoisoned(status_cache()) = None;
}

/// Reject symlinks and Windows junctions/reparse points before walking or
/// deleting anything below a profile.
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

fn is_safe_entry(meta: &fs::Metadata) -> bool {
  if meta.file_type().is_symlink() {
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

fn plain_entries(path: &Path) -> Vec<fs::DirEntry> {
  let Ok(entries) = fs::read_dir(path) else {
    return Vec::new();
  };
  let mut entries = entries
    .flatten()
    .filter(|entry| {
      fs::symlink_metadata(entry.path())
        .map(|meta| is_safe_entry(&meta))
        .unwrap_or(false)
    })
    .collect::<Vec<_>>();
  entries.sort_by_key(|entry| entry.file_name());
  entries
}

/// Return both the logical byte total and the newest modification time found
/// beneath a disposable cache folder. The timestamp is used to avoid sweeping
/// a profile while Chromium is still writing cache files for it.
fn scan_cache_folder(path: &Path) -> (u64, Option<u64>) {
  let mut total = 0_u64;
  let mut newest = None;
  let update_newest = |newest: &mut Option<u64>, candidate: Option<u64>| {
    if let Some(candidate) = candidate {
      *newest = Some(newest.map_or(candidate, |current| current.max(candidate)));
    }
  };
  if let Ok(meta) = fs::symlink_metadata(path) {
    update_newest(
      &mut newest,
      meta.modified().ok().and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)),
    );
  }
  for entry in plain_entries(path) {
    let Ok(meta) = fs::symlink_metadata(entry.path()) else {
      continue;
    };
    let modified = meta.modified().ok().and_then(|time| time.duration_since(UNIX_EPOCH).ok())
      .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX));
    update_newest(&mut newest, modified);
    if meta.is_dir() {
      let (child_bytes, child_newest) = scan_cache_folder(&entry.path());
      total = total.saturating_add(child_bytes);
      update_newest(&mut newest, child_newest);
    } else if meta.is_file() {
      total = total.saturating_add(meta.len());
    }
  }
  (total, newest)
}

fn reclaimable_folders(app_data_dir: &Path) -> Vec<CacheFolder> {
  let mut result = Vec::new();
  for profile in plain_entries(&app_data_dir.join("profiles")) {
    let profile_path = profile.path();
    if !is_plain_directory(&profile_path) {
      continue;
    }
    let Some(profile_id) = profile.file_name().to_str().map(str::to_owned) else {
      continue;
    };
    let webview_root = profile_path.join("EBWebView");
    if !is_plain_directory(&webview_root) {
      continue;
    }
    for rel in RECLAIMABLE_CACHE_DIRS {
      let cache = webview_root.join(rel);
      if is_plain_directory(&cache) {
        result.push(CacheFolder { profile: profile_id.clone(), relative: rel, path: cache });
      }
    }
  }
  result
}

fn profile_ids(app_data_dir: &Path) -> HashSet<String> {
  plain_entries(&app_data_dir.join("profiles"))
    .into_iter()
    .filter(|entry| is_plain_directory(&entry.path()))
    .filter_map(|entry| entry.file_name().into_string().ok())
    .collect()
}

fn cache_key(profile: &str, relative: &str) -> String {
  format!("{profile}/{relative}")
}

fn marker_age_ms(app_data_dir: &Path) -> Option<u64> {
  let marker = app_data_dir.join(CACHE_SWEEP_MARKER);
  let modified = fs::metadata(marker).ok()?.modified().ok()?;
  let ms = modified.duration_since(UNIX_EPOCH).ok()?.as_millis();
  u64::try_from(ms).ok()
}

fn load_state(app_data_dir: &Path) -> MaintenanceState {
  let path = app_data_dir.join(MAINTENANCE_STATE_FILE);
  if let Ok(raw) = fs::read_to_string(&path) {
    if let Ok(mut state) = serde_json::from_str::<MaintenanceState>(&raw) {
      if state.version == 2 {
        state.legacy_success_ms = None;
        return state;
      }
    }
  }
  MaintenanceState { legacy_success_ms: marker_age_ms(app_data_dir), ..Default::default() }
}

fn write_state(app_data_dir: &Path, state: &MaintenanceState) -> std::io::Result<()> {
  let bytes = serde_json::to_vec(state).map_err(std::io::Error::other)?;
  let path = app_data_dir.join(MAINTENANCE_STATE_FILE);
  let temp = app_data_dir.join(format!("{MAINTENANCE_STATE_FILE}.tmp"));
  fs::write(&temp, bytes)?;
  if fs::rename(&temp, &path).is_err() {
    // Some Windows configurations do not replace an existing destination in
    // one rename. Keep the old state until the replacement is ready.
    let _ = fs::remove_file(&path);
    fs::rename(&temp, &path)?;
  }
  // Preserve the v1 marker for older builds and for status fallback after a
  // future state-file migration. The v2 state remains authoritative.
  let _ = fs::write(app_data_dir.join(CACHE_SWEEP_MARKER), b"v2\n");
  Ok(())
}

fn retry_delay(failures: u32) -> Duration {
  let exponent = failures.saturating_sub(1).min(6);
  FAILURE_RETRY_BASE.saturating_mul(1_u32 << exponent).min(FAILURE_RETRY_MAX)
}

fn fallback_success_ms(state: &MaintenanceState) -> Option<u64> {
  state.last_success_ms.or(state.legacy_success_ms)
}

fn entry_is_due(
  entry: Option<&CacheEntryState>, legacy_success_ms: Option<u64>, now_ms: u64,
) -> bool {
  let min_gap = ms(CACHE_SWEEP_MIN_AGE);
  let Some(entry) = entry else {
    return legacy_success_ms.map_or(true, |success| now_ms >= success.saturating_add(min_gap));
  };
  if entry.failures > 0 {
    return now_ms >= entry.retry_after_ms;
  }
  entry.last_success_ms.map_or(true, |success| now_ms >= success.saturating_add(min_gap))
}

fn recompute_last_success(state: &mut MaintenanceState) {
  state.last_success_ms = state
    .entries
    .values()
    .filter_map(|entry| entry.last_success_ms)
    .max()
    .or(state.legacy_success_ms);
}

fn clear_locked(app_data_dir: &Path, now_ms: u64) -> WebviewCacheClearResult {
  let mut result = WebviewCacheClearResult { freed_bytes: 0, removed: 0, failed: 0 };
  let mut state = load_state(app_data_dir);
  let mut changed = false;
  for folder in reclaimable_folders(app_data_dir) {
    let key = cache_key(&folder.profile, folder.relative);
    let (before, _) = scan_cache_folder(&folder.path);
    match fs::remove_dir_all(&folder.path) {
      Ok(()) => {
        result.removed += 1;
        result.freed_bytes = result.freed_bytes.saturating_add(before);
        state.entries.insert(
          key,
          CacheEntryState { last_success_ms: Some(now_ms), failures: 0, retry_after_ms: 0 },
        );
      }
      Err(_) => {
        let (after, _) = scan_cache_folder(&folder.path);
        result.failed += 1;
        result.freed_bytes = result.freed_bytes.saturating_add(before.saturating_sub(after));
        let entry = state.entries.entry(key).or_default();
        entry.failures = entry.failures.saturating_add(1);
        entry.retry_after_ms = now_ms.saturating_add(ms(retry_delay(entry.failures)));
      }
    }
    changed = true;
  }
  if changed {
    state.last_attempt_ms = now_ms;
    recompute_last_success(&mut state);
    let _ = write_state(app_data_dir, &state);
  } else if !app_data_dir.join(MAINTENANCE_STATE_FILE).exists() {
    state.last_attempt_ms = now_ms;
    let _ = write_state(app_data_dir, &state);
  }
  invalidate_status_cache();
  result
}

/// Explicit user-triggered cleanup uses the same allow-list and gate as the
/// background worker and reports how many bytes were actually reclaimed.
pub(crate) fn clear_reclaimable_caches(app_data_dir: &Path) -> WebviewCacheClearResult {
  let _guard = lock_unpoisoned(&MAINTENANCE_GATE);
  clear_locked(app_data_dir, now_ms())
}

fn scan_status(app_data_dir: &Path) -> WebviewCacheStatus {
  let folders = reclaimable_folders(app_data_dir);
  let existing_keys = folders
    .iter()
    .map(|folder| cache_key(&folder.profile, folder.relative))
    .collect::<HashSet<_>>();
  let state = load_state(app_data_dir);
  let cache_bytes = folders.iter().map(|folder| scan_cache_folder(&folder.path).0)
    .fold(0_u64, u64::saturating_add);
  let pending_retry_dirs = state.entries.iter()
    .filter(|(key, entry)| entry.failures > 0 && existing_keys.contains(*key))
    .count();
  WebviewCacheStatus {
    cache_bytes,
    cache_dir_count: folders.len(),
    profile_count: profile_ids(app_data_dir).len(),
    // `write_state` touches the legacy marker even after a failed attempt.
    // Only the v2 success timestamp (or a genuine pre-v2 marker from
    // `load_state`) may be reported as a successful cleanup.
    last_cleaned_at_ms: fallback_success_ms(&state),
    auto_clean_days: CACHE_SWEEP_MIN_AGE.as_secs() / 86_400,
    auto_clean_threshold_bytes: AUTO_CLEAN_PROFILE_THRESHOLD_BYTES,
    pending_retry_dirs,
  }
}

/// Cached view of the reclaimable cache roots. This never opens WebView
/// databases or follows links outside a checked profile directory. The scan
/// runs off the UI thread in the Tauri command; callers may request a fresh
/// value after the 15-second TTL.
pub(crate) fn cache_status(app_data_dir: &Path) -> WebviewCacheStatus {
  if let Some((cached_root, at, value)) = lock_unpoisoned(status_cache()).as_ref() {
    if cached_root == app_data_dir && at.elapsed() < STATUS_CACHE_TTL {
      return value.clone();
    }
  }
  let value = scan_status(app_data_dir);
  *lock_unpoisoned(status_cache()) = Some((app_data_dir.to_path_buf(), Instant::now(), value.clone()));
  value
}

fn prune_state_entries(state: &mut MaintenanceState, profiles: &HashSet<String>) -> bool {
  let before = state.entries.len();
  state.entries.retain(|key, _| {
    key.split_once('/').is_some_and(|(profile, _)| profiles.contains(profile))
  });
  before != state.entries.len()
}

fn sweep_if_due_at<F>(
  app_data_dir: &Path, now_ms: u64, min_profile_bytes: u64, is_profile_active: &F,
) -> std::io::Result<bool>
where
  F: Fn(&str) -> bool,
{
  let mut state = load_state(app_data_dir);
  let profiles = profile_ids(app_data_dir);
  let mut changed = prune_state_entries(&mut state, &profiles);
  let existing_keys = reclaimable_folders(app_data_dir)
    .into_iter()
    .map(|folder| cache_key(&folder.profile, folder.relative))
    .collect::<HashSet<_>>();
  let entries_before_prune = state.entries.len();
  state.entries.retain(|key, _| existing_keys.contains(key));
  changed |= entries_before_prune != state.entries.len();
  let mut attempted = false;
  let active_grace_ms = ms(CACHE_ACTIVITY_GRACE);
  for profile in &profiles {
    if is_profile_active(profile) {
      continue;
    }
    let webview_root = app_data_dir.join("profiles").join(profile).join("EBWebView");
    if !is_plain_directory(&webview_root) {
      continue;
    }
    let mut folders = Vec::new();
    let mut newest_activity = 0_u64;
    for rel in RECLAIMABLE_CACHE_DIRS {
      let path = webview_root.join(rel);
      if !is_plain_directory(&path) {
        continue;
      }
      let (bytes, newest) = scan_cache_folder(&path);
      newest_activity = newest_activity.max(newest.unwrap_or(0));
      folders.push((rel, path, bytes));
    }
    let profile_bytes = folders.iter().map(|(_, _, bytes)| *bytes)
      .fold(0_u64, u64::saturating_add);
    if newest_activity > 0 && now_ms < newest_activity.saturating_add(active_grace_ms) {
      continue;
    }
    let has_pending_retry = folders.iter().any(|(rel, _, _)| {
      state.entries.get(&cache_key(profile, rel)).is_some_and(|entry| entry.failures > 0)
    });
    if profile_bytes < min_profile_bytes && !has_pending_retry {
      continue;
    }
    for (rel, path, before) in folders {
      let key = cache_key(profile, rel);
      if !entry_is_due(state.entries.get(&key), state.legacy_success_ms, now_ms) {
        continue;
      }
      attempted = true;
      match fs::remove_dir_all(&path) {
        Ok(()) => {
          state.entries.insert(
            key,
            CacheEntryState { last_success_ms: Some(now_ms), failures: 0, retry_after_ms: 0 },
          );
          // Only a completed sweep advances last_success_ms.
          state.last_success_ms = Some(state.last_success_ms.map_or(now_ms, |old| old.max(now_ms)));
          changed = true;
        }
        Err(_) => {
          let entry = state.entries.entry(key).or_default();
          entry.failures = entry.failures.saturating_add(1);
          entry.retry_after_ms = now_ms.saturating_add(ms(retry_delay(entry.failures)));
          changed = true;
        }
      }
    }
  }
  if attempted {
    state.last_attempt_ms = now_ms;
  }
  recompute_last_success(&mut state);
  if changed {
    write_state(app_data_dir, &state)?;
    invalidate_status_cache();
  }
  Ok(attempted)
}

/// Background pass: if a manual clear (or another worker tick) owns the gate,
/// leave it alone rather than queueing more disk work.
fn background_sweep_due<F>(app_data_dir: &Path, now_ms: u64, is_profile_active: &F) -> bool
where
  F: Fn(&str) -> bool,
{
  let Some(_guard) = try_lock_unpoisoned(&MAINTENANCE_GATE) else {
    return false;
  };
  sweep_if_due_at(app_data_dir, now_ms, AUTO_CLEAN_PROFILE_THRESHOLD_BYTES, is_profile_active)
    .unwrap_or(false)
}

/// Start the desktop maintenance worker. It deliberately sleeps before the
/// first pass so application startup is never delayed by disk activity. The
/// `is_profile_active` closure lets the host protect profiles whose WebViews
/// are still alive in the warm pool.
pub(crate) fn start_background_maintenance<F>(app_data_dir: PathBuf, is_profile_active: F)
where
  F: Fn(&str) -> bool + Send + 'static,
{
  let _ = thread::Builder::new()
    .name("webview-cache-maintenance".into())
    .spawn(move || {
      thread::sleep(INITIAL_DELAY);
      loop {
        let root = app_data_dir.clone();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
          let _ = background_sweep_due(&root, now_ms(), &is_profile_active);
        }));
        thread::sleep(CACHE_CHECK_PERIOD);
      }
    });
}

/// Direct sweeper retained for callers/tests that need an explicit allow-list
/// pass. It bypasses the automatic activity/threshold policy and remains
/// deliberately narrow: only checked directories in the allow-list are removed.
pub(crate) fn sweep_reclaimable_caches(app_data_dir: &Path) -> CacheSweepStats {
  let mut stats = CacheSweepStats::default();
  for folder in reclaimable_folders(app_data_dir) {
    let before = scan_cache_folder(&folder.path).0;
    match fs::remove_dir_all(&folder.path) {
      Ok(()) => {
        stats.removed += 1;
        stats.freed_bytes = stats.freed_bytes.saturating_add(before);
      }
      Err(_) => stats.failed += 1,
    }
  }
  if stats.removed > 0 || stats.failed > 0 {
    invalidate_status_cache();
  }
  stats
}

#[cfg(test)]
mod tests {
  use super::*;

  fn scratch(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("maam-{name}-{}", std::process::id()))
  }

  fn webview(root: &Path, profile: &str) -> PathBuf {
    root.join("profiles").join(profile).join("EBWebView")
  }

  fn write_over_threshold(path: &Path) {
    fs::write(path, vec![b'x'; AUTO_CLEAN_PROFILE_THRESHOLD_BYTES as usize + 1]).unwrap();
  }

  #[test]
  fn sweep_is_narrow_per_profile_and_serialized() {
    let root = scratch("cache-sweep");
    let _ = fs::remove_dir_all(&root);
    let first = webview(&root, "account-1");
    let second = webview(&root, "account-2");
    fs::create_dir_all(first.join("Default/Cache/Cache_Data")).unwrap();
    fs::create_dir_all(first.join("component_crx_cache")).unwrap();
    fs::create_dir_all(first.join("Default/Network")).unwrap();
    fs::create_dir_all(first.join("Default/IndexedDB")).unwrap();
    write_over_threshold(&first.join("Default/Cache/Cache_Data/blob"));
    fs::write(first.join("component_crx_cache/blob"), b"disposable").unwrap();
    fs::write(first.join("Default/Network/Cookies"), b"account-session").unwrap();
    fs::write(first.join("Default/IndexedDB/data"), b"account-data").unwrap();
    fs::create_dir_all(second.join("Default/Cache")).unwrap();
    write_over_threshold(&second.join("Default/Cache/blob"));

    let now = now_ms().saturating_add(ms(CACHE_SWEEP_MIN_AGE + CACHE_ACTIVITY_GRACE)) + 10_000;
    // The gate is held by a manual caller: a background tick must not queue or
    // start a competing sweep.
    {
      let _gate = lock_unpoisoned(&MAINTENANCE_GATE);
      assert!(!background_sweep_due(&root, now, &|_| false));
      assert!(first.join("Default/Cache").exists());
    }
    // An active warm-pool profile is left untouched; an idle profile is swept.
    assert!(background_sweep_due(&root, now, &|profile| profile == "account-1"));
    assert!(first.join("Default/Cache").exists());
    assert!(!second.join("Default/Cache").exists());
    assert!(background_sweep_due(&root, now + 1_000, &|_| false));
    assert!(!first.join("Default/Cache").exists());
    assert!(!first.join("component_crx_cache").exists());
    assert!(first.join("Default/Network/Cookies").exists());
    assert!(first.join("Default/IndexedDB/data").exists());
    assert!(root.join(MAINTENANCE_STATE_FILE).exists());

    // A newly written cache is not swept again inside its per-profile window.
    fs::create_dir_all(first.join("Default/Cache")).unwrap();
    write_over_threshold(&first.join("Default/Cache/new"));
    let later = now + ms(CACHE_SWEEP_MIN_AGE) + 10_000;
    assert!(!background_sweep_due(&root, now + 60_000, &|_| true));
    assert!(first.join("Default/Cache/new").exists());
    assert!(background_sweep_due(&root, later + ms(CACHE_ACTIVITY_GRACE), &|_| false));
    assert!(!first.join("Default/Cache").exists());
    let _ = fs::remove_dir_all(&root);
  }

  #[test]
  fn small_profiles_are_auto_skipped_but_manual_clear_always_works() {
    let root = scratch("cache-threshold");
    let _ = fs::remove_dir_all(&root);
    let cache = webview(&root, "small").join("Default/Cache");
    fs::create_dir_all(&cache).unwrap();
    fs::write(cache.join("blob"), b"small").unwrap();
    let now = now_ms().saturating_add(ms(CACHE_SWEEP_MIN_AGE + CACHE_ACTIVITY_GRACE)) + 10_000;
    assert!(!background_sweep_due(&root, now, &|_| false));
    assert!(cache.exists());
    let result = clear_reclaimable_caches(&root);
    assert_eq!(result.removed, 1);
    assert_eq!(result.failed, 0);
    assert!(!cache.exists());
    let status = scan_status(&root);
    assert!(status.last_cleaned_at_ms.is_some());
    assert_eq!(status.pending_retry_dirs, 0);
    let _ = fs::remove_dir_all(&root);
  }

  #[test]
  fn failed_directories_back_off_per_profile_and_recent_activity_is_respected() {
    let now = 10_000_000_u64;
    let mut entry = CacheEntryState::default();
    entry.failures = 1;
    entry.retry_after_ms = now + ms(retry_delay(entry.failures));
    assert!(!entry_is_due(Some(&entry), None, now));
    assert!(entry_is_due(Some(&entry), None, entry.retry_after_ms));
    entry.failures += 1;
    assert_eq!(retry_delay(entry.failures), FAILURE_RETRY_BASE * 2);
    for _ in 0..20 {
      entry.failures = entry.failures.saturating_add(1);
    }
    assert_eq!(retry_delay(entry.failures), FAILURE_RETRY_MAX);
    entry.failures = 0;
    entry.last_success_ms = Some(now);
    assert!(!entry_is_due(Some(&entry), None, now + ms(CACHE_SWEEP_MIN_AGE) - 1));
    assert!(entry_is_due(Some(&entry), None, now + ms(CACHE_SWEEP_MIN_AGE)));

    let root = scratch("cache-backoff");
    let _ = fs::remove_dir_all(&root);
    let cache = webview(&root, "recent").join("Default/Cache");
    fs::create_dir_all(&cache).unwrap();
    write_over_threshold(&cache.join("blob"));
    let actual_now = now_ms();
    // Recent files are left alone even when the rest of the policy is due.
    assert!(!background_sweep_due(&root, actual_now, &|_| false));
    assert!(cache.exists());
    let _ = fs::remove_dir_all(&root);
  }

  #[test]
  fn failed_attempts_are_not_reported_as_success_and_stale_retries_are_pruned() {
    let root = scratch("cache-status-state");
    let _ = fs::remove_dir_all(&root);
    let cache = webview(&root, "account-status").join("Default/Cache");
    fs::create_dir_all(&cache).unwrap();
    let now = now_ms();
    let key = "account-status/Default/Cache".to_string();
    let mut state = MaintenanceState::default();
    state.entries.insert(
      key.clone(),
      CacheEntryState {
        last_success_ms: None,
        failures: 1,
        retry_after_ms: now + ms(FAILURE_RETRY_BASE),
      },
    );
    state.last_attempt_ms = now;
    write_state(&root, &state).unwrap();
    let failed = scan_status(&root);
    assert_eq!(failed.last_cleaned_at_ms, None);
    assert_eq!(failed.pending_retry_dirs, 1);

    // A stale entry for a directory that no longer exists is not pending.
    state.entries.insert(
      "removed-account/Default/Cache".to_string(),
      state.entries[&key].clone(),
    );
    write_state(&root, &state).unwrap();
    assert_eq!(scan_status(&root).pending_retry_dirs, 1);

    state.entries.insert(
      key,
      CacheEntryState {
        last_success_ms: Some(now),
        failures: 0,
        retry_after_ms: 0,
      },
    );
    recompute_last_success(&mut state);
    write_state(&root, &state).unwrap();
    let succeeded = scan_status(&root);
    assert_eq!(succeeded.last_cleaned_at_ms, Some(now));
    assert_eq!(succeeded.pending_retry_dirs, 0);
    let _ = fs::remove_dir_all(&root);
  }
}
