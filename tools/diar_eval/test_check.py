import json
import os
import stat
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from check import _compare, _update
from metrics import write_json_atomic


def row(language: str, der: float, speakers_ref: int = 2, speakers_hyp: int | None = None) -> dict:
    hyp = speakers_ref if speakers_hyp is None else speakers_hyp
    return {
        "language": language,
        "speakers_ref": str(speakers_ref),
        "speakers_hyp": str(hyp),
        "WER": "0.1",
        "CER": "0.05",
        "DER": str(der),
        "SCA": "1.0",
        "cpWER": "0.1",
        "attribution": "1.0",
    }


class CheckTest(unittest.TestCase):
    def test_compare_cases(self):
        cases = [
            ("equal", {"a": row("ru", 0.3)}, {"a": row("ru", 0.3)}, False, 0, 0),
            ("ru_worse", {"a": row("ru", 0.3)}, {"a": row("ru", 0.31)}, False, 1, 1),
            ("ru_better", {"a": row("ru", 0.3)}, {"a": row("ru", 0.29)}, False, 0, 1),
            ("en_worse", {"a": row("en", 0.3)}, {"a": row("en", 0.31)}, False, 0, 1),
            ("ru_speakers", {"a": row("ru", 0.3, 2)}, {"a": row("ru", 0.3, 2, 1)}, False, 1, 1),
            ("missing", {"a": row("ru", 0.3)}, {}, False, 1, 0),
            ("extra_blocked", {}, {"a": row("ru", 0.3)}, False, 1, 0),
            ("extra_allowed", {}, {"a": row("ru", 0.3)}, True, 0, 0),
            ("null_baseline_is_unknown", {"a": {**row("ru", 0.3), "DER": ""}}, {"a": row("ru", 0.3)}, False, 0, 0),
            ("malformed_baseline_is_error", {"a": {**row("ru", 0.3), "DER": "bad"}}, {"a": row("ru", 0.3)}, False, 1, 0),
            ("bool_baseline_is_error", {"a": {**row("ru", 0.3), "DER": True}}, {"a": row("ru", 0.3)}, False, 1, 0),
            ("missing_actual_value", {"a": row("ru", 0.3)}, {"a": {**row("ru", 0.3), "DER": ""}}, False, 1, 0),
        ]
        for name, expected, actual, allow_extra, err_count, chg_count in cases:
            with self.subTest(name=name):
                errors, changes = _compare(expected, actual, allow_extra=allow_extra)
                self.assertEqual((len(errors), len(changes)), (err_count, chg_count))

    def test_update_writes_null_for_missing_metrics(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "baseline.json"
            baseline = {"suites": {}}
            actual = {
                "a": {
                    "language": "ru",
                    "dataset": "ds",
                    "subset": "x",
                    "speakers_ref": "2",
                    "speakers_hyp": "",
                    "WER": "0.1",
                    "CER": "0.1",
                    "DER": "nan",
                    "SCA": "",
                    "cpWER": "",
                    "attribution": "",
                }
            }
            _update(path, "small", actual, baseline)
            document = json.loads(path.read_text(encoding="utf-8"))
            self.assertIsNone(document["metrics"]["a"]["DER"])
            self.assertIsNone(document["metrics"]["a"]["speakers_hyp"])
            self.assertEqual(document["suites"]["small"]["records"]["a"]["WER"], 0.1)
            self.assertEqual(list(Path(tmp).iterdir()), [path])

    def test_write_json_atomic_cleans_up_and_preserves_mode(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "data.json"
            write_json_atomic(path, {"ok": True})
            if os.name != "nt":
                os.chmod(path, 0o640)
            with patch("metrics.os.replace", side_effect=OSError("boom")):
                with self.assertRaises(OSError):
                    write_json_atomic(path, {"ok": False})
            self.assertEqual(list(Path(tmp).iterdir()), [path])
            self.assertEqual(json.loads(path.read_text(encoding="utf-8")), {"ok": True})
            write_json_atomic(path, {"ok": 2})
            self.assertEqual(json.loads(path.read_text(encoding="utf-8")), {"ok": 2})
            if os.name != "nt":
                self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o640)


if __name__ == "__main__":
    unittest.main()
