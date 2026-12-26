use super::SessionManager;
use crate::storage::AccountKey;
use base64::Engine as _;
use std::collections::HashSet;
use std::sync::{Arc, Mutex, OnceLock};
use tauri::AppHandle;

fn avatar_cache_inflight() -> &'static Mutex<HashSet<String>> {
  static SET: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
  SET.get_or_init(|| Mutex::new(HashSet::new()))
}

fn is_http_url(url: &str) -> bool {
  url.starts_with("https://") || url.starts_with("http://")
}

fn sniff_image_mime(bytes: &[u8]) -> Option<&'static str> {
  if bytes.len() >= 8 && bytes[..8] == [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a] {
    return Some("image/png");
  }
  if bytes.len() >= 3 && bytes[0] == 0xff && bytes[1] == 0xd8 && bytes[2] == 0xff {
    return Some("image/jpeg");
  }
  if bytes.len() >= 6 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a") {
    return Some("image/gif");
  }
  if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
    return Some("image/webp");
  }
  None
}

impl SessionManager {
  /// 为仍在使用远程 URL 的账号（主要是 Muse）把头像下载成本地 data URL 缓存。
  /// 启动时和收到新头像源时触发；下载失败保持原 URL，下次再试。
  pub fn schedule_pending_avatar_cache(self: &Arc<Self>, app: AppHandle) {
    let mgr = Arc::clone(self);
    tauri::async_runtime::spawn(async move {
      let targets: Vec<(AccountKey, String)> = {
        let locked = mgr.inner.lock().await;
        locked
          .store
          .accounts
          .iter()
          .filter_map(|acc| {
            let url = if let Some(u) = acc.avatar_url.as_deref().filter(|u| is_http_url(u)) {
              u
            } else if acc.avatar_url.is_none() {
              acc
                .avatar_source_url
                .as_deref()
                .filter(|u| is_http_url(u))?
            } else {
              return None;
            };
            Some((
              AccountKey {
                provider_id: acc.provider_id.clone(),
                uuid: acc.uuid.clone(),
              },
              url.to_string(),
            ))
          })
          .collect()
      };
      for (key, url) in targets {
        mgr.schedule_avatar_cache_for_url(app.clone(), key, url);
      }
    });
  }

  pub fn schedule_avatar_cache_for_key(self: &Arc<Self>, app: AppHandle, key: AccountKey) {
    let mgr = Arc::clone(self);
    tauri::async_runtime::spawn(async move {
      let url = {
        let locked = mgr.inner.lock().await;
        locked
          .store
          .accounts
          .iter()
          .find(|a| a.provider_id == key.provider_id && a.uuid == key.uuid)
          .and_then(|acc| {
            if acc
              .avatar_url
              .as_deref()
              .is_some_and(|u| is_http_url(u))
            {
              acc.avatar_url.clone()
            } else if acc.avatar_url.is_none() {
              acc
                .avatar_source_url
                .as_deref()
                .filter(|u| is_http_url(u))
                .map(str::to_string)
            } else {
              None
            }
          })
      };
      if let Some(url) = url {
        mgr.schedule_avatar_cache_for_url(app, key, url);
      }
    });
  }

  fn schedule_avatar_cache_for_url(
    self: &Arc<Self>,
    app: AppHandle,
    key: AccountKey,
    url: String,
  ) {
    let dedupe_key = format!("{}:{}:{}", key.provider_id.as_str(), key.uuid, url);
    {
      let mut set = avatar_cache_inflight()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
      if !set.insert(dedupe_key.clone()) {
        return;
      }
    }
    let mgr = Arc::clone(self);
    tauri::async_runtime::spawn(async move {
      let _ = mgr.cache_avatar_from_url(&app, &key, &url).await;
      if let Ok(mut set) = avatar_cache_inflight().lock() {
        set.remove(&dedupe_key);
      }
    });
  }

