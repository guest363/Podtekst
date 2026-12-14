#!/usr/bin/env python3
"""
Генератор скриншотов, GIF и демо-видео для документации и лендинга Подтекст.
"""

import asyncio
import base64
import json
import os
import shutil
import socket
import subprocess
import tempfile
import time
import urllib.request
import wave
from pathlib import Path
import websockets

ROOT_DIR = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
DOCS_DIR = os.path.join(ROOT_DIR, "docs")
SCREENSHOTS_DIR = os.path.join(DOCS_DIR, "screenshots")
SITE_SCREENSHOTS_DIR = os.path.join(ROOT_DIR, "site", "assets", "screenshots")
HTML_URL = f"file://{DOCS_DIR}/render_screenshots.html"


def find_free_port():
    with socket.socket() as s:
        s.bind(("", 0))
        return s.getsockname()[1]


class ChromeRunner:
    def __init__(self, port=None):
        self.port = port or find_free_port()
        self.proc = None
        self.profile_dir = tempfile.mkdtemp(prefix="chrome_shot_")

    def start(self):
        cmd = [
            "google-chrome",
            "--headless",
            "--disable-gpu",
            "--no-sandbox",
            "--disable-dev-shm-usage",
            f"--user-data-dir={self.profile_dir}",
            f"--remote-debugging-port={self.port}",
            "--window-size=1440,952",
            "--hide-scrollbars",
            "about:blank",
        ]
        self.proc = subprocess.Popen(
            cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL
        )
        for _ in range(50):
            time.sleep(0.1)
            try:
                req = urllib.request.urlopen(
                    f"http://127.0.0.1:{self.port}/json", timeout=1
                )
                tabs = json.loads(req.read().decode())
                page_tab = next(
                    (
                        t
                        for t in tabs
                        if t.get("type") == "page" and "webSocketDebuggerUrl" in t
                    ),
                    None,
                )
                if page_tab:
                    return page_tab["webSocketDebuggerUrl"]
            except Exception:
                pass
        raise RuntimeError("Не удалось запустить headless Chrome и подключиться по CDP")

    def stop(self):
        if self.proc:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                self.proc.kill()
            self.proc = None
        if os.path.exists(self.profile_dir):
            shutil.rmtree(self.profile_dir, ignore_errors=True)


class CdpClient:
    def __init__(self, ws_url):
        self.ws_url = ws_url
        self.ws = None
        self._msg_id = 0

    async def connect(self):
        self.ws = await websockets.connect(self.ws_url, max_size=30 * 1024 * 1024)
        await self.send("Page.enable")
        await self.send("Runtime.enable")

    async def close(self):
        if self.ws:
            await self.ws.close()

    async def send(self, method, params=None):
        self._msg_id += 1
        msg_id = self._msg_id
        payload = {"id": msg_id, "method": method}
        if params:
            payload["params"] = params
        await self.ws.send(json.dumps(payload))
        while True:
            resp_str = await self.ws.recv()
            resp = json.loads(resp_str)
            if resp.get("id") == msg_id:
                return resp.get("result")

    async def navigate(self, url):
        await self.send("Page.navigate", {"url": url})
        await asyncio.sleep(0.5)

    async def evaluate(self, expression):
        res = await self.send(
            "Runtime.evaluate",
            {"expression": expression, "awaitPromise": True, "returnByValue": True},
        )
        return res.get("result", {}).get("value")

    async def set_viewport(self, width, height, device_scale=1.0):
        await self.send(
            "Emulation.setDeviceMetricsOverride",
            {
                "width": width,
                "height": height,
                "deviceScaleFactor": device_scale,
                "mobile": False,
            },
        )

    async def capture_screenshot(self, output_path):
        res = await self.send("Page.captureScreenshot", {"format": "png"})
        data = base64.b64decode(res["data"])
        with open(output_path, "wb") as f:
            f.write(data)


def make_wav(path: Path, seconds: float) -> None:
    with wave.open(str(path), "wb") as out:
        out.setnchannels(2)
        out.setsampwidth(2)
        out.setframerate(16000)
        out.writeframes(b"\0\0\0\0" * int(16000 * seconds))


