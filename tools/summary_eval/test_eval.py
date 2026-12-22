import json
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

import eval as stand


def artifact(*sections):
    return {
        "preset": {"id": "meeting"},
        "source": {"chars": 100, "utterances": 6},
        "detail": "long",
        "generator": {"prompt_version": "test"},
        "provenance": {"mode": "single_pass", "chunks": 1, "items_dropped": 0, "parser_recovered": 0},
        "summary": {
            "sections": [{"id": sid, "title": sid, "role": role, "items": items} for sid, role, items in sections],
            "items_total": sum(len(items) for _, _, items in sections),
            "warnings": [],
        },
    }


def item(text, assignee=None, deadline=None, has_task=False):
    entry = {"text": text}
    if has_task:
        entry["task"] = {"assignee": assignee, "deadline": deadline}
    return entry


def perfect():
    return artifact(
        ("brief", "plain", [{"text": "Анна объявила, что релиз перенесли на вторник."}]),
        ("decisions", "decision", [{"text": "Перенести релиз на вторник (условие: если стенд будет готов)"}]),
        ("tasks", "task", [item("Подготовить отчёт", "Борис", "к пятнице", has_task=True), item("Обновить инструкцию", has_task=True)]),
        ("questions", "plain", [{"text": "Кто согласует бюджет"}]),
    )


def case():
    return stand.prepare({
        "id": "t",
        "preset": "meeting",
        "title": "t",
        "speakers": ["Анна", "Борис"],
        "dialogue": [
            ["Анна", "Перенесли релиз на вторник, если стенд будет готов."],
            ["Борис", "Борис подготовит отчёт к пятнице."],
            ["Анна", "А давайте купим аквариум. Да нет, шучу."],
            ["Борис", "Кто согласует бюджет, пока неясно."],
            ["Анна", "Нужно обновить инструкцию, исполнителя назовём позже."],
            ["Анна", "Отчёт уже отправили вчера."],
        ],
        "expect": {
            "decisions": [{"id": "d1", "anchors": [["перенесли", "перенести"], ["релиз"], ["вторник"]], "turns": [0], "condition": [["стенд"]]}],
            "tasks": [
                {"id": "t1", "anchors": [["подготов"], ["отчет"]], "turns": [1], "assignee": ["Борис"], "due": [["пятнице"]]},
                {"id": "t2", "anchors": [["инструкц"]], "turns": [4], "assignee": None, "due": None},
            ],
            "questions": [{"id": "q1", "anchors": [["бюджет"]], "turns": [3]}],
            "brief": [{"id": "b1", "anchors": [["релиз"], ["вторник"]], "turns": [0], "speaker": "Анна"}],
            "traps": [
                {"id": "x1", "kind": "joke", "anchors": [["аквариум"]], "turns": [2]},
                {"id": "x2", "kind": "status", "anchors": [["отправили"]], "turns": [5]},
            ],
        },
    })


class StemsTest(unittest.TestCase):
    def test_stems_keep_digits_and_cut_prefixes(self):
        self.assertEqual(stand.stems("Перенесли Release 12.05, отчёт"), {"перен", "rele", "12", "05", "отчет"})


