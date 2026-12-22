import csv
import json
import tempfile
import unittest
from pathlib import Path

from run_suite import _combine_run

SUITES = Path(__file__).with_name("suites")


class CombineRunTest(unittest.TestCase):
    def _write(self, out: Path, name: str, file_id: str) -> None:
        path = out / name
        path.mkdir(parents=True)
        (path / "metrics.csv").write_text(f"file_id,error\n{file_id},\n", encoding="utf-8")

    def test_only_successful_runs_are_combined(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp)
            self._write(out, "one", "a")
            self._write(out, "two", "b")
            suite = {"manifests": [{"name": "one"}, {"name": "two"}]}
            target = _combine_run(out, suite, [0, 1])
            with target.open(encoding="utf-8") as handle:
                rows = list(csv.DictReader(handle))
            self.assertEqual([row["file_id"] for row in rows], ["a"])
            with self.assertRaises(ValueError):
                _combine_run(out, suite, [1, 2])


class SuiteTest(unittest.TestCase):
    def test_small_full_and_perf_are_defined(self):
        suites = {}
        for name in ("small", "full", "perf"):
            suite = json.loads((SUITES / f"{name}.json").read_text(encoding="utf-8"))
            suites[name] = suite
            self.assertEqual(suite["name"], name)
            self.assertEqual(len({e["name"] for e in suite["manifests"]}), len(suite["manifests"]))
            self.assertTrue(all(e.get("path") for e in suite["manifests"]))
            self.assertTrue(all(e.get("ids") for e in suite["manifests"] if name == "perf"))
        self.assertLess(len(suites["small"]["manifests"]), len(suites["full"]["manifests"]))
        self.assertIn("asr-ru", {e["name"] for e in suites["full"]["manifests"]})


if __name__ == "__main__":
    unittest.main()
