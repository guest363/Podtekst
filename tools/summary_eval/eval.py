#!/usr/bin/env python3
"""Стенд качества локальных итогов: синтетический корпус с эталонами и базовая линия.

Гоняет корпус через настоящий HTTP-бэкенд приложения (`--web`, sidecar-модель),
оценивает итоги по якорным стемам без LLM-судьи и сверяет с `baseline.json`.
Корпус синтетический: числа сравнивают версии между собой, а не измеряют
качество на живых встречах. Формат кейса и политика базовой линии - в README.md.
"""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import os
import platform
import re
import subprocess
import sys
import time
import unicodedata
from collections import Counter
from math import sqrt
from statistics import stdev
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
CORPUS = Path(__file__).with_name("corpus")
BASELINE = Path(__file__).with_name("baseline.json")
DEFAULT_EXE = ROOT / (
    "src-tauri/target/release-fast/podtekst.exe"
    if os.name == "nt"
    else "src-tauri/target/release-fast/podtekst"
)

KINDS = ("decisions", "tasks", "questions", "brief")
ACTION_KINDS = ("decisions", "tasks", "questions")
TRAP_KINDS = ("joke", "hypothesis", "rejected", "cancelled", "status", "proposal")
ROLE_OF_KIND = {"decision": "decisions", "task": "tasks"}
QUESTION_IDS = {"questions", "open_topics"}
# Предел регрессии - max(TOLERANCE, FACTOR * шум * sqrt(2 / прогонов)): два средних по N
# прогонам расходятся с дисперсией 2*шум^2/N, а порог 2.5 сигмы даёт ложную тревогу по
# одной метрике в 3-4% сравнений. Меньший сдвиг - разброс модели, а не движение.
TOLERANCE = 1
FACTOR = 2.5
BETTER_HIGH = tuple(f"{kind}_found" for kind in KINDS)
ERRORS = ("assignee_bad", "deadline_bad", "cond_bad", "attrib_bad")
BETTER_LOW = ("extra", "dup", "dup_cross", "misplaced", "traps_hit", *ERRORS)
COUNTERS = (
    *[f"{kind}_expected" for kind in KINDS],
    "conditions",
    "assignees",
    "deadlines",
    "attributions",
    "traps",
    "cond_ok",
    "assignee_ok",
    "deadline_ok",
    "attribution_ok",
    *BETTER_HIGH,
    *BETTER_LOW,
)
RATE_PAIRS = (
    ("decisions_expected", "decisions_found"),
    ("tasks_expected", "tasks_found"),
    ("questions_expected", "questions_found"),
    ("brief_expected", "brief_found"),
    ("conditions", "cond_ok"),
    ("assignees", "assignee_ok"),
    ("deadlines", "deadline_ok"),
    ("attributions", "attribution_ok"),
    ("traps", "traps_hit"),
)
NOTES = (
    "missed",
    "misplaced",
    "dup",
    "dup_cross",
    "traps_hit",
    *ERRORS,
    "extra",
)

WORD = re.compile(r"[^\W_]+", re.UNICODE)
CYRILLIC = re.compile(r"[а-яе]")


