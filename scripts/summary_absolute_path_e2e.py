#!/usr/bin/env python3
"""E2E проверки итогов: абсолютный путь, newer-major и выключенная фича.

Запускает настоящий HTTP-бэкенд Podtekst (debug-сборка) с
`MR_SUMMARY_FAKE_BACKEND=1` и разреженным файлом модели, чтобы не качать
5,6 ГиБ. С `--real` фейк не включается: нужны настоящие runtime и модель
(через `MR_SUMMARY_MODEL`/каталог данных приложения).

Требуется собранный фронт (`cd ui/web/frontend && yarn build`) и debug-бинарник
(`cargo build -p mr-app --manifest-path src-tauri/Cargo.toml`). Запуск:
    python3 scripts/summary_absolute_path_e2e.py
"""

import argparse
import contextlib
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.request
import wave
from pathlib import Path
from urllib.parse import quote

from playwright.sync_api import sync_playwright

ROOT = Path(__file__).resolve().parents[1]
MANIFEST = ROOT / "src-tauri/crates/mr-models/models-manifest.json"

TRANSCRIPTS = {
    "meeting": [
        "Коллеги, начинаем рабочую встречу и проверяем план на неделю.",
        "Первым делом обсудим подготовку отчёта и сроки его сдачи.",
        "Предлагаю перенести запуск на следующую неделю и проверить результат.",
        "Тогда зафиксируем решение, назначим ответственного и запишем задачи.",
    ],
    "newer": [
        "Проверяем совместимость старого формата итогов с новой версией.",
        "Нужно сохранить прежний артефакт и собрать его заново только по команде.",
        "После проверки сравним разделы и убедимся, что данные не потерялись.",
    ],
    "short": [
        "Короткая заметка для проверки предупреждения.",
        "Текста мало, но его достаточно для сборки итогов.",
    ],
    "legal": [
        "Разбираем проект договора и проверяем сроки исполнения обязательств.",
        "Нужно уточнить подсудность и подготовить письменные возражения.",
        "Стороны согласовали порядок обмена документами по электронной почте.",
    ],
    "english": [
        "We review the quarterly plan and the remaining work.",
        "The report must be prepared before the next meeting.",
    ],
}


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def wait_http(port: int, timeout: float = 30.0) -> None:
    deadline = time.time() + timeout
    url = f"http://127.0.0.1:{port}/api/status"
    while time.time() < deadline:
        try:
            with urllib.request.urlopen(url, timeout=1) as response:
                if response.status == 200:
                    return
        except Exception:
            time.sleep(0.2)
    raise RuntimeError(f"backend did not start on port {port}")


def get_json(port: int, path: str) -> object:
    with urllib.request.urlopen(f"http://127.0.0.1:{port}{path}", timeout=5) as response:
        return json.loads(response.read().decode("utf-8"))


def make_recording(directory: Path, stem: str, texts: list[str], seconds: float = 2.0) -> None:
    with wave.open(str(directory / f"{stem}.wav"), "wb") as out:
        out.setnchannels(1)
        out.setsampwidth(2)
        out.setframerate(16000)
        out.writeframes(b"\0\0" * int(16000 * seconds))
    utterances = [
        {
            "start": round(index * 4.0, 1),
            "end": round(index * 4.0 + 3.5, 1),
            "speaker": "Спикер 1" if index % 2 == 0 else "Спикер 2",
            "channel": None,
            "text": text,
        }
        for index, text in enumerate(texts)
    ]
    data = {
        "meta": {
            "title": stem, "audio": f"{stem}.wav", "duration_sec": round(len(texts) * 4.0, 1),
            "engine": "synthetic", "speaker_method": "synthetic",
            "speakers": ["Спикер 1", "Спикер 2"], "speakers_info": [],
        },
        "stats": {"utterances": len(utterances)},
        "utterances": utterances,
    }
    (directory / f"{stem}.transcript.json").write_text(json.dumps(data, ensure_ascii=False, indent=2), encoding="utf-8")
    md = "\n\n".join(f"**{item['speaker']}:** {item['text']}" for item in utterances)
    (directory / f"{stem}.md").write_text(md + "\n", encoding="utf-8")


