//! Low-priority maintenance for disposable Chromium profile caches.
//!
//! Only a fixed allow-list of cache directories below
//! `<app-data>/profiles/<id>/EBWebView` is considered. Cookies, storage,
//! IndexedDB, local/session storage, network state, preferences and the
//! database are never touched. Manual and automatic work are serialized.
//! Settings reads a background snapshot instead of walking every profile.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, TryLockError};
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
const AUTO_CLEAN_PROFILE_THRESHOLD_BYTES: u64 = 8 * 1024 * 1024;
/// One automatic pass removes at most this many directories or this much
/// reclaimable material. A single oversized directory is allowed so progress
/// is guaranteed; the following pass waits for the cooldown below.
const AUTO_CLEAN_MAX_DIRS_PER_PASS: usize = 12;
const AUTO_CLEAN_MAX_BYTES_PER_PASS: u64 = 128 * 1024 * 1024;
const AUTO_CLEAN_BUDGET_COOLDOWN: Duration = Duration::from_secs(2 * 60);
const HINT_ACTIVE_RETRY: Duration = Duration::from_secs(60);
const GATE_RETRY: Duration = Duration::from_secs(2);
const MANUAL_BATCH_PAUSE: Duration = Duration::from_millis(12);
const STATUS_SCAN_NOT_READY_BYTES: u64 = 0;

/// Directories verified to contain only regenerable Chromium cache material.
/// Keep this list narrow: never add Network, Local Storage, IndexedDB,
/// Session Storage, Service Worker, Speech or blob storage here.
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

