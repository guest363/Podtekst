#!/usr/bin/env bash
# Подтекст (Podtekst) — запуск нативного Rust-ядра.
set -e
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" >/dev/null 2>&1 && pwd)"

# Добавляем пути Cargo и пользовательских бинарников (в GUI-сессиях GNOME/KDE они не подгружаются)
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"

# Запуск с иконки идёт без терминала: ошибки не увидеть. Пишем их в лог
# и показываем уведомление, иначе клик выглядит как «ничего не произошло».
LOG="${XDG_STATE_HOME:-$HOME/.local/state}/podtekst/run.log"
IS_CLI=0
for arg in "$@"; do
    case "$arg" in
        --transcribe|--transcribe=*|--engine=*|--web|--browser|--help|-h|--version|-V|--diagnostics)
            IS_CLI=1
            ;;
    esac
done
if [ ! -t 1 ] && [ "$IS_CLI" = 0 ]; then
    mkdir -p "$(dirname "$LOG")"
    exec >>"$LOG" 2>&1
fi

ZENITY_PID=""
stop_progress() {
    if [ -n "$ZENITY_PID" ]; then
        kill "$ZENITY_PID" 2>/dev/null || true
        wait "$ZENITY_PID" 2>/dev/null || true
        ZENITY_PID=""
    fi
}

on_error() {
    local code=$?
    stop_progress
    echo "Ошибка запуска, код $code. Лог: $LOG" >&2
    if command -v notify-send >/dev/null 2>&1; then
        notify-send -a "Подтекст" -i "$SCRIPT_DIR/icon.png" "Приложение не запустилось" \
            "Код $code. Подробности: $LOG" >/dev/null 2>&1 || true
    fi
}
trap on_error ERR

CLEAN_ARGS=()
WANT_BUILD=0
WANT_WEB=0
WANT_DEV=0
WANT_CLI=0
for a in "$@"; do
    case "$a" in
        --build|--rebuild)
            WANT_BUILD=1
            ;;
        --dev)
            WANT_DEV=1
            ;;
        --transcribe|--transcribe=*|--engine=*|--help|-h|--version|-V|--diagnostics)
            WANT_CLI=1
            CLEAN_ARGS+=("$a")
            ;;
        --web|--browser)
            WANT_WEB=1
            CLEAN_ARGS+=("$a")
            ;;
        *)
            CLEAN_ARGS+=("$a")
            ;;
    esac
done

if [ "$WANT_WEB" = 1 ]; then
    FEATS=""
    SUFFIX="-web"
elif [ "$WANT_DEV" = 1 ] && [ "$WANT_CLI" = 1 ]; then
    # CLI-путь не требует WebView: отдельная цель, чтобы не перезаписать
    # оконный бинарник сборкой без tauri-ui.
    FEATS=""
    SUFFIX=""
else
    FEATS="--features tauri-ui"
    SUFFIX=""
fi

if [ "$WANT_DEV" = 1 ]; then
    if [ "$WANT_CLI" = 1 ]; then
        TARGET_DIR="target/dev-cli"
    else
        TARGET_DIR="target/dev$SUFFIX"
    fi
    BIN="$SCRIPT_DIR/src-tauri/$TARGET_DIR/dev-opt/podtekst"
    export MR_LOG="${MR_LOG:-info,vad=debug,asr=debug,diar=debug,cluster=debug,json=debug}"
    export MR_DIAG_DUMP="${MR_DIAG_DUMP:-1}"
else
    TARGET_DIR=""
    BIN="$SCRIPT_DIR/src-tauri/target/release/podtekst$SUFFIX"
fi
UI_MARKER="PODTEKST_TAURI_UI_BUILD_V1"

# Сборка нужна ТОЛЬКО если бинарник отсутствует, изменились исходники или передан явный флаг --build / --rebuild.
# На обычный клик по иконке или вызов CLI запуск мгновенный без фоновых компиляций Cargo.
FRONT_DIR="$SCRIPT_DIR/ui/web/frontend"
FRONT_STAMP="$SCRIPT_DIR/ui/web/static/.mr-stamp"
NEEDS_FRONT_BUILD=0
if [ "$WANT_BUILD" = 1 ]; then
    NEEDS_FRONT_BUILD=1
elif [ ! -f "$SCRIPT_DIR/ui/web/static/js/app.js" ] || [ ! -f "$FRONT_STAMP" ]; then
    NEEDS_FRONT_BUILD=1
elif [ -n "$(find "$FRONT_DIR/src" "$FRONT_DIR/index.html" "$FRONT_DIR/package.json" \
    "$FRONT_DIR/yarn.lock" "$FRONT_DIR/vite.config.ts" -type f -newer "$FRONT_STAMP" 2>/dev/null | head -n 1)" ]; then
    NEEDS_FRONT_BUILD=1
fi

NEEDS_RUST_BUILD=0
if [ "$WANT_BUILD" = 1 ] || [ ! -f "$BIN" ]; then
    NEEDS_RUST_BUILD=1
elif [ -n "$(find "$SCRIPT_DIR/src-tauri/crates"/*/src "$SCRIPT_DIR/src-tauri/crates"/*/Cargo.toml \
    "$SCRIPT_DIR/src-tauri/crates"/*/build.rs "$SCRIPT_DIR/src-tauri/crates/mr-app/tauri.conf.json" \
    "$SCRIPT_DIR/src-tauri/Cargo.toml" "$SCRIPT_DIR/src-tauri/Cargo.lock" \
    -type f -newer "$BIN" 2>/dev/null | head -n 1)" ]; then
    NEEDS_RUST_BUILD=1
