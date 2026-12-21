#!/usr/bin/env bash
# Единый расчёт штампа исходников фронта: его пишут run.sh и pre-push, сверяет CI.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

sha256() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$@"
  else
    shasum -a 256 "$@"
  fi
}

find ui/web/frontend/src ui/web/frontend/index.html ui/web/frontend/package.json \
  ui/web/frontend/yarn.lock ui/web/frontend/vite.config.ts -type f -print \
  | LC_ALL=C sort \
  | while IFS= read -r f; do
      if [ "$f" = ui/web/frontend/package.json ]; then
        # Версия меняется каждым тегом, но в сборку не входит: иначе релиз требует пересчёта штампа.
        sed 's/^  "version": ".*",$/"version": "",/' "$f" | sha256 | sed "s|-|$f|"
      else
        sha256 "$f"
      fi
    done \
  | sed 's/ \*/  /' \
  | sha256 \
  | cut -d' ' -f1