static MAINTENANCE_GATE: Mutex<()> = Mutex::new(());
static STATUS_SNAPSHOTS: OnceLock<Mutex<BTreeMap<PathBuf, WebviewCacheStatus>>> = OnceLock::new();
static MANUAL_JOB: OnceLock<Mutex<ManualJobState>> = OnceLock::new();
static HINTED_PROFILES: OnceLock<Mutex<BTreeSet<String>>> = OnceLock::new();
static WORKER_WAKE: OnceLock<(Mutex<u64>, Condvar)> = OnceLock::new();
static NEXT_AUTO_CHECK_MS: AtomicU64 = AtomicU64::new(0);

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
  pub(crate) snapshot_ready: bool,
  pub(crate) scanned_at_ms: Option<u64>,
  pub(crate) next_auto_check_at_ms: Option<u64>,
  pub(crate) next_clean_at_ms: Option<u64>,
  pub(crate) next_retry_at_ms: Option<u64>,
  pub(crate) auto_check_interval_hours: u64,
  pub(crate) auto_clean_grace_mins: u64,
  pub(crate) auto_clean_max_bytes_per_pass: u64,
  pub(crate) auto_clean_max_dirs_per_pass: usize,
  pub(crate) manual_clear_running: bool,
  pub(crate) manual_clear_job_id: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WebviewCacheClearResult {
  pub(crate) job_id: u64,
  pub(crate) freed_bytes: u64,
  pub(crate) removed: usize,
  pub(crate) failed: usize,
  pub(crate) skipped_in_use: usize,
  pub(crate) skipped_recent: usize,
  pub(crate) cancelled: bool,
  pub(crate) forced: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WebviewCacheClearProgress {
  pub(crate) job_id: u64,
  pub(crate) forced: bool,
  pub(crate) stage: &'static str,
  pub(crate) processed_profiles: usize,
  pub(crate) total_profiles: usize,
  pub(crate) percent: u8,
  pub(crate) freed_bytes: u64,
  pub(crate) removed: usize,
  pub(crate) failed: usize,
  pub(crate) skipped_in_use: usize,
  pub(crate) skipped_recent: usize,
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

struct ManualJobState {
  active: bool,
  next_id: u64,
  cancel: Arc<AtomicBool>,
}

impl Default for ManualJobState {
  fn default() -> Self {
    Self { active: false, next_id: 0, cancel: Arc::new(AtomicBool::new(false)) }
  }
}

/// Keeps the process-wide "manual job active" flag honest even if the blocking
/// task unwinds. The settings page can therefore rediscover a running job after
/// the modal is closed and reopened.
pub(crate) struct ManualJobGuard {
  id: u64,
}

impl ManualJobGuard {
  pub(crate) fn id(&self) -> u64 {
    self.id
  }
}

impl Drop for ManualJobGuard {
  fn drop(&mut self) {
    let mut job = lock_unpoisoned(manual_job_state());
    if job.active && job.next_id == self.id {
      job.active = false;
    }
  }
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

fn manual_job_state() -> &'static Mutex<ManualJobState> {
  MANUAL_JOB.get_or_init(|| Mutex::new(ManualJobState::default()))
}

/// Register a manual job before it is handed to the blocking thread so an
/// immediate cancel request cannot race with worker startup.
pub(crate) fn begin_manual_job() -> Result<(ManualJobGuard, Arc<AtomicBool>), String> {
  let mut job = lock_unpoisoned(manual_job_state());
  if job.active {
    return Err("已有缓存清理任务正在运行，请等待完成或先取消该任务。".to_string());
  }
  job.next_id = job.next_id.wrapping_add(1).max(1);
  let cancel = Arc::new(AtomicBool::new(false));
  job.cancel = Arc::clone(&cancel);
  job.active = true;
  Ok((ManualJobGuard { id: job.next_id }, cancel))
}

pub(crate) fn request_cancel_manual_job() -> bool {
  let job = lock_unpoisoned(manual_job_state());
  if job.active {
    job.cancel.store(true, Ordering::Release);
    true
  } else {
    false
  }
}

fn status_snapshots() -> &'static Mutex<BTreeMap<PathBuf, WebviewCacheStatus>> {
  STATUS_SNAPSHOTS.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn next_auto_check() -> Option<u64> {
  let value = NEXT_AUTO_CHECK_MS.load(Ordering::Relaxed);
  (value != 0).then_some(value)
}

fn set_next_auto_check_ms(value: u64) {
  NEXT_AUTO_CHECK_MS.store(value, Ordering::Relaxed);
}

fn unavailable_status() -> WebviewCacheStatus {
  WebviewCacheStatus {
    cache_bytes: STATUS_SCAN_NOT_READY_BYTES,
    cache_dir_count: 0,
    profile_count: 0,
    last_cleaned_at_ms: None,
    auto_clean_days: CACHE_SWEEP_MIN_AGE.as_secs() / 86_400,
    auto_clean_threshold_bytes: AUTO_CLEAN_PROFILE_THRESHOLD_BYTES,
    pending_retry_dirs: 0,
    snapshot_ready: false,
    scanned_at_ms: None,
    next_auto_check_at_ms: None,
    next_clean_at_ms: None,
    next_retry_at_ms: None,
    auto_check_interval_hours: CACHE_CHECK_PERIOD.as_secs() / 3_600,
    auto_clean_grace_mins: CACHE_ACTIVITY_GRACE.as_secs() / 60,
    auto_clean_max_bytes_per_pass: AUTO_CLEAN_MAX_BYTES_PER_PASS,
    auto_clean_max_dirs_per_pass: AUTO_CLEAN_MAX_DIRS_PER_PASS,
    manual_clear_running: false,
    manual_clear_job_id: None,
  }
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

fn modified_ms(meta: &fs::Metadata) -> Option<u64> {
  meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()
    .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
}

fn update_newest(newest: &mut Option<u64>, candidate: Option<u64>) {
  if let Some(candidate) = candidate {
    *newest = Some(newest.map_or(candidate, |current| current.max(candidate)));
  }
}

fn update_earliest(current: &mut Option<u64>, candidate: u64) {
  *current = Some(current.map_or(candidate, |existing| existing.min(candidate)));
}

/// Cancellable recursive scan. Returns `None` as soon as cancellation is
/// observed, so a large cache tree cannot hold the manual job indefinitely.
fn scan_cache_folder_with_cancel(path: &Path, cancel: &AtomicBool) -> Option<(u64, Option<u64>)> {
  if cancel.load(Ordering::Relaxed) {
    return None;
  }
  let mut total = 0_u64;
  let mut newest = None;
  if let Ok(meta) = fs::symlink_metadata(path) {
    update_newest(&mut newest, modified_ms(&meta));
  }
  for entry in plain_entries(path) {
    if cancel.load(Ordering::Relaxed) {
      return None;
    }
    let Ok(meta) = fs::symlink_metadata(entry.path()) else {
      continue;
    };
    update_newest(&mut newest, modified_ms(&meta));
    if meta.is_dir() {
      let (child_bytes, child_newest) = scan_cache_folder_with_cancel(&entry.path(), cancel)?;
      total = total.saturating_add(child_bytes);
      update_newest(&mut newest, child_newest);
    } else if meta.is_file() {
      total = total.saturating_add(meta.len());
    }
  }
  Some((total, newest))
}

/// Return both the logical byte total and the newest modification time found
/// beneath a disposable cache folder. The timestamp is used to avoid sweeping
/// a profile while Chromium is still writing cache files for it.
fn scan_cache_folder(path: &Path) -> (u64, Option<u64>) {
  static NEVER_CANCELLED: AtomicBool = AtomicBool::new(false);
  scan_cache_folder_with_cancel(path, &NEVER_CANCELLED).unwrap_or((0, None))
}

fn within_activity_grace(newest: Option<u64>, now_ms: u64) -> bool {
  newest.is_some_and(|last| now_ms < last.saturating_add(ms(CACHE_ACTIVITY_GRACE)))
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

fn profile_ids(app_data_dir: &Path) -> Vec<String> {
  let mut ids = plain_entries(&app_data_dir.join("profiles"))
    .into_iter()
    .filter(|entry| is_plain_directory(&entry.path()))
    .filter_map(|entry| entry.file_name().into_string().ok())
    .collect::<Vec<_>>();
  ids.sort();
  ids
}

fn cache_key(profile: &str, relative: &str) -> String {
  format!("{profile}/{relative}")
}

fn marker_age_ms(app_data_dir: &Path) -> Option<u64> {
  let marker = app_data_dir.join(CACHE_SWEEP_MARKER);
  modified_ms(&fs::metadata(marker).ok()?)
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
  let latest = state
    .entries
    .values()
    .filter_map(|entry| entry.last_success_ms)
    .max();
  state.last_success_ms = match (state.last_success_ms, latest, state.legacy_success_ms) {
    (Some(previous), Some(latest), _) => Some(previous.max(latest)),
    (Some(previous), None, _) => Some(previous),
    (None, Some(latest), _) => Some(latest),
    (None, None, legacy) => legacy,
  };
}

/// Earliest time the periodic sweep could consider one of this profile's
/// existing cache directories. This is an estimate for the settings page:
/// an active WebView and a per-pass budget can delay actual deletion.
fn profile_next_auto_clean_ms(
  folders: &[&CacheFolder],
  profile_bytes: u64,
  newest_activity: Option<u64>,
  state: &MaintenanceState,
  now_ms: u64,
) -> Option<u64> {
  let has_pending_retry = folders.iter().any(|folder| {
    state
      .entries
      .get(&cache_key(&folder.profile, folder.relative))
      .is_some_and(|entry| entry.failures > 0)
  });
  if profile_bytes < AUTO_CLEAN_PROFILE_THRESHOLD_BYTES && !has_pending_retry {
    return None;
  }
  let recent_until = newest_activity
    .map(|last| last.saturating_add(ms(CACHE_ACTIVITY_GRACE)).saturating_add(1))
    .unwrap_or(now_ms);
  let min_gap = ms(CACHE_SWEEP_MIN_AGE);
  let mut earliest: Option<u64> = None;
  for folder in folders {
    let key = cache_key(&folder.profile, folder.relative);
    let cooldown_until = match state.entries.get(&key) {
      Some(entry) if entry.failures > 0 => entry.retry_after_ms,
      Some(entry) => entry
        .last_success_ms
        .map_or(now_ms, |success| success.saturating_add(min_gap)),
      None => state
        .legacy_success_ms
        .map_or(now_ms, |success| success.saturating_add(min_gap)),
    };
    let eligible = cooldown_until.max(recent_until).max(now_ms);
    update_earliest(&mut earliest, eligible);
  }
  earliest
}

fn scan_status(app_data_dir: &Path) -> WebviewCacheStatus {
  let now_ms = now_ms();
  let folders = reclaimable_folders(app_data_dir);
  let existing_keys = folders
    .iter()
    .map(|folder| cache_key(&folder.profile, folder.relative))
    .collect::<HashSet<_>>();
  let state = load_state(app_data_dir);
  let mut by_profile = BTreeMap::<&str, (u64, Option<u64>, Vec<&CacheFolder>)>::new();
  for folder in &folders {
    let (bytes, newest) = scan_cache_folder(&folder.path);
    let entry = by_profile.entry(folder.profile.as_str()).or_default();
    entry.0 = entry.0.saturating_add(bytes);
    update_newest(&mut entry.1, newest);
    entry.2.push(folder);
  }
  let cache_bytes = by_profile
    .values()
    .map(|(bytes, _, _)| *bytes)
    .fold(0_u64, u64::saturating_add);
  let next_clean_at_ms = by_profile
    .values()
    .filter_map(|(bytes, newest, profile_folders)| {
      profile_next_auto_clean_ms(profile_folders, *bytes, *newest, &state, now_ms)
    })
    .min();
  let pending = state.entries.iter()
    .filter(|(key, entry)| entry.failures > 0 && existing_keys.contains(*key))
    .collect::<Vec<_>>();
  let next_retry_at_ms = pending.iter().map(|(_, entry)| entry.retry_after_ms).min();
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
    pending_retry_dirs: pending.len(),
    snapshot_ready: true,
    scanned_at_ms: Some(now_ms),
    next_auto_check_at_ms: next_auto_check(),
    next_clean_at_ms,
    next_retry_at_ms,
    auto_check_interval_hours: CACHE_CHECK_PERIOD.as_secs() / 3_600,
    auto_clean_grace_mins: CACHE_ACTIVITY_GRACE.as_secs() / 60,
    auto_clean_max_bytes_per_pass: AUTO_CLEAN_MAX_BYTES_PER_PASS,
    auto_clean_max_dirs_per_pass: AUTO_CLEAN_MAX_DIRS_PER_PASS,
    manual_clear_running: false,
    manual_clear_job_id: None,
  }
}

/// Called only by the background maintenance thread (or a manual worker after
/// it has changed disk). Readers never trigger a recursive scan themselves.
fn refresh_status_snapshot(app_data_dir: &Path) -> WebviewCacheStatus {
  let value = scan_status(app_data_dir);
  lock_unpoisoned(status_snapshots()).insert(app_data_dir.to_path_buf(), value.clone());
  value
}

/// Fast settings read. A cold process or a different data directory reports
/// `snapshot_ready = false`; it never walks the profiles on the request path.
pub(crate) fn cache_status(app_data_dir: &Path) -> WebviewCacheStatus {
  let mut value = lock_unpoisoned(status_snapshots())
    .get(app_data_dir)
    .cloned()
    .unwrap_or_else(unavailable_status);
  value.next_auto_check_at_ms = next_auto_check();
  let (running, job_id) = {
    let job = lock_unpoisoned(manual_job_state());
    (job.active, job.active.then_some(job.next_id))
  };
  value.manual_clear_running = running;
  value.manual_clear_job_id = job_id;
  value
}

fn prune_state_entries(state: &mut MaintenanceState, profiles: &HashSet<String>) -> bool {
  let before = state.entries.len();
  state.entries.retain(|key, _| {
    key.split_once('/').is_some_and(|(profile, _)| profiles.contains(profile))
  });
  before != state.entries.len()
}

#[derive(Debug, Clone, Copy)]
struct SweepBudget {
  max_dirs: usize,
  max_bytes: u64,
}

const UNLIMITED_SWEEP_BUDGET: SweepBudget =
  SweepBudget { max_dirs: usize::MAX, max_bytes: u64::MAX };

#[derive(Debug, Default)]
struct SweepPassOutcome {
  attempted: bool,
  changed: bool,
  budget_exhausted: bool,
  next_hint_wake_ms: Option<u64>,
  keep_hints: BTreeSet<String>,
}

fn sweep_if_due_at_with_policy<F>(
  app_data_dir: &Path,
  now_ms: u64,
  min_profile_bytes: u64,
  is_profile_active: &F,
  hinted: &BTreeSet<String>,
  budget: SweepBudget,
) -> std::io::Result<SweepPassOutcome>
where
  F: Fn(&str) -> bool,
{
  let mut state = load_state(app_data_dir);
  let profiles = profile_ids(app_data_dir);
  let profile_set = profiles.iter().cloned().collect::<HashSet<_>>();
  let mut changed = prune_state_entries(&mut state, &profile_set);
  let existing_keys = reclaimable_folders(app_data_dir)
    .into_iter()
    .map(|folder| cache_key(&folder.profile, folder.relative))
    .collect::<HashSet<_>>();
  let entries_before_prune = state.entries.len();
  state.entries.retain(|key, _| existing_keys.contains(key));
  changed |= entries_before_prune != state.entries.len();

  let mut order = profiles;
  // A just-evicted warm profile is handled first, but never before the same
  // safety rules as the periodic pass.
  order.sort_by_key(|profile| (!hinted.contains(profile), profile.clone()));
  let mut outcome = SweepPassOutcome::default();
  let mut used_dirs = 0_usize;
  let mut used_bytes = 0_u64;
  let mut budget_hit = false;

  'profiles: for profile in &order {
    let is_hinted = hinted.contains(profile);
    if is_profile_active(profile) {
      if is_hinted {
        outcome.keep_hints.insert(profile.clone());
        update_earliest(&mut outcome.next_hint_wake_ms, now_ms.saturating_add(ms(HINT_ACTIVE_RETRY)));
      }
      continue;
    }
    let webview_root = app_data_dir.join("profiles").join(profile).join("EBWebView");
    if !is_plain_directory(&webview_root) {
      continue;
    }
    let mut folders = Vec::new();
    let mut newest_activity = None;
    for rel in RECLAIMABLE_CACHE_DIRS {
      let path = webview_root.join(rel);
      if !is_plain_directory(&path) {
        continue;
      }
      let (bytes, newest) = scan_cache_folder(&path);
      update_newest(&mut newest_activity, newest);
      folders.push((rel, path, bytes));
    }
    if folders.is_empty() {
      continue;
    }
    // The account may have been opened while its cache directories were being
    // scanned. Re-check before making the delete decision.
    if is_profile_active(profile) {
      if is_hinted {
        outcome.keep_hints.insert(profile.clone());
        update_earliest(&mut outcome.next_hint_wake_ms, now_ms.saturating_add(ms(HINT_ACTIVE_RETRY)));
      }
      continue;
    }
    if within_activity_grace(newest_activity, now_ms) {
      if is_hinted {
        outcome.keep_hints.insert(profile.clone());
        let eligible = newest_activity.unwrap_or(now_ms)
          .saturating_add(ms(CACHE_ACTIVITY_GRACE)).saturating_add(1);
        update_earliest(&mut outcome.next_hint_wake_ms, eligible);
      }
      continue;
    }
    let profile_bytes = folders.iter().map(|(_, _, bytes)| *bytes)
      .fold(0_u64, u64::saturating_add);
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
      // Keep the gap between the active check and removal as small as
      // possible; a busy manager is reported active by the callback.
      if is_profile_active(profile) {
        if is_hinted {
          outcome.keep_hints.insert(profile.clone());
          update_earliest(&mut outcome.next_hint_wake_ms, now_ms.saturating_add(ms(HINT_ACTIVE_RETRY)));
        }
        break;
      }
      if used_dirs > 0 && (used_dirs >= budget.max_dirs || used_bytes >= budget.max_bytes) {
        budget_hit = true;
        if is_hinted {
          outcome.keep_hints.insert(profile.clone());
        }
        break 'profiles;
      }
      outcome.attempted = true;
      used_dirs = used_dirs.saturating_add(1);
      used_bytes = used_bytes.saturating_add(before);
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
  if budget_hit {
    outcome.budget_exhausted = true;
    // Hints not reached before the budget boundary must survive for the next
    // follow-up pass. Already-resolved hints are harmless and disappear on
    // their next evaluation.
    outcome.keep_hints.extend(hinted.iter().cloned());
  }
  if outcome.attempted {
    state.last_attempt_ms = now_ms;
  }
  recompute_last_success(&mut state);
  if changed {
    write_state(app_data_dir, &state)?;
  }
  outcome.changed = changed;
  Ok(outcome)
}

/// Compatibility wrapper for the periodic policy tests and callers that do not
/// use eviction hints or a pass budget.
#[cfg(test)]
fn sweep_if_due_at<F>(
  app_data_dir: &Path, now_ms: u64, min_profile_bytes: u64, is_profile_active: &F,
) -> std::io::Result<bool>
where
  F: Fn(&str) -> bool,
{
  let outcome = sweep_if_due_at_with_policy(
    app_data_dir,
    now_ms,
    min_profile_bytes,
    is_profile_active,
    &BTreeSet::new(),
    UNLIMITED_SWEEP_BUDGET,
  )?;
  Ok(outcome.attempted)
}

/// Background pass: if a manual clear (or another worker tick) owns the gate,
/// leave it alone rather than queueing more disk work.
fn background_sweep_due_with_hints<F>(
  app_data_dir: &Path,
  now_ms: u64,
  is_profile_active: &F,
  hinted: &BTreeSet<String>,
) -> Option<std::io::Result<SweepPassOutcome>>
where
  F: Fn(&str) -> bool,
{
  let _guard = try_lock_unpoisoned(&MAINTENANCE_GATE)?;
  Some(sweep_if_due_at_with_policy(
    app_data_dir,
    now_ms,
    AUTO_CLEAN_PROFILE_THRESHOLD_BYTES,
    is_profile_active,
    hinted,
    SweepBudget { max_dirs: AUTO_CLEAN_MAX_DIRS_PER_PASS, max_bytes: AUTO_CLEAN_MAX_BYTES_PER_PASS },
  ))
}

#[cfg(test)]
fn background_sweep_due<F>(app_data_dir: &Path, now_ms: u64, is_profile_active: &F) -> bool
where
  F: Fn(&str) -> bool,
{
  background_sweep_due_with_hints(app_data_dir, now_ms, is_profile_active, &BTreeSet::new())
    .and_then(Result::ok)
    .is_some_and(|outcome| outcome.attempted)
}

fn worker_wake() -> &'static (Mutex<u64>, Condvar) {
  WORKER_WAKE.get_or_init(|| (Mutex::new(0), Condvar::new()))
}

fn current_worker_generation() -> u64 {
  *lock_unpoisoned(&worker_wake().0)
}

fn notify_background_worker() {
  let (generation, wake) = worker_wake();
  let mut value = lock_unpoisoned(generation);
  *value = value.wrapping_add(1);
  wake.notify_all();
}

fn hinted_profiles() -> &'static Mutex<BTreeSet<String>> {
  HINTED_PROFILES.get_or_init(|| Mutex::new(BTreeSet::new()))
}

fn has_hinted_profiles() -> bool {
  !lock_unpoisoned(hinted_profiles()).is_empty()
}

/// Drain the hints accumulated before a pass. Hints raised while the pass is
/// running then land in the newly emptied set instead of colliding with the
/// snapshot being processed. The worker restores keep_hints (or the entire
/// snapshot if the pass could not run).
fn take_hinted_profiles() -> BTreeSet<String> {
  std::mem::take(&mut *lock_unpoisoned(hinted_profiles()))
}

fn merge_hinted_profiles(hints: &BTreeSet<String>) {
  if hints.is_empty() {
    return;
  }
  lock_unpoisoned(hinted_profiles()).extend(hints.iter().cloned());
}

/// Called after the warm pool actually closes a WebView. Repeated evictions
/// of the same account coalesce into one hint. The worker still enforces the
/// write-activity grace period, the 8 MiB threshold, retry backoff and budgets.
pub(crate) fn mark_profile_for_background_sweep(profile: &str) {
  let profile = profile.trim();
  if profile.is_empty() {
    return;
  }
  lock_unpoisoned(hinted_profiles()).insert(profile.to_string());
  notify_background_worker();
}

/// Start the desktop maintenance worker. It publishes a fresh status snapshot
/// immediately, then waits ten minutes before the first periodic sweep.
/// Warm-pool eviction hints wake it early; a busy gate is retried without
/// queueing competing disk passes. A pass that reaches its budget sleeps for a
/// cooldown before resuming the remaining work.
pub(crate) fn start_background_maintenance<F>(app_data_dir: PathBuf, is_profile_active: F)
where
  F: Fn(&str) -> bool + Send + 'static,
{
  let _ = thread::Builder::new()
    .name("webview-cache-maintenance".into())
    .spawn(move || {
      let mut next_auto_check = Instant::now() + INITIAL_DELAY;
      set_next_auto_check_ms(now_ms().saturating_add(ms(INITIAL_DELAY)));
      let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = refresh_status_snapshot(&app_data_dir);
      }));
      let mut hint_check: Option<Instant> = None;
      let mut followup: Option<Instant> = None;
      let mut seen_wake = current_worker_generation();
      loop {
        let now_instant = Instant::now();
        let auto_due = now_instant >= next_auto_check;
        let hints_present = has_hinted_profiles();
        let current_wake = current_worker_generation();
        if current_wake != seen_wake {
          seen_wake = current_wake;
          if hints_present {
            hint_check = Some(hint_check.map_or(now_instant, |scheduled| scheduled.min(now_instant)));
          }
        }
        if hints_present && hint_check.is_none() {
          hint_check = Some(now_instant);
        } else if !hints_present {
          hint_check = None;
        }
        let hint_due = hint_check.is_some_and(|scheduled| now_instant >= scheduled);
        let followup_due = followup.is_some_and(|scheduled| now_instant >= scheduled);

        if auto_due || hint_due || followup_due {
          let snapshot_hints = take_hinted_profiles();
          let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            background_sweep_due_with_hints(
              &app_data_dir,
              now_ms(),
              &is_profile_active,
              &snapshot_hints,
            )
          }));
          match run {
            Ok(Some(Ok(outcome))) => {
              if auto_due {
                next_auto_check = Instant::now() + CACHE_CHECK_PERIOD;
                set_next_auto_check_ms(now_ms().saturating_add(ms(CACHE_CHECK_PERIOD)));
              }
              // New evictions during the pass are already in the global set;
              // only restore what this snapshot still needs to revisit.
              merge_hinted_profiles(&outcome.keep_hints);
              let remaining_hints = has_hinted_profiles();
              if outcome.budget_exhausted {
                let resume = Instant::now() + AUTO_CLEAN_BUDGET_COOLDOWN;
                followup = Some(resume);
                if remaining_hints {
                  hint_check = Some(resume);
                }
              } else {
                followup = None;
                if remaining_hints {
                  hint_check = outcome.next_hint_wake_ms.map(|wake_ms| {
                    let delay = Duration::from_millis(wake_ms.saturating_sub(now_ms()).max(1_000));
                    Instant::now() + delay
                  });
                } else {
                  hint_check = None;
                }
              }
              if outcome.attempted || outcome.changed || auto_due || followup_due {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                  let _ = refresh_status_snapshot(&app_data_dir);
                }));
              }
            }
            Ok(Some(Err(_))) => {
              merge_hinted_profiles(&snapshot_hints);
              // State persistence failed. Do not hammer the disk; retry on the
              // next periodic window (or after the same delay for live hints).
              next_auto_check = Instant::now() + CACHE_CHECK_PERIOD;
              set_next_auto_check_ms(now_ms().saturating_add(ms(CACHE_CHECK_PERIOD)));
              followup = None;
              hint_check = has_hinted_profiles().then(|| Instant::now() + CACHE_CHECK_PERIOD);
            }
            Ok(None) => {
              merge_hinted_profiles(&snapshot_hints);
              // A manual job owns the gate. Retry briefly without advancing
              // the successful periodic schedule.
              let retry = Instant::now() + GATE_RETRY;
              if auto_due {
                next_auto_check = retry;
                set_next_auto_check_ms(now_ms().saturating_add(ms(GATE_RETRY)));
              }
              if hint_due {
                hint_check = Some(retry);
              }
              if followup_due {
                followup = Some(retry);
              }
            }
            Err(_) => {
              merge_hinted_profiles(&snapshot_hints);
              next_auto_check = Instant::now() + CACHE_CHECK_PERIOD;
              set_next_auto_check_ms(now_ms().saturating_add(ms(CACHE_CHECK_PERIOD)));
              followup = None;
            hint_check = has_hinted_profiles().then(|| Instant::now() + CACHE_CHECK_PERIOD);
            }
          }
        }

        let mut deadline = next_auto_check;
        if let Some(scheduled) = hint_check {
          deadline = deadline.min(scheduled);
        }
        if let Some(scheduled) = followup {
          deadline = deadline.min(scheduled);
        }
        let wait_for = deadline.saturating_duration_since(Instant::now());
        let (generation, wake) = worker_wake();
        let mut value = lock_unpoisoned(generation);
        if *value == seen_wake {
          let _ = wake.wait_timeout(value, wait_for);
        }
      }
    });
}