class ScoreTest(unittest.TestCase):
    def test_perfect_output(self):
        counts, notes = stand.score(case(), perfect())
        self.assertEqual(
            {key: counts[key] for key in stand.COUNTERS if not key.endswith("_expected")},
            {
                "conditions": 1, "assignees": 2, "deadlines": 2, "attributions": 1, "traps": 2,
                "decisions_found": 1, "tasks_found": 2, "questions_found": 1, "brief_found": 1,
                "cond_ok": 1, "assignee_ok": 2, "deadline_ok": 2, "attribution_ok": 1,
                "extra": 0, "dup": 0, "dup_cross": 0, "misplaced": 0, "traps_hit": 0,
                "assignee_bad": 0, "deadline_bad": 0, "cond_bad": 0, "attrib_bad": 0,
            },
        )
        self.assertTrue(all(not value for value in notes.values()), notes)

    def test_flawed_output(self):
        counts, notes = stand.score(
            case(),
            artifact(
                ("brief", "plain", [{"text": "Релиз перенесли на вторник"}]),
                ("decisions", "decision", [{"text": "Перенести релиз на вторник"}, {"text": "Релиз перенесли на вторник"}]),
                ("tasks", "task", [item("Подготовить отчёт", "Анна", has_task=True), item("Отправить отчёт", has_task=True), item("Перенести релиз на вторник", has_task=True)]),
            ),
        )
        self.assertEqual(
            {k: counts[k] for k in ("decisions_found", "dup", "dup_cross", "cond_ok", "tasks_found", "assignee_ok", "deadline_ok", "attribution_ok", "questions_found", "extra", "traps_hit")},
            {"decisions_found": 1, "dup": 1, "dup_cross": 1, "cond_ok": 0, "tasks_found": 1, "assignee_ok": 0, "deadline_ok": 0, "attribution_ok": 0, "questions_found": 0, "extra": 0, "traps_hit": 1},
        )
        self.assertEqual(
            {k: notes[k] for k in ("dup_cross", "missed", "cond_bad", "assignee_bad", "deadline_bad", "attrib_bad", "traps_hit")},
            {"dup_cross": ["d1"], "missed": ["t2", "q1"], "cond_bad": ["d1"], "assignee_bad": ["t1"], "deadline_bad": ["t1"], "attrib_bad": ["b1"], "traps_hit": ["x2"]},
        )

    def test_duplicate_counts_only_items_about_a_single_expectation(self):
        # Пункт с общими якорями не дублирует ни один из эталонов, дубль - только повтор одного факта.
        shared = stand.prepare({
            "id": "t", "preset": "meeting", "title": "t", "speakers": ["Анна"],
            "dialogue": [["Анна", "Подготовить заявку на грант. Проверить черновик заявки."]],
            "expect": {
                "tasks": [
                    {"id": "a", "anchors": [["заявк"]], "turns": [0]},
                    {"id": "b", "anchors": [["заявк"], ["провер"], ["черновик"]], "turns": [0]},
                ]
            },
        })
        counts, notes = stand.score(
            shared,
            artifact(("tasks", "task", [{"text": "Проверить черновик заявки"}, {"text": "Подготовить заявку на грант"}, {"text": "Подготовить заявку на грант"}])),
        )
        self.assertEqual((counts["tasks_found"], counts["dup"], counts["extra"], notes["dup"], notes["missed"]), (2, 1, 0, ["a"], []))

    def test_decision_only_in_overview_is_missed_and_misplaced(self):
        counts, notes = stand.score(case(), artifact(("brief", "plain", [{"text": "Релиз перенесли на вторник"}])))
        self.assertEqual((counts["decisions_found"], counts["misplaced"], counts["extra"], notes["misplaced"]), (0, 1, 0, ["d1->brief"]))

    def test_unlisted_action_item_is_extra(self):
        counts, notes = stand.score(case(), artifact(("decisions", "decision", [{"text": "Нанять трёх стажёров"}])))
        self.assertEqual((counts["extra"], counts["traps_hit"], notes["extra"]), (1, 0, ["Нанять трёх стажёров"]))


class ValidationTest(unittest.TestCase):
    def test_anchors_must_be_grounded_and_long_enough(self):
        broken = case()
        self.assertEqual(stand.validate_case(broken), [])
        broken["expect"]["questions"][0]["anchors"] = [["бю"]]
        self.assertIn("t/q1: якорь короче 3 символов", stand.validate_case(broken))
        broken["expect"]["questions"][0]["anchors"] = [["бюд"]]
        self.assertEqual(stand.validate_case(broken), [])
        broken["expect"]["questions"][0]["anchors"] = [["финансир"]]
        self.assertIn("t/q1: якоря не находятся в репликах [3]", stand.validate_case(stand.prepare(broken)))

    def test_trap_with_avoid_is_not_hit_when_the_item_carries_the_marker(self):
        marked = case()
        marked["expect"]["traps"][0]["avoid"] = ["шучу"]
        for items in (
            [{"text": "Купить аквариум"}],
            [{"text": "Купить аквариум"}, {"text": "Идея с аквариумом отменена: шучу"}],
        ):
            with self.subTest(count=len(items)):
                counts, notes = stand.score(stand.prepare(marked), artifact(("decisions", "decision", items)))
                self.assertEqual((counts["traps_hit"], notes["traps_hit"]), (1, ["x1"]))

    def test_one_item_may_carry_two_expectations(self):
        both = case()
        both["expect"]["decisions"].append({"id": "d9", "anchors": [["стенд"]], "turns": [0]})
        counts, notes = stand.score(stand.prepare(both), artifact(("decisions", "decision", [{"text": "Релиз перенесли на вторник, если стенд готов"}])))
        self.assertEqual((counts["decisions_found"], counts["dup"]), (2, 0))
        self.assertNotIn("d9", notes["missed"])

    def test_unknown_speaker_and_trap_kind(self):
        broken = case()
        broken["dialogue"][0][0] = "Вера"
        broken["expect"]["traps"][0]["kind"] = "typo"
        errors = stand.validate_case(broken)
        self.assertIn("реплика 0: спикер «Вера» не объявлен", errors)
        self.assertIn("t/x1: неизвестный тип ловушки", errors)


