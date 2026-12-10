import argparse
import contextlib
import csv
import io
import json
import os
import stat
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import perf
import perf_ab
from run_batch import _read_perf_sidecar, _run_record


def record(rtf_norm=1.0, duration=10.0, **stages):
    values = {
        "perf_ms": 1000.0, "calib_ms": 50.0, "rtf_perf": 0.1, "rtf_norm": rtf_norm,
        "other_ms": 5.0, "peak_rss_inproc_kb": 1000, "input_channels": 1,
        "calib_version": 1, "calib_dim": 448, "calib_profile": "release",
        "perf_engine": "gigaam", "perf_ctc": "True",
        "audio_sec": duration, "processed_channels": 1, "duration": duration,
    }
    for name in perf.STAGE_NAMES:
        values[f"{name}_ms"] = stages.get(name, 100.0)
    return values


def dataset(**records):
    return {"records": records, "aggregate": perf.aggregate_records(records)}


def write_metrics(path: Path, rows: list[dict]) -> None:
    fieldnames = [
        "file_id", "requested_id", "duration", "audio_sec", "perf_ms", "calib_ms",
        "calib_version", "calib_dim", "calib_profile", "perf_engine", "perf_ctc",
        "processed_channels", *perf.STAGE_COLUMNS,
    ]
    with path.open("w", newline="", encoding="utf-8") as handle:
        writer = csv.DictWriter(handle, fieldnames=fieldnames)
        writer.writeheader()
        writer.writerows(rows)


def csv_row(file_id: str, perf_ms: float = 1000, requested_id: str = "", **extra) -> dict:
    return {
        "file_id": file_id, "requested_id": requested_id, "duration": 10, "audio_sec": 10,
        "perf_ms": perf_ms, "calib_ms": 50, "calib_version": 1, "calib_dim": 448,
        "calib_profile": "release", "perf_engine": "gigaam", "perf_ctc": "True",
        "processed_channels": 1, **{c: 100 for c in perf.STAGE_COLUMNS}, **extra,
    }


class PerfHelpersTest(unittest.TestCase):
    def test_median_aggregation_over_reps_and_files(self):
        summary = perf.summarize_rows([
            {"perf_ms": "10", "calib_ms": "1"},
            {"perf_ms": "30", "calib_ms": "1"},
            {"perf_ms": "20", "calib_ms": "1"},
        ])
        self.assertEqual(summary["perf_ms"], 20.0)
        self.assertIsNone(summary["rtf_perf"])
        self.assertEqual(perf.aggregate_records({"a": record(rtf_norm=1.0), "b": record(rtf_norm=3.0)})["rtf_norm"], 2.0)

    def test_rtf_norm_is_computed_from_median_parts_not_ratio_median(self):
        summary = perf.summarize_rows([
            {"perf_ms": "1000", "calib_ms": "10", "duration": "10", "rtf_norm": "100"},
            {"perf_ms": "3000", "calib_ms": "30", "duration": "10", "rtf_norm": "100"},
        ])
        self.assertAlmostEqual(summary["rtf_perf"], 0.2)
        self.assertAlmostEqual(summary["rtf_norm"], 10.0)

    def test_audio_sec_is_preferred_over_duration(self):
        summary = perf.summarize_rows([{"perf_ms": "1000", "calib_ms": "50", "duration": "10", "audio_sec": "5", "rtf_norm": "1"}])
        self.assertAlmostEqual(summary["rtf_perf"], 0.2)
        self.assertAlmostEqual(summary["rtf_norm"], 4.0)

    def test_identity_mismatch_between_reps_is_rejected(self):
        with self.assertRaises(ValueError):
            perf.summarize_rows([record(), {**record(), "perf_engine": "whisper"}])

    def test_identity_issues_for_engine_ctc_and_missing_identity(self):
        baseline = {"a": record()}
        issues = perf.identity_issues(baseline, {"a": {**record(), "perf_engine": "whisper", "perf_ctc": "False"}})
        self.assertTrue(any("engine" in issue for issue in issues))
        self.assertTrue(any("ctc" in issue for issue in issues))
        missing = {"a": {"file_id": "a", "perf_ms": "1", "calib_ms": "1"}}
        self.assertTrue(any("identity отсутствует" in issue for issue in perf.identity_issues(baseline, missing)))

    def test_machine_id_is_stable_and_uses_bench_id(self):
        with tempfile.TemporaryDirectory() as directory, patch.dict(os.environ, {"MR_DIAR_BENCH_ROOT": directory}):
            first = perf.machine_fingerprint()
            second = perf.machine_fingerprint()
            self.assertEqual(first["machine_id"], second["machine_id"])
            self.assertEqual(len(first["machine_id"]), 12)
            self.assertTrue(first["bench_id"] and first["cpu"])
            if os.name != "nt":
                self.assertEqual(stat.S_IMODE((Path(directory) / "machine-id").stat().st_mode), 0o600)

    def test_sidecar_path_from_transcript(self):
        self.assertEqual(perf.perf_path_for_transcript(Path("/tmp/a.transcript.json")), Path("/tmp/a.perf.json"))
        self.assertIsNone(perf.perf_path_for_transcript(Path("/tmp/a.json")))