fn acquire_maintenance_gate(cancel: &AtomicBool) -> Option<MutexGuard<'static, ()>> {
  loop {
    if cancel.load(Ordering::Acquire) {
      return None;
    }
    match MAINTENANCE_GATE.try_lock() {
      Ok(guard) => return Some(guard),
      Err(TryLockError::Poisoned(poisoned)) => return Some(poisoned.into_inner()),
      Err(TryLockError::WouldBlock) => thread::sleep(Duration::from_millis(20)),
    }
  }
}

fn clear_progress(
  job_id: u64,
  forced: bool,
  stage: &'static str,
  processed_profiles: usize,
  total_profiles: usize,
  result: &WebviewCacheClearResult,
) -> WebviewCacheClearProgress {
  let percent = match stage {
    "done" => 100,
    // A cancelled job still refreshes the status snapshot after any partial
    // deletion, but its progress must not jump up to 99% and then fall back
    // on the terminal "cancelled" event.
    "refreshing" if !result.cancelled => 99,
    _ if total_profiles == 0 => 0,
    _ => processed_profiles.saturating_mul(100).checked_div(total_profiles).unwrap_or(0).min(99) as u8,
  };
  WebviewCacheClearProgress {
    job_id,
    forced,
    stage,
    processed_profiles,
    total_profiles,
    percent,
    freed_bytes: result.freed_bytes,
    removed: result.removed,
    failed: result.failed,
    skipped_in_use: result.skipped_in_use,
    skipped_recent: result.skipped_recent,
  }
}

