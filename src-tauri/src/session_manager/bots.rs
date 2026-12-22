use super::{ManagerSnapshot, SessionManager};
use crate::storage::{
  AccountKey, AuthState, AutomationRun, AutomationStep, BotAutomation, BotItem, BotProfile,
  ImChannelTargetKind,
};
use std::sync::Arc;
use std::time::Duration;
use tauri::AppHandle;
use uuid::Uuid;

impl SessionManager {
  fn compose_bot_prompt(bot: &BotProfile, content: &str) -> String {
    let soul = bot.soul_md.trim();
    let memory = bot.memory_md.trim();
    if soul.is_empty() && memory.is_empty() {
      return content.to_string();
    }
    let mut out = String::new();
    if !soul.is_empty() {
      out.push_str("【Bot 人设】\n");
      out.push_str(soul);
      out.push_str("\n\n");
    }
    if !memory.is_empty() {
      out.push_str("【Bot 记忆】\n");
      out.push_str(memory);
      out.push_str("\n\n");
    }
    out.push_str(content);
    out
  }

  fn pick_bot_account(
    locked: &super::InnerState,
    bot: &BotProfile,
  ) -> Option<AccountKey> {
    let find_acc = |key: &AccountKey| {
      locked
        .store
        .accounts
        .iter()
        .find(|a| a.provider_id == key.provider_id && a.uuid == key.uuid)
    };
    if let Some(key) = bot.target_account.as_ref() {
      if let Some(acc) = find_acc(key) {
        if acc.auth_state == AuthState::Authenticated {
          return Some(key.clone());
        }
      }
    }
    let mut candidates: Vec<(AccountKey, u8)> = Vec::new();
    for key in &bot.account_pool {
      if let Some(acc) = find_acc(key) {
        if acc.auth_state == AuthState::Authenticated {
          candidates.push((key.clone(), acc.quota_percent.unwrap_or(100)));
        }
      }
    }
    if candidates.is_empty() {
      for acc in &locked.store.accounts {
        if acc.auth_state == AuthState::Authenticated {
          candidates.push((
            AccountKey {
              provider_id: acc.provider_id.clone(),
              uuid: acc.uuid.clone(),
            },
            acc.quota_percent.unwrap_or(100),
          ));
        }
      }
    }
    if bot.routing_policy.trim() == "manual" {
      return bot
        .account_pool
        .first()
        .cloned()
        .or_else(|| candidates.first().map(|(k, _)| k.clone()));
    }
    candidates.sort_by(|a, b| b.1.cmp(&a.1));
    candidates.first().map(|(k, _)| k.clone())
  }

  pub async fn upsert_bot(
    self: &Arc<Self>,
    app: &AppHandle,
    mut bot: BotProfile,
  ) -> Result<ManagerSnapshot, String> {
    bot.name = bot.name.trim().chars().take(80).collect();
    if bot.name.is_empty() {
      return Err("Bot 名称不能为空".to_string());
    }
    let now = crate::storage::now_ms();
    let snap = {
      let mut locked = self.inner.lock().await;
      let clean_id = bot.id.trim().to_string();
      let existing_created = if clean_id.is_empty() {
        None
      } else {
        locked
          .store
          .bots
          .iter()
          .find(|b| b.id == clean_id)
          .map(|b| b.created_at_ms)
      };
      bot.id = if clean_id.is_empty() {
        format!("bot_{}", Uuid::new_v4().simple())
      } else {
        clean_id
      };
      bot.created_at_ms = existing_created.unwrap_or(now);
      bot.updated_at_ms = now;
      bot.soul_md = bot.soul_md.chars().take(20_000).collect();
      bot.memory_md = bot.memory_md.chars().take(30_000).collect();
      if bot.routing_policy.trim().is_empty() {
        bot.routing_policy = "quota".to_string();
      }
      if bot.permission_mode.trim().is_empty() {
        bot.permission_mode = "ask".to_string();
      }
      if let Some(pos) = locked.store.bots.iter().position(|b| b.id == bot.id) {
        locked.store.bots[pos] = bot;
      } else {
        locked.store.bots.push(bot);
      }
      locked.persist_metadata()?;
      self.mark_store_dirty();
      Self::snapshot_from_locked(&locked)
    };
    self.emit_snapshot(app, &snap);
    Ok(snap)
  }

