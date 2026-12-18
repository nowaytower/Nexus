#!/usr/bin/env node
// Assemble release directory from whatever platform artifacts exist (fork-friendly partial builds).
import fs from 'node:fs';
import path from 'node:path';
import crypto from 'node:crypto';
import { execSync } from 'node:child_process';

const [pubDir, artsDir, repo] = process.argv.slice(2);
if (!pubDir || !artsDir || !repo) {
  console.error('usage: make-release-manifest.mjs <pubDir> <artifactsDir> <repo>');
  process.exit(1);
}
fs.mkdirSync(pubDir, { recursive: true });

function walk(dir, out = []) {
  if (!fs.existsSync(dir)) return out;
  for (const ent of fs.readdirSync(dir, { withFileTypes: true })) {
    const p = path.join(dir, ent.name);
    if (ent.isDirectory()) walk(p, out);
    else out.push(p);
  }
  return out;
}
const all = walk(artsDir);
function findLast(re) {
  return all.filter((f) => re.test(path.basename(f))).sort().pop() || '';
}
function copyTo(src, name) {
  const dst = path.join(pubDir, name);
  fs.copyFileSync(src, dst);
  return dst;
}
function sha256(file) {
  return crypto.createHash('sha256').update(fs.readFileSync(file)).digest('hex');
}

const assets = {};
const macTar = findLast(/\.app\.tar\.gz$/i);
const macDmg = findLast(/\.dmg$/i);
const winExe = findLast(/-setup\.exe$/i);
const apk = findLast(/-release\.apk$/i);
const ipa = findLast(/\.ipa$/i);
const winPortable = findLast(/windows-x64-portable\.zip$/i);

if (macTar) assets['account-manager-macos-universal.app.tar.gz'] = copyTo(macTar, 'account-manager-macos-universal.app.tar.gz');
if (macDmg) assets['account-manager-macos-universal.dmg'] = copyTo(macDmg, 'account-manager-macos-universal.dmg');
if (winExe) assets['account-manager-windows-x64-setup.exe'] = copyTo(winExe, 'account-manager-windows-x64-setup.exe');
if (apk) assets['account-manager-android-universal-release.apk'] = copyTo(apk, 'account-manager-android-universal-release.apk');
if (ipa) assets['account-manager-ios-unsigned.ipa'] = copyTo(ipa, 'account-manager-ios-unsigned.ipa');
if (winPortable) assets['account-manager-windows-x64-portable.zip'] = copyTo(winPortable, 'account-manager-windows-x64-portable.zip');
if (!apk && !winExe) {
  console.error('No Android APK or Windows installer artifacts found; aborting release publish');
  process.exit(1);
}

// browser extension zip
const extDir = 'browser-extension';
if (fs.existsSync(path.join(extDir, 'manifest.json'))) {
  execSync(`zip -qr "${path.join(pubDir, 'account-manager-browser-extension.zip')}" browser-extension -x '*.DS_Store' '*__MACOSX*' '*.map'`);
  assets['account-manager-browser-extension.zip'] = path.join(pubDir, 'account-manager-browser-extension.zip');
}

function meta(file, name) {
  const st = fs.statSync(file);
  return {
    url: `https://github.com/${repo}/releases/download/${tag}/${name}`,
    sha256: sha256(file),
    filename: name,
    size: st.size,
  };
}

const pkg = JSON.parse(fs.readFileSync('package.json', 'utf8'));
const refType = process.env.GITHUB_REF_TYPE || '';
const refName = process.env.GITHUB_REF_NAME || '';
const tag = refType === 'tag' && refName ? refName : `v${pkg.version}`;
const version = tag.replace(/^[vV]/, '');

let notes = '';
// 1) 优先读取 CHANGELOG.md 中当前版本的中文更新日志
const changelogPath = 'CHANGELOG.md';
if (fs.existsSync(changelogPath)) {
  const cl = fs.readFileSync(changelogPath, 'utf8');
  const lines = cl.split(/\r?\n/);
  const esc = version.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const headRe = new RegExp(`^##\\s*\\[?v?${esc}(?:\\]|\\s|$)`);
  const start = lines.findIndex((l) => headRe.test(l));
  if (start >= 0) {
    let i = start + 1;
    while (i < lines.length && !/^##\s/.test(lines[i])) i += 1;
    notes = lines.slice(start + 1, i).join('\n').trim();
  }
}
// 2) 没有对应 CHANGELOG 段落时使用中文通用说明（不输出英文 commit 标题）
if (!notes) notes = `叠号 ${tag} 发布，详细变更请查看仓库 CHANGELOG.md 与提交记录。`;
const platforms = {};
const add = (key, name, extra = {}) => {
  if (!assets[name]) return;
  platforms[key] = { ...meta(assets[name], name), ...extra };
};
add('macos', 'account-manager-macos-universal.app.tar.gz');
add('windows', 'account-manager-windows-x64-setup.exe');
add('android', 'account-manager-android-universal-release.apk');
if (assets['account-manager-windows-x64-portable.zip'] && platforms.windows) {
  const pf = meta(assets['account-manager-windows-x64-portable.zip'], 'account-manager-windows-x64-portable.zip');
  platforms.windows.portable = { url: pf.url, sha256: pf.sha256, filename: pf.filename, size: pf.size };
}
add('ios', 'account-manager-ios-unsigned.ipa');
if (assets['account-manager-macos-universal.dmg']) {
  platforms.macos = platforms.macos || {};
  platforms.macos.dmg = {
    url: `https://github.com/${repo}/releases/download/${tag}/account-manager-macos-universal.dmg`,
    sha256: sha256(assets['account-manager-macos-universal.dmg']),
    filename: 'account-manager-macos-universal.dmg',
    size: fs.statSync(assets['account-manager-macos-universal.dmg']).size,
  };
}

const latest = {
  version,
  notes,
  pub_date: new Date().toISOString().replace(/\.\d{3}Z$/, 'Z'),
  release_page_url: `https://github.com/${repo}/releases/tag/${tag}`,
  platforms,
};
fs.writeFileSync(path.join(pubDir, 'latest.json'), JSON.stringify(latest, null, 2));
fs.writeFileSync(path.join(pubDir, 'release-tag.txt'), tag);
fs.writeFileSync(path.join(pubDir, 'release-notes.txt'), notes);
console.log('Prepared release', tag, 'platforms:', Object.keys(platforms).join(','), 'files:', Object.keys(assets).join(','));
