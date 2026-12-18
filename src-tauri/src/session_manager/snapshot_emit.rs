use crate::session_manager::ManagerSnapshot;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use tauri::{AppHandle, Emitter};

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
}

impl SnapshotEmitCoalescer {
  pub(crate) fn new() -> Self {
    Self {
      in_window: AtomicBool::new(false),
      pending: Mutex::new(None),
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
    let _ = app.emit("manager-state-changed", snapshot);
  }
}
