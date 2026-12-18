use crate::session_manager::ManagerSnapshot;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use tauri::{AppHandle, Emitter};
use serde::Serialize;
use serde_json::{Map, Value};

/// Minimum interval for coalescing bursts of `manager-state-changed` events.
/// The first snapshot in an idle period is still emitted synchronously.
pub(crate) const SNAPSHOT_EMIT_WINDOW: Duration = Duration::from_millis(32);

/// Coalesces bursts of manager snapshots into at most one broadcast per
/// animation-scale window while always broadcasting the newest accepted state.
///
/// The leading snapshot is delivered on the caller's thread. During the short
/// window, newer snapshots replace each other in `pending`; a lightweight
/// asynchronous task delivers only the latest one at window expiry. No event is
/// dropped from the snapshot history: every accepted state advances
/// `state_version`, and the last state of each burst is guaranteed to be sent.
pub(crate) struct SnapshotEmitCoalescer {
  in_window: AtomicBool,
  pending: Mutex<Option<ManagerSnapshot>>,
  last_emitted: Mutex<Option<Value>>,
}

impl SnapshotEmitCoalescer {
  pub(crate) fn new() -> Self {
    Self {
      in_window: AtomicBool::new(false),
      pending: Mutex::new(None),
      last_emitted: Mutex::new(None),
    }
  }

  pub(crate) fn submit(self: &std::sync::Arc<Self>, app: &AppHandle, snapshot: &ManagerSnapshot) {
    let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
    if self.in_window.load(Ordering::Acquire) {
      crate::observability::record_snapshot_emit_merged();
      *pending = Some(snapshot.clone());
      return;
    }

    self.in_window.store(true, Ordering::Release);
    *pending = None;
    drop(pending);

    // Keep the state_version produced with the snapshot. A later pending
    // snapshot was produced after this one, so its version is strictly newer
    // and the frontend will accept it after the leading event.
    self.emit_now(app, snapshot);

    let coalescer = std::sync::Arc::clone(self);
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
      loop {
        tokio::time::sleep(SNAPSHOT_EMIT_WINDOW).await;
        let next = {
          let mut pending = coalescer.pending.lock().unwrap_or_else(|e| e.into_inner());
          let Some(next) = pending.take() else {
            coalescer.in_window.store(false, Ordering::Release);
            break;
          };
          next
        };
        coalescer.emit_now(&app, &next);
      }
    });
  }

  fn emit_now(&self, app: &AppHandle, snapshot: &ManagerSnapshot) {
    crate::observability::record_snapshot_emit(snapshot);
    let Ok(current) = serde_json::to_value(snapshot) else {
      *self.last_emitted.lock().unwrap_or_else(|e| e.into_inner()) = None;
      let _ = app.emit("manager-state-changed", snapshot);
      return;
    };
    let mut last = self.last_emitted.lock().unwrap_or_else(|e| e.into_inner());
    let Some(previous) = last.as_ref() else {
      *last = Some(current);
      let _ = app.emit("manager-state-changed", snapshot);
      return;
    };
    let (Some(base), Some(version)) = (
      previous.get("stateVersion").and_then(Value::as_u64),
      current.get("stateVersion").and_then(Value::as_u64),
    ) else {
      *last = Some(current);
      let _ = app.emit("manager-state-changed", snapshot);
      return;
    };
    if version <= base {
      return;
    }
    let (Some(old_fields), Some(new_fields)) = (previous.as_object(), current.as_object()) else {
      *last = Some(current);
      let _ = app.emit("manager-state-changed", snapshot);
      return;
    };
    let changes: Map<String, Value> = new_fields
      .iter()
      .filter(|(key, value)| old_fields.get(*key) != Some(*value))
      .map(|(key, value)| (key.clone(), value.clone()))
      .collect();
    let patch = SnapshotPatch { base_version: base, state_version: version, changes };
    *last = Some(current);
    drop(last);
    let _ = app.emit("manager-state-patch", patch);
  }
}

/// Wire-level delta for an already initialized manager UI. Unchanged large
/// collections (accounts, chats, notes, templates) are not serialized again.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SnapshotPatch {
  base_version: u64,
  state_version: u64,
  changes: Map<String, Value>,
}