class IdFilterTest(unittest.TestCase):
    def test_requested_id_for_keeps_suite_id(self):
        item = {"audio": "fleurs/ru_ru/legacy.wav", "dataset": "fleurs-ru", "subset": "test"}
        self.assertEqual(perf.requested_id_for(item, "fleurs/ru_ru/legacy"), "fleurs/ru_ru/legacy")
        self.assertIsNone(perf.requested_id_for(item, "other"))

    def test_filters_canonical_id_and_legacy_audio_suffix(self):
        records = [
            {"id": "fleurs/ru_ru/canonical", "audio": "elsewhere/canonical.wav"},
            {"audio": "fleurs/ru_ru/legacy.wav", "dataset": "fleurs-ru", "subset": "test"},
        ]
        self.assertEqual([perf.record_id(i) for i in perf.filter_by_ids(records, "fleurs/ru_ru/canonical")], ["fleurs/ru_ru/canonical"])
        self.assertEqual([perf.record_id(i) for i in perf.filter_by_ids(records, "fleurs/ru_ru/legacy")], ["fleurs-ru/test/legacy"])
        with self.assertRaises(ValueError):
            perf.filter_by_ids(records, "missing")

    def test_exact_id_wins_over_suffix_of_another_record(self):
        records = [
            {"id": "fleurs/ru_ru/x", "audio": "exact/x.wav"},
            {"audio": "fleurs/ru_ru/x.wav", "dataset": "fleurs-ru", "subset": "test"},
        ]
        selected = perf.filter_by_ids(records, "fleurs/ru_ru/x")
        self.assertEqual([perf.record_id(item) for item in selected], ["fleurs/ru_ru/x"])

    def test_ambiguous_audio_suffix_lists_candidates(self):
        records = [
            {"audio": "a/fleurs/ru_ru/x.wav", "dataset": "a", "subset": "test"},
            {"audio": "b/fleurs/ru_ru/x.wav", "dataset": "b", "subset": "test"},
        ]
        with self.assertRaises(ValueError) as error:
            perf.filter_by_ids(records, "fleurs/ru_ru/x")
        self.assertIn("a/test/x", str(error.exception))
        self.assertIn("b/test/x", str(error.exception))