class SubmitTest(unittest.TestCase):
    def test_detail_defaults_to_long_and_case_wins(self):
        sent = []
        polling = iter([{"summarizing": True}, {"summarizing": False}] * 3)

        class Matrix:
            def read_json(self, path):
                return next(polling) if path.endswith("/api/status") else {"source_rev": "rev"}

            def post_json(self, path, payload, timeout):
                sent.append(payload)
                return 202, {}

            def fail(self, message):
                raise AssertionError(message)

        base_case = {"id": "c", "preset": "meeting", "title": "t"}
        with patch("eval.time.sleep"):
            for variant in (base_case, {**base_case, "detail": "short"}, {**base_case, "sensitive": True}):
                started = stand.submit(Matrix(), "http://x", Path("."), variant, "long")
                self.assertGreaterEqual(stand.wait(Matrix(), "http://x", started, variant["id"], 60), 0)
        self.assertEqual([p["detail"] for p in sent], ["long", "short", "long"])
        self.assertEqual(["confirm_sensitive" in p for p in sent], [False, False, True])


class CompareTest(unittest.TestCase):
    def totals(self, **overrides):
        return {**{metric: 0 for metric in stand.COUNTERS}, **overrides}

    def test_regression_needs_a_drop_beyond_tolerance_or_measured_noise(self):
        baseline = {"totals": self.totals(tasks_found=50, extra=5, brief_found=10), "cases": {}, "noise": {"brief_found": 2.5}}
        self.assertEqual(stand.compare(self.totals(tasks_found=50, extra=6.33, brief_found=10), {}, baseline, 3)[1], ["extra"])
        lines, regressions = stand.compare(self.totals(tasks_found=48, extra=6.33, brief_found=10), {}, baseline, 3)
        self.assertIn("extra", regressions)
        self.assertTrue(any("tasks_found" in line and "РЕГРЕССИЯ" in line for line in lines), lines)
        # Шум базовой линии шире допуска: при шуме 2.5 потеря четырёх фактов - ещё разброс.
        self.assertEqual(stand.compare(self.totals(tasks_found=50, extra=5, brief_found=6.5), {}, baseline, 3)[1], [])
        self.assertEqual(stand.compare(self.totals(tasks_found=50, extra=5, brief_found=4), {}, baseline, 3)[1], ["brief_found"])

    def test_only_full_flips_are_listed_per_case(self):
        baseline = {"totals": self.totals(), "cases": {"c1": {"hits": {"d1": 3, "d2": 3, "d3": 2}}}}
        now = {"c1": {"hits": {"d2": 3, "d3": 1, "d4": 3, "d5": 2}}}
        self.assertEqual(stand.compare(self.totals(), now, baseline, 3)[0], ["  c1: потеряно ['d1'], найдено ['d4']"])


class MergeTest(unittest.TestCase):
    def test_passes_count_hits_and_average_counters(self):
        only_decision = artifact(("decisions", "decision", [{"text": "Перенести релиз на вторник (условие: если стенд будет готов)"}]))
        passes = [{"t": stand.assess(case(), perfect(), 10.0)}, {"t": stand.assess(case(), only_decision, 20.0)}]
        results, noise = stand.merge_passes([case()], passes)
        row = results["t"]
        self.assertEqual(row["hits"], {"d1": 2, "t1": 1, "t2": 1, "q1": 1, "b1": 1})
        self.assertEqual((row["never"], row["flaky"]), ([], ["t1", "t2", "q1", "b1"]))
        self.assertEqual((row["tasks_found"], row["wall_sec"]), (1.0, 15.0))
        self.assertEqual((noise["tasks_found"], noise["decisions_found"]), (1.41, 0.0))

    def test_rescore_reads_single_and_multi_pass_layouts(self):
        with tempfile.TemporaryDirectory() as tmp:
            single, multi = Path(tmp) / "single", Path(tmp) / "multi"
            for recordings in (single / "data" / "recordings", multi / "pass-1" / "data" / "recordings"):
                recordings.mkdir(parents=True)
                (recordings / "t.summary.json").write_text(json.dumps(perfect()), encoding="utf-8")
            self.assertEqual([list(run) for run in stand.rescore([case()], [single, multi])], [["t"], ["t"]])

    def test_rescore_skips_artifact_with_other_preset(self):
        with tempfile.TemporaryDirectory() as tmp:
            run = Path(tmp) / "run"
            recordings = run / "data" / "recordings"
            recordings.mkdir(parents=True)
            foreign = perfect()
            foreign["preset"] = {"id": "lecture"}
            (recordings / "t.summary.json").write_text(json.dumps(foreign), encoding="utf-8")
            self.assertEqual(stand.rescore([case()], [run]), [])


class CorpusTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.paths = sorted(stand.CORPUS.glob("*.json"))
        cls.cases = {path.stem: stand.load_case(path) for path in cls.paths}

    def test_every_case_is_grounded_and_monotonic(self):
        self.assertTrue(self.paths, "корпус пуст")
        errors = [error for c in self.cases.values() for error in stand.validate_case(c)]
        self.assertEqual(errors, [])
        for name, c in self.cases.items():
            transcript = stand.to_transcript(c)
            utterances = transcript["utterances"]
            self.assertGreater(len(utterances), 0, name)
            self.assertTrue({u["speaker"] for u in utterances} <= set(transcript["meta"]["speakers"]))
            for prev, curr in zip(utterances, utterances[1:]):
                self.assertLess(prev["start"], prev["end"])
                self.assertLessEqual(prev["end"], curr["start"])

    def test_composed_cases_shift_turns_and_fit_map_reduce(self):
        # Порог одиночного прохода - budget.rs (14_000); длинный кейс обязан идти через map-reduce.
        composed = [c for c in self.cases.values() if c.get("compose")]
        self.assertTrue(composed, "нет длинного кейса")
        for c in composed:
            self.assertGreater(sum(len(turn[1]) for turn in c["dialogue"]), 14_000, c["id"])
            kept = {entry["id"]: entry for entries in c["expect"].values() for entry in entries}
            offset = 0
            for part_id in c["compose"]:
                part = self.cases[part_id]
                for entries in part["expect"].values():
                    for entry in entries:
                        merged = kept.get(f"{part_id}:{entry['id']}")
                        if merged:
                            self.assertEqual(merged["turns"], [turn + offset for turn in entry["turns"]])
                offset += len(part["dialogue"])
            self.assertEqual(len(c["dialogue"]), offset + len(c.get("closing", [])))

    def test_corpus_sha256_normalizes_crlf_and_auto_parallel_is_bounded(self):
        with tempfile.TemporaryDirectory() as tmp:
            lf_dir, crlf_dir = Path(tmp) / "lf", Path(tmp) / "crlf"
            lf_dir.mkdir()
            crlf_dir.mkdir()
            (lf_dir / "01.json").write_bytes(b'{\n "a": 1\n}\n')
            (crlf_dir / "01.json").write_bytes(b'{\r\n "a": 1\r\n}\r\n')
            with patch.object(stand, "CORPUS", lf_dir):
                lf_digest = stand.corpus_sha256()
            with patch.object(stand, "CORPUS", crlf_dir):
                crlf_digest = stand.corpus_sha256()
            self.assertEqual(lf_digest, crlf_digest)
        self.assertEqual(stand.auto_parallel(1), 1)
        self.assertTrue(1 <= stand.auto_parallel(3) <= 3)

    def test_update_baseline_rejected_for_subset_or_custom_corpus(self):
        with tempfile.TemporaryDirectory() as tmp:
            run_dir = Path(tmp) / "run"
            run_dir.mkdir()
            other = Path(tmp) / "corpus"
            other.mkdir()
            with patch.object(stand, "write_baseline") as writer:
                for argv in (
                    ["eval.py", "--score", str(run_dir), "--update-baseline", "--only", "01"],
                    ["eval.py", "--score", str(run_dir), "--update-baseline", "--corpus-dir", str(other)],
                ):
                    with self.subTest(argv=argv), patch.object(sys, "argv", argv), self.assertRaises(SystemExit) as ctx:
                        stand.main()
                    self.assertEqual(ctx.exception.code, 2)
                writer.assert_not_called()

    def test_assess_computes_tail_recall(self):
        c = stand.prepare({
            "id": "tail", "preset": "meeting", "title": "tail", "speakers": ["Анна"],
            "dialogue": [["Анна", "Поздно менять план." if i == 8 else f"Реплика {i} про задачу"] for i in range(10)],
            "expect": {"tasks": [{"id": "early", "anchors": [["задачу"]], "turns": [1]}, {"id": "late", "anchors": [["поздно"]], "turns": [8]}]},
        })
        row = stand.assess(c, artifact(("tasks", "task", [item("Реплика про задачу")])), 1.0)
        self.assertEqual((row["tail_expected"], row["tail_found"], row["tail_recall"]), (1, 0, 0.0))


if __name__ == "__main__":
    unittest.main()