def write_summary_config(data: Path, preset: str | None = None, classifier: str = "heuristic") -> None:
    (data / "summary-config.json").write_text(
        json.dumps({"auto_suggest": True, "default_preset": preset, "detail": "normal", "classifier": classifier, "enabled": True}),
        encoding="utf-8",
    )


def summary_model_target(data: Path) -> tuple[Path, int]:
    manifest = json.loads(MANIFEST.read_text(encoding="utf-8"))
    model = next(item for item in manifest["models"] if item.get("kind") == "summary")
    file_info = model["files"][0]
    target = data / "models" / model["id"] / file_info["filename"]
    target.parent.mkdir(parents=True, exist_ok=True)
    return target, file_info["size_bytes"]


def prepare_data(base: Path, fake: bool) -> tuple[Path, Path | None]:
    data = base / "data"
    recordings = data / "recordings"
    recordings.mkdir(parents=True)
    (data / "config.json").write_text(json.dumps({"save_dir": str(recordings)}), encoding="utf-8")
    for stem, texts in TRANSCRIPTS.items():
        make_recording(recordings, stem, texts)

    # Новее мажор: UI обязан показать явную кнопку downgrade, не трогая файл.
    for stem in ("newer", "legal"):
        (recordings / f"{stem}.summary.json").write_text(
            json.dumps({"schema": "podtekst.summary/v2", "schema_minor": 0, "sections": [{"id": "future", "title": "Будущее", "items": []}]}, ensure_ascii=False),
            encoding="utf-8",
        )
        (recordings / f"{stem}.summary.md").write_text("# Будущий формат\n", encoding="utf-8")

    # Английский артефакт: task-фолбэки и метаданные должны приходить из API, а не собираться в UI.
    golden = json.loads((ROOT / "src-tauri/crates/mr-summarize/tests/golden/summary-artifact.json").read_text(encoding="utf-8"))
    golden.update({
        "id": "11111111-2222-4333-8444-555555555555",
        "generated_at": "2026-11-08T10:00:00Z",
        "output_language": "en",
    })
    golden["source"].update({"rev": "stale-english-rev", "language": "en"})
    golden["preset"]["label"] = "Meeting"
    golden["summary"] = {
        "sections": [{
            "id": "tasks", "title": "Tasks", "role": "task",
            "items": [{
                "text": "Prepare the report.", "role": "task", "refs": [],
                "task": {"assignee": None, "deadline": None, "deadline_ref": None, "deadline_source": "model"},
            }],
        }],
        "items_total": 1,
        "warnings": [],
    }
    (recordings / "english.summary.json").write_text(json.dumps(golden, ensure_ascii=False, indent=2), encoding="utf-8")
    (recordings / "english.summary.md").write_text("# Tasks\n\n- Prepare the report.\n", encoding="utf-8")

    model_path = None
    if fake:
        model_path, size_bytes = summary_model_target(data)
        with open(model_path, "wb") as handle:
            handle.truncate(size_bytes)
        write_summary_config(data)
    else:
        # Реальному режиму нужна установленная модель: --real + MR_SUMMARY_MODEL.
        source = os.environ.get("MR_SUMMARY_MODEL") or os.environ.get("PODTEKST_SUMMARY_MODEL")
        if source and Path(source).is_file():
            target, _ = summary_model_target(data)
            target.symlink_to(Path(source))
    return data, model_path


@contextlib.contextmanager
def running_app(binary: Path, data: Path, enabled: bool, fake: bool, model: Path | None):
    port = free_port()
    env = os.environ.copy()
    env.pop("PODTEKST_DATA_DIR", None)
    env["MEETING_RECORDER_DATA_DIR"] = str(data)
    env["PODTEKST_SUMMARY_ENABLED"] = "1" if enabled else "0"
    if fake:
        env["MR_SUMMARY_FAKE_BACKEND"] = "slow"
        if model:
            env["MR_SUMMARY_MODEL"] = str(model)
    # Лог в файл, а не в пайп: невычитанный PIPE на 64 КБ блокирует писателя
    # и прогон зависает вместо внятной ошибки.
    log_path = data / f"app-{port}.log"
    log_file = open(log_path, "wb")
    process = subprocess.Popen(
        [str(binary), "--web", "--no-browser", "--port", str(port)],
        cwd=str(ROOT), env=env, stdout=log_file, stderr=subprocess.STDOUT,
    )
    try:
        try:
            wait_http(port)
        except Exception:
            output = log_path.read_text(errors="replace") if log_path.is_file() else ""
            raise RuntimeError(f"app failed to start:\n{output[-4000:]}")
        yield port, f"http://127.0.0.1:{port}"
    finally:
        process.terminate()
        try:
            process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait(timeout=5)
        log_file.close()


