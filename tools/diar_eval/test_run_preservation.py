import argparse
import contextlib
import hashlib
import io
import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from run_batch import _DevLogIndex, _run_process, _run_record, _save_dev_run, run_batch


def _write_dev_run(runs: Path, name: str, audio: Path, audio_bytes: bytes = b"audio") -> tuple[Path, Path]:
    run_dir = runs / name
    run_dir.mkdir(parents=True, exist_ok=True)
    doc = {"input": {"file": str(audio), "sha256": hashlib.sha256(audio_bytes).hexdigest()}}
    manifest = run_dir / "manifest.json"
    manifest.write_text(json.dumps(doc), encoding="utf-8")
    return run_dir, manifest


class RunPreservationTest(unittest.TestCase):
    def test_scoring_uses_exact_saved_inputs_and_reports_snapshot_failures(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            audio = root / "input.wav"
            audio.write_bytes(b"audio")
            transcript = root / "input.transcript.json"
            original = (json.dumps({"utterances": [{"speaker": "A", "start": 0, "end": 1, "text": "альфа"}]}, ensure_ascii=False, indent=3) + "\n").encode()
            reference = root / "reference.json"
            reference.write_bytes(original)
            options = argparse.Namespace(engine=None, language=None, ctc=None, timeout=60)
            record = {"id": "sample", "audio": str(audio), "duration": 1, "ref_text": str(reference)}
            out = root / "saved"
            out.mkdir()

            def process(*_args):
                transcript.write_bytes(original)
                return {
                    "stdout": json.dumps({"type": "done", "code": 0, "json": str(transcript)}),
                    "stderr": "", "exit_code": 0, "timed_out": False, "wall_sec": 1.0, "peak_rss_kb": None,
                }

            with patch.multiple(
                "run_batch",
                _run_process=process,
                wer_details=lambda *_a: {"wer": 0, "ref_words": 1, "errors": 0},
                cer_details=lambda *_a: {"cer": 0, "ref_chars": 5, "errors": 0},
                cpwer=lambda *_a: {"cpwer": 0, "version": "speaker-stream-v2", "ref_words": 1, "errors": 0},
            ), contextlib.redirect_stderr(io.StringIO()):
                row = _run_record(record, 1, 1, options, root, out, root / "app", None)
                self.assertEqual(row["error"], "")
                self.assertTrue(Path(row["transcript_snapshot"]).is_absolute())
                self.assertTrue(Path(row["reference_snapshot"]).is_absolute())
                transcript.write_bytes(b"replaced")
                reference.write_bytes(b"replaced")
                self.assertEqual(Path(row["transcript_snapshot"]).read_bytes(), original)
                self.assertEqual(Path(row["reference_snapshot"]).read_bytes(), original)

                (out / "transcripts" / "sample.json").unlink()
                (out / "transcripts" / "sample.json").mkdir()
                failed = _run_record(record, 1, 1, options, root, out, root / "app", None)
                self.assertTrue(failed["error"])
                self.assertNotIn("transcript_snapshot", failed)

    def test_overwritten_reference_text_is_read_before_run_and_restored(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            audio = root / "input.wav"
            audio.write_bytes(b"audio")
            reference = root / "input.txt"
            original = "альфа бета".encode("utf-8")
            reference.write_bytes(original)
            transcript = root / "input.transcript.json"
            hypothesis = json.dumps(
                {"utterances": [{"speaker": "A", "start": 0, "end": 1, "text": "альфа бета"}]},
                ensure_ascii=False,
            ).encode("utf-8")
            options = argparse.Namespace(engine=None, language=None, ctc=None, timeout=60)
            record = {
                "id": "sample",
                "audio": "input.wav",
                "duration": 1,
                "ref_text": "input.txt",
            }

            def process(*_args):
                reference.write_bytes("[00:00:01] Собеседник: чужая гипотеза\n".encode("utf-8"))
                transcript.write_bytes(hypothesis)
                return {
                    "stdout": json.dumps({"type": "done", "code": 0, "json": str(transcript)}),
                    "stderr": "", "exit_code": 0, "timed_out": False, "wall_sec": 1.0, "peak_rss_kb": None,
                }

            seen: dict[str, str] = {}

            def wer(ref, hyp):
                seen["ref"] = ref
                return {"wer": 0.0, "ref_words": 2, "errors": 0}

            with patch.multiple(
                "run_batch",
                _run_process=process,
                wer_details=wer,
                cer_details=lambda *_a: {"cer": 0.0, "ref_chars": 10, "errors": 0},
                cpwer=lambda *_a: {"cpwer": 0.0, "version": "speaker-stream-v2", "ref_words": 2, "errors": 0},
            ), contextlib.redirect_stderr(io.StringIO()):
                row = _run_record(record, 1, 1, options, root, root / "saved", root / "app", None)
                self.assertEqual(row["error"], "")
                self.assertEqual(Path(row["reference_snapshot"]).read_bytes(), original)
            self.assertEqual(reference.read_bytes(), original)
            self.assertEqual(seen["ref"], "альфа бета")

    def test_launch_failure_also_reports_unrestored_reference(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "input.wav").write_bytes(b"audio")
            (root / "input.txt").write_bytes("альфа бета".encode("utf-8"))
            options = argparse.Namespace(engine=None, language=None, ctc=None, timeout=60)
            record = {
                "id": "sample",
                "audio": "input.wav",
                "duration": 1,
                "ref_text": "input.txt",
            }

            def failed_launch(*_args):
                raise OSError("app not found")

            with patch.multiple(
                "run_batch",
                _run_process=failed_launch,
                _restore_file=lambda *_a: False,
            ), contextlib.redirect_stderr(io.StringIO()):
                row = _run_record(record, 1, 1, options, root, root / "saved", root / "app", None)
            self.assertIn("не удалось запустить приложение", row["error"])
            self.assertIn("эталон не восстановлен", row["error"])

    def test_saved_artifacts_require_a_unique_new_matching_input(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            audio = root / "input.wav"
            audio.write_bytes(b"audio")
            runs = root / "runs"
            _, first = _write_dev_run(runs, "first", audio)
            with self.assertRaises(ValueError):
                _save_dev_run(runs, {first}, audio, root / "saved")
            _write_dev_run(runs, "second", audio)
            saved = _save_dev_run(runs, {first}, audio, root / "saved")
            self.assertEqual(json.loads((saved / "manifest.json").read_text())["input"]["file"], str(audio))
            with self.assertRaises(ValueError):
                _save_dev_run(runs, set(), audio, root / "ambiguous")

    def test_save_dev_run_reuses_existing_target_directory(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            audio = root / "input.wav"
            audio.write_bytes(b"audio")
            runs = root / "runs"
            run_dir, _ = _write_dev_run(runs, "run", audio)
            dest = root / "saved"
            first = _save_dev_run(runs, set(), audio, dest)
            (run_dir / "extra.json").write_text("{}", encoding="utf-8")
            second = _save_dev_run(runs, set(), audio, dest)
            self.assertEqual(first, second)
            self.assertTrue((second / "manifest.json").is_file())
            self.assertTrue((second / "extra.json").is_file())

    def test_dev_log_index_survives_new_logs(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            audio = root / "input.wav"
            audio.write_bytes(b"audio")
            runs = root / "runs"
            _write_dev_run(runs, "run-a", audio)
            dev = root / "dev"
            dev.mkdir()
            (dev / "dev-1.log").write_text("start run=run-a stage=run\n", encoding="utf-8")
            index = _DevLogIndex(runs)
            saved = _save_dev_run(runs, set(), audio, root / "saved", index)
            self.assertTrue((saved / "events-0.log").is_file())
            (dev / "dev-2.log").write_text('{"run": "run-a"}\n', encoding="utf-8")
            saved = _save_dev_run(runs, set(), audio, root / "saved-2", index)
            self.assertEqual(
                sorted(path.name for path in saved.glob("events-*.log")),
                ["events-0.log", "events-1.log"],
            )

    def test_interrupt_terminates_child_in_its_own_session(self):
        class FakeProcess:
            def __init__(self):
                self.terminated = False
                self.returncode = None

            def communicate(self, timeout=None):
                if not self.terminated:
                    raise KeyboardInterrupt
                self.returncode = -9
                return "", ""

            def poll(self):
                return self.returncode

        process = FakeProcess()
        with patch("run_batch.subprocess.Popen", return_value=process), patch(
            "run_batch._terminate",
            lambda target: setattr(target, "terminated", True),
        ):
            with self.assertRaises(KeyboardInterrupt):
                _run_process(["app"], 10.0, None)
        self.assertTrue(process.terminated)

    def test_existing_metrics_are_rejected_before_any_output_is_replaced(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            manifest = root / "input.json"
            manifest.write_text('{"records": []}', encoding="utf-8")
            output = root / "saved"
            output.mkdir()
            (output / "metrics.csv").write_bytes(b"saved-baseline\n")
            (output / "manifest.json").write_bytes(b"saved-provenance\n")
            options = argparse.Namespace(
                manifest=manifest, out=output, dataset=None, limit=None, timeout=60, data_root=None,
            )
            with self.assertRaises(FileExistsError):
                run_batch(options)
            self.assertEqual((output / "metrics.csv").read_bytes(), b"saved-baseline\n")
            self.assertEqual((output / "manifest.json").read_bytes(), b"saved-provenance\n")


if __name__ == "__main__":
    unittest.main()