fn emit_clear_progress<R>(
  report: &mut R,
  job_id: u64,
  forced: bool,
  stage: &'static str,
  processed_profiles: usize,
  total_profiles: usize,
  result: &WebviewCacheClearResult,
) where
  R: FnMut(&WebviewCacheClearProgress) + ?Sized,
{
  let progress = clear_progress(job_id, forced, stage, processed_profiles, total_profiles, result);
  report(&progress);
}

/// Manual cleanup with explicit policy. Safe mode never attempts a warm-pool
/// profile or one whose whitelisted cache changed during the grace window.
/// Force mode attempts every profile. Both modes use only the allow-list.
/// Cancellation is checked between directories and account batches (not
/// inside an OS recursive removal); progress is streamed to the settings UI.
fn clear_reclaimable_caches_at<F, R>(
  app_data_dir: &Path,
  now_ms: u64,
  force: bool,
  job_id: u64,
  is_profile_active: &F,
  cancel: &AtomicBool,
  report: &mut R,
) -> WebviewCacheClearResult
where
  F: Fn(&str) -> bool,
  R: FnMut(&WebviewCacheClearProgress) + ?Sized,
{
  let mut result = WebviewCacheClearResult { job_id, forced: force, ..Default::default() };
  emit_clear_progress(report, job_id, force, "queued", 0, 0, &result);
  let Some(_guard) = acquire_maintenance_gate(cancel) else {
    result.cancelled = true;
    emit_clear_progress(report, job_id, force, "cancelled", 0, 0, &result);
    return result;
  };

  let profiles = profile_ids(app_data_dir);
  let total_profiles = profiles.len();
  let mut processed_profiles = 0_usize;
  let mut by_profile = BTreeMap::<String, Vec<CacheFolder>>::new();
  for folder in reclaimable_folders(app_data_dir) {
    by_profile.entry(folder.profile.clone()).or_default().push(folder);
  }
  let mut state = load_state(app_data_dir);
  let mut changed = false;
  let mut attempted_any = false;
  emit_clear_progress(report, job_id, force, "scanning", 0, total_profiles, &result);

  for (index, profile) in profiles.iter().enumerate() {
    if cancel.load(Ordering::Acquire) {
      result.cancelled = true;
      break;
    }
    emit_clear_progress(report, job_id, force, "scanning", index, total_profiles, &result);
    if !force && is_profile_active(profile) {
      result.skipped_in_use += 1;
      processed_profiles = index + 1;
      emit_clear_progress(
        report, job_id, force, "scanning", processed_profiles, total_profiles, &result,
      );
      continue;
    }
    let folders = by_profile.remove(profile).unwrap_or_default();
    if folders.is_empty() {
      processed_profiles = index + 1;
      emit_clear_progress(
        report, job_id, force, "scanning", processed_profiles, total_profiles, &result,
      );
      continue;
    }
    let mut scanned = Vec::new();
    let mut newest_activity = None;
    let mut scan_cancelled = false;
    for folder in folders {
      let Some((before, newest)) = scan_cache_folder_with_cancel(&folder.path, cancel) else {
        scan_cancelled = true;
        break;
      };
      update_newest(&mut newest_activity, newest);
      scanned.push((folder, before));
    }
    if scan_cancelled {
      result.cancelled = true;
      break;
    }
    if !force && is_profile_active(profile) {
      result.skipped_in_use += 1;
      processed_profiles = index + 1;
      emit_clear_progress(
        report, job_id, force, "scanning", processed_profiles, total_profiles, &result,
      );
      if index + 1 < total_profiles && !cancel.load(Ordering::Acquire) {
        thread::sleep(MANUAL_BATCH_PAUSE);
      }
      continue;
    }
    if !force && within_activity_grace(newest_activity, now_ms) {
      result.skipped_recent += 1;
      processed_profiles = index + 1;
      emit_clear_progress(
        report, job_id, force, "scanning", processed_profiles, total_profiles, &result,
      );
      if index + 1 < total_profiles && !cancel.load(Ordering::Acquire) {
        thread::sleep(MANUAL_BATCH_PAUSE);
      }
      continue;
    }

    emit_clear_progress(report, job_id, force, "cleaning", index, total_profiles, &result);
    let mut cancel_during_profile = false;
    let mut became_active = false;
    for (folder, before) in scanned {
      if cancel.load(Ordering::Acquire) {
        cancel_during_profile = true;
        break;
      }
      if !force && is_profile_active(profile) {
        became_active = true;
        break;
      }
      let key = cache_key(&folder.profile, folder.relative);
      attempted_any = true;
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
      emit_clear_progress(report, job_id, force, "cleaning", index, total_profiles, &result);
    }
    if cancel_during_profile {
      result.cancelled = true;
      break;
    }
    if became_active {
      // Some directories may already be reclaimed, so report the account as
      // in use and leave every remaining directory for the next safe run.
      result.skipped_in_use += 1;
      processed_profiles = index + 1;
      emit_clear_progress(
        report, job_id, force, "cleaning", processed_profiles, total_profiles, &result,
      );
      if index + 1 < total_profiles && !cancel.load(Ordering::Acquire) {
        thread::sleep(MANUAL_BATCH_PAUSE);
      }
      continue;
    }
    processed_profiles = index + 1;
    emit_clear_progress(
      report, job_id, force, "cleaning", processed_profiles, total_profiles, &result,
    );
    if index + 1 < total_profiles && !cancel.load(Ordering::Acquire) {
      // Let interactive reads and other accounts' WebViews use the disk
      // between profiles instead of deleting one profile after another.
      thread::sleep(MANUAL_BATCH_PAUSE);
    }
  }

  if changed {
    state.last_attempt_ms = now_ms;
    recompute_last_success(&mut state);
    let _ = write_state(app_data_dir, &state);
  }
  if attempted_any || !result.cancelled {
    emit_clear_progress(report, job_id, force, "refreshing", processed_profiles, total_profiles, &result);
    let _ = refresh_status_snapshot(app_data_dir);
  }
  if !result.cancelled {
    processed_profiles = total_profiles;
  }
  emit_clear_progress(
    report,
    job_id,
    force,
    if result.cancelled { "cancelled" } else { "done" },
    processed_profiles,
    total_profiles,
    &result,
  );
  result
}