  pub async fn delete_bot(
    self: &Arc<Self>,
    app: &AppHandle,
    bot_id: &str,
  ) -> Result<ManagerSnapshot, String> {
    let id = bot_id.trim().to_string();
    let snap = {
      let mut locked = self.inner.lock().await;
      locked.store.bots.retain(|b| b.id != id);
      locked.store.bot_items.retain(|i| i.bot_id != id);
      locked.store.automations.retain(|a| a.bot_id != id);
      locked.persist_metadata()?;
      self.mark_store_dirty();
      Self::snapshot_from_locked(&locked)
    };
    self.emit_snapshot(app, &snap);
    Ok(snap)
  }

  pub async fn write_bot_memory(
    self: &Arc<Self>,
    app: &AppHandle,
    bot_id: &str,
    memory_md: &str,
  ) -> Result<ManagerSnapshot, String> {
    let id = bot_id.trim();
    let memory: String = memory_md.chars().take(30_000).collect();
    let now = crate::storage::now_ms();
    let snap = {
      let mut locked = self.inner.lock().await;
      let bot = locked
        .store
        .bots
        .iter_mut()
        .find(|b| b.id == id)
        .ok_or_else(|| "未找到对应 Bot".to_string())?;
      bot.memory_md = memory;
      bot.updated_at_ms = now;
      locked.persist_metadata()?;
      self.mark_store_dirty();
      Self::snapshot_from_locked(&locked)
    };
    self.emit_snapshot(app, &snap);
    Ok(snap)
  }

  fn push_bot_need_item(
    locked: &mut super::InnerState,
    bot_id: &str,
    title: &str,
    detail: &str,
  ) {
    let now = crate::storage::now_ms();
    locked.store.bot_items.push(BotItem {
      id: format!("item_{}", Uuid::new_v4().simple()),
      bot_id: bot_id.to_string(),
      title: title.chars().take(120).collect(),
      detail: detail.chars().take(2000).collect(),
      status: "needs_you".to_string(),
      source: "bot".to_string(),
      requested_by: "self".to_string(),
      source_ref: None,
      resolution: None,
      created_at_ms: now,
      updated_at_ms: now,
    });
    if locked.store.bot_items.len() > 1000 {
      let overflow = locked.store.bot_items.len() - 1000;
      locked.store.bot_items.drain(0..overflow);
    }
  }