def recording_path(port: int, name: str) -> str:
    data = get_json(port, "/api/recordings")
    for item in data.get("items") or data.get("recordings") or []:
        if item.get("name") == name:
            path = item.get("path")
            assert path and path.startswith("/"), f"expected absolute path, got {path!r}"
            return path
    raise AssertionError(f"{name} not found in /api/recordings")


def new_page(browser):
    context = browser.new_context(viewport={"width": 1280, "height": 900})
    context.add_init_script("localStorage.setItem('mr_intro_seen','1');localStorage.setItem('mr_speakers_open','false')")
    page = context.new_page()
    errors, bodies = [], {}
    page.on("console", lambda msg: errors.append(msg.text) if msg.type == "error" else None)
    page.on("request", lambda req: bodies.__setitem__("generate", json.loads(req.post_data or "{}")) if "/api/summary/generate" in req.url else None)
    return context, page, errors, bodies


def check_absolute_path(browser, base: str, port: int, slow: bool) -> None:
    absolute = recording_path(port, "meeting.wav")
    context, page, errors, bodies = new_page(browser)
    page.goto(f"{base}/#/transcript?path={quote(absolute)}&video=0")
    page.wait_for_selector(".summary-block", timeout=20000)
    page.locator(".summary-actions .btn-primary").first.click()
    page.wait_for_selector(".summary-progress", timeout=10000)
    assert page.locator(".summary-progress [role=progressbar]").count() == 1
    if slow:
        # Тикер сверяется с /api/summary каждые 3 с; при рассинхроне путей
        # прогресс сменился бы на «предложение» ещё до завершения.
        page.wait_for_timeout(3500)
        assert page.locator(".summary-progress").count() == 1, "active job dropped early"
    page.wait_for_selector(".summary-result", timeout=90000)
    text = page.locator(".summary-block").inner_text()
    assert "Готово" in text and "Сгенерировано" in text
    assert page.locator(".summary-result h3").count() >= 1
    body = bodies.get("generate")
    assert body and body.get("file") == absolute and body.get("allow_downgrade") is not True, body
    context.close()
    assert not errors, errors[:3]


def check_short_source(browser, base: str, port: int) -> None:
    absolute = recording_path(port, "short.wav")
    context, page, errors, _ = new_page(browser)
    page.goto(f"{base}/#/transcript?path={quote(absolute)}&video=0")
    page.wait_for_selector(".summary-block", timeout=20000)
    assert "мало текста" in page.locator(".summary-block").inner_text()
    context.close()
    assert not errors, errors[:3]


def check_downgrade(browser, base: str, port: int, recordings: Path, stem: str, sensitive: bool = False) -> None:
    absolute = recording_path(port, f"{stem}.wav")
    artifact = recordings / f"{stem}.summary.json"
    before = artifact.read_text(encoding="utf-8")
    context, page, errors, bodies = new_page(browser)
    page.goto(f"{base}/#/transcript?path={quote(absolute)}&video=0")
    page.wait_for_selector(".summary-block", timeout=20000)
    page.wait_for_selector("text=более новом формате", timeout=10000)
    assert artifact.read_text(encoding="utf-8") == before, "artifact changed before downgrade"
    page.get_by_role("button", name="Собрать в старом формате").click()
    if sensitive:
        page.wait_for_selector(".summary-confirm", timeout=10000)
        assert "чувствительным" in page.locator(".summary-confirm-title").inner_text()
        assert bodies.get("generate") is None, "generate started before sensitive confirmation"
        page.locator(".summary-confirm .btn-primary").click()
    page.wait_for_selector(".summary-result", timeout=90000)
    body = bodies.get("generate")
    assert body and body.get("file") == absolute, body
    assert body.get("force") is True and body.get("allow_downgrade") is True, body
    if sensitive:
        assert body.get("preset_id") == stem and body.get("confirm_sensitive") is True, body
    assert json.loads(artifact.read_text(encoding="utf-8")).get("schema") == "podtekst.summary/v1"
    assert list(recordings.glob(f"{stem}.summary.json.newer.*")), "no .newer backup"
    context.close()
    assert not errors, errors[:3]


