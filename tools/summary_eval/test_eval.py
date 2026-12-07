import json
import tempfile
import unittest
from collections import Counter
from pathlib import Path

import eval as stand


def artifact(*sections):
    return {
        "source": {"chars": 100, "utterances": 6},
        "detail": "long",
        "generator": {"prompt_version": "test"},
        "provenance": {"mode": "single_pass", "chunks": 1, "items_dropped": 0, "parser_recovered": 0},
        "summary": {
            "sections": [
                {"id": section_id, "title": section_id, "role": role, "items": items}
                for section_id, role, items in sections
            ],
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
        (
            "tasks",
            "task",
            [
                item("Подготовить отчёт", "Борис", "к пятнице", has_task=True),
                item("Обновить инструкцию", has_task=True),
            ],
        ),
        ("questions", "plain", [{"text": "Кто согласует бюджет"}]),
    )


def case():
    return stand.prepare(
        {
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
                "decisions": [
                    {
                        "id": "d1",
                        "anchors": [["перенесли", "перенести"], ["релиз"], ["вторник"]],
                        "turns": [0],
                        "condition": [["стенд"]],
                    }
                ],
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
        }
    )


class StemsTest(unittest.TestCase):
    def test_stems_keep_digits_and_cut_prefixes(self):
        self.assertEqual(stand.stems("Перенесли Release 12.05, отчёт"), {"перен", "rele", "12", "05", "отчет"})


class ScoreTest(unittest.TestCase):
    def test_case_fixture_itself_is_grounded(self):
        self.assertEqual(stand.validate_case(case()), [])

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
                (
                    "decisions",
                    "decision",
                    [{"text": "Перенести релиз на вторник"}, {"text": "Релиз перенесли на вторник"}],
                ),
                (
                    "tasks",
                    "task",
                    [
                        item("Подготовить отчёт", "Анна", has_task=True),
                        item("Отправить отчёт", has_task=True),
                        item("Перенести релиз на вторник", has_task=True),
                    ],
                ),
            ),
        )
        self.assertEqual(
            {key: counts[key] for key in ("decisions_found", "dup", "dup_cross", "cond_ok", "tasks_found")},
            {"decisions_found": 1, "dup": 1, "dup_cross": 1, "cond_ok": 0, "tasks_found": 1},
        )
        self.assertEqual(
            [counts[key] for key in ("assignee_ok", "deadline_ok", "attribution_ok", "questions_found")],
            [0, 0, 0, 0],
        )
        self.assertEqual((counts["extra"], counts["traps_hit"]), (0, 1))
        self.assertEqual(notes["dup_cross"], ["d1"])
        self.assertEqual(notes["missed"], ["t2", "q1"])
        self.assertEqual(notes["cond_bad"], ["d1"])
        self.assertEqual(notes["assignee_bad"], ["t1"])
        self.assertEqual(notes["deadline_bad"], ["t1"])
        self.assertEqual(notes["attrib_bad"], ["b1"])
        self.assertEqual(notes["traps_hit"], ["x2"])

    def test_duplicate_counts_only_items_about_a_single_expectation(self):
        # Пункт с общими якорями не дублирует ни один из эталонов, дубль - только повтор одного факта.
        shared = stand.prepare(
            {
                "id": "t",
                "preset": "meeting",
                "title": "t",
                "speakers": ["Анна"],
                "dialogue": [["Анна", "Подготовить заявку на грант. Проверить черновик заявки."]],
                "expect": {
                    "tasks": [
                        {"id": "a", "anchors": [["заявк"]], "turns": [0]},
                        {"id": "b", "anchors": [["заявк"], ["провер"], ["черновик"]], "turns": [0]},
                    ]
                },
            }
        )
        counts, notes = stand.score(
            shared,
            artifact(
                (
                    "tasks",
                    "task",
                    [
                        {"text": "Проверить черновик заявки"},
                        {"text": "Подготовить заявку на грант"},
                        {"text": "Подготовить заявку на грант"},
                    ],
                )
            ),
        )
        self.assertEqual((counts["tasks_found"], counts["dup"], counts["extra"]), (2, 1, 0))
        self.assertEqual(notes["dup"], ["a"])
        self.assertEqual(notes["missed"], [])

    def test_decision_only_in_overview_is_missed_and_misplaced(self):
        counts, notes = stand.score(case(), artifact(("brief", "plain", [{"text": "Релиз перенесли на вторник"}])))
        self.assertEqual((counts["decisions_found"], counts["misplaced"], counts["extra"]), (0, 1, 0))
        self.assertEqual(notes["misplaced"], ["d1->brief"])

    def test_unlisted_action_item_is_extra(self):
        counts, notes = stand.score(
            case(), artifact(("decisions", "decision", [{"text": "Нанять трёх стажёров"}]))
        )
        self.assertEqual((counts["extra"], counts["traps_hit"]), (1, 0))
        self.assertEqual(notes["extra"], ["Нанять трёх стажёров"])


