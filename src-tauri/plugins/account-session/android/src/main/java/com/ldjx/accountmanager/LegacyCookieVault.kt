package com.ldjx.accountmanager

import android.content.Context
import android.net.Uri
import android.webkit.CookieManager
import android.webkit.WebStorage
import app.tauri.plugin.JSArray
import app.tauri.plugin.JSObject
import org.json.JSONArray
import org.json.JSONObject
import java.util.concurrent.atomic.AtomicInteger

object LegacyCookieVault {
    private const val PREFS_NAME = "maam_legacy_cookie_vault"
    private const val KEY_PROFILES = "known_profiles"
    private const val KEY_ACTIVE_UUID = "active_uuid"
    private const val KEY_ACTIVE_URLS = "active_urls"
    private const val KEY_PROFILE_PREFIX = "profile_"

    private val lock = Any()

    private fun prefs(ctx: Context) =
        ctx.applicationContext.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)

    fun allProfileNames(ctx: Context): List<String> = synchronized(lock) {
        val raw = prefs(ctx).getString(KEY_PROFILES, null) ?: return emptyList()
        val arr = runCatching { JSONArray(raw) }.getOrNull() ?: return emptyList()
        val out = ArrayList<String>(arr.length())
        for (i in 0 until arr.length()) {
            val s = arr.optString(i, "").trim()
            if (s.isNotEmpty()) out.add(s)
        }
        out
    }

    fun ensureProfile(ctx: Context, uuid: String) = synchronized(lock) {
        val clean = uuid.trim()
        if (clean.isEmpty()) return@synchronized
        val p = prefs(ctx)
        val arr = runCatching { JSONArray(p.getString(KEY_PROFILES, "[]")) }.getOrNull() ?: JSONArray()
        for (i in 0 until arr.length()) {
            if (arr.optString(i) == clean) return@synchronized
        }
        arr.put(clean)
        p.edit().putString(KEY_PROFILES, arr.toString()).apply()
    }

    fun activeUuid(ctx: Context): String = synchronized(lock) {
        prefs(ctx).getString(KEY_ACTIVE_UUID, "") ?: ""
    }

    private fun normalizeHostUrl(raw: String): String? {
        val trimmed = raw.trim()
        if (trimmed.isEmpty()) return null
        val uri = runCatching { Uri.parse(trimmed) }.getOrNull() ?: return null
        val scheme = uri.scheme?.lowercase()
        val host = uri.host?.lowercase()?.trimStart('.')
        return if (!host.isNullOrEmpty() && (scheme == "http" || scheme == "https")) {
            "$scheme://$host/"
        } else if (!trimmed.contains("://") && !trimmed.contains('/') && !trimmed.contains(' ')) {
            "https://${trimmed.trimStart('.').lowercase()}/"
        } else {
            null
        }
    }

    private fun loadProfileMapLocked(ctx: Context, uuid: String): JSONObject {
        val raw = prefs(ctx).getString("$KEY_PROFILE_PREFIX$uuid", null) ?: return JSONObject()
        return runCatching { JSONObject(raw) }.getOrNull() ?: JSONObject()
    }

    private fun saveProfileMapLocked(ctx: Context, uuid: String, map: JSONObject) {
        prefs(ctx).edit().putString("$KEY_PROFILE_PREFIX$uuid", map.toString()).apply()
    }

    private fun loadStringListLocked(ctx: Context, key: String): LinkedHashSet<String> {
        val out = LinkedHashSet<String>()
        val raw = prefs(ctx).getString(key, null) ?: return out
        val arr = runCatching { JSONArray(raw) }.getOrNull() ?: return out
        for (i in 0 until arr.length()) {
            val s = arr.optString(i, "").trim()
            if (s.isNotEmpty()) out.add(s)
        }
        return out
    }

    private fun saveStringListLocked(ctx: Context, key: String, items: Collection<String>) {
        val arr = JSONArray()
        for (s in items) arr.put(s)
        prefs(ctx).edit().putString(key, arr.toString()).apply()
    }

    fun snapshotFromCookieManager(
        ctx: Context,
        uuid: String,
        urls: Collection<String>,
        visitedUrls: Collection<String> = emptyList(),
    ) {
        val cleanUuid = uuid.trim()
        if (cleanUuid.isEmpty()) return
        val cm = runCatching { CookieManager.getInstance() }.getOrNull() ?: return
        synchronized(lock) {
            if (prefs(ctx).getString(KEY_ACTIVE_UUID, "") != cleanUuid) return
            val activeUrls = loadStringListLocked(ctx, KEY_ACTIVE_URLS)
            for (u in urls) {
                normalizeHostUrl(u)?.let { activeUrls.add(it) }
            }
            val visitedHosts = HashSet<String>()
            for (u in visitedUrls) {
                normalizeHostUrl(u)?.let {
                    activeUrls.add(it)
                    visitedHosts.add(it)
                }
            }
            saveStringListLocked(ctx, KEY_ACTIVE_URLS, activeUrls)
            val map = loadProfileMapLocked(ctx, cleanUuid)
            for (hostUrl in activeUrls) {
                val raw = cm.getCookie(hostUrl)
                if (raw.isNullOrBlank()) {
                    if (visitedHosts.contains(hostUrl)) {
                        map.remove(hostUrl)
                    }
                    continue
                }
                val existingHost = map.optJSONObject(hostUrl) ?: JSONObject()
                val nextHost = JSONObject()
                val secure = hostUrl.startsWith("https://", ignoreCase = true)
                for (pair in raw.split(';')) {
                    val trimmed = pair.trim()
                    val eq = trimmed.indexOf('=')
                    if (eq <= 0) continue
                    val name = trimmed.substring(0, eq).trim()
                    val value = trimmed.substring(eq + 1).trim()
                    if (name.isEmpty()) continue
                    val prevHeader = existingHost.optString(name, "")
                    val header = if (prevHeader.startsWith("$name=$value;") || prevHeader == "$name=$value") {
                        prevHeader
                    } else if (secure) {
                        "$name=$value; Path=/; Secure"
                    } else {
                        "$name=$value; Path=/"
                    }
                    nextHost.put(name, header)
                }
                if (nextHost.length() > 0) {
                    map.put(hostUrl, nextHost)
                } else {
                    map.remove(hostUrl)
                }
            }
            saveProfileMapLocked(ctx, cleanUuid, map)
        }
    }

    fun switchToProfile(
        ctx: Context,
        targetUuid: String,
        targetUrls: Collection<String>,
        onReady: () -> Unit,
    ) {
        val cleanTarget = targetUuid.trim()
        ensureProfile(ctx, cleanTarget)
        val cm = runCatching { CookieManager.getInstance() }.getOrNull()
        if (cm == null) {
            onReady()
            return
        }
        val (sameProfile, pairs) = synchronized(lock) {
            val prevUuid = prefs(ctx).getString(KEY_ACTIVE_UUID, "") ?: ""
            if (prevUuid == cleanTarget) {
                val activeUrls = loadStringListLocked(ctx, KEY_ACTIVE_URLS)
                for (u in targetUrls) {
                    normalizeHostUrl(u)?.let { activeUrls.add(it) }
                }
                saveStringListLocked(ctx, KEY_ACTIVE_URLS, activeUrls)
                return@synchronized Pair(true, emptyList<Pair<String, String>>())
            }
            if (prevUuid.isNotEmpty()) {
                snapshotFromCookieManager(ctx, prevUuid, targetUrls)
            }
            val map = loadProfileMapLocked(ctx, cleanTarget)
            val restorePairs = ArrayList<Pair<String, String>>()
            val keys = map.keys()
            while (keys.hasNext()) {
                val hostUrl = keys.next()
                val hostObj = map.optJSONObject(hostUrl) ?: continue
                val cKeys = hostObj.keys()
                while (cKeys.hasNext()) {
                    val cname = cKeys.next()
                    val header = hostObj.optString(cname, "").trim()
                    if (header.isNotEmpty()) {
                        restorePairs.add(Pair(hostUrl, header))
                    }
                }
            }
            Pair(false, restorePairs)
        }
        if (sameProfile) {
            cm.setAcceptCookie(true)
            onReady()
            return
        }
        cm.removeAllCookies {
            runCatching { WebStorage.getInstance().deleteAllData() }
            cm.setAcceptCookie(true)
            val nextUrls = LinkedHashSet<String>()
            for (u in targetUrls) {
                normalizeHostUrl(u)?.let { nextUrls.add(it) }
            }
            for ((u, _) in pairs) {
                normalizeHostUrl(u)?.let { nextUrls.add(it) }
            }
            val finishSwitch = {
                synchronized(lock) {
                    prefs(ctx).edit().putString(KEY_ACTIVE_UUID, cleanTarget).apply()
                    saveStringListLocked(ctx, KEY_ACTIVE_URLS, nextUrls)
                }
                runCatching { cm.flush() }
                onReady()
            }
            if (pairs.isEmpty()) {
                finishSwitch()
            } else {
                val remaining = AtomicInteger(pairs.size)
                for ((url, header) in pairs) {
                    cm.setCookie(url, header) {
                        if (remaining.decrementAndGet() == 0) {
                            finishSwitch()
                        }
                    }
                }
            }
        }
    }

    fun getCookieForUrl(ctx: Context, uuid: String, url: String): String? {
        val cleanUuid = uuid.trim()
        if (cleanUuid.isEmpty()) return null
        if (activeUuid(ctx) == cleanUuid) {
            val live = runCatching { CookieManager.getInstance().getCookie(url) }.getOrNull()
            if (!live.isNullOrEmpty()) return live
        }
        val targetHostUrl = normalizeHostUrl(url) ?: return null
        val targetHost = Uri.parse(targetHostUrl).host?.lowercase() ?: return null
        return synchronized(lock) {
            val map = loadProfileMapLocked(ctx, cleanUuid)
            val pairs = ArrayList<String>()
            val seen = HashSet<String>()
            val keys = map.keys()
            while (keys.hasNext()) {
                val hostUrl = keys.next()
                val h = runCatching { Uri.parse(hostUrl).host?.lowercase() }.getOrNull() ?: continue
                if (h == targetHost || targetHost.endsWith(".$h")) {
                    val hostObj = map.optJSONObject(hostUrl) ?: continue
                    val cKeys = hostObj.keys()
                    while (cKeys.hasNext()) {
                        val cname = cKeys.next()
                        if (!seen.add(cname)) continue
                        val header = hostObj.optString(cname, "")
                        val semi = header.indexOf(';')
                        val kv = (if (semi >= 0) header.substring(0, semi) else header).trim()
                        if (kv.isNotEmpty()) pairs.add(kv)
                    }
                }
            }
            if (pairs.isEmpty()) null else pairs.joinToString("; ")
        }
    }

    fun setCookies(
        ctx: Context,
        uuid: String,
        pairs: List<Pair<String, String>>,
        clearHosts: List<String>,
        onDone: () -> Unit,
    ) {
        val cleanUuid = uuid.trim()
        ensureProfile(ctx, cleanUuid)
        val isActive = synchronized(lock) {
            val map = loadProfileMapLocked(ctx, cleanUuid)
            for (rawHost in clearHosts) {
                val host = rawHost.trim().trimStart('.').lowercase()
                if (host.isEmpty() || host.contains('/') || host.contains(' ')) continue
                map.remove("https://$host/")
                map.remove("http://$host/")
            }
            val activeUrls = loadStringListLocked(ctx, KEY_ACTIVE_URLS)
            val activeNow = (prefs(ctx).getString(KEY_ACTIVE_UUID, "") ?: "") == cleanUuid
            for ((targetUrl, header) in pairs) {
                val hostUrl = normalizeHostUrl(targetUrl) ?: continue
                val semi = header.indexOf(';')
                val kv = (if (semi >= 0) header.substring(0, semi) else header).trim()
                val eq = kv.indexOf('=')
                if (eq <= 0) continue
                val name = kv.substring(0, eq).trim()
                if (name.isEmpty()) continue
                val hostObj = map.optJSONObject(hostUrl) ?: JSONObject()
                hostObj.put(name, header)
                map.put(hostUrl, hostObj)
                if (activeNow) activeUrls.add(hostUrl)
            }
            saveProfileMapLocked(ctx, cleanUuid, map)
            if (activeNow) saveStringListLocked(ctx, KEY_ACTIVE_URLS, activeUrls)
            activeNow
        }
        if (!isActive || pairs.isEmpty()) {
            onDone()
            return
        }
        val cm = runCatching { CookieManager.getInstance() }.getOrNull()
        if (cm == null) {
            onDone()
            return
        }
        cm.setAcceptCookie(true)
        val clearOps = ArrayList<Pair<String, String>>()
        for (rawHost in clearHosts) {
            val host = rawHost.trim().trimStart('.').lowercase()
            if (host.isEmpty() || host.contains('/') || host.contains(' ')) continue
            val hostUrl = "https://$host/"
            val existing = cm.getCookie(hostUrl)
            if (!existing.isNullOrBlank()) {
                for (part in existing.split(';')) {
                    val eq = part.indexOf('=')
                    if (eq <= 0) continue
                    val cname = part.substring(0, eq).trim()
                    if (cname.isEmpty()) continue
                    clearOps.add(Pair(hostUrl, "$cname=; Path=/; Max-Age=0"))
                    if (!cname.startsWith("__Host-")) {
                        clearOps.add(Pair(hostUrl, "$cname=; Domain=.$host; Path=/; Max-Age=0"))
                    }
                }
            }
        }
        val writePairs = {
            val remaining = AtomicInteger(pairs.size)
            for ((targetUrl, header) in pairs) {
                cm.setCookie(targetUrl, header) {
                    if (remaining.decrementAndGet() == 0) {
                        cm.flush()
                        onDone()
                    }
                }
            }
        }
        if (clearOps.isEmpty()) {
            writePairs()
        } else {
            val clearRemaining = AtomicInteger(clearOps.size)
            for ((clearUrl, clearHeader) in clearOps) {
                cm.setCookie(clearUrl, clearHeader) {
                    if (clearRemaining.decrementAndGet() == 0) {
                        writePairs()
                    }
                }
            }
        }
    }

    fun exportCookies(
        ctx: Context,
        uuid: String,
        urls: List<String>,
        allowedHosts: List<String>,
    ): JSArray {
        val arr = JSArray()
        val allowedSet = allowedHosts
            .map { it.trim().trimStart('.').lowercase() }
            .filter { it.isNotEmpty() }
            .toSet()
        val seen = HashSet<String>()
        for (rawUrl in urls) {
            val u = rawUrl.trim()
            if (u.isEmpty()) continue
            val host = runCatching { Uri.parse(u).host?.lowercase()?.trimStart('.') ?: "" }.getOrDefault("")
            if (host.isEmpty()) continue
            val rawCookie = getCookieForUrl(ctx, uuid, u) ?: continue
            for (pair in rawCookie.split(';')) {
                val trimmed = pair.trim()
                val eqIdx = trimmed.indexOf('=')
                if (eqIdx <= 0) continue
                val name = trimmed.substring(0, eqIdx).trim()
                val value = trimmed.substring(eqIdx + 1).trim()
                if (name.isEmpty()) continue
                if (!seen.add("$host|$name")) continue
                val exportedDomain = if (!name.startsWith("__Host-") && allowedSet.contains(host)) {
                    ".$host"
                } else {
                    host
                }
                val item = JSObject().apply {
                    put("name", name)
                    put("value", value)
                    put("domain", exportedDomain)
                    put("path", "/")
                    put("secure", u.startsWith("https://", ignoreCase = true))
                    put("httpOnly", false)
                    put("maxAgeSecs", 604800L)
                }
                arr.put(item)
            }
        }
        return arr
    }

    fun deleteProfile(ctx: Context, uuid: String) {
        val clean = uuid.trim()
        if (clean.isEmpty()) return
        val wasActive = synchronized(lock) {
            val p = prefs(ctx)
            val arr = runCatching { JSONArray(p.getString(KEY_PROFILES, "[]")) }.getOrNull() ?: JSONArray()
            val next = JSONArray()
            for (i in 0 until arr.length()) {
                val s = arr.optString(i, "")
                if (s.isNotEmpty() && s != clean) next.put(s)
            }
            val activeNow = (p.getString(KEY_ACTIVE_UUID, "") ?: "") == clean
            val editor = p.edit()
                .putString(KEY_PROFILES, next.toString())
                .remove("$KEY_PROFILE_PREFIX$clean")
            if (activeNow) {
                editor.remove(KEY_ACTIVE_UUID).remove(KEY_ACTIVE_URLS)
            }
            editor.apply()
            activeNow
        }
        if (wasActive) {
            runCatching { CookieManager.getInstance().removeAllCookies(null) }
            runCatching { WebStorage.getInstance().deleteAllData() }
        }
    }
}