/// Explicit user-triggered cleanup uses the same allow-list and gate as the
/// background worker and reports how many bytes were actually reclaimed.
pub(crate) fn clear_reclaimable_caches_with_policy<F, R>(
  app_data_dir: &Path,
  force: bool,
  job_id: u64,
  is_profile_active: &F,
  cancel: &AtomicBool,
  report: &mut R,
) -> WebviewCacheClearResult
where
  F: Fn(&str) -> bool,
  R: FnMut(&WebviewCacheClearProgress) + ?Sized,
{
  clear_reclaimable_caches_at(app_data_dir, now_ms(), force, job_id, is_profile_active, cancel, report)
}

#[cfg(test)]
fn clear_reclaimable_caches(app_data_dir: &Path) -> WebviewCacheClearResult {
  let cancel = AtomicBool::new(false);
  let mut report = |_: &WebviewCacheClearProgress| {};
  clear_reclaimable_caches_at(app_data_dir, now_ms(), true, 0, &|_| false, &cancel, &mut report)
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
    {
      let _gate = lock_unpoisoned(&MAINTENANCE_GATE);
      assert!(!background_sweep_due(&root, now, &|_| false));
      assert!(first.join("Default/Cache").exists());
    }
    assert!(background_sweep_due(&root, now, &|profile| profile == "account-1"));
    assert!(first.join("Default/Cache").exists());
    assert!(!second.join("Default/Cache").exists());
    assert!(background_sweep_due(&root, now + 1_000, &|_| false));
    assert!(!first.join("Default/Cache").exists());
    assert!(!first.join("component_crx_cache").exists());
    assert!(first.join("Default/Network/Cookies").exists());
    assert!(first.join("Default/IndexedDB/data").exists());
    assert!(root.join(MAINTENANCE_STATE_FILE).exists());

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
    assert_eq!(failed.next_retry_at_ms, Some(now + ms(FAILURE_RETRY_BASE)));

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

  #[test]
  fn manual_safe_skips_live_and_recent_accounts_while_force_attempts_all() {
    let root = scratch("cache-manual-policy");
    let _ = fs::remove_dir_all(&root);
    for profile in ["idle", "live", "recent"] {
      let cache = webview(&root, profile).join("Default/Cache");
      fs::create_dir_all(&cache).unwrap();
      fs::write(cache.join("blob"), b"small-cache").unwrap();
    }
    let recent_file = fs::File::options()
      .write(true)
      .open(webview(&root, "recent").join("Default/Cache/blob"))
      .unwrap();
    recent_file.set_modified(SystemTime::now() + Duration::from_secs(3_600)).unwrap();
    drop(recent_file);

    let check_now = now_ms().saturating_add(ms(CACHE_ACTIVITY_GRACE)).saturating_add(60_000);
    let cancel = AtomicBool::new(false);
    let mut events = Vec::new();
    let mut report = |progress: &WebviewCacheClearProgress| events.push(progress.clone());
    let safe = clear_reclaimable_caches_at(
      &root, check_now, false, 7, &|profile| profile == "live", &cancel, &mut report,
    );
    assert_eq!(safe.removed, 1);
    assert_eq!(safe.failed, 0);
    assert_eq!(safe.skipped_in_use, 1);
    assert_eq!(safe.skipped_recent, 1);
    assert!(!safe.forced);
    assert!(!safe.cancelled);
    assert_eq!(safe.job_id, 7);
    assert!(!webview(&root, "idle").join("Default/Cache").exists());
    assert!(webview(&root, "live").join("Default/Cache").exists());
    assert!(webview(&root, "recent").join("Default/Cache").exists());
    let last = events.last().unwrap();
    assert_eq!(last.job_id, 7);
    assert_eq!(last.stage, "done");
    assert_eq!(last.percent, 100);
    assert_eq!(last.total_profiles, 3);
    assert_eq!(last.processed_profiles, 3);
    assert!(events.iter().any(|event| event.stage == "refreshing"));

    let mut force_events = Vec::new();
    let mut force_report = |progress: &WebviewCacheClearProgress| force_events.push(progress.clone());
    let forced = clear_reclaimable_caches_at(
      &root, check_now, true, 8, &|profile| profile == "live", &cancel, &mut force_report,
    );
    assert_eq!(forced.removed, 2);
    assert_eq!(forced.failed, 0);
    assert_eq!(forced.skipped_in_use, 0);
    assert_eq!(forced.skipped_recent, 0);
    assert!(forced.forced);
    assert!(!forced.cancelled);
    assert_eq!(forced.job_id, 8);
    assert!(!webview(&root, "live").join("Default/Cache").exists());
    assert!(!webview(&root, "recent").join("Default/Cache").exists());
    assert_eq!(force_events.last().unwrap().stage, "done");
    assert!(force_events.last().unwrap().forced);
    let _ = fs::remove_dir_all(&root);
  }

  #[test]
  fn manual_cancel_stops_between_directories_and_keeps_partial_summary() {
    let root = scratch("cache-manual-cancel");
    let _ = fs::remove_dir_all(&root);
    let first = webview(&root, "account-a");
    let second = webview(&root, "account-b");
    fs::create_dir_all(first.join("Default/Cache")).unwrap();
    fs::create_dir_all(first.join("Default/GPUCache")).unwrap();
    fs::create_dir_all(second.join("Default/Cache")).unwrap();
    for path in [
      first.join("Default/Cache/blob"),
      first.join("Default/GPUCache/blob"),
      second.join("Default/Cache/blob"),
    ] {
      fs::write(path, b"disposable").unwrap();
    }
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_from_report = Arc::clone(&cancel);
    let mut events = Vec::new();
    let mut report = |progress: &WebviewCacheClearProgress| {
      events.push(progress.clone());
      if progress.stage == "cleaning" && progress.removed >= 1 {
        cancel_from_report.store(true, Ordering::Release);
      }
    };
    let test_now = now_ms();
    let result = clear_reclaimable_caches_at(
      &root, test_now, true, 9, &|_| false, cancel.as_ref(), &mut report,
    );
    assert!(result.cancelled);
    assert_eq!(result.removed, 1);
    assert_eq!(result.failed, 0);
    assert_eq!(result.freed_bytes, 10);
    assert!(!first.join("Default/Cache").exists());
    assert!(first.join("Default/GPUCache").exists());
    assert!(second.join("Default/Cache").exists());
    let last = events.last().unwrap();
    assert_eq!(last.stage, "cancelled");
    assert_eq!(last.removed, 1);
    assert!(last.percent < 100);
    assert!(events.iter().any(|event| event.stage == "refreshing"));
    let refreshing = events.iter().find(|event| event.stage == "refreshing").unwrap();
    assert_eq!(refreshing.percent, last.percent, "cancelled progress must never jump up before settling");
    let persisted = load_state(&root);
    assert_eq!(persisted.entries["account-a/Default/Cache"].failures, 0);
    assert_eq!(persisted.entries["account-a/Default/Cache"].last_success_ms, Some(test_now));
    assert!(!persisted.entries.contains_key("account-b/Default/Cache"));

    let queued_cancel = AtomicBool::new(true);
    let mut cancelled_events = Vec::new();
    let mut cancelled_report = |progress: &WebviewCacheClearProgress| cancelled_events.push(progress.clone());
    let queued = clear_reclaimable_caches_at(
      &root, now_ms(), false, 10, &|_| false, &queued_cancel, &mut cancelled_report,
    );
    assert!(queued.cancelled);
    assert_eq!(queued.removed, 0);
    assert_eq!(cancelled_events.last().unwrap().stage, "cancelled");
    let _ = fs::remove_dir_all(&root);
  }

  #[test]
  fn settings_status_reads_background_snapshot_without_rescanning() {
    let root = scratch("cache-snapshot");
    let _ = fs::remove_dir_all(&root);
    let cache = webview(&root, "snapshot-account").join("Default/Cache");
    fs::create_dir_all(&cache).unwrap();
    let file = cache.join("blob");
    fs::write(&file, b"abc").unwrap();
    let cold = cache_status(&root);
    assert!(!cold.snapshot_ready);
    assert_eq!(cold.cache_bytes, 0);

    let first = refresh_status_snapshot(&root);
    assert!(first.snapshot_ready);
    assert_eq!(first.cache_bytes, 3);
    assert_eq!(first.cache_dir_count, 1);
    assert_eq!(first.profile_count, 1);
    assert!(first.scanned_at_ms.is_some());
    fs::write(&file, b"abcdefgh").unwrap();
    let cached = cache_status(&root);
    assert!(cached.snapshot_ready);
    assert_eq!(cached.cache_bytes, 3, "settings read must not walk cache files");
    let refreshed = refresh_status_snapshot(&root);
    assert_eq!(refreshed.cache_bytes, 8);
    let _ = fs::remove_dir_all(&root);
  }

  #[test]
  fn automatic_pass_respects_dir_budget_and_resumes_later() {
    let root = scratch("cache-auto-budget");
    let _ = fs::remove_dir_all(&root);
    for profile in ["budget-a", "budget-b", "budget-c"] {
      let cache = webview(&root, profile).join("Default/Cache");
      fs::create_dir_all(&cache).unwrap();
      write_over_threshold(&cache.join("blob"));
    }
    let now = now_ms().saturating_add(ms(CACHE_SWEEP_MIN_AGE + CACHE_ACTIVITY_GRACE)) + 10_000;
    let hinted = BTreeSet::new();
    let budget = SweepBudget { max_dirs: 1, max_bytes: u64::MAX };
    let first = sweep_if_due_at_with_policy(
      &root, now, AUTO_CLEAN_PROFILE_THRESHOLD_BYTES, &|_| false, &hinted, budget,
    ).unwrap();
    assert!(first.attempted);
    assert!(first.budget_exhausted);
    assert!(!webview(&root, "budget-a").join("Default/Cache").exists());
    assert!(webview(&root, "budget-b").join("Default/Cache").exists());
    let second = sweep_if_due_at_with_policy(
      &root, now, AUTO_CLEAN_PROFILE_THRESHOLD_BYTES, &|_| false, &hinted, budget,
    ).unwrap();
    assert!(second.budget_exhausted);
    assert!(!webview(&root, "budget-b").join("Default/Cache").exists());
    let third = sweep_if_due_at_with_policy(
      &root, now, AUTO_CLEAN_PROFILE_THRESHOLD_BYTES, &|_| false, &hinted, budget,
    ).unwrap();
    assert!(third.attempted);
    assert!(!third.budget_exhausted);
    assert!(!webview(&root, "budget-c").join("Default/Cache").exists());
    let _ = fs::remove_dir_all(&root);
  }

  #[test]
  fn warm_eviction_hint_waits_for_grace_then_cleans_the_evicted_profile() {
    let root = scratch("cache-hint");
    let _ = fs::remove_dir_all(&root);
    let cache = webview(&root, "evicted").join("Default/Cache");
    fs::create_dir_all(&cache).unwrap();
    write_over_threshold(&cache.join("blob"));
    let now = now_ms();
    let mut hinted = BTreeSet::new();
    hinted.insert("evicted".to_string());
    let recent = sweep_if_due_at_with_policy(
      &root, now, AUTO_CLEAN_PROFILE_THRESHOLD_BYTES, &|_| false, &hinted,
      SweepBudget { max_dirs: AUTO_CLEAN_MAX_DIRS_PER_PASS, max_bytes: AUTO_CLEAN_MAX_BYTES_PER_PASS },
    ).unwrap();
    assert!(!recent.attempted);
    assert!(recent.keep_hints.contains("evicted"));
    let wake = recent.next_hint_wake_ms.expect("recent hint should schedule a grace-expiry wake");
    assert!(wake > now);
    assert!(cache.exists());
    let later = sweep_if_due_at_with_policy(
      &root, wake.saturating_add(2_000), AUTO_CLEAN_PROFILE_THRESHOLD_BYTES, &|_| false, &hinted,
      SweepBudget { max_dirs: AUTO_CLEAN_MAX_DIRS_PER_PASS, max_bytes: AUTO_CLEAN_MAX_BYTES_PER_PASS },
    ).unwrap();
    assert!(later.attempted);
    assert!(!later.budget_exhausted);
    assert!(later.keep_hints.is_empty());
    assert!(!cache.exists());
    let _ = fs::remove_dir_all(&root);
  }

  #[test]
  fn last_success_history_survives_pruned_entries_and_never_regresses() {
    let mut state = MaintenanceState::default();
    let key = "gone/Default/Cache".to_string();
    state.entries.insert(
      key.clone(),
      CacheEntryState {
        last_success_ms: Some(2_000),
        failures: 1,
        retry_after_ms: 9_000,
      },
    );
    state.last_success_ms = Some(2_000);
    recompute_last_success(&mut state);
    assert_eq!(state.last_success_ms, Some(2_000));
    state.entries.clear();
    recompute_last_success(&mut state);
    assert_eq!(state.last_success_ms, Some(2_000));
    assert_eq!(fallback_success_ms(&state), Some(2_000));

    state.entries.insert(
      key,
      CacheEntryState {
        last_success_ms: Some(1_500),
        failures: 0,
        retry_after_ms: 0,
      },
    );
    recompute_last_success(&mut state);
    assert_eq!(state.last_success_ms, Some(2_000), "an older directory timestamp must not move history backwards");
  }

  #[test]
  fn status_estimates_next_clean_from_cooldown_retry_and_write_grace() {
    let root = scratch("cache-next-clean");
    let _ = fs::remove_dir_all(&root);
    let cache = webview(&root, "planned").join("Default/Cache");
    fs::create_dir_all(&cache).unwrap();
    let file = cache.join("blob");
    write_over_threshold(&file);
    let old_file = fs::File::options().write(true).open(&file).unwrap();
    old_file.set_modified(SystemTime::now() - Duration::from_secs(3_600)).unwrap();
    drop(old_file);
    let key = "planned/Default/Cache".to_string();
    let now = now_ms();
    let success = now.saturating_sub(ms(CACHE_SWEEP_MIN_AGE) / 2);
    let mut state = MaintenanceState::default();
    state.entries.insert(
      key.clone(),
      CacheEntryState { last_success_ms: Some(success), failures: 0, retry_after_ms: 0 },
    );
    state.last_success_ms = Some(success);
    write_state(&root, &state).unwrap();
    let cooling = scan_status(&root);
    let expected_cooldown = success + ms(CACHE_SWEEP_MIN_AGE);
    assert_eq!(cooling.next_clean_at_ms, Some(expected_cooldown.max(now).max(cooling.scanned_at_ms.unwrap())));
    assert_eq!(cooling.next_retry_at_ms, None);

    // The directory itself was just written, so its 15-minute grace is still
    // in force; use a retry beyond that window to isolate backoff scheduling.
    let retry = now.saturating_add(20 * 60_000);
    state.entries.insert(
      key,
      CacheEntryState { last_success_ms: Some(success), failures: 1, retry_after_ms: retry },
    );
    write_state(&root, &state).unwrap();
    let retrying = scan_status(&root);
    assert_eq!(retrying.next_retry_at_ms, Some(retry));
    assert_eq!(retrying.next_clean_at_ms, Some(retry.max(retrying.scanned_at_ms.unwrap())));

    let recent_time = SystemTime::now() + Duration::from_secs(3_600);
    let recent_file = fs::File::options().write(true).open(&file).unwrap();
    recent_file.set_modified(recent_time).unwrap();
    drop(recent_file);
    let newest = fs::metadata(&file).unwrap().modified().unwrap()
      .duration_since(UNIX_EPOCH).unwrap().as_millis() as u64;
    let recent = scan_status(&root);
    let next = recent.next_clean_at_ms.unwrap();
    assert!(next >= newest.saturating_add(ms(CACHE_ACTIVITY_GRACE)), "grace must delay retry eligibility");
    assert!(next > retry, "a recent write should outlast the earlier retry time");

    fs::remove_file(&file).unwrap();
    fs::write(&file, b"small").unwrap();
    write_state(&root, &MaintenanceState::default()).unwrap();
    let small = scan_status(&root);
    assert_eq!(small.next_clean_at_ms, None, "small idle profiles are not eligible for automatic cleanup");
    let _ = fs::remove_dir_all(&root);
  }

  #[test]
  fn pruned_state_alone_marks_a_background_pass_as_changed() {
    let root = scratch("cache-prune-only");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(webview(&root, "kept")).unwrap();
    let mut state = MaintenanceState::default();
    state.entries.insert(
      "kept/Default/Cache".to_string(),
      CacheEntryState { last_success_ms: Some(123_456), failures: 0, retry_after_ms: 0 },
    );
    state.last_success_ms = Some(123_456);
    state.entries.insert(
      "deleted-profile/Default/Cache".to_string(),
      CacheEntryState { last_success_ms: Some(99_999), failures: 1, retry_after_ms: 1 },
    );
    write_state(&root, &state).unwrap();
    let outcome = sweep_if_due_at_with_policy(
      &root,
      now_ms(),
      AUTO_CLEAN_PROFILE_THRESHOLD_BYTES,
      &|_| false,
      &BTreeSet::new(),
      UNLIMITED_SWEEP_BUDGET,
    ).unwrap();
    assert!(!outcome.attempted);
    assert!(outcome.changed);
    let persisted = load_state(&root);
    assert!(persisted.entries.is_empty());
    assert_eq!(persisted.last_success_ms, Some(123_456), "pruning must retain the last successful cleanup time");
    let _ = fs::remove_dir_all(&root);
  }

  #[test]
  fn eviction_hints_arriving_during_a_pass_are_not_erased() {
    lock_unpoisoned(hinted_profiles()).clear();
    mark_profile_for_background_sweep("first");
    mark_profile_for_background_sweep("second");
    let snapshot = take_hinted_profiles();
    assert_eq!(snapshot, BTreeSet::from(["first".to_string(), "second".to_string()]));
    assert!(!has_hinted_profiles(), "a running pass owns only its drained snapshot");

    // The first account is evicted again and another one is added while the
    // earlier snapshot is still being processed.
    mark_profile_for_background_sweep("first");
    mark_profile_for_background_sweep("late");
    merge_hinted_profiles(&BTreeSet::from(["second".to_string()]));
    assert_eq!(
      lock_unpoisoned(hinted_profiles()).clone(),
      BTreeSet::from(["first".to_string(), "late".to_string(), "second".to_string()]),
    );
    lock_unpoisoned(hinted_profiles()).clear();
  }

  #[test]
  fn automatic_sweep_rechecks_activity_after_scanning() {
    let root = scratch("cache-auto-opened-during-scan");
    let _ = fs::remove_dir_all(&root);
    let cache = webview(&root, "opening").join("Default/Cache");
    fs::create_dir_all(&cache).unwrap();
    write_over_threshold(&cache.join("blob"));
    let now = now_ms().saturating_add(ms(CACHE_SWEEP_MIN_AGE + CACHE_ACTIVITY_GRACE)) + 10_000;
    let calls = std::sync::atomic::AtomicUsize::new(0);
    let hinted = BTreeSet::from(["opening".to_string()]);
    let outcome = sweep_if_due_at_with_policy(
      &root,
      now,
      AUTO_CLEAN_PROFILE_THRESHOLD_BYTES,
      &|_| calls.fetch_add(1, Ordering::SeqCst) >= 1,
      &hinted,
      UNLIMITED_SWEEP_BUDGET,
    ).unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(!outcome.attempted);
    assert!(outcome.keep_hints.contains("opening"));
    assert_eq!(outcome.next_hint_wake_ms, Some(now.saturating_add(ms(HINT_ACTIVE_RETRY))));
    assert!(cache.exists(), "an account opened during the scan must not lose its cache");
    let _ = fs::remove_dir_all(&root);
  }

  #[test]
  fn manual_safe_rechecks_activity_before_each_directory() {
    let root = scratch("cache-manual-opened-during-clean");
    let _ = fs::remove_dir_all(&root);
    let webview = webview(&root, "opening");
    let first = webview.join("Default/Cache");
    let second = webview.join("Default/Code Cache");
    fs::create_dir_all(&first).unwrap();
    fs::create_dir_all(&second).unwrap();
    fs::write(first.join("blob"), b"first").unwrap();
    fs::write(second.join("blob"), b"second").unwrap();
    let check_now = now_ms().saturating_add(ms(CACHE_ACTIVITY_GRACE)).saturating_add(60_000);
    let calls = std::sync::atomic::AtomicUsize::new(0);
    let cancel = AtomicBool::new(false);
    let mut report = |_: &WebviewCacheClearProgress| {};
    let result = clear_reclaimable_caches_at(
      &root,
      check_now,
      false,
      21,
      &|_| calls.fetch_add(1, Ordering::SeqCst) >= 3,
      &cancel,
      &mut report,
    );
    assert_eq!(calls.load(Ordering::SeqCst), 4);
    assert_eq!(result.removed, 1);
    assert_eq!(result.failed, 0);
    assert_eq!(result.skipped_in_use, 1);
    assert!(!result.cancelled);
    assert!(!first.exists());
    assert!(second.exists(), "remaining directories stay untouched after the account becomes active");
    let _ = fs::remove_dir_all(&root);
  }
}