def write_demo_transcript(
    rec_dir: Path,
    stem: str,
    seconds: float,
    utterances: list[dict],
    speakers_info: list[dict],
) -> None:
    mins = int(seconds // 60)
    secs = int(seconds % 60)
    doc = {
        "schema": 1,
        "meta": {
            "audio": f"{stem}.wav",
            "is_video": False,
            "duration": f"{mins:02d}:{secs:02d}",
            "engine": "GigaAM-v4 (русский язык) + CTC-уточнение",
            "speaker_method": "Микрофон и система (модели: VAD, GigaAM, векторы голосов)",
            "speakers": [s["name"] for s in speakers_info],
            "speakers_info": speakers_info,
            "hotwords_applied": ["докер => Docker", "кликхаус => ClickHouse", "си ай си ди => CI/CD"],
            "confidence": {"engine": "ctc", "threshold": 0.55},
        },
        "stats": {
            "segments": len(utterances),
            "words": sum(len(u["text"].split()) for u in utterances),
            "speech_sec": float(seconds),
            "diarized": True,
        },
        "utterances": utterances,
    }
    (rec_dir / f"{stem}.transcript.json").write_text(
        json.dumps(doc, ensure_ascii=False, indent=2), encoding="utf-8"
    )
    md = "\n\n".join(f"**{u['speaker']}:** {u['text']}" for u in utterances)
    (rec_dir / f"{stem}.md").write_text(md + "\n", encoding="utf-8")


def prepare_demo_data(data_dir: Path) -> Path:
    rec_dir = data_dir / "recordings"
    packs_dir = data_dir / "packs" / "default"
    rec_dir.mkdir(parents=True)
    packs_dir.mkdir(parents=True)

    live_data = Path.home() / ".local" / "share" / "podtekst"
    for sub in ("models", "runtime"):
        src = live_data / sub
        if src.exists():
            os.symlink(src, data_dir / sub)

    (packs_dir / "people.json").write_text(
        json.dumps(
            [
                {"name": "Вы", "role": "Руководитель"},
                {"name": "Участник 1", "role": "Разработчик"},
                {"name": "Участник 2", "role": "Аналитик"},
            ],
            ensure_ascii=False,
            indent=2,
        ),
        encoding="utf-8",
    )

    (data_dir / "config.json").write_text(
        json.dumps(
            {
                "save_dir": str(rec_dir),
                "record_mode": "split",
                "auto_transcribe": True,
                "ctc_enabled": True,
                "hotword_presets": ["it"],
                "hotwords": [
                    "докер => Docker",
                    "кубер => Kubernetes",
                    "кликхаус => ClickHouse",
                    "постгрес => PostgreSQL",
                    "си ай си ди => CI/CD",
                    "пул реквест => Pull Request",
                    "код ревью => Code Review",
                    "эскуэль => SQL",
                    "GigaAM",
                    "PyAnnote",
                    "Silero",
                    "диарация",
                    "эмбеддинг",
                    "таймкод",
                    "субтитры",
                    "пайплайн",
                ],
            },
            ensure_ascii=False,
            indent=2,
        ),
        encoding="utf-8",
    )

    main_utts = [
        {
            "start": 0.0,
            "end": 3.5,
            "speaker": "Вы",
            "channel": 0,
            "diarized": True,
            "text": "Всем привет, меня хорошо слышно?",
        },
        {
            "start": 4.0,
            "end": 6.5,
            "speaker": "Участник 1",
            "channel": 1,
            "diarized": True,
            "text": "Да, звук отличный, экран тоже видно.",
        },
        {
            "start": 7.0,
            "end": 12.5,
            "speaker": "Вы",
            "channel": 0,
            "diarized": True,
            "text": "Начинаем разбор релиза 1.6. Основная цель — пресеты словаря и локальная сверка итогов.",
        },
        {
            "start": 13.0,
            "end": 18.5,
            "speaker": "Участник 1",
            "channel": 1,
            "diarized": True,
            "text": "Пресеты для IT, маркетинга и права подключаются поверх лимита 500, а Docker и ClickHouse распознаются сразу.",
        },
        {
            "start": 19.0,
            "end": 23.5,
            "speaker": "Участник 2",
            "channel": 1,
            "diarized": True,
            "text": "Модель BGE-reranker-v2-m3 в один проход находит опорные реплики и отсеивает приветствия.",
        },
        {
            "start": 24.0,
            "end": 29.0,
            "speaker": "Вы",
            "channel": 0,
            "diarized": True,
            "text": "Договорились, включаем готовые пресеты в словарь и оставляем склейку реплик в итогах.",
        },
        {
            "start": 30.0,
            "end": 34.5,
            "speaker": "Участник 1",
            "channel": 1,
            "diarized": True,
            "text": "Я обновлю описание на лендинге и в документации до пятницы.",
        },
        {
            "start": 35.0,
            "end": 39.5,
            "speaker": "Участник 2",
            "channel": 1,
            "diarized": True,
            "text": "Я прогоню проверку сборки и пересниму скриншоты интерфейса завтра.",
        },
    ]
    main_speakers = [
        {
            "id": "spk_0",
            "name": "Вы",
            "matched": True,
            "matched_name": "Вы",
            "matched_pack_id": "default",
            "matched_pack_name": "Команда",
            "similarity": 0.94,
            "utterances_count": 3,
            "sample": {
                "start": 7.0,
                "end": 12.5,
                "dur": 5.5,
                "text": "Начинаем разбор релиза 1.6. Основная цель...",
                "channel": 0,
            },
        },
        {
            "id": "spk_1",
            "name": "Участник 1",
            "matched": True,
            "matched_name": "Участник 1",
            "matched_pack_id": "default",
            "matched_pack_name": "Команда",
            "similarity": 0.91,
            "utterances_count": 3,
            "sample": {
                "start": 13.0,
                "end": 18.5,
                "dur": 5.5,
                "text": "Пресеты для IT, маркетинга и права...",
                "channel": 1,
            },
        },
        {
            "id": "spk_2",
            "name": "Участник 2",
            "matched": True,
            "matched_name": "Участник 2",
            "matched_pack_id": "default",
            "matched_pack_name": "Команда",
            "similarity": 0.89,
            "utterances_count": 2,
            "sample": {
                "start": 19.0,
                "end": 23.5,
                "dur": 4.5,
                "text": "Модель BGE-reranker-v2-m3 в один проход...",
                "channel": 1,
            },
        },
    ]

    make_wav(rec_dir / "2026-12-02_10-00_demo-meeting.wav", 40.0)
    write_demo_transcript(
        rec_dir, "2026-12-02_10-00_demo-meeting", 40.0, main_utts, main_speakers
    )

    make_wav(rec_dir / "2026-12-01_15-30_sprint-sync.wav", 75.0)
    write_demo_transcript(
        rec_dir,
        "2026-12-01_15-30_sprint-sync",
        75.0,
        [
            {
                "start": 0.0,
                "end": 4.0,
                "speaker": "Вы",
                "channel": 0,
                "diarized": True,
                "text": "Проверяем CI/CD пайплайн и время ответа базы ClickHouse.",
            },
            {
                "start": 5.0,
                "end": 10.0,
                "speaker": "Участник 1",
                "channel": 1,
                "diarized": True,
                "text": "Нагрузка стабильная, миграции в PostgreSQL прошли без задержек.",
            },
        ],
        main_speakers[:2],
    )

    make_wav(rec_dir / "2026-11-30_11-00_contract-review.wav", 55.0)
    write_demo_transcript(
        rec_dir,
        "2026-11-30_11-00_contract-review",
        55.0,
        [
            {
                "start": 0.0,
                "end": 5.0,
                "speaker": "Вы",
                "channel": 0,
                "diarized": True,
                "text": "Согласовали текст соглашения и проверили реквизиты контрагента.",
            },
            {
                "start": 6.0,
                "end": 11.0,
                "speaker": "Участник 2",
                "channel": 1,
                "diarized": True,
                "text": "Допсоглашение подпишем через электронный документооборот.",
            },
        ],
        [main_speakers[0], main_speakers[2]],
    )
    now = time.time()
    for offset, stem in (
        (-120.0, "2026-11-30_11-00_contract-review"),
        (-60.0, "2026-12-01_15-30_sprint-sync"),
        (0.0, "2026-12-02_10-00_demo-meeting"),
    ):
        for ext in (".wav", ".transcript.json", ".md"):
            p = rec_dir / f"{stem}{ext}"
            if p.exists():
                os.utime(p, (now + offset, now + offset))
    return rec_dir


def write_fresh_summary(port: int, rec_dir: Path, stem: str) -> None:
    req = urllib.request.urlopen(
        f"http://127.0.0.1:{port}/api/summary?file={stem}.wav", timeout=5
    )
    payload = json.loads(req.read().decode("utf-8"))
    source_rev = payload["source_rev"]
    golden = json.loads(
        (
            Path(ROOT_DIR)
            / "ui/web/frontend/src/lib/fixtures/summary-artifact.golden.json"
        ).read_text(encoding="utf-8")
    )
    golden["source"]["rev"] = source_rev
    golden["source"]["utterances"] = 8
    golden["source"]["duration_sec"] = 40.0
    golden["generator"]["model_id"] = "sum-qwen35-9b-ud-q4kxl"
    golden["generator"]["model_title"] = "Qwen3.5-9B (итоги, UD-Q4_K_XL)"
    golden["generator"]["quant"] = "UD-Q4_K_XL"
    golden["generator"]["duration_ms"] = 14000
    golden["summary"]["sections"] = [
        {
            "id": "brief",
            "title": "Кратко",
            "role": "plain",
            "items": [
                {
                    "text": "Обсудили пресеты словаря терминов и локальную сверку итогов.",
                    "role": "plain",
                    "source_turns": [2, 3],
                }
            ],
        },
        {
            "id": "decisions",
            "title": "Решения",
            "role": "decision",
            "items": [
                {
                    "text": "Подключать пресеты для IT, маркетинга и права поверх лимита 500.",
                    "role": "decision",
                    "source_turns": [3, 5],
                },
                {
                    "text": "Отсеивать приветствия через BGE-reranker-v2-m3 в один проход.",
                    "role": "decision",
                    "source_turns": [4],
                },
            ],
        },
        {
            "id": "tasks",
            "title": "Задачи",
            "role": "task",
            "items": [
                {
                    "text": "Обновить описание на лендинге и в документации.",
                    "role": "task",
                    "task": {
                        "assignee": "Участник 1",
                        "deadline": "до пятницы",
                        "deadline_source": "extracted",
                    },
                    "source_turns": [6],
                },
                {
                    "text": "Проверить сборку и обновить скриншоты интерфейса.",
                    "role": "task",
                    "task": {
                        "assignee": "Участник 2",
                        "deadline": "завтра",
                        "deadline_source": "extracted",
                    },
                    "source_turns": [7],
                },
            ],
        },
    ]
    golden["summary"]["items_total"] = 5
    (rec_dir / f"{stem}.summary.json").write_text(
        json.dumps(golden, ensure_ascii=False, indent=2), encoding="utf-8"
    )
    (rec_dir / f"{stem}.summary.md").write_text("# Итоги встречи\n", encoding="utf-8")


def start_backend(data_dir: Path, port: int) -> subprocess.Popen:
    candidates = [
        p
        for p in (
            Path(ROOT_DIR) / "src-tauri/target/debug/podtekst",
            Path(ROOT_DIR) / "src-tauri/target/release/podtekst",
        )
        if p.exists()
    ]
    if not candidates:
        raise RuntimeError("Не найден собранный бинарник podtekst (debug/release)")
    bin_path = max(candidates, key=lambda p: p.stat().st_mtime)
    env = os.environ.copy()
    env["PODTEKST_DATA_DIR"] = str(data_dir)
    env["MEETING_RECORDER_DATA_DIR"] = str(data_dir)
    proc = subprocess.Popen(
        [str(bin_path), "--web", "--no-browser", "--port", str(port)],
        cwd=ROOT_DIR,
        env=env,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    deadline = time.time() + 20.0
    while time.time() < deadline:
        try:
            with urllib.request.urlopen(
                f"http://127.0.0.1:{port}/api/status", timeout=1
            ) as resp:
                if resp.status == 200:
                    return proc
        except Exception:
            time.sleep(0.15)
    proc.kill()
    raise RuntimeError("Не удалось запустить локальный HTTP-сервер podtekst")


def png_to_webp(src_png: str, dst_webp: str, width: int | None = None) -> None:
    cmd = ["ffmpeg", "-y", "-i", src_png]
    if width:
        cmd.extend(["-vf", f"scale={width}:-1"])
    cmd.extend(["-q:v", "88", dst_webp])
    subprocess.run(
        cmd, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL
    )


def render_gif(frames_dir: str, concat_txt: str, out_gif: str) -> None:
    pal_path = os.path.join(frames_dir, "palette.png")
    subprocess.run(
        [
            "ffmpeg",
            "-y",
            "-f",
            "concat",
            "-safe",
            "0",
            "-i",
            concat_txt,
            "-vf",
            "fps=15,palettegen=stats_mode=diff",
            pal_path,
        ],
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    subprocess.run(
        [
            "ffmpeg",
            "-y",
            "-f",
            "concat",
            "-safe",
            "0",
            "-i",
            concat_txt,
            "-i",
            pal_path,
            "-lavfi",
            "fps=15 [x]; [x][1:v] paletteuse=dither=bayer:bayer_scale=3",
            out_gif,
        ],
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )


async def ensure_cursor(client: CdpClient) -> None:
    await client.evaluate(
        """
        (() => {
          let c = document.getElementById('demo-cdp-cursor');
          if (!c) {
            c = document.createElement('div');
            c.id = 'demo-cdp-cursor';
            c.style.cssText = 'position:fixed;left:40px;top:40px;z-index:999999;pointer-events:none;transition:left 160ms ease,top 160ms ease;';
            c.innerHTML = '<svg width="22" height="22" viewBox="0 0 24 24" fill="none" style="filter:drop-shadow(0 2px 5px rgba(0,0,0,0.35));"><path d="M4 4l7.07 17 2.51-7.39L21 11.07 4 4z" fill="#0f172a" stroke="#ffffff" stroke-width="1.6"/></svg>';
            document.body.appendChild(c);
          }
          c.style.display = 'block';
        })()
        """
    )


async def move_cursor_to(client: CdpClient, js_el_expr: str) -> None:
    await ensure_cursor(client)
    await client.evaluate(
        f"""
        (() => {{
          const el = {js_el_expr};
          const c = document.getElementById('demo-cdp-cursor');
          if (!el || !c) return;
          const r = el.getBoundingClientRect();
          c.style.left = Math.round(r.left + r.width * 0.55) + 'px';
          c.style.top = Math.round(r.top + r.height * 0.55) + 'px';
        }})()
        """
    )
    await asyncio.sleep(0.22)


async def hide_cursor(client: CdpClient) -> None:
    await client.evaluate(
        "(() => { const c = document.getElementById('demo-cdp-cursor'); if (c) c.style.display = 'none'; })()"
    )


async def click_sidebar_tab(client: CdpClient, label: str) -> None:
    await client.evaluate(
        f"""
        (() => {{
          const btns = [...document.querySelectorAll('.sidebar-btn')];
          const target = btns.find(b => b.textContent.includes({json.dumps(label)}));
          if (target) target.click();
        }})()
        """
    )
    await asyncio.sleep(0.35)


async def open_demo_transcript(client: CdpClient) -> None:
    await click_sidebar_tab(client, "Запись")
    await asyncio.sleep(0.25)
    await client.evaluate(
        """
        (() => {
          const cards = [...document.querySelectorAll('.rec-card, .rec-item')];
          const target = cards.find(c => c.textContent.includes('2026-12-02_10-00_demo-meeting'));
          const scope = target || document;
          const btn = scope.querySelector('.rec-row-hit') || [...scope.querySelectorAll('button')].find(b => b.textContent.trim() === 'Текст и спикеры');
          if (btn) btn.click();
        })()
        """
    )
    await asyncio.sleep(0.6)
    await client.evaluate(
        """
        (() => {
          const spk = document.querySelector('.btn-speakers-toggle');
          if (spk && !spk.classList.contains('active')) spk.click();
          const sum = document.querySelector('.btn-summary-toggle');
          if (sum && !sum.classList.contains('active')) sum.click();
        })()
        """
    )
    await asyncio.sleep(0.45)


async def main():
    os.makedirs(SCREENSHOTS_DIR, exist_ok=True)
    os.makedirs(SITE_SCREENSHOTS_DIR, exist_ok=True)
    temp_data = Path(tempfile.mkdtemp(prefix="podtekst_shots_"))
    app_port = find_free_port()
    backend_proc = None
    runner = ChromeRunner()

    try:
        rec_dir = prepare_demo_data(temp_data)
        backend_proc = start_backend(temp_data, app_port)
        write_fresh_summary(app_port, rec_dir, "2026-12-02_10-00_demo-meeting")

        ws_url = runner.start()
        client = CdpClient(ws_url)
        await client.connect()

        try:
            base_url = f"http://127.0.0.1:{app_port}/"
            await client.navigate(base_url)
            await client.evaluate("localStorage.setItem('mr_intro_seen', '1');")
            await client.navigate(base_url)
            await asyncio.sleep(0.8)

            with tempfile.TemporaryDirectory() as tmpdir:
                print("[1/7] Скриншоты главного экрана (recording.webp и main-console.png)…")
                await client.set_viewport(1080, 600, 2.0)
                await asyncio.sleep(0.25)
                rec_png = os.path.join(tmpdir, "recording_2x.png")
                await client.capture_screenshot(rec_png)
                png_to_webp(
                    rec_png, os.path.join(SITE_SCREENSHOTS_DIR, "recording.webp"), 2160
                )

                await client.set_viewport(1240, 820, 1.0)
                await asyncio.sleep(0.25)
                await client.capture_screenshot(
                    os.path.join(SCREENSHOTS_DIR, "main-console.png")
                )

                print("[2/7] Скриншоты раздела «Словарь» (dictionary-view.png и dictionary.webp)…")
                await click_sidebar_tab(client, "Словарь")
                await client.set_viewport(1240, 820, 2.0)
                await asyncio.sleep(0.25)
                await client.capture_screenshot(
                    os.path.join(SCREENSHOTS_DIR, "dictionary-view.png")
                )

                await client.set_viewport(1080, 700, 2.0)
                await asyncio.sleep(0.25)
                dict_png = os.path.join(tmpdir, "dict_2x.png")
                await client.capture_screenshot(dict_png)
                png_to_webp(
                    dict_png, os.path.join(SITE_SCREENSHOTS_DIR, "dictionary.webp"), 2160
                )

                print("[3/7] Скриншот «Модели ИИ» (settings-models.png)…")
                await click_sidebar_tab(client, "Модели ИИ")
                await client.set_viewport(1240, 820, 1.0)
                await asyncio.sleep(0.25)
                await client.capture_screenshot(
                    os.path.join(SCREENSHOTS_DIR, "settings-models.png")
                )

                print("[4/7] Скриншоты расшифровки и итогов (transcript-view.png и transcript.webp)…")
                await client.set_viewport(1440, 900, 2.0)
                await open_demo_transcript(client)
                await client.evaluate(
                    "(() => { const el = document.querySelector('.summary-claim'); if (el) el.click(); })()"
                )
                await asyncio.sleep(0.35)
                await client.capture_screenshot(
                    os.path.join(SCREENSHOTS_DIR, "transcript-view.png")
                )

                await client.set_viewport(1440, 952, 1.5)
                await asyncio.sleep(0.3)
                tr_png = os.path.join(tmpdir, "transcript_2x.png")
                await client.capture_screenshot(tr_png)
                png_to_webp(
                    tr_png, os.path.join(SITE_SCREENSHOTS_DIR, "transcript.webp"), 2160
                )

                print("[5/7] Скринкаст лендинга demo-transcript.mp4 + demo-poster.webp (1440x952)…")
                await client.set_viewport(1440, 952, 1.0)
                await client.evaluate(
                    "(() => { const clr = document.querySelector('.evidence-clear-btn'); if (clr) clr.click(); })()"
                )
                await asyncio.sleep(0.25)
                await hide_cursor(client)

                mp4_steps: list[tuple[str, float]] = []

                async def snap_mp4(dur: float) -> str:
                    idx = len(mp4_steps)
                    fp = os.path.join(tmpdir, f"mp4_{idx:02d}.png")
                    await client.capture_screenshot(fp)
                    mp4_steps.append((fp, dur))
                    return fp

                f0 = await snap_mp4(1.3)
                png_to_webp(f0, os.path.join(SITE_SCREENSHOTS_DIR, "demo-poster.webp"))

                await move_cursor_to(client, "document.querySelector('.summary-claim')")
                await snap_mp4(0.5)
                await client.evaluate(
                    "(() => { const el = document.querySelector('.summary-claim'); if (el) el.click(); })()"
                )
                await asyncio.sleep(0.3)
                await snap_mp4(1.6)

                await move_cursor_to(
                    client, "document.querySelector('[title=\"Следующая реплика\"]')"
                )
                await snap_mp4(0.4)
                await client.evaluate(
                    "(() => { const el = document.querySelector('[title=\"Следующая реплика\"]'); if (el) el.click(); })()"
                )
                await asyncio.sleep(0.3)
                await snap_mp4(1.4)

                await move_cursor_to(client, "document.querySelector('.btn-close-page')")
                await snap_mp4(0.4)
                await client.evaluate(
                    "(() => { const el = document.querySelector('.btn-close-page'); if (el) el.click(); })()"
                )
                await asyncio.sleep(0.35)
                await move_cursor_to(
                    client,
                    "[...document.querySelectorAll('.sidebar-btn')].find(b => b.textContent.includes('Словарь'))",
                )
                await snap_mp4(0.35)
                await click_sidebar_tab(client, "Словарь")
                await snap_mp4(1.8)

                await move_cursor_to(
                    client,
                    "[...document.querySelectorAll('.seg-item')].find(b => b.textContent.includes('Готовые пресеты'))",
                )
                await snap_mp4(0.45)
                await client.evaluate(
                    "(() => { const b = [...document.querySelectorAll('.seg-item')].find(x => x.textContent.includes('Готовые пресеты')); if (b) b.click(); })()"
                )
                await asyncio.sleep(0.3)
                await snap_mp4(1.1)

                await move_cursor_to(
                    client,
                    "document.querySelectorAll('.preset-card .switch')[1]",
                )
                await snap_mp4(0.4)
                await client.evaluate(
                    "(() => { const s = document.querySelectorAll('.preset-card .switch')[1]; if (s) s.click(); })()"
                )
                await asyncio.sleep(0.35)
                await snap_mp4(1.6)

                await hide_cursor(client)
                mp4_concat = os.path.join(tmpdir, "mp4_concat.txt")
                with open(mp4_concat, "w") as cf:
                    for fp, dur in mp4_steps:
                        cf.write(f"file '{os.path.basename(fp)}'\n")
                        cf.write(f"duration {dur:.3f}\n")
                    cf.write(f"file '{os.path.basename(mp4_steps[-1][0])}'\n")

                subprocess.run(
                    [
                        "ffmpeg",
                        "-y",
                        "-f",
                        "concat",
                        "-safe",
                        "0",
                        "-i",
                        mp4_concat,
                        "-vf",
                        "fps=15,format=yuv420p",
                        "-c:v",
                        "libx264",
                        "-crf",
                        "22",
                        "-movflags",
                        "+faststart",
                        os.path.join(ROOT_DIR, "site/assets/demo-transcript.mp4"),
                    ],
                    check=True,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                )

                print("[6/7] Рендеринг demo-walkthrough.gif (880x609) из реального UI…")
                await client.evaluate(
                    "(() => { const s = document.querySelectorAll('.preset-card .switch')[1]; if (s && s.classList.contains('on')) s.click(); })()"
                )
                await asyncio.sleep(0.3)
                await client.set_viewport(880, 609, 1.0)
                await click_sidebar_tab(client, "Запись")
                await asyncio.sleep(0.3)
                await hide_cursor(client)

                wt_steps: list[tuple[str, float]] = []

                async def snap_wt(dur: float) -> None:
                    idx = len(wt_steps)
                    fp = os.path.join(tmpdir, f"wt_{idx:02d}.png")
                    await client.capture_screenshot(fp)
                    wt_steps.append((fp, dur))

                await snap_wt(1.4)
                await move_cursor_to(
                    client,
                    "[...document.querySelectorAll('.sidebar-btn')].find(b => b.textContent.includes('Словарь'))",
                )
                await snap_wt(0.4)
                await click_sidebar_tab(client, "Словарь")
                await snap_wt(1.8)

                await move_cursor_to(
                    client,
                    "[...document.querySelectorAll('.seg-item')].find(b => b.textContent.includes('Готовые пресеты'))",
                )
                await snap_wt(0.4)
                await client.evaluate(
                    "(() => { const b = [...document.querySelectorAll('.seg-item')].find(x => x.textContent.includes('Готовые пресеты')); if (b) b.click(); })()"
                )
                await asyncio.sleep(0.3)
                await snap_wt(1.4)

                await move_cursor_to(
                    client,
                    "document.querySelectorAll('.preset-card .switch')[1]",
                )
                await snap_wt(0.4)
                await client.evaluate(
                    "(() => { const s = document.querySelectorAll('.preset-card .switch')[1]; if (s) s.click(); })()"
                )
                await asyncio.sleep(0.35)
                await snap_wt(1.4)

                await open_demo_transcript(client)
                await client.evaluate(
                    "(() => { const sum = document.querySelector('.btn-summary-toggle'); if (sum && sum.classList.contains('active')) sum.click(); })()"
                )
                await asyncio.sleep(0.25)
                await hide_cursor(client)
                await snap_wt(1.4)
                await client.evaluate(
                    "(() => { const sum = document.querySelector('.btn-summary-toggle'); if (sum && !sum.classList.contains('active')) sum.click(); })()"
                )
                await asyncio.sleep(0.35)
                await snap_wt(1.8)

                await client.evaluate(
                    "(() => { const el = document.querySelector('.btn-close-page'); if (el) el.click(); })()"
                )
                await asyncio.sleep(0.3)
                await click_sidebar_tab(client, "Модели ИИ")
                await asyncio.sleep(0.3)
                await snap_wt(1.5)

                wt_concat = os.path.join(tmpdir, "wt_concat.txt")
                with open(wt_concat, "w") as cf:
                    for fp, dur in wt_steps:
                        cf.write(f"file '{os.path.basename(fp)}'\n")
                        cf.write(f"duration {dur:.3f}\n")
                    cf.write(f"file '{os.path.basename(wt_steps[-1][0])}'\n")
                render_gif(
                    tmpdir, wt_concat, os.path.join(SCREENSHOTS_DIR, "demo-walkthrough.gif")
                )

                print("[7/7] Обновление queue-hub.png, screen-recording-demo.gif и og-image.png…")
                await client.navigate(f"{HTML_URL}#queue")
                await client.set_viewport(1240, 820, 1.0)
                await asyncio.sleep(0.3)
                await client.capture_screenshot(
                    os.path.join(SCREENSHOTS_DIR, "queue-hub.png")
                )

                sc_durations = [1.52, 1.48, 2.52]
                sc_files = []
                await client.set_viewport(880, 520, 1.0)
                for i, name in enumerate(["sc-1", "sc-2", "sc-3"]):
                    await client.evaluate(
                        f"window.location.hash = '{name}'; updateRoute();"
                    )
                    await asyncio.sleep(0.1)
                    fp = os.path.join(tmpdir, f"sc_{i}.png")
                    await client.capture_screenshot(fp)
                    sc_files.append(fp)
                sc_concat = os.path.join(tmpdir, "sc_concat.txt")
                with open(sc_concat, "w") as cf:
                    for fp, dur in zip(sc_files, sc_durations):
                        cf.write(f"file '{os.path.basename(fp)}'\n")
                        cf.write(f"duration {dur:.3f}\n")
                    cf.write(f"file '{os.path.basename(sc_files[-1])}'\n")
                render_gif(
                    tmpdir,
                    sc_concat,
                    os.path.join(SCREENSHOTS_DIR, "screen-recording-demo.gif"),
                )

                og_html = f"file://{DOCS_DIR}/og-template.html"
                await client.navigate(og_html)
                await client.set_viewport(1200, 630, 1.0)
                await asyncio.sleep(0.3)
                og_site_path = os.path.join(ROOT_DIR, "site/assets/og-image.png")
                await client.capture_screenshot(og_site_path)
                subprocess.run(
                    [
                        "ffmpeg",
                        "-y",
                        "-i",
                        og_site_path,
                        "-vf",
                        "pad=1280:640:40:5:#f7f7f4",
                        os.path.join(DOCS_DIR, "og-image.png"),
                    ],
                    check=True,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                )
                shutil.copyfile(
                    os.path.join(DOCS_DIR, "og-image.png"),
                    os.path.join(SCREENSHOTS_DIR, "og-image.png"),
                )
        finally:
            await client.close()
    finally:
        runner.stop()
        if backend_proc:
            backend_proc.terminate()
            try:
                backend_proc.wait(timeout=4)
            except subprocess.TimeoutExpired:
                backend_proc.kill()
        shutil.rmtree(temp_data, ignore_errors=True)
        print("Готово!")


if __name__ == "__main__":
    asyncio.run(main())