class ValidationTest(unittest.TestCase):
    def test_anchors_must_be_grounded_and_long_enough(self):
        broken = case()
        broken["expect"]["questions"][0]["anchors"] = [["бю"]]
        self.assertIn("t/q1: якорь короче 3 символов", stand.validate_case(broken))
        broken["expect"]["questions"][0]["anchors"] = [["бюд"]]
        self.assertEqual(stand.validate_case(broken), [])
        broken["expect"]["questions"][0]["anchors"] = [["финансир"]]
        self.assertIn("t/q1: якоря не находятся в репликах [3]", stand.validate_case(stand.prepare(broken)))

    def test_trap_with_avoid_is_not_hit_when_the_item_carries_the_marker(self):
        marked = case()
        marked["expect"]["traps"][0]["avoid"] = ["шучу"]
        counts, notes = stand.score(
            stand.prepare(marked),
            artifact(("decisions", "decision", [{"text": "Купить аквариум"}])),
        )
        self.assertEqual((counts["traps_hit"], notes["traps_hit"]), (1, ["x1"]))
        counts, notes = stand.score(
            stand.prepare(marked),
            artifact(
                (
                    "decisions",
                    "decision",
                    [{"text": "Купить аквариум"}, {"text": "Идея с аквариумом отменена: шучу"}],
                )
            ),
        )
        self.assertEqual((counts["traps_hit"], notes["traps_hit"]), (1, ["x1"]))

    def test_one_item_may_carry_two_expectations(self):
        both = case()
        both["expect"]["decisions"].append({"id": "d9", "anchors": [["стенд"]], "turns": [0]})
        counts, notes = stand.score(
            stand.prepare(both),
            artifact(("decisions", "decision", [{"text": "Релиз перенесли на вторник, если стенд готов"}])),
        )
        self.assertEqual((counts["decisions_found"], counts["dup"]), (2, 0))
        self.assertNotIn("d9", notes["missed"])

    def test_unknown_speaker_and_trap_kind(self):
        broken = case()
        broken["dialogue"][0][0] = "Вера"
        broken["expect"]["traps"][0]["kind"] = "typo"
        self.assertIn("реплика 0: спикер «Вера» не объявлен", stand.validate_case(broken))
        self.assertIn("t/x1: неизвестный тип ловушки", stand.validate_case(broken))


class TotalsTest(unittest.TestCase):
    def test_totals_print_rates_against_expected_counts(self):
        totals = Counter()
        totals.update(stand.score(case(), artifact())[0])
        stand.print_totals(totals)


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

        case = {"id": "c", "preset": "meeting", "title": "t"}
        for variant in (case, {**case, "detail": "short"}, {**case, "sensitive": True}):
            started = stand.submit(Matrix(), "http://x", Path("."), variant, "long")
            self.assertGreaterEqual(stand.wait(Matrix(), "http://x", started, variant["id"], 60), 0)
        self.assertEqual([payload["detail"] for payload in sent], ["long", "short", "long"])
        self.assertEqual(["confirm_sensitive" in payload for payload in sent], [False, False, True])


class CompareTest(unittest.TestCase):
    def totals(self, **overrides):
        values = {metric: 0 for metric in stand.COUNTERS}
        values.update(overrides)
        return values

    def test_regression_needs_a_drop_beyond_tolerance_or_measured_noise(self):
        baseline = {
            "totals": self.totals(tasks_found=50, extra=5, brief_found=10),
            "cases": {},
            "noise": {"brief_found": 2.5},
        }
        now = self.totals(tasks_found=50, extra=6.33, brief_found=10)
        _, regressions = stand.compare(now, {}, baseline, 3)
        self.assertEqual(regressions, ["extra"])
        now = self.totals(tasks_found=48, extra=6.33, brief_found=10)
        lines, regressions = stand.compare(now, {}, baseline, 3)
        self.assertIn("extra", regressions)
        self.assertTrue(any("tasks_found" in line and "РЕГРЕССИЯ" in line for line in lines), lines)
        # Шум базовой линии шире допуса: при шуме 2.5 потеря четырёх фактов - ещё разброс.
        now = self.totals(tasks_found=50, extra=5, brief_found=6.5)
        _, regressions = stand.compare(now, {}, baseline, 3)
        self.assertEqual(regressions, [])
        now = self.totals(tasks_found=50, extra=5, brief_found=4)
        _, regressions = stand.compare(now, {}, baseline, 3)
        self.assertEqual(regressions, ["brief_found"])

    def test_only_full_flips_are_listed_per_case(self):
        baseline = {"totals": self.totals(), "cases": {"c1": {"hits": {"d1": 3, "d2": 3, "d3": 2}}}}
        now = {"c1": {"hits": {"d2": 3, "d3": 1, "d4": 3, "d5": 2}}}
        lines, _ = stand.compare(self.totals(), now, baseline, 3)
        self.assertEqual(lines, ["  c1: потеряно ['d1'], найдено ['d4']"])


