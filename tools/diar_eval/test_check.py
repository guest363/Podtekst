import json
import tempfile
import unittest
from pathlib import Path

from check import _compare, _update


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


if __name__ == "__main__":
    unittest.main()
