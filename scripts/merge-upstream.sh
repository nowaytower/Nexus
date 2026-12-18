#!/usr/bin/env bash
set -euo pipefail
# 合并上游更新，保留本仓库本地提交。用法: bash scripts/merge-upstream.sh
UPSTREAM_URL="${UPSTREAM_URL:-https://github.com/ldjx7/multi-agent-account-manager.git}"
if ! git remote get-url upstream >/dev/null 2>&1; then
  git remote add upstream "$UPSTREAM_URL"
fi
git checkout main
git fetch upstream --tags
git merge --no-edit upstream/main
echo "已合并 upstream/main；如有冲突请解决后 git add -A && git commit，然后 git push origin main --tags"
