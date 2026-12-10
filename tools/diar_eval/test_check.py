import unittest

from check import _compare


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
        ]
        for name, expected, actual, allow_extra, err_count, chg_count in cases:
            with self.subTest(name=name):
                errors, changes = _compare(expected, actual, allow_extra=allow_extra)
                self.assertEqual((len(errors), len(changes)), (err_count, chg_count))


if __name__ == "__main__":
    unittest.main()