elif [ "$NEEDS_FRONT_BUILD" = 1 ]; then
    NEEDS_RUST_BUILD=1
elif [ "$WANT_WEB" = 0 ] && [ "$WANT_CLI" = 0 ] && ! grep -aq "$UI_MARKER" "$BIN" 2>/dev/null; then
    NEEDS_RUST_BUILD=1
fi

# 3. Если требуется сборка (фронта или Rust), явно и красиво информируем пользователя!
if [ "$NEEDS_FRONT_BUILD" = 1 ] || [ "$NEEDS_RUST_BUILD" = 1 ]; then
    if command -v notify-send >/dev/null 2>&1; then
        notify-send -a "Подтекст" -i "$SCRIPT_DIR/icon.png" "Подтекст" \
            "Идёт сборка обновления... Пожалуйста, подождите" 2>/dev/null || true
    fi
    if [ ! -t 1 ] && command -v zenity >/dev/null 2>&1 && [ -n "$DISPLAY$WAYLAND_DISPLAY" ]; then
        (zenity --progress --pulsate --title="Подтекст" \
            --text="Сборка обновления Подтекст...\nПожалуйста, подождите" \
            --no-cancel --icon="$SCRIPT_DIR/icon.png" --width=360 2>/dev/null) &
        ZENITY_PID=$!
    fi
fi

# Сборка фронта, если нужно
if [ "$NEEDS_FRONT_BUILD" = 1 ]; then
    if ! command -v node >/dev/null 2>&1; then
        stop_progress
        echo "Ошибка: установите Node.js 20+: https://nodejs.org (нужен только для сборки фронта)"
        exit 1
    fi
    if ! command -v corepack >/dev/null 2>&1 && ! command -v yarn >/dev/null 2>&1; then
        stop_progress
        echo "Ошибка: установите Yarn 4+: corepack enable"
        exit 1
    fi
    if command -v corepack >/dev/null 2>&1; then
        export COREPACK_ENABLE_DOWNLOAD_PROMPT=0
        YARN=(corepack yarn)
    else
        YARN=(yarn)
    fi
    echo "→ Собираю фронт (Svelte + Vite)…"
    (cd "$FRONT_DIR" && "${YARN[@]}" install --immutable && "${YARN[@]}" build)
    # Пути в хеше — относительно корня репозитория: тот же расчёт в CI,
    # иначе абсолютный путь в run.sh давал другой хеш.
    "$SCRIPT_DIR/scripts/frontend-stamp.sh" > "$FRONT_STAMP"
fi

# Сборка Rust, если нужно
if [ "$NEEDS_RUST_BUILD" = 1 ]; then
    if ! command -v cargo >/dev/null 2>&1; then
        stop_progress
        if [ -f "$BIN" ]; then
            echo "Внимание: cargo не найден, запускаю существующий бинарник: $BIN" >&2
        else
            echo "Ошибка: установите Rust: https://rustup.rs (curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh)"
            exit 1
        fi
    else
        echo "→ Сборка podtekst (Rust)…"
        if [ "$WANT_DEV" = 1 ]; then
            # --bin podtekst пропускает сборку мобильных staticlib/cdylib mr_app_lib.
            # shellcheck disable=SC2086
            (cd "$SCRIPT_DIR/src-tauri" && CARGO_TARGET_DIR="$TARGET_DIR" cargo build --profile dev-opt -p mr-app --bin podtekst $FEATS)
        elif [ "$WANT_WEB" = 1 ]; then
            (cd "$SCRIPT_DIR/src-tauri" && CARGO_TARGET_DIR=target/web cargo build --release -p mr-app --bin podtekst)
            cp "$SCRIPT_DIR/src-tauri/target/web/release/podtekst" "$BIN"
        else
            # shellcheck disable=SC2086
            (cd "$SCRIPT_DIR/src-tauri" && cargo build --release -p mr-app --bin podtekst $FEATS)
        fi
        if [ "$WANT_DEV" = 0 ]; then
            mkdir -p "$SCRIPT_DIR/dist"
            case "$(uname -s)" in
                Darwin) PLATFORM_NAME="macos" ;;
                MINGW*|MSYS*|CYGWIN*) PLATFORM_NAME="windows" ;;
                *) PLATFORM_NAME="linux" ;;
            esac
            cp "$BIN" "$SCRIPT_DIR/dist/podtekst-$PLATFORM_NAME$SUFFIX"
        fi
    fi
fi

if [ "$NEEDS_FRONT_BUILD" = 1 ] || [ "$NEEDS_RUST_BUILD" = 1 ]; then
    stop_progress
    if command -v notify-send >/dev/null 2>&1; then
        notify-send -a "Подтекст" -i "$SCRIPT_DIR/icon.png" "Подтекст" \
            "Приложение готово, запуск!" 2>/dev/null || true
    fi
fi

# macOS: ad-hoc подпись даёт TCC стабильную личность для доступа к микрофону.
if [ "$(uname -s)" = "Darwin" ] && [ -f "$BIN" ]; then
    codesign --force --sign - "$BIN" 2>/dev/null || true
fi

if [ "$WANT_DEV" = 1 ]; then
    DATA_DIR="${PODTEKST_DATA_DIR:-${MEETING_RECORDER_DATA_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/podtekst}}"
    echo "dev-режим: MR_LOG=$MR_LOG MR_DIAG_DUMP=$MR_DIAG_DUMP"
    echo "  события: $DATA_DIR/logs/dev/dev-*.log"
    echo "  артефакты: $DATA_DIR/logs/dev-runs/"
fi

exec "$BIN" "${CLEAN_ARGS[@]}"