def matrix_module():
    path = ROOT / ".github/scripts/summary_real_matrix.py"
    spec = importlib.util.spec_from_file_location("summary_real_matrix", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def stem(token: str) -> str:
    if token.isdigit():
        return token
    return token[:5] if CYRILLIC.match(token) else token[:4]


def words(text: str) -> list[str]:
    text = unicodedata.normalize("NFC", text.lower()).replace("ё", "е")
    return WORD.findall(text)


def stems(text: str) -> set[str]:
    return {stem(token) for token in words(text)}


def groups_match(groups: list[list[set[str]]], known: set[str]) -> bool:
    return all(any(anchor <= known for anchor in group) for group in groups)


def prepare(case: dict) -> dict:
    for entries in case["expect"].values():
        for entry in entries:
            for field in ("anchors", "condition", "due"):
                if entry.get(field):
                    entry[f"{field}_groups"] = [[stems(anchor) for anchor in group] for group in entry[field]]
            if entry.get("avoid"):
                entry["avoid_groups"] = [stems(anchor) for anchor in entry["avoid"]]
            entry["groups"] = entry["anchors_groups"]
    return case


def shift(entry: dict, offset: int, prefix: str) -> dict:
    return {**entry, "id": f"{prefix}:{entry['id']}", "turns": [t + offset for t in entry["turns"]]}


def collect_tags(case: dict, key: str) -> dict[str, list[int]]:
    # Третий элемент реплики - метки: эталон с тем же id берёт эти реплики, блоки можно вставлять без перенумерации.
    tags: dict[str, list[int]] = {}
    turns = []
    for index, turn in enumerate(case[key]):
        turns.append(turn[:2])
        for name in turn[2:]:
            tags.setdefault(name, []).append(index)
    case[key] = turns
    return tags


def resolve_turns(case: dict, tags: dict[str, list[int]], offset: int = 0) -> dict:
    for entries in case["expect"].values():
        for entry in entries:
            names = entry.get("turns", [entry["id"]])
            missing = [name for name in names if name not in tags]
            if missing:
                raise ValueError(f"{case['id']}/{entry['id']}: нет реплик с меткой {missing}")
            entry["turns"] = sorted({turn + offset for name in names for turn in tags[name]})
    return case


def compose(case: dict, corpus: Path | None = None) -> dict:
    corpus = corpus or CORPUS
    closing_tags = collect_tags(case, "closing")
    dialogue, speakers, expect, offset = [], [], {kind: [] for kind in (*KINDS, "traps")}, 0
    for part_id in case["compose"]:
        part = load_case(corpus / f"{part_id}.json", corpus)
        dialogue += list(part["dialogue"])
        speakers += [name for name in part["speakers"] if name not in speakers]
        for kind, entries in part["expect"].items():
            expect[kind] += [shift(entry, offset, part_id) for entry in entries]
        offset += len(part["dialogue"])
    resolve_turns(case, closing_tags, offset)
    dialogue += case["closing"]
    for kind, entries in case.get("expect", {}).items():
        expect[kind] += entries
    drop = set(case.get("drop", []))
    expect = {kind: [e for e in entries if e["id"] not in drop] for kind, entries in expect.items()}
    return {**case, "dialogue": dialogue, "speakers": speakers, "expect": expect}


def load_case(path: Path, corpus: Path | None = None) -> dict:
    corpus = corpus or CORPUS
    case = json.loads(path.read_text(encoding="utf-8"))
    case["id"] = path.stem
    if case.get("compose"):
        return prepare(compose(case, corpus))
    return prepare(resolve_turns(case, collect_tags(case, "dialogue")))


def to_transcript(case: dict) -> dict:
    utterances, clock = [], 0.0
    for speaker, text in case["dialogue"]:
        seconds = max(1.0, len(text) / 15.0)
        utterances.append(
            {
                "start": round(clock, 2),
                "end": round(clock + seconds, 2),
                "speaker": speaker,
                "channel": None,
                "text": text,
                "diarized": True,
                "silhouette": 0.9,
                "words": [],
                "ctc_used": False,
            }
        )
        clock += seconds + 0.3
    minutes, seconds = divmod(int(clock), 60)
    return {
        "meta": {
            "title": case["title"],
            "audio": f"{case['id']}.wav",
            "duration": f"{minutes:02d}:{seconds:02d}",
            "duration_sec": round(clock, 1),
            "engine": "synthetic",
            "speaker_method": "synthetic",
            "speakers": case["speakers"],
            "speakers_info": [],
        },
        "stats": {"utterances": len(utterances)},
        "utterances": utterances,
    }


def validate_case(case: dict) -> list[str]:
    errors, speakers, ids = [], set(case["speakers"]), set()
    dialogue = case["dialogue"]
    for index, (speaker, _) in enumerate(dialogue):
        if speaker not in speakers:
            errors.append(f"реплика {index}: спикер «{speaker}» не объявлен")
    for kind, entries in case["expect"].items():
        if kind not in (*KINDS, "traps"):
            errors.append(f"неизвестный раздел эталона «{kind}»")
        for entry in entries:
            where = f"{case['id']}/{entry['id']}"
            if entry["id"] in ids:
                errors.append(f"{where}: повтор id")
            ids.add(entry["id"])
            if kind == "traps" and entry.get("kind") not in TRAP_KINDS:
                errors.append(f"{where}: неизвестный тип ловушки")
            for group in entry["anchors"]:
                lone = [a for a in group if len(words(a)) == 1 and len(words(a)[0]) < 3 and not words(a)[0].isdigit()]
                if not group or not all(words(anchor) for anchor in group) or lone:
                    errors.append(f"{where}: якорь короче 3 символов")
            turns = entry.get("turns", [])
            if not turns or any(not 0 <= turn < len(dialogue) for turn in turns):
                errors.append(f"{where}: нет реплик")
                continue
            spoken = set().union(*(stems(dialogue[turn][1]) for turn in turns))
            if not groups_match(entry["groups"], spoken):
                errors.append(f"{where}: якоря не находятся в репликах {turns}")
            if "avoid_groups" in entry and not any(group <= spoken for group in entry["avoid_groups"]):
                errors.append(f"{where}: avoid не находится в репликах {turns}")
            if any(name not in speakers for name in entry.get("assignee") or []):
                errors.append(f"{where}: исполнитель не в списке спикеров")
            if entry.get("speaker") and entry["speaker"] not in speakers:
                errors.append(f"{where}: спикер не в списке спикеров")
    return errors


def pools(artifact: dict) -> dict[str, list[dict]]:
    items = {kind: [] for kind in KINDS}
    for section in artifact["summary"]["sections"]:
        if section["id"] in QUESTION_IDS:
            items["questions"] += section["items"]
        elif section["role"] in ROLE_OF_KIND:
            items[ROLE_OF_KIND[section["role"]]] += section["items"]
        else:
            items["brief"] += section["items"]
    return items


def check_meta(kind: str, entry: dict, item: dict, counts: Counter, notes: dict) -> None:
    task = item.get("task") or {}
    if kind == "decisions" and "condition" in entry:
        counts["conditions"] += 1
        if groups_match(entry["condition_groups"], stems(item["text"])):
            counts["cond_ok"] += 1
        else:
            counts["cond_bad"] += 1
            notes["cond_bad"].append(entry["id"])
    if kind == "tasks" and "assignee" in entry:
        counts["assignees"] += 1
        got = stems(task.get("assignee") or "")
        names = set().union(*(stems(name) for name in entry["assignee"] or []))
        if not got if entry["assignee"] is None else bool(got & names):
            counts["assignee_ok"] += 1
        else:
            counts["assignee_bad"] += 1
            notes["assignee_bad"].append(entry["id"])
    if kind == "tasks" and "due" in entry:
        counts["deadlines"] += 1
        got = stems(task.get("deadline") or "")
        if not got if entry["due"] is None else groups_match(entry["due_groups"], got):
            counts["deadline_ok"] += 1
        else:
            counts["deadline_bad"] += 1
            notes["deadline_bad"].append(entry["id"])
    if kind == "brief" and "speaker" in entry:
        counts["attributions"] += 1
        if stems(entry["speaker"]) & stems(item["text"]):
            counts["attribution_ok"] += 1
        else:
            counts["attrib_bad"] += 1
            notes["attrib_bad"].append(entry["id"])


def score(case: dict, artifact: dict) -> tuple[Counter, dict]:
    items = pools(artifact)
    known = {kind: [stems(item["text"]) for item in pool] for kind, pool in items.items()}
    counts, notes = Counter(), {name: [] for name in NOTES}

    def find(kind: str, entry: dict) -> list[int]:
        return [i for i, words in enumerate(known[kind]) if groups_match(entry["groups"], words)]

    # Пункт может нести несколько фактов, поэтому «найдено» не требует исключительности.
    for kind in KINDS:
        entries = case["expect"].get(kind, [])
        hits = {entry["id"]: find(kind, entry) for entry in entries}
        for entry in entries:
            counts[f"{kind}_expected"] += 1
            found = hits[entry["id"]]
            if not found:
                elsewhere = [other for other in KINDS if other != kind and find(other, entry)]
                if elsewhere:
                    counts["misplaced"] += 1
                    notes["misplaced"].append(f"{entry['id']}->{elsewhere[0]}")
                else:
                    notes["missed"].append(entry["id"])
                continue
            counts[f"{kind}_found"] += 1
            # Общий пункт может нести чужого исполнителя, поэтому метаполя берём из пункта,
            # который подходит наименьшему числу эталонов.
            best = min(found, key=lambda i: sum(i in hits[other["id"]] for other in entries))
            check_meta(kind, entry, items[kind][best], counts, notes)
            # Дубль - повтор факта в пунктах действий, которые не говорят ни о чём другом;
            # обзорные секции пересказывают одно и другое по построению.
            alone = [i for i in found if sum(i in hits[other["id"]] for other in entries) == 1]
            if kind in ACTION_KINDS and len(alone) > 1:
                counts["dup"] += len(alone) - 1
                notes["dup"].append(entry["id"])

    traps = case["expect"].get("traps", [])
    counts["traps"] = len(traps)
    # В конспектах лекций раздел «вопросы» - это вопросы из зала, их нельзя сверять с эталоном.
    scored = ACTION_KINDS[:2] if case.get("questions_free") else ACTION_KINDS
    neighbour = {"decisions": "tasks", "tasks": "decisions"}
    located = {entry["id"] for kind in neighbour for entry in case["expect"].get(kind, []) if find(kind, entry)}
    for kind in scored:
        other = case["expect"].get(neighbour.get(kind), [])
        for index, item in enumerate(items[kind]):
            if any(groups_match(e["groups"], known[kind][index]) for e in case["expect"].get(kind, [])):
                continue
            twin = next((e["id"] for e in other if groups_match(e["groups"], known[kind][index])), None)
            if twin:
                # Пункт повторяет факт соседней секции: дубль, если факт есть и у себя, иначе это и есть «не там».
                if twin in located:
                    counts["dup_cross"] += 1
                    notes["dup_cross"].append(twin)
                continue
            trap = next(
                (
                    e["id"]
                    for e in traps
                    if groups_match(e["groups"], known[kind][index])
                    and not any(group <= known[kind][index] for group in e.get("avoid_groups", []))
                ),
                None,
            )
            if trap:
                counts["traps_hit"] += 1
                notes["traps_hit"].append(trap)
            else:
                counts["extra"] += 1
                notes["extra"].append(item["text"])
    return counts, notes


def assess(case: dict, artifact: dict, wall: float | None) -> dict:
    counts, notes = score(case, artifact)
    provenance, summary = artifact["provenance"], artifact["summary"]
    found = found_ids(case, notes)
    total_turns = len(case["dialogue"])
    tail_cutoff = total_turns * 0.6
    tail_entries = [
        entry
        for kind in KINDS
        for entry in case["expect"].get(kind, [])
        if entry.get("turns") and max(entry["turns"]) >= tail_cutoff
    ]
    tail_expected = len(tail_entries)
    tail_found = sum(1 for entry in tail_entries if entry["id"] in found)
    return {
        **{metric: counts[metric] for metric in COUNTERS},
        "tail_expected": tail_expected,
        "tail_found": tail_found,
        "tail_recall": round(tail_found / tail_expected, 3) if tail_expected else None,
        "wall_sec": wall,
        "chars": artifact["source"]["chars"],
        "turns": artifact["source"]["utterances"],
        "mode": provenance["mode"],
        "chunks": provenance["chunks"],
        "items_total": summary["items_total"],
        "items_dropped": provenance["items_dropped"],
        "parser_recovered": provenance["parser_recovered"],
        "truncated_generations": provenance.get("truncated_generations", 0),
        "warnings": summary["warnings"],
        "detail": artifact["detail"],
        "generator": artifact["generator"],
        "notes": notes,
    }


def found_ids(case: dict, notes: dict) -> set[str]:
    gone = set(notes["missed"]) | {note.split("->")[0] for note in notes["misplaced"]}
    return {entry["id"] for kind in KINDS for entry in case["expect"].get(kind, [])} - gone


def num(value: float) -> str:
    return str(int(value)) if value == int(value) else f"{value:.1f}"


def print_totals(totals: dict) -> None:
    print("метрика             ок / нужно")
    for expected, ok in RATE_PAIRS:
        need, have = totals[expected], totals[ok]
        print(f"{ok:18s} {num(have):>6}/{num(need):<6} {100 * have / need if need else 0:5.1f}%")
    print("ошибки и лишнее")
    for name in ("extra", "dup", "dup_cross", "misplaced", *ERRORS):
        print(f"{name:18s} {num(totals[name]):>6}")


def compare(totals: dict, results: dict, baseline: dict, passes: int) -> tuple[list[str], list[str]]:
    lines, regressions = [], []
    for metric in (*BETTER_HIGH, *BETTER_LOW):
        # Базовая линия хранит средние с двумя знаками, иначе округление выглядит как сдвиг.
        now, was = round(totals[metric], 2), round(baseline["totals"].get(metric, 0), 2)
        if now == was:
            continue
        better = now > was if metric in BETTER_HIGH else now < was
        drift = abs(now - was)
        noise = baseline.get("noise", {}).get(metric, 0)
        limit = max(TOLERANCE, FACTOR * noise * sqrt(2 / passes))
        verdict = "" if better else ("  РЕГРЕССИЯ" if drift > limit else "  (в пределах допуска)")
        lines.append(f"  {metric:16s} {num(was):>6} -> {num(now):>6} ({now - was:+.1f}){verdict}")
        if not better and drift > limit:
            regressions.append(metric)
    # Нестабильные факты переворачиваются сами по себе, поэтому печатают только полный
    # переворот: было во всех прогонах, стало ни в одном (и наоборот).
    for case_id, now in results.items():
        was = baseline["cases"].get(case_id)
        if not was:
            continue
        lost = [fact for fact, hits in was["hits"].items() if hits == passes and not now["hits"].get(fact)]
        gained = [fact for fact, hits in now["hits"].items() if hits == passes and not was["hits"].get(fact)]
        if lost or gained:
            lines.append(f"  {case_id}: потеряно {lost}, найдено {gained}")
    return lines, regressions


def corpus_sha256(corpus: Path | None = None) -> str:
    corpus = corpus or CORPUS
    digest = hashlib.sha256()
    for path in sorted(corpus.glob("*.json")):
        digest.update(path.name.encode("utf-8"))
        digest.update(path.read_bytes().replace(b"\r\n", b"\n"))
    return digest.hexdigest()


def submit(matrix, base: str, recordings: Path, case: dict, detail: str) -> float:
    media = f"{case['id']}.wav"
    view = matrix.read_json(f"{base}/api/summary?file={media}")
    if view.get("block_reason") is not None:
        matrix.fail(f"{case['id']}: preflight блокирует: {view.get('block_reason')}")
    payload = {
        "file": media,
        "preset_id": case["preset"],
        "detail": case.get("detail", detail),
        "source_rev": view["source_rev"],
    }
    if case.get("sensitive"):
        payload["confirm_sensitive"] = True
    status, body = matrix.post_json(f"{base}/api/summary/generate", payload, timeout=120)
    if status != 202:
        matrix.fail(f"{case['id']}: generate HTTP {status} {body}")
    return time.monotonic()


def wait(matrix, base: str, started: float, case_id: str, timeout: int) -> float:
    while matrix.read_json(f"{base}/api/status").get("summarizing") is True:
        if time.monotonic() - started > timeout:
            matrix.fail(f"{case_id}: генерация не завершилась за {timeout} с")
        time.sleep(0.5)
    return round(time.monotonic() - started, 2)


def total_ram_gib() -> float | None:
    if os.name == "nt":
        import ctypes

        class MemoryStatusEx(ctypes.Structure):
            _fields_ = [
                ("length", ctypes.c_ulong),
                ("memory_load", ctypes.c_ulong),
                ("total_phys", ctypes.c_ulonglong),
                ("avail_phys", ctypes.c_ulonglong),
                ("total_page_file", ctypes.c_ulonglong),
                ("avail_page_file", ctypes.c_ulonglong),
                ("total_virtual", ctypes.c_ulonglong),
                ("avail_virtual", ctypes.c_ulonglong),
                ("avail_extended_virtual", ctypes.c_ulonglong),
            ]

        status = MemoryStatusEx(length=ctypes.sizeof(MemoryStatusEx))
        return status.total_phys / 2**30 if ctypes.windll.kernel32.GlobalMemoryStatusEx(ctypes.byref(status)) else None
    meminfo = Path("/proc/meminfo")
    if meminfo.is_file():
        for line in meminfo.read_text(encoding="utf-8", errors="ignore").splitlines():
            if line.startswith("MemTotal:"):
                return int(line.split()[1]) / 2**20
    if sys.platform == "darwin":
        try:
            out = subprocess.check_output(["sysctl", "-n", "hw.memsize"], text=True, timeout=2)
            return int(out.strip()) / 2**30
        except (OSError, subprocess.SubprocessError, ValueError):
            return None
    return None


def auto_parallel(passes: int) -> int:
    # Каждый экземпляр держит свою копию модели с контекстом (около 9 ГБ): на машине с
    # минимумом памяти прогоны идут по одному, иначе второй экземпляр не поднимет sidecar.
    if passes <= 1:
        return 1
    gib = total_ram_gib()
    return 1 if gib is None else max(1, min(passes, int(gib // 9)))


def installed_gpu_dir() -> Path | None:
    """Установленный GPU-пакет из пользовательского каталога данных.

    Нужен изолированным прогонам (`MEETING_RECORDER_DATA_DIR` во временном каталоге),
    иначе sidecar молча уходит на CPU. Явный `MR_SUMMARY_GPU_DIR` не переопределяем.
    """
    if os.environ.get("MR_SUMMARY_GPU_DIR"):
        return None
    candidates = []
    for key in ("PODTEKST_DATA_DIR", "MEETING_RECORDER_DATA_DIR"):
        value = os.environ.get(key)
        if value:
            candidates.append(Path(value))
    if os.name == "nt":
        if appdata := os.environ.get("APPDATA"):
            candidates.append(Path(appdata) / "Podtekst")
    elif sys.platform == "darwin":
        if home := os.environ.get("HOME"):
            candidates.append(Path(home) / "Library" / "Application Support" / "Podtekst")
    else:
        if xdg := os.environ.get("XDG_DATA_HOME"):
            base = Path(xdg)
        elif home := os.environ.get("HOME"):
            base = Path(home) / ".local" / "share"
        else:
            base = None
        if base is not None:
            candidates.append(base / "podtekst")
    for data in candidates:
        for state in sorted((data / "runtime" / "gpu").glob("*/state.json")):
            pack = state.parent
            if any((pack / name).is_file() for name in ("libggml-vulkan.so", "ggml-vulkan.dll")):
                return pack
    return None


def run_group(cases: list[dict], args, matrix, run: Path, numbers: range) -> list[dict[str, dict]]:
    env = os.environ.copy()
    for key in ("PODTEKST_DATA_DIR", "MR_SUMMARY_FAKE_BACKEND"):
        env.pop(key, None)
    env.update(
        PODTEKST_SUMMARY_ENABLED="1",
        MR_SUMMARY_RUNTIME=str(args.runtime.resolve()),
        MR_SUMMARY_MODEL=str(args.model.resolve()),
    )
    if args.reranker:
        env["MR_SUMMARY_RERANKER_DIR"] = str(args.reranker.resolve())
    if gpu_dir := installed_gpu_dir():
        env["MR_SUMMARY_GPU_DIR"] = str(gpu_dir)

    servers = []
    passes = []
    try:
        for number in numbers:
            home = run / f"pass-{number}"
            data, recordings = home / "data", home / "data" / "recordings"
            recordings.mkdir(parents=True, exist_ok=True)
            (data / "config.json").write_text(
                json.dumps({"save_dir": str(recordings), "auto_transcribe": False}), encoding="utf-8"
            )
            for case in cases:
                transcript = json.dumps(to_transcript(case), ensure_ascii=False)
                (recordings / f"{case['id']}.transcript.json").write_text(transcript, encoding="utf-8")
                (recordings / f"{case['id']}.md").write_text("# synthetic\n", encoding="utf-8")
            env["MEETING_RECORDER_DATA_DIR"] = str(data)
            base = f"http://127.0.0.1:{matrix.free_port()}"
            log = (home / "server.log").open("wb")
            command = [str(args.exe.resolve()), "--web", "--no-browser", "--port", base.rsplit(":", 1)[1]]
            try:
                proc = subprocess.Popen(command, cwd=home, env=env, stdout=log, stderr=subprocess.STDOUT)
            except Exception:
                log.close()
                raise
            servers.append((base, recordings, proc, home, log))
        passes = [{} for _ in servers]
        for base, _, proc, home, _ in servers:
            status = matrix.wait_ready(proc, base, args.startup_timeout, home / "server.log")
            if status.get("summary_runtime") != "sidecar":
                matrix.fail(f"summary_runtime={status.get('summary_runtime')!r}, нужен sidecar")
            if status.get("summary_model_ready") is not True:
                matrix.fail("модель итогов не готова (MR_SUMMARY_MODEL)")
        for case in cases:
            starts = [submit(matrix, base, recordings, case, args.detail) for base, recordings, _, _, _ in servers]
            for index, (base, recordings, _, _, _) in enumerate(servers):
                wall = wait(matrix, base, starts[index], case["id"], args.timeout)
                path = recordings / f"{case['id']}.summary.json"
                artifact = json.loads(path.read_text(encoding="utf-8"))
                passes[index][case["id"]] = assess(case, artifact, wall)
    finally:
        active_error = sys.exc_info()[0] is not None
        cleanup_error = None
        for _, _, proc, _, log in servers:
            try:
                matrix.stop(proc)
            except BaseException as exc:
                if cleanup_error is None:
                    cleanup_error = exc
            finally:
                log.close()
        if cleanup_error is not None and not active_error:
            raise cleanup_error
    return passes


def live_run(cases: list[dict], args, matrix) -> tuple[Path, list[dict[str, dict]]]:
    run = (args.out or Path(__file__).with_name("runs") / time.strftime("%Y%m%d-%H%M%S")).resolve()
    # Группа прогонов идёт параллельно на своих экземплярах, иначе N прогонов стоили бы N времени.
    parallel = args.parallel or auto_parallel(args.passes)
    passes = []
    for first in range(0, args.passes, parallel):
        group = range(first + 1, min(first + parallel, args.passes) + 1)
        passes += run_group(cases, args, matrix, run, group)
    return run, passes


def rescore(cases: list[dict], runs: list[Path]) -> list[dict[str, dict]]:
    """Готовые артефакты прогонов без модели: так проверяют правки оценщика и эталонов."""
    passes = []
    for run in runs:
        homes = sorted(run.glob("pass-*/data/recordings")) or [run / "data" / "recordings"]
        for recordings in homes:
            rows = {}
            for case in cases:
                path = recordings / f"{case['id']}.summary.json"
                if not path.is_file():
                    continue
                artifact = json.loads(path.read_text(encoding="utf-8"))
                preset = (artifact.get("preset") or {}).get("id")
                if preset != case["preset"]:
                    print(
                        f"{case['id']}: пропущен, preset {preset!r} != {case['preset']!r}",
                        file=sys.stderr,
                    )
                    continue
                rows[case["id"]] = assess(case, artifact, None)
            if rows:
                passes.append(rows)
    return passes


def merge_passes(cases: list[dict], passes: list[dict[str, dict]]) -> tuple[dict, dict]:
    """Средние счётчики по прогонам и число прогонов, в которых факт найден."""
    results = {}
    for case in cases:
        rows = [run[case["id"]] for run in passes if case["id"] in run]
        if not rows:
            continue
        facts = [entry["id"] for kind in KINDS for entry in case["expect"].get(kind, [])]
        hits = Counter(fact for row in rows for fact in found_ids(case, row["notes"]))
        def uniq(name: str) -> list[str]:
            return sorted({note.split("->")[0] for row in rows for note in row["notes"][name]})

        results[case["id"]] = {
            **{metric: sum(row[metric] for row in rows) / len(rows) for metric in COUNTERS},
            "hits": {fact: hits[fact] for fact in facts if hits[fact]},
            "never": [fact for fact in facts if not hits[fact]],
            "flaky": [fact for fact in facts if 0 < hits[fact] < len(rows)],
            "misplaced_ids": uniq("misplaced"),
            "extra_texts": uniq("extra"),
            "traps_hit_ids": uniq("traps_hit"),
            "meta_bad": sorted({fact for row in rows for name in ERRORS for fact in row["notes"][name]}),
            "warnings": sorted({warning for row in rows for warning in row["warnings"]}),
            **{key: rows[0][key] for key in ("mode", "chars", "turns", "detail")},
            "wall_sec": round(sum(row["wall_sec"] or 0 for row in rows) / len(rows), 1),
            "items_total": round(sum(row["items_total"] for row in rows) / len(rows), 1),
            "items_dropped": round(sum(row["items_dropped"] for row in rows) / len(rows), 1),
            "passes": rows,
        }
    noise = {metric: 0 for metric in (*BETTER_HIGH, *BETTER_LOW)}
    if len(passes) > 1:
        noise = {
            metric: round(stdev(sum(row[metric] for row in run.values()) for run in passes), 2)
            for metric in (*BETTER_HIGH, *BETTER_LOW)
        }
    return results, noise


def describe(case_id: str, row: dict) -> None:
    print(
        f"{case_id}: mode={row['mode']} chars={row['chars']} wall={row['wall_sec']}s "
        f"items={num(row['items_total'])} dropped={num(row['items_dropped'])} "
        f"never={len(row['never'])} flaky={len(row['flaky'])} "
        f"extra={len(row['extra_texts'])} traps_hit={len(row['traps_hit_ids'])}"
    )


def main() -> int:
    parser = argparse.ArgumentParser(description="Стенд качества итогов: корпус + baseline")
    parser.add_argument("--exe", type=Path, default=DEFAULT_EXE)
    parser.add_argument("--runtime", type=Path, help="каталог с llama-server")
    parser.add_argument("--model", type=Path, help="GGUF-модель итогов")
    parser.add_argument("--reranker", type=Path, help="каталог реранкера, как в установленном приложении")
    parser.add_argument("--score", type=Path, nargs="+", help="каталоги прогонов: пересчитать готовые итоги без модели")
    # На «normal» бюджет 10 пунктов связывает recall, и стенд видит только отбор; «long» даёт запас.
    parser.add_argument("--detail", default="long", choices=("short", "normal", "long"), help="уровень подробности")
    # Промпт детерминирован (nonce зависит от содержания), поэтому на одной машине итог
    # воспроизводим и одного прогона хватает; несколько нужны там, где генерация расходится.
    parser.add_argument("--passes", type=int, default=1, help="число прогонов корпуса")
    parser.add_argument("--parallel", type=int, default=0, help="сколько прогонов идти одновременно, по умолчанию по памяти")
    parser.add_argument("--only", default="", help="id кейсов через запятую; сверка с baseline пропускается")
    parser.add_argument("--corpus-dir", type=Path, default=CORPUS, help="каталог с кейсами (по умолчанию corpus/)")
    parser.add_argument("--out", type=Path, help="каталог прогона, по умолчанию runs/<время>")
    parser.add_argument("--timeout", type=int, default=1800)
    parser.add_argument("--startup-timeout", type=int, default=120)
    parser.add_argument("--update-baseline", action="store_true")
    args = parser.parse_args()
    if args.passes < 1 or args.parallel < 0 or args.parallel > args.passes:
        parser.error("--passes должен быть >= 1, а --parallel - от 0 до --passes")

    if args.score:
        for path in args.score:
            if not path.is_dir():
                parser.error(f"нет прогон: {path}")
    else:
        for name, path, check, optional in (
            ("exe", args.exe, Path.is_file, False),
            ("runtime", args.runtime, Path.is_dir, False),
            ("model", args.model, Path.is_file, False),
            ("reranker", args.reranker, Path.is_dir, True),
        ):
            if path is None and not optional:
                parser.error(f"нужен --{name} (или --score)")
            if path is not None and not check(path):
                parser.error(f"нет {name}: {path}")
    matrix = None if args.score else matrix_module()
    only = {name.strip() for name in args.only.split(",") if name.strip()}
    corpus_dir = args.corpus_dir.resolve()
    if args.update_baseline and (only or corpus_dir != CORPUS.resolve()):
        parser.error("--update-baseline недоступен с --only или другим --corpus-dir")
    paths = [path for path in sorted(corpus_dir.glob("*.json")) if not only or path.stem in only]
    if not paths:
        parser.error("нет кейсов для прогона")
    cases = [load_case(path, corpus_dir) for path in paths]
    errors = [error for case in cases for error in validate_case(case)]
    if errors:
        print("\n".join(errors), file=sys.stderr)
        return 2

    reranker = bool(args.reranker)
    if args.score:
        run, passes = None, rescore(cases, [item.resolve() for item in args.score])
        reports = [json.loads((item / "report.json").read_text(encoding="utf-8")) for item in map(Path.resolve, args.score) if (item / "report.json").is_file()]
        reranker = bool(reports) and all(report.get("reranker") for report in reports)
        if not passes:
            parser.error("в каталогах прогона нет артефактов")
    else:
        run, passes = live_run(cases, args, matrix)
    results, noise = merge_passes(cases, passes)
    if not results:
        parser.error("нет кейсов для оценки")
    totals = {metric: sum(row[metric] for row in results.values()) for metric in COUNTERS}
    tail_expected = sum(row["passes"][0]["tail_expected"] for row in results.values())
    tail_found = sum(
        sum(p["tail_found"] for p in row["passes"]) / len(row["passes"])
        for row in results.values()
    )
    digest = corpus_sha256(corpus_dir)
    for case_id, row in results.items():
        describe(case_id, row)
        if args.score:
            notes = {key: row[key] for key in ("never", "flaky", "misplaced_ids", "extra_texts", "traps_hit_ids", "meta_bad", "warnings")}
            print("  " + json.dumps(notes, ensure_ascii=False))
    print_totals(totals)
    if tail_expected:
        print(f"{'tail_recall':18s} {num(tail_found):>6}/{num(tail_expected):<6} {100 * tail_found / tail_expected:5.1f}%")
    if len(passes) > 1:
        print("шум между прогонами (sd): " + " ".join(f"{m}={noise[m]:g}" for m in (*BETTER_HIGH, *BETTER_LOW) if noise[m]))

    if run:
        report = {
            "corpus_sha256": digest,
            "passes": len(passes),
            "reranker": reranker,
            "host": {"platform": platform.system(), "logical_cores": os.cpu_count()},
            "generator": next(iter(results.values()))["passes"][0]["generator"],
            "noise": noise,
            "cases": results,
            "totals": totals,
        }
        (run / "report.json").write_text(
            json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
        )
        print(f"отчёт: {run}")

    if args.update_baseline:
        write_baseline(results, totals, noise, digest, len(passes), reranker)
        print(f"baseline обновлён: {BASELINE}")
        return 0
    if only or corpus_dir != CORPUS.resolve() or not BASELINE.is_file():
        return 0
    baseline = json.loads(BASELINE.read_text(encoding="utf-8"))
    detail = sorted({row["detail"] for row in results.values()})
    same = (baseline.get("corpus_sha256"), baseline.get("detail"), baseline.get("passes")) == (digest, detail, len(passes))
    if not same or sorted(results) != sorted(baseline["cases"]):
        print(
            "baseline снят на другом корпусе, наборе кейсов, уровне подробности или числе прогонов: "
            "снимите заново (--update-baseline)",
            file=sys.stderr,
        )
        return 1
    lines, regressions = compare(totals, results, baseline, len(passes))
    print("\n".join(lines) if lines else "совпадает с baseline")
    return 1 if regressions else 0


def write_baseline(results: dict, totals: dict, noise: dict, digest: str, passes: int, reranker: bool) -> None:
    old = json.loads(BASELINE.read_text(encoding="utf-8")) if BASELINE.is_file() else {}
    rows = [row for result in results.values() for row in result["passes"]]
    first = rows[0]["generator"]
    slim = {
        case_id: {key: row[key] for key in ("hits", "never", "flaky", "extra_texts", "traps_hit_ids", "meta_bad", "misplaced_ids")}
        for case_id, row in results.items()
    }
    payload = {
        "schema": 2,
        "corpus_sha256": digest,
        "passes": passes,
        "detail": sorted({row["detail"] for row in results.values()}),
        "generator": {key: first[key] for key in ("runtime", "model_id", "model_sha256", "seed", "temperature")},
        "prompt_versions": sorted({row["generator"]["prompt_version"] for row in rows}),
        "reranker": reranker,
        "host": {"platform": platform.system(), "logical_cores": os.cpu_count()},
        "noise": noise,
        "cases": slim,
        "totals": {metric: round(value, 2) for metric, value in totals.items()},
        "known_gaps": old.get("known_gaps", []),
    }
    BASELINE.write_text(
        json.dumps(payload, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )


if __name__ == "__main__":
    raise SystemExit(main())