def check_english_task_fallback(browser, base: str, port: int) -> None:
    absolute = recording_path(port, "english.wav")
    context, page, errors, _ = new_page(browser)
    page.goto(f"{base}/#/transcript?path={quote(absolute)}&video=0")
    page.wait_for_selector(".summary-block", timeout=20000)
    page.get_by_role("button", name="Открыть").click()
    page.wait_for_selector(".summary-result", timeout=10000)
    task = page.locator(".summary-task").first.inner_text()
    assert "unassigned" in task and "deadline not stated" in task, task
    assert "не назначен" not in task and "срок не назван" not in task, task
    assert page.locator(".summary-section h3").first.inner_text() == "Tasks"
    assert "Meeting" in page.locator(".summary-meta").inner_text()
    context.close()
    assert not errors, errors[:3]


def check_disabled(browser, base: str, port: int) -> None:
    absolute = recording_path(port, "meeting.wav")
    summary_requests = []
    context, page, errors, _ = new_page(browser)
    page.on("request", lambda req: summary_requests.append(req.url) if "/api/summary?" in req.url else None)
    page.goto(f"{base}/#/transcript?path={quote(absolute)}&video=0")
    page.wait_for_selector(".transcript-doc", timeout=20000)
    page.wait_for_timeout(1500)
    assert page.locator(".summary-block").count() == 0, "summary panel is visible when disabled"
    assert not summary_requests, f"panel requested summary: {summary_requests}"
    page.goto(f"{base}/#/settings")
    page.wait_for_selector("text=Модели ИИ", timeout=10000)
    assert page.get_by_role("tab", name="Итоги").count() == 0, "summary tab is visible"
    context.close()
    # Проверка фичи — намеренный 503 от /api/summary/settings; браузер пишет
    # его в console, но видимого тоста быть не должно.
    errors = [error for error in errors if "503 (Service Unavailable)" not in error]
    assert not errors, errors[:3]


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", type=Path, help="Path to Podtekst binary")
    parser.add_argument("--real", action="store_true", help="Use the real summary model/runtime")
    parser.add_argument("--keep", action="store_true", help="Keep the temporary data directory")
    args = parser.parse_args()

    binary = args.binary or (ROOT / ("src-tauri/target/release/podtekst" if args.real else "src-tauri/target/debug/podtekst"))
    if not binary.is_file():
        print(f"missing binary: {binary}", file=sys.stderr)
        return 2
    if not (ROOT / "ui/web/static/js/app.js").is_file():
        print("missing built frontend: run `yarn build` in ui/web/frontend", file=sys.stderr)
        return 2

    base_dir = Path(tempfile.mkdtemp(prefix="podtekst-summary-e2e-"))
    fake = not args.real
    data, model = prepare_data(base_dir, fake)
    recordings = data / "recordings"
    try:
        with sync_playwright() as playwright:
            browser = playwright.chromium.launch(headless=True)
            try:
                with running_app(binary, data, True, fake, model) as (port, base):
                    check_absolute_path(browser, base, port, slow=fake)
                    check_short_source(browser, base, port)
                    check_downgrade(browser, base, port, recordings, "newer")
                    check_english_task_fallback(browser, base, port)

                write_summary_config(data, "legal", "manual_only")
                with running_app(binary, data, True, fake, model) as (port, base):
                    check_downgrade(browser, base, port, recordings, "legal", sensitive=True)

                with running_app(binary, data, False, fake, model) as (port, base):
                    check_disabled(browser, base, port)
            finally:
                browser.close()
        print("summary e2e: ok")
        return 0
    finally:
        if not args.keep:
            shutil.rmtree(base_dir, ignore_errors=True)
        else:
            print(f"kept: {base_dir}")


if __name__ == "__main__":
    raise SystemExit(main())