class MergeTest(unittest.TestCase):
    def test_passes_count_hits_and_average_counters(self):
        only_decision = artifact(
            ("decisions", "decision", [{"text": "Перенести релиз на вторник (условие: если стенд будет готов)"}])
        )
        passes = [
            {"t": stand.assess(case(), perfect(), 10.0)},
            {"t": stand.assess(case(), only_decision, 20.0)},
        ]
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
                name = case()["id"]
                (recordings / f"{name}.summary.json").write_text(json.dumps(perfect()), encoding="utf-8")
            passes = stand.rescore([case()], [single, multi])
            self.assertEqual([list(run) for run in passes], [["t"], ["t"]])


class CorpusTest(unittest.TestCase):
    def test_every_case_is_grounded(self):
        paths = sorted(stand.CORPUS.glob("*.json"))
        self.assertTrue(paths, "корпус пуст")
        errors = [error for path in paths for error in stand.validate_case(stand.load_case(path))]
        self.assertEqual(errors, [])

    def test_composed_case_shifts_turns_and_prefixes_ids(self):
        composed = [path for path in sorted(stand.CORPUS.glob("*.json")) if '"compose"' in path.read_text(encoding="utf-8")]
        self.assertTrue(composed, "нет длинного кейса")
        for path in composed:
            case = stand.load_case(path)
            offset = 0
            for part_id in case["compose"]:
                part = stand.load_case(stand.CORPUS / f"{part_id}.json")
                kept = {entry["id"]: entry for entries in case["expect"].values() for entry in entries}
                for entries in part["expect"].values():
                    for entry in entries:
                        merged = kept.get(f"{part_id}:{entry['id']}")
                        if merged:
                            self.assertEqual(merged["turns"], [turn + offset for turn in entry["turns"]])
                offset += len(part["dialogue"])
            self.assertEqual(len(case["dialogue"]), offset + len(case.get("closing", [])))

    def test_composed_case_is_long_enough_for_map_reduce(self):
        # Порог одиночного прохода - budget.rs (14_000); длинный кейс обязан идти через map-reduce.
        composed = [stand.load_case(p) for p in sorted(stand.CORPUS.glob("*.json")) if stand.load_case(p).get("compose")]
        self.assertTrue(composed, "нет длинного кейса")
        for case in composed:
            self.assertGreater(sum(len(turn[1]) for turn in case["dialogue"]), 14_000, case["id"])

    def test_transcript_timings_are_monotonic(self):
        for path in sorted(stand.CORPUS.glob("*.json")):
            transcript = stand.to_transcript(stand.load_case(path))
            utterances = transcript["utterances"]
            self.assertGreater(len(utterances), 0, path.stem)
            self.assertTrue({u["speaker"] for u in utterances} <= set(transcript["meta"]["speakers"]))
            for previous, current in zip(utterances, utterances[1:]):
                self.assertLess(previous["start"], previous["end"])
                self.assertLessEqual(previous["end"], current["start"])

    def test_corpus_sha256_normalizes_crlf_and_auto_parallel_is_cross_platform(self):
        with tempfile.TemporaryDirectory() as tmp:
            lf_dir, crlf_dir = Path(tmp) / "lf", Path(tmp) / "crlf"
            lf_dir.mkdir()
            crlf_dir.mkdir()
            (lf_dir / "01.json").write_bytes(b'{\n "a": 1\n}\n')
            (crlf_dir / "01.json").write_bytes(b'{\r\n "a": 1\r\n}\r\n')
            prev = stand.CORPUS
            try:
                stand.CORPUS = lf_dir
                lf_digest = stand.corpus_sha256()
                stand.CORPUS = crlf_dir
                crlf_digest = stand.corpus_sha256()
            finally:
                stand.CORPUS = prev
            self.assertEqual(lf_digest, crlf_digest)
        self.assertEqual(stand.auto_parallel(1), 1)
        self.assertGreaterEqual(stand.auto_parallel(3), 1)
        self.assertLessEqual(stand.auto_parallel(3), 3)

    def test_assess_computes_tail_recall(self):
        c = stand.prepare(
            {
                "id": "tail",
                "preset": "meeting",
                "title": "tail",
                "speakers": ["Анна"],
                "dialogue": [["Анна", f"Реплика {i} про задачу"] for i in range(10)],
                "expect": {
                    "tasks": [
                        {"id": "early", "anchors": [["задачу"]], "turns": [1]},
                        {"id": "late", "anchors": [["поздно"]], "turns": [8]},
                    ]
                },
            }
        )
        c["dialogue"][8] = ["Анна", "Поздно менять план."]
        row = stand.assess(c, artifact(("tasks", "task", [item("Реплика про задачу")])), 1.0)
        self.assertEqual(row["tail_expected"], 1)
        self.assertEqual(row["tail_found"], 0)
        self.assertEqual(row["tail_recall"], 0.0)


if __name__ == "__main__":
    unittest.main()