class CheckThresholdTest(unittest.TestCase):
    def test_total_and_stage_thresholds(self):
        self.assertEqual(perf.compare_perf(dataset(a=record(rtf_norm=1.0)), dataset(a=record(rtf_norm=1.04)))[0], [])
        errors, _ = perf.compare_perf(dataset(a=record(rtf_norm=1.0)), dataset(a=record(rtf_norm=1.06)))
        self.assertTrue(any("total rtf_norm" in err for err in errors), errors)

        errors, _ = perf.compare_perf(dataset(a=record(asr=100.0)), dataset(a=record(asr=150.0)))
        self.assertTrue(any("asr_ms" in err for err in errors), errors)
        self.assertEqual(perf.compare_perf(dataset(a=record(asr=10.0)), dataset(a=record(asr=15.0)))[0], [])

    def test_per_file_stage_noise_is_not_blocking_when_aggregate_is_flat(self):
        baseline = dataset(a=record(diar_models=100.0), b=record(diar_models=100.0))
        current = dataset(a=record(diar_models=150.0), b=record(diar_models=50.0))
        self.assertEqual(perf.compare_perf(baseline, current)[0], [])

    def test_multiple_runs_median_out_a_single_outlier(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            files = []
            for index, perf_ms in enumerate((1000, 1000, 1500)):
                path = root / f"run-{index}.csv"
                write_metrics(path, [csv_row("a", perf_ms=perf_ms)])
                files.append(path)
            records, runs = perf.summarize_runs(files)
            self.assertEqual(runs, 3)
            self.assertAlmostEqual(records["a"]["rtf_norm"], 2.0)
            errors, _ = perf.compare_perf(dataset(a=record(rtf_norm=2.0)), {"records": records, "aggregate": perf.aggregate_records(records)})
            self.assertEqual(errors, [])

    def test_result_key_prefers_requested_id_and_falls_back_to_file_id(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "metrics.csv"
            write_metrics(path, [
                csv_row("fleurs-ru/test/x", requested_id="fleurs/ru_ru/x"),
                csv_row("legacy"),
            ])
            records, runs = perf.summarize_runs([path])
            self.assertEqual(runs, 1)
            self.assertEqual(set(records), {"fleurs/ru_ru/x", "legacy"})
            current = {"records": {"legacy": records["legacy"]}, "aggregate": perf.aggregate_records({"legacy": records["legacy"]})}
            self.assertEqual(perf.compare_perf(dataset(legacy=record(rtf_norm=records["legacy"]["rtf_norm"])), current)[0], [])

    def test_collect_run_files_expands_rep_directories(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for rep in ("rep-01", "rep-02"):
                (root / rep).mkdir()
                write_metrics(root / rep / "metrics.csv", [csv_row(rep, perf_ms=1)])
            self.assertEqual([p.parent.name for p in perf.collect_run_files([root])], ["rep-01", "rep-02"])

    def test_calib_signature_rejects_mixed_dimensions(self):
        version, dim, profiles = perf._calib_signature({"a": record(), "b": {**record(), "calib_dim": 96}})
        self.assertEqual((version, dim, profiles), (1, None, {"release"}))


class BenchIdTest(unittest.TestCase):
    def test_check_with_explicit_bench_id_needs_no_machine_file(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            csv_path = root / "metrics.csv"
            write_metrics(csv_path, [csv_row("a")])
            records, _ = perf.summarize_runs([csv_path])
            fingerprint = perf.machine_fingerprint(root, "deadbeefcafe")
            baseline = {
                "schema": 1,
                "machines": {
                    fingerprint["machine_id"]: {
                        "bench_id": "deadbeefcafe", "calib_version": 1, "calib_dim": 448,
                        "calib_profile": "release", "suite": "perf",
                        "records": records, "aggregate": perf.aggregate_records(records),
                    }
                },
            }
            baseline_path = root / "baseline.json"
            baseline_path.write_text(json.dumps(baseline), encoding="utf-8")
            args = argparse.Namespace(run=[csv_path], baseline=baseline_path, root=root, bench_id="deadbeefcafe")
            with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(perf.check(args), 0)
                self.assertFalse((root / "machine-id").exists())
                baseline["machines"][fingerprint["machine_id"]]["records"]["a"]["engine"] = "whisper"
                baseline_path.write_text(json.dumps(baseline), encoding="utf-8")
                self.assertEqual(perf.check(args), 2)


class CapturePolicyTest(unittest.TestCase):
    def test_merge_keeps_other_machines_and_rejects_other_suite(self):
        baseline = {"schema": 1, "machines": {"other": {"suite": "perf", "x": 1}}}
        perf.merge_baseline(baseline, "mine", {"suite": "perf"}, "perf")
        self.assertEqual(baseline["machines"]["other"], {"suite": "perf", "x": 1})
        with self.assertRaises(ValueError):
            perf.merge_baseline(baseline, "mine", {"suite": "full"}, "full")

    def test_overwrite_cleans_only_rep_directories(self):
        with tempfile.TemporaryDirectory() as directory:
            out = Path(directory)
            (out / "rep-01").mkdir()
            (out / "rep-02").mkdir()
            (out / "keep.txt").write_text("x", encoding="utf-8")
            perf.clean_reps(out)
            self.assertFalse((out / "rep-01").exists())
            self.assertTrue((out / "keep.txt").is_file())

    def test_non_release_capture_is_rejected(self):
        perf.require_release({"a": {"calib_profile": "release"}})
        for bad in ({"a": {"calib_profile": "debug"}}, {"a": {}}):
            with self.assertRaises(ValueError):
                perf.require_release(bad)


class PerfSidecarReadTest(unittest.TestCase):
    def test_run_record_reads_perf_sidecar_and_computes_rtf_norm(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            audio = root / "fleurs/ru_ru/input.wav"
            audio.parent.mkdir(parents=True)
            audio.write_bytes(b"audio")
            transcript = audio.with_name("input.transcript.json")
            sidecar = audio.with_name("input.perf.json")
            out = root / "saved"
            out.mkdir()
            options = argparse.Namespace(
                engine=None, language=None, ctc=None, timeout=60, perf=True,
                collar=0.0, skip_overlap=False, ids="fleurs/ru_ru/input",
            )
            item = {"id": "legacy/test/input", "audio": str(audio), "duration": 10.0}

            def process(*args):
                self.assertEqual(args[3], {"MR_PERF": "1"})
                transcript.write_text('{"meta": {}, "utterances": []}', encoding="utf-8")
                sidecar.write_text(json.dumps({
                    "schema": 1, "total_ms": 5000.0, "audio_sec": 5.0, "other_ms": 7.0,
                    "peak_rss_kb": 123456, "input_channels": 2, "processed_channels": 1,
                    "engine": "gigaam", "ctc": True, "stages_ms": {"decode": 10.0, "asr": 4000.0},
                    "calib": {"version": 1, "ms": 50.0, "dim": 448, "profile": "release", "logical_cpus": 8},
                }), encoding="utf-8")
                return {
                    "stdout": json.dumps({"type": "done", "code": 0, "json": str(transcript)}),
                    "stderr": "", "exit_code": 0, "timed_out": False, "wall_sec": 5.0, "peak_rss_kb": None,
                }

            with patch("run_batch._run_process", side_effect=process), contextlib.redirect_stderr(io.StringIO()):
                row = _run_record(item, 1, 1, options, root, out, root / "app", None)
            expected = {
                "error": "", "perf_ms": 5000.0, "calib_ms": 50.0, "asr_ms": 4000.0,
                "input_channels": 2, "calib_dim": 448, "calib_profile": "release",
                "perf_engine": "gigaam", "perf_ctc": True, "processed_channels": 1,
                "audio_sec": 5.0, "file_id": "legacy/test/input", "requested_id": "fleurs/ru_ru/input",
            }
            self.assertEqual({k: row[k] for k in expected}, expected)
            self.assertIs(row["perf_ctc"], True)
            self.assertAlmostEqual(row["rtf_perf"], 1.0)
            self.assertAlmostEqual(row["rtf_norm"], 20.0)

    def test_stale_sidecar_is_ignored(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            transcript = root / "a.transcript.json"
            sidecar = root / "a.perf.json"
            transcript.write_text("{}", encoding="utf-8")
            sidecar.write_text("{}", encoding="utf-8")
            os.utime(sidecar, ns=(1, 1))
            self.assertEqual(_read_perf_sidecar(transcript), {})
            self.assertEqual(_read_perf_sidecar(root / "missing.transcript.json"), {})


class AbTest(unittest.TestCase):
    def _run_ab(self, root: Path, fake, warmup: int = 0) -> tuple[int, Path]:
        app_a, app_b, out = root / "old", root / "new", root / "ab"
        app_a.write_text("old", encoding="utf-8")
        app_b.write_text("new", encoding="utf-8")
        with patch("perf_ab._run_one", side_effect=fake), contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            code = perf_ab.main([
                "--a", str(app_a), "--b", str(app_b), "--suite", "perf",
                "--reps", "1", "--warmup", str(warmup), "--root", str(root), "--out", str(out),
            ])
        return code, out / "ab.json"

    def test_alternates_warmup_pairs_and_exits_on_regression(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            calls: list[tuple[str, str]] = []

            def fake(app, _manifest, _data_root, file_id, _run_out, _timeout):
                variant = "a" if app.name == "old" else "b"
                calls.append((variant, file_id))
                row = {
                    "rtf_norm": "1.0" if variant == "a" else "2.0", "perf_ms": "1000",
                    "perf_engine": "gigaam", "perf_ctc": "True", "calib_version": "1",
                    "calib_dim": "448", "calib_profile": "release", "error": "",
                    **{column: "100" for column in perf.STAGE_COLUMNS},
                }
                return row, {"commit": f"commit-{variant}", "engine": "gigaam"}

            code, report_path = self._run_ab(root, fake, warmup=1)
            self.assertEqual(code, 1)
            self.assertEqual([v for v, _ in calls[:2]], ["a", "b"])
            self.assertEqual([v for v, _ in calls[6:8]], ["b", "a"])
            report = json.loads(report_path.read_text(encoding="utf-8"))
            self.assertEqual((report["total"]["median"], report["total"]["n"], report["metric"]), (2.0, 3, "rtf_norm"))
            self.assertEqual((report["binaries"]["a"]["commit"], report["binaries"]["b"]["commit"], report["stages"]["asr_ms"]["n"]), ("commit-a", "commit-b", 3))
            self.assertTrue(all(item["reps"] == 1 for item in report["files"].values()))
            self.assertEqual(self._run_ab(root, fake, warmup=1)[0], 1)

    def test_old_binary_falls_back_to_wall_rtf(self):
        with tempfile.TemporaryDirectory() as directory:
            def fake(app, *_args):
                if app.name == "old":
                    return {"rtf": "0.5", "error": ""}, {"commit": "commit-a", "engine": "gigaam"}
                return {
                    "rtf": "1.0", "perf_ms": "1000", "rtf_norm": "1", "perf_engine": "gigaam",
                    "perf_ctc": "True", "calib_version": "1", "calib_dim": "448", "calib_profile": "release", "error": "",
                }, {"commit": "commit-b", "engine": "gigaam"}

            code, report_path = self._run_ab(Path(directory), fake)
            self.assertEqual(code, 1)
            report = json.loads(report_path.read_text(encoding="utf-8"))
            self.assertEqual((report["metric"], report["normalized"], report["stages_compared"], report["total"]["median"]), ("rtf", False, False, 2.0))

    def test_identity_mismatch_and_missing_identity_are_incomparable(self):
        for b_row in ({"perf_engine": "whisper"}, {"perf_engine": None}):
            with self.subTest(b_row=b_row), tempfile.TemporaryDirectory() as directory:
                def fake(app, *_args, patch_row=b_row):
                    row = {
                        "rtf_norm": "1", "perf_ms": "1000", "perf_engine": "gigaam", "perf_ctc": "True",
                        "calib_version": "1", "calib_dim": "448", "calib_profile": "release", "error": "",
                    }
                    if app.name == "new":
                        row.update(patch_row)
                    return row, {}

                self.assertEqual(self._run_ab(Path(directory), fake)[0], 2)


if __name__ == "__main__":
    unittest.main()