  async fn cache_avatar_from_url(
    self: &Arc<Self>,
    app: &AppHandle,
    key: &AccountKey,
    url: &str,
  ) -> Result<(), String> {
    if !is_http_url(url) || url.len() > 2048 {
      return Ok(());
    }
    // Muse 头像地址按状态分文件，下载前统一归一成 idle 静态头像地址。
    let normalized_url = Self::normalize_muse_avatar_source_url(url);
    let url = normalized_url.as_str();
    let (proxy, referer) = {
      let locked = self.inner.lock().await;
      let Some(account) = locked
        .store
        .accounts
        .iter()
        .find(|a| a.provider_id == key.provider_id && a.uuid == key.uuid)
      else {
        return Ok(());
      };
      let same_source = account
        .avatar_source_url
        .as_deref()
        .map(Self::normalize_muse_avatar_source_url)
        .as_deref()
        == Some(url)
        || account.avatar_url.as_deref() == Some(url);
      if !same_source {
        return Ok(());
      }
      let proxy = Self::resolve_account_effective_proxy(&locked.store, account).ok().flatten();
      let referer = crate::providers::resolve_provider(&key.provider_id).and_then(|spec| {
        url::Url::parse(&spec.info.entry_url).ok().map(|u| {
          u.origin().ascii_serialization()
        })
      });
      (proxy, referer)
    };
    let client = crate::protocol_client::build_fresh_protocol_http_client(proxy.as_ref(), 12)?;
    let cookie = self
      .read_protocol_cookie_header_for_key(app, key)
      .await
      .unwrap_or_default();
    let mut req = client
      .get(url)
      .header(
        "Accept",
        "image/avif,image/webp,image/apng,image/svg+xml,image/*,*/*;q=0.8",
      );
    if let Some(referer) = referer {
      if let Ok(value) = reqwest::header::HeaderValue::from_str(&format!("{referer}/")) {
        req = req.header("Referer", value);
      }
    }
    if !cookie.trim().is_empty() && cookie.len() < 16_384 && !cookie.contains('\n') {
      if let Ok(value) = reqwest::header::HeaderValue::from_str(cookie.trim()) {
        req = req.header(reqwest::header::COOKIE, value);
      }
    }
    let response = req.send().await.map_err(|e| e.to_string())?;
    if !response.status().is_success() {
      return Ok(());
    }
    if let Some(len) = response.content_length() {
      if len > 350_000 {
        return Ok(());
      }
    }
    let header_mime = response
      .headers()
      .get(reqwest::header::CONTENT_TYPE)
      .and_then(|v| v.to_str().ok())
      .map(|s| s.split(';').next().unwrap_or("").trim().to_ascii_lowercase())
      .filter(|s| s.starts_with("image/") && !s.contains("svg"));
    let bytes = response.bytes().await.map_err(|e| e.to_string())?;
    if bytes.is_empty() || bytes.len() > 350_000 {
      return Ok(());
    }
    let mime = header_mime
      .or_else(|| sniff_image_mime(&bytes).map(str::to_string))
      .unwrap_or_default();
    if !mime.starts_with("image/") {
      return Ok(());
    }
    let data_url = format!(
      "data:{mime};base64,{}",
      base64::engine::general_purpose::STANDARD.encode(&bytes)
    );
    let snap = {
      let mut locked = self.inner.lock().await;
      let Some(account) = locked
        .store
        .accounts
        .iter_mut()
        .find(|a| a.provider_id == key.provider_id && a.uuid == key.uuid)
      else {
        return Ok(());
      };
      let same_source = account
        .avatar_source_url
        .as_deref()
        .map(Self::normalize_muse_avatar_source_url)
        .as_deref()
        == Some(url)
        || account.avatar_url.as_deref() == Some(url);
      if !same_source {
        return Ok(());
      }
      if account.avatar_url.as_deref() == Some(data_url.as_str())
        && account.avatar_source_url.as_deref() == Some(url)
      {
        return Ok(());
      }
      account.avatar_url = Some(data_url);
      account.avatar_source_url = Some(url.to_string());
      locked.persist_metadata()?;
      self.mark_store_dirty();
      Self::snapshot_from_locked(&locked)
    };
    self.emit_snapshot(app, &snap);
    Ok(())
  }
}
