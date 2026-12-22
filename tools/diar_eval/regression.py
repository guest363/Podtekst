#!/usr/bin/env python3
"""Локальный регрессионный прогон синтетических встреч."""

import argparse
import csv
import math
import json
import os
import subprocess
import sys
import time
from pathlib import Path

from synth_meetings import DEFAULT_SEED, generate
from metrics import parse_number
from prepare_fleurs_speakers import digest, validate


def regression_scenarios(language: str = "all") -> list[tuple]:
    scenarios = [("ru", 2, 0, 0), ("ru", 2, 0, -18), ("ru", 3, 5, 0),
                 ("ru", 4, 15, 0), ("en", 2, 0, 0), ("en", 2, 0, -18)]
    return [scenario for scenario in scenarios if language == "all" or scenario[0] == language]


def check_metrics(rows: dict, scenarios: list, baseline: dict | None = None) -> list[str]:
    errors = []
    for language, speakers, overlap, gain in scenarios:
        name = f"synth-{language}-{speakers}spk-60s-ov{overlap}"
        if gain:
            name += "-spk2-18db-quieter"
        row = rows.get(name)
        if not row or row["exit_code"] != "0" or row["error"]:
            errors.append(f"{name}: ошибка выполнения")
            continue
        try:
            der = float(row["DER"])
            count = int(row["speakers_hyp"])
        except (TypeError, ValueError):
            errors.append(f"{name}: отсутствуют метрики")
            continue
        if not math.isfinite(der):
            errors.append(f"{name}: DER не является числом")
        elif language == "en" and der > 0.15:
            errors.append(f"{name}: DER {der:.2%} > 15%")
        if language == "ru" and speakers == 2 and count != 2:
            errors.append(f"{name}: обнаружено спикеров {count}, ожидалось 2")
        if speakers in (3, 4) and baseline is not None:
            base = baseline.get(name)
            if base is None:
                errors.append(f"{name}: нет записи в baseline")
            else:
                base_der = parse_number(base.get("DER"))
                base_count = parse_number(base.get("speakers_hyp"))
                if base_der is None or base_count is None:
                    errors.append(f"{name}: в baseline нет DER или speakers_hyp")
                else:
                    if math.isfinite(der) and der > base_der + 0.000001:
                        errors.append(f"{name}: DER {der:.2%} > baseline")
                    if abs(count - speakers) > abs(int(base_count) - speakers):
                        errors.append(f"{name}: ошибка числа спикеров больше baseline")
        print(f"{name}: DER={der:.2%}, speakers={count}")
    return errors


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--prepare-only", action="store_true")
    parser.add_argument("--language", choices=["ru", "en", "all"], default="all")
    parser.add_argument("--baseline", type=Path)
    args = parser.parse_args()
    if os.environ.get("MR_DIAR_BENCH") != "1":
        print("MR_DIAR_BENCH != 1: пропуск")
        return 0
    root = Path(os.environ["MR_DIAR_BENCH_ROOT"]).resolve()
    validate(root)
    out = root / "regression-verified"
    out.mkdir(parents=True, exist_ok=True)
    manifest = out / ("manifest.json" if args.language == "all" else f"manifest-{args.language}.json")
    manifest.unlink(missing_ok=True)
    scenarios = regression_scenarios(args.language)
    for language, speakers, overlap, gain in scenarios:
        name = f"synth-{language}-{speakers}spk-60s-ov{overlap}"
        if gain:
            name += "-spk2-18db-quieter"
        generate(root / "diar-regression-clips" / ("en_us" if language == "en" else "ru_ru"),
                 out / name, speakers, 60, overlap, DEFAULT_SEED, language=language,
                 name=name, manifest_out=manifest, second_speaker_db=gain)
    if args.prepare_only:
        print(f"Манифест подготовлен: {manifest}")
        return 0
    if args.baseline is None:
        parser.error("для проверки нужен --baseline, измеренный на подтверждённых клипах")
    baseline_doc = json.loads(args.baseline.read_text(encoding="utf-8"))
    if baseline_doc["proof_sha256"] != digest((root / "diar-regression-clips/proof.json").read_bytes()):
        raise ValueError("baseline относится к другой выборке")
    baseline = baseline_doc["metrics"]
    app = Path(os.environ["MR_DIAR_BENCH_APP"]).resolve()
    run = out / f"run-{args.language}-{time.time_ns()}"
    subprocess.run([sys.executable, str(Path(__file__).with_name("run_batch.py")),
                    "--manifest", str(manifest), "--out", str(run),
                    "--app", str(app), "--timeout", "900"], check=True)
    with (run / "metrics.csv").open(newline="", encoding="utf-8") as file:
        rows = {row["file_id"]: row for row in csv.DictReader(file)}
    errors = check_metrics(rows, scenarios, baseline)
    for error in errors:
        print(error, file=sys.stderr)
    return int(bool(errors))


if __name__ == "__main__":
    raise SystemExit(main())