  pub async fn send_bot_message(
    self: &Arc<Self>,
    app: &AppHandle,
    bot_id: &str,
    content: &str,
  ) -> Result<ManagerSnapshot, String> {
    let bot = {
      let locked = self.inner.lock().await;
      locked
        .store
        .bots
        .iter()
        .find(|b| b.id == bot_id.trim())
        .cloned()
        .ok_or_else(|| "未找到对应 Bot".to_string())?
    };
    let content = content.trim();
    if content.is_empty() {
      return Err("消息内容不能为空".to_string());
    }
    let prompt = Self::compose_bot_prompt(&bot, content);
    let result = if bot.target_kind == ImChannelTargetKind::Group {
      let gid = bot
        .target_group_id
        .clone()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| "Bot 未绑定群聊".to_string())?;
      self
        .send_group_message_inner(
          app,
          gid,
          prompt,
          None,
          None,
          None,
          None,
          None,
          None,
          None,
        )
        .await
        .map(|(snap, _)| snap)
    } else {
      let key = {
        let locked = self.inner.lock().await;
        Self::pick_bot_account(&locked, &bot)
      }
      .ok_or_else(|| "Bot 没有可用账号（请先添加账号或配置账号池）".to_string())?;
      self
        .send_direct_message(app, key.provider_id.as_str(), &key.uuid, &prompt, None)
        .await
    };
    match result {
      Ok(snap) => Ok(snap),
      Err(err) => {
        let snap = {
          let mut locked = self.inner.lock().await;
          Self::push_bot_need_item(&mut locked, &bot.id, "Bot 发送失败", &err);
          locked.notice = Some(err.clone());
          locked.persist_metadata()?;
          self.mark_store_dirty();
          Self::snapshot_from_locked(&locked)
        };
        self.emit_snapshot(app, &snap);
        Err(err)
      }
    }
  }

  pub async fn resolve_bot_item(
    self: &Arc<Self>,
    app: &AppHandle,
    item_id: &str,
    status: Option<String>,
    resolution: Option<String>,
  ) -> Result<ManagerSnapshot, String> {
    let now = crate::storage::now_ms();
    let snap = {
      let mut locked = self.inner.lock().await;
      let item = locked
        .store
        .bot_items
        .iter_mut()
        .find(|i| i.id == item_id.trim())
        .ok_or_else(|| "未找到对应收件箱条目".to_string())?;
      item.status = status
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "done".to_string());
      item.resolution = resolution.map(|s| s.chars().take(2000).collect());
      item.updated_at_ms = now;
      locked.persist_metadata()?;
      self.mark_store_dirty();
      Self::snapshot_from_locked(&locked)
    };
    self.emit_snapshot(app, &snap);
    Ok(snap)
  }

  pub async fn upsert_automation(
    self: &Arc<Self>,
    app: &AppHandle,
    mut automation: BotAutomation,
  ) -> Result<ManagerSnapshot, String> {
    automation.name = automation.name.trim().chars().take(100).collect();
    if automation.name.is_empty() {
      return Err("自动化名称不能为空".to_string());
    }
    let now = crate::storage::now_ms();
    let snap = {
      let mut locked = self.inner.lock().await;
      let clean_id = automation.id.trim().to_string();
      let existing = if clean_id.is_empty() {
        None
      } else {
        locked.store.automations.iter().find(|a| a.id == clean_id).cloned()
      };
      automation.id = if clean_id.is_empty() {
        format!("auto_{}", Uuid::new_v4().simple())
      } else {
        clean_id
      };
      automation.created_at_ms = existing.as_ref().map(|a| a.created_at_ms).unwrap_or(now);
      automation.updated_at_ms = now;
      if automation.trigger_kind.trim().is_empty() {
        automation.trigger_kind = "manual".to_string();
      }
      automation.interval_minutes = automation.interval_minutes.min(10_080);
      if automation.trigger_kind.trim() == "interval" && automation.interval_minutes == 0 {
        automation.interval_minutes = 60;
      }
      let clean_steps: Vec<AutomationStep> = automation
        .steps
        .iter()
        .filter(|s| !s.bot_id.trim().is_empty() && !s.prompt.trim().is_empty())
        .map(|s| AutomationStep {
          bot_id: s.bot_id.trim().to_string(),
          prompt: s.prompt.chars().take(20_000).collect(),
        })
        .collect();
      automation.steps = clean_steps;
      automation.prompt = automation.prompt.chars().take(20_000).collect();
      let same_schedule = existing
        .as_ref()
        .is_some_and(|e| e.trigger_kind == automation.trigger_kind && e.interval_minutes == automation.interval_minutes);
      automation.next_run_at_ms = if automation.enabled
        && automation.trigger_kind.trim() == "interval"
        && automation.interval_minutes > 0
      {
        if same_schedule
          && existing
            .as_ref()
            .is_some_and(|e| e.next_run_at_ms > now)
        {
          existing.as_ref().map(|e| e.next_run_at_ms).unwrap_or(now)
        } else {
          now.saturating_add((automation.interval_minutes as u64).saturating_mul(60_000))
        }
      } else {
        0
      };
      if let Some(pos) = locked.store.automations.iter().position(|a| a.id == automation.id) {
        locked.store.automations[pos] = automation;
      } else {
        locked.store.automations.push(automation);
      }
      locked.persist_metadata()?;
      self.mark_store_dirty();
      Self::snapshot_from_locked(&locked)
    };
    self.emit_snapshot(app, &snap);
    Ok(snap)
  }

  pub async fn delete_automation(
    self: &Arc<Self>,
    app: &AppHandle,
    automation_id: &str,
  ) -> Result<ManagerSnapshot, String> {
    let id = automation_id.trim().to_string();
    let snap = {
      let mut locked = self.inner.lock().await;
      locked.store.automations.retain(|a| a.id != id);
      locked.store.automation_runs.retain(|r| r.automation_id != id);
      locked.persist_metadata()?;
      self.mark_store_dirty();
      Self::snapshot_from_locked(&locked)
    };
    self.emit_snapshot(app, &snap);
    Ok(snap)
  }

  pub async fn set_automation_enabled(
    self: &Arc<Self>,
    app: &AppHandle,
    automation_id: &str,
    enabled: bool,
  ) -> Result<ManagerSnapshot, String> {
    let now = crate::storage::now_ms();
    let snap = {
      let mut locked = self.inner.lock().await;
      let automation = locked
        .store
        .automations
        .iter_mut()
        .find(|a| a.id == automation_id.trim())
        .ok_or_else(|| "未找到对应自动化".to_string())?;
      automation.enabled = enabled;
      automation.updated_at_ms = now;
      automation.next_run_at_ms = if enabled
        && automation.trigger_kind.trim() == "interval"
        && automation.interval_minutes > 0
      {
        now.saturating_add((automation.interval_minutes as u64).saturating_mul(60_000))
      } else {
        0
      };
      locked.persist_metadata()?;
      self.mark_store_dirty();
      Self::snapshot_from_locked(&locked)
    };
    self.emit_snapshot(app, &snap);
    Ok(snap)
  }

  pub async fn run_automation_now(
    self: &Arc<Self>,
    app: &AppHandle,
    automation_id: &str,
  ) -> Result<ManagerSnapshot, String> {
    self.run_automation_internal(app, automation_id, "manual").await
  }

  async fn run_automation_internal(
    self: &Arc<Self>,
    app: &AppHandle,
    automation_id: &str,
    requested_by: &str,
  ) -> Result<ManagerSnapshot, String> {
    let automation = {
      let locked = self.inner.lock().await;
      locked
        .store
        .automations
        .iter()
        .find(|a| a.id == automation_id.trim())
        .cloned()
        .ok_or_else(|| "未找到对应自动化".to_string())?
    };
    let mut steps = automation.steps.clone();
    if steps.is_empty() && !automation.bot_id.trim().is_empty() {
      steps.push(AutomationStep {
        bot_id: automation.bot_id.clone(),
        prompt: automation.prompt.clone(),
      });
    }
    if steps.is_empty() {
      return Err("自动化未配置执行步骤".to_string());
    }
    let started = crate::storage::now_ms();
    let mut done = 0usize;
    let mut last_err: Option<String> = None;
    for step in &steps {
      match self
        .send_bot_message(app, &step.bot_id, &step.prompt)
        .await
      {
        Ok(_) => done += 1,
        Err(err) => {
          last_err = Some(err);
          break;
        }
      }
    }
    let finished = crate::storage::now_ms();
    let run = AutomationRun {
      id: format!("run_{}", Uuid::new_v4().simple()),
      automation_id: automation.id.clone(),
      status: if last_err.is_none() { "success" } else { "failed" }.to_string(),
      error: last_err.clone(),
      result_preview: format!("已执行 {done}/{} 步", steps.len()),
      requested_by: requested_by.to_string(),
      started_at_ms: started,
      finished_at_ms: finished,
    };
    let snap = {
      let mut locked = self.inner.lock().await;
      if let Some(a) = locked
        .store
        .automations
        .iter_mut()
        .find(|a| a.id == automation.id)
      {
        a.last_run_at_ms = finished;
        a.next_run_at_ms = if a.enabled
          && a.trigger_kind.trim() == "interval"
          && a.interval_minutes > 0
        {
          finished.saturating_add((a.interval_minutes as u64).saturating_mul(60_000))
        } else {
          0
        };
        a.updated_at_ms = finished;
      }
      locked.store.automation_runs.push(run);
      if locked.store.automation_runs.len() > 500 {
        let overflow = locked.store.automation_runs.len() - 500;
        locked.store.automation_runs.drain(0..overflow);
      }
      locked.persist_metadata()?;
      self.mark_store_dirty();
      Self::snapshot_from_locked(&locked)
    };
    self.emit_snapshot(app, &snap);
    Ok(snap)
  }

  pub fn start_automation_scheduler(self: &Arc<Self>, app: AppHandle) {
    let mgr = Arc::clone(self);
    tauri::async_runtime::spawn(async move {
      let mut ticker = tokio::time::interval(Duration::from_secs(30));
      ticker.tick().await;
      loop {
        ticker.tick().await;
        let due = {
          let now = crate::storage::now_ms();
          let mut locked = mgr.inner.lock().await;
          let mut due_ids = Vec::new();
          for a in locked.store.automations.iter_mut() {
            if a.enabled
              && a.trigger_kind.trim() == "interval"
              && a.interval_minutes > 0
              && a.next_run_at_ms > 0
              && a.next_run_at_ms <= now
            {
              a.next_run_at_ms = now
                .saturating_add((a.interval_minutes as u64).saturating_mul(60_000));
              due_ids.push(a.id.clone());
            }
          }
          if !due_ids.is_empty() {
            let _ = locked.persist_metadata();
          }
          due_ids
        };
        for id in due {
          let _ = mgr.run_automation_internal(&app, &id, "scheduler").await;
        }
      }
    });
  }
}
