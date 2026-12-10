import json
import unittest
from pathlib import Path

SUITES = Path(__file__).with_name("suites")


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
