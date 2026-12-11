from concurrent.futures import ThreadPoolExecutor
from threading import Barrier
import io
import json
import os
import pathlib
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import orchestrate  # noqa: E402

TARGET = {"inference_backends": [{"endpoint": "http://127.0.0.1:18781/v1"}],
          "inference_profiles": [{"model_name": "inkling-2-mini"}]}
IMAGE_ID = "sha256:" + "1" * 64


def write(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(value if isinstance(value, str) else json.dumps(value))


class HostileFiles(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = pathlib.Path(directory.name)
        self.secret = self.root / "secret"
        self.secret.write_text("host file")

    def test_reads_follow_no_link_and_take_only_small_regular_files(self):
        export = self.root / "export"
        write(export / "result.json", {"exit_code": 0})
        (export / "linked.json").symlink_to(self.secret)
        (export / "big.json").write_bytes(b" " * 100)
        (export / "dir.json").mkdir()
        os.mkfifo(export / "fifo.json")
        (export / "home").symlink_to(self.root)
        self.assertEqual(orchestrate.untrusted_json(export, ["result.json"], 64), {"exit_code": 0})
        for parts in (["linked.json"], ["big.json"], ["dir.json"], ["fifo.json"], ["home", "secret"],
                      ["..", "secret"], ["/etc/passwd"], ["missing.json"], []):
            with self.assertRaises(orchestrate.Untrusted, msg=parts):
                orchestrate.read_untrusted(export, parts, 64)

    def test_a_result_must_be_well_formed_and_name_a_plain_run(self):
        good = {"exit_code": 0, "run_ids": ["ladder-l1-abc"]}
        self.assertEqual(orchestrate.validated_result(good), {"exit_code": 0, "run_id": "ladder-l1-abc"})
        for bad in ([], {"exit_code": "0", "run_ids": []}, {"exit_code": True, "run_ids": []},
                    {"exit_code": 300, "run_ids": []}, {"exit_code": 0, "run_ids": "x"},
                    {"exit_code": 0, "run_ids": ["../../etc"]}, {"exit_code": 0, "run_ids": ["/abs"]},
                    {"exit_code": 0, "run_ids": ["a,dst=/"]}, {"exit_code": 0, "run_ids": ["a", "b"]}):
            with self.assertRaises(orchestrate.Untrusted, msg=bad):
                orchestrate.validated_result(bad)

    def tar(self, members):
        stream = io.BytesIO()
        with tarfile.open(fileobj=stream, mode="w") as archive:
            for info, data in members:
                archive.addfile(info, io.BytesIO(data) if data is not None else None)
        stream.seek(0)
        return stream

    def entry(self, name, kind=tarfile.REGTYPE, data=b"", link=""):
        info = tarfile.TarInfo(name)
        info.type, info.linkname = kind, link
        info.size = len(data) if kind == tarfile.REGTYPE else 0
        return info, data if kind == tarfile.REGTYPE else None

    def test_an_export_keeps_only_regular_files_and_directories_inside_it(self):
        stream = self.tar([
            self.entry("./home", tarfile.DIRTYPE),
            self.entry("./home/report.json", data=b"{}"),
            self.entry("./result.json", tarfile.SYMTYPE, link=str(self.secret)),
            self.entry("./home/inner", tarfile.SYMTYPE, link="report.json"),
            self.entry("./hard", tarfile.LNKTYPE, link="./home/report.json"),
            self.entry("/abs.json", data=b"x"),
            self.entry("../escape.json", data=b"x"),
            self.entry("./dev", tarfile.CHRTYPE),
            self.entry("./fifo", tarfile.FIFOTYPE),
        ])
        destination = self.root / "attempt" / "eval"
        skipped = orchestrate.extract_export(stream, destination, 1 << 20)
        found = sorted(str(path.relative_to(destination)) for path in destination.rglob("*"))
        self.assertEqual(found, ["home", "home/report.json"])
        self.assertEqual(len(skipped), 7, skipped)
        self.assertFalse((self.root / "escape.json").exists())
        self.assertEqual(self.secret.read_text(), "host file")

    def test_an_export_is_bounded_in_bytes_and_entries(self):
        big = self.tar([self.entry("./big", data=b"x" * 200_000)])
        with self.assertRaises(orchestrate.Untrusted):
            orchestrate.extract_export(big, self.root / "a" / "eval", 64 * 1024)
        many = self.tar([self.entry(f"./f{index}") for index in range(20)])
        with self.assertRaises(orchestrate.Untrusted):
            orchestrate.extract_export(many, self.root / "b" / "eval", 1 << 20, limit_files=10)


class HostileRun(unittest.TestCase):
    """A run whose run.json names the suites directory every run shares."""

    def setUp(self):
        directory = tempfile.TemporaryDirectory(dir="/tmp")
        self.addCleanup(directory.cleanup)
        self.run_dir = pathlib.Path(directory.name) / "run"
        write(self.run_dir / "targets" / "replica-a.json", TARGET)
        self.fixtures = self.run_dir.parent.resolve() / "suites-checkout"
        self.matrix = self.fixtures / "matrix.json"
        write(self.matrix, {"default": ["s1"]})
        fixtures = self.fixtures
        for suite in ("s1", "s2"):
            write(fixtures / f"ladder/{suite}/suite.json", {"id": suite, "title": suite, "coverage": []})
            write(fixtures / f"ladder/{suite}/pack_config.json",
                  {"eval_definitions": [{"definition_id": f"{suite}-definition", "cases": ["./cases/a.json"]}]})
            write(fixtures / f"ladder/{suite}/cases/a.json", {"case_id": f"{suite}-case", "split": "train"})
        self.config = {"name": "hostile", "image": "gents-eval:abc", "image_id": IMAGE_ID,
                       "suites": ["s1"], "cases": [], "splits": ["train"],
                       "trials": 1, "per_replica": 1, "per_trial": 1, "cpuset_pool": "off", "seed_base": 1000,
                       "command_execution": "unrestricted", "replicas": ["replica-a"],
                       "limits": {"cpus": "4", "memory": "8g", "pids": 4096, "disk": "1m", "trial_secs": 60},
                       "suites_dir": str(self.fixtures), "suites_commit": None}
        write(self.run_dir / "run.json", self.config)

    def started(self, run):
        slots, suites = run.plan()
        with patch.object(run, "docker", return_value=""), patch.object(orchestrate.subprocess, "run") as docker:
            docker.side_effect = [subprocess.CalledProcessError(125, "docker run"), None]
            with self.assertRaises(subprocess.CalledProcessError):
                run.run_slot(slots[0], run.replicas[0], Mock(), suites["s1"], None)
        return docker.call_args_list[0].args[0], suites

    def test_a_trial_mounts_only_its_filtered_suite_and_the_suites_directory_is_left_as_it_was(self):
        write(self.fixtures / "ladder/s1/cases/held.json", {"case_id": "held", "split": "held_out"})
        before = {path: path.read_bytes() for path in self.fixtures.rglob("*") if path.is_file()}
        start, suites = self.started(orchestrate.Run(self.run_dir))
        mounts = [start[index + 1] for index, argument in enumerate(start) if argument == "--mount"]
        view = suites["s1"]["view"]
        self.assertIn(f"type=bind,src={view},dst={orchestrate.SUITES_MOUNT},readonly", mounts)
        self.assertEqual(view, self.run_dir.resolve() / "views/s1")
        self.assertFalse((view / "ladder/s1/cases/held.json").exists())
        self.assertFalse(any(f"src={self.fixtures}" in mount for mount in mounts))
        self.assertEqual(sum(mount.endswith(",readonly") for mount in mounts), len(mounts))
        self.assertIn(f"{orchestrate.registry.SUITES_DIR}={orchestrate.SUITES_MOUNT}", start)
        self.assertEqual({path: path.read_bytes() for path in self.fixtures.rglob("*") if path.is_file()}, before)

    def test_the_image_and_its_release_check_have_the_suite_mount_point(self):
        evals = pathlib.Path(__file__).resolve().parents[1]
        for path in (evals / "container/Dockerfile", evals.parents[1] / ".github/workflows/release-container.yml"):
            self.assertRegex(path.read_text(), rf"(?m)[ \t]{orchestrate.SUITES_MOUNT}([ \t;\\)]|$)", path.name)
        entrypoint = (evals / "container/entrypoint.sh").read_text()
        self.assertIn(orchestrate.registry.SUITES_DIR, entrypoint)

    def test_a_run_that_names_no_suites_directory_is_refused(self):
        config = self.config.copy()
        config.pop("suites_dir")
        write(self.run_dir / "run.json", config)
        with self.assertRaisesRegex(ValueError, "suites_dir None must be an absolute path"):
            orchestrate.Run(self.run_dir)

    def resumed(self):
        """The slots a first `run` plans, and the Run a later `run` of the same directory makes."""
        write(self.fixtures / "ladder/s1/vectors/s1-case.json", {"expected": "answer"})
        slots, suites = orchestrate.Run(self.run_dir).plan()
        self.assertEqual(slots, ["s1.s1-case.t0"])
        stamp = json.loads((self.run_dir / "stamps/s1.json").read_text())
        self.assertEqual(sorted(stamp), ["inputs_sha256", "source", "splits", "suites_commit", "view_sha256"])
        return slots, suites["s1"]["view"], orchestrate.Run(self.run_dir)

    def refused(self, run, *named):
        with patch.object(run, "run_slot") as run_slot, self.assertRaises(SystemExit) as refusal:
            run.plan()
        for part in ("start a new run directory", *named):
            self.assertIn(part, str(refusal.exception))
        run_slot.assert_not_called()
        self.assertEqual(sorted(path.name for path in (self.run_dir / "slots").iterdir()), ["s1.s1-case.t0"])

    def finish(self, slot_id):
        write(self.run_dir / "slots" / slot_id / "state.json", {"state": "done", "attempt": 1})

    def test_a_resumed_run_plans_from_its_view_of_unchanged_suites(self):
        slots, view, run = self.resumed()
        write(self.fixtures / "ladder/s1/vectors/s1-case.json", {"expected": "another answer"})
        write(self.fixtures / "ladder/s1/cases/held.json", {"case_id": "held", "split": "held_out"})
        write(self.fixtures / "ladder/s2/cases/a.json", {"case_id": "s2-other", "split": "train"})
        with patch.object(run, "stage", wraps=run.stage) as stage:
            self.assertEqual(run.plan()[0], slots)
            stage.assert_not_called()
        self.finish(slots[0])
        self.assertEqual(orchestrate.Run(self.run_dir).plan()[0], slots)

    def test_a_resumed_run_is_refused_when_its_staged_view_was_changed(self):
        for finished in (False, True):
            for change in (lambda view: write(view / "ladder/s1/cases/a.json", {"case_id": "frozen", "split": "train"}),
                           lambda view: write(view / "ladder/s1/vectors/s1-case.json", {"expected": "answer"}),
                           lambda view: (view / "ladder/s1/suite.json").unlink()):
                with self.subTest(finished=finished, change=change):
                    for name in ("views", "stamps", "slots", "plan.json"):
                        path = self.run_dir / name
                        path.unlink() if path.is_file() else orchestrate.shutil.rmtree(path, ignore_errors=True)
                    slots, view, run = self.resumed()
                    if finished:
                        self.finish(slots[0])
                    made = json.loads((self.run_dir / "stamps/s1.json").read_text())["view_sha256"]
                    change(view)
                    self.refused(run, "suite s1", f"staged a view with sha256 {made}")

    def test_a_run_with_finished_slots_never_makes_a_missing_view_stamp_or_plan_again(self):
        for lose in (lambda: (self.run_dir / "stamps/s1.json").unlink(),
                     lambda: orchestrate.shutil.rmtree(self.run_dir / "views/s1"),
                     lambda: (self.run_dir / "plan.json").unlink(),
                     lambda: write(self.run_dir / "plan.json", {"suites_commit": None, "slots": {}})):
            with self.subTest(lose=lose):
                for name in ("views", "stamps", "slots", "plan.json"):
                    path = self.run_dir / name
                    path.unlink() if path.is_file() else orchestrate.shutil.rmtree(path, ignore_errors=True)
                slots, _, run = self.resumed()
                lose()
                with patch.object(run, "stage", wraps=run.stage) as stage:
                    self.assertEqual(run.plan()[0], slots, "an unstarted run stages and plans again")
                self.finish(slots[0])
                lose()
                with patch.object(run, "stage", wraps=run.stage) as stage:
                    self.refused(run, "has finished slots")
                    stage.assert_not_called()

    def test_the_slot_plan_is_kept_and_a_finished_run_resumes_only_that_plan(self):
        slots, _, run = self.resumed()
        plan = json.loads((self.run_dir / "plan.json").read_text())
        self.assertEqual(plan, {"suites_commit": None, "slots": {
            "s1.s1-case.t0": {"suite": "s1", "case_id": "s1-case", "split": "train", "trial_index": 0, "seed_base": 1000}}})
        self.finish(slots[0])
        for change, refusal in (({"trials": 2}, "finished slots under the slot plan"),
                                ({"seed_base": 7}, "finished slots under the slot plan"),
                                ({"suites": ["s1", "s2"]}, "suite s2: run hostile has finished slots")):
            with self.subTest(change=change):
                write(self.run_dir / "run.json", {**self.config, **change})
                with self.assertRaisesRegex(SystemExit, refusal):
                    orchestrate.Run(self.run_dir).plan()
                self.assertEqual(json.loads((self.run_dir / "plan.json").read_text()), plan)
        write(self.run_dir / "run.json", self.config)
        self.assertEqual(orchestrate.Run(self.run_dir).plan()[0], slots)

    def test_a_resumed_run_is_refused_when_a_suite_input_changed(self):
        for change in (lambda: write(self.fixtures / "ladder/s1/cases/a.json", {"case_id": "s1-case", "split": "train", "stages": []}),
                       lambda: write(self.fixtures / "ladder/s1/suite.json", {"id": "s1", "title": "renamed", "coverage": []}),
                       lambda: write(self.fixtures / "ladder/s1/fixtures/seed.txt", "added"),
                       lambda: (self.fixtures / "ladder/s1/fixtures/seed.txt").unlink(),
                       lambda: write(self.fixtures / "ladder/s1/cases/a.json", {"case_id": "s1-case", "split": "validation"})):
            with self.subTest(change=change):
                for name in ("views", "stamps", "slots"):
                    orchestrate.shutil.rmtree(self.run_dir / name, ignore_errors=True)
                _, _, run = self.resumed()
                made = json.loads((self.run_dir / "stamps/s1.json").read_text())["inputs_sha256"]
                change()
                self.refused(run, "suite s1", f"inputs sha256 {made}, which now has")

    def test_the_suites_must_be_at_the_recorded_commit_before_and_after_the_views_are_staged(self):
        recorded = "a" * 40
        write(self.run_dir / "run.json", {**self.config, "suites_commit": recorded})
        for now in ("b" * 40, recorded + "-dirty", None):
            with self.subTest(now=now), patch.object(orchestrate.registry, "revision", return_value=now), \
                 self.assertRaisesRegex(SystemExit, f"at commit {recorded}, which before its views are staged is at commit {now}"):
                orchestrate.Run(self.run_dir).plan()
            self.assertFalse((self.run_dir / "views").exists())
        run = orchestrate.Run(self.run_dir)
        with patch.object(orchestrate.registry, "revision", side_effect=[recorded, "b" * 40]), \
             self.assertRaisesRegex(SystemExit, "which after its views were staged is at commit " + "b" * 40):
            run.plan()
        self.assertIsNone(run.suites_commit)
        self.assertFalse((self.run_dir / "slots").exists())
        self.assertFalse((self.run_dir / "plan.json").exists())
        with patch.object(orchestrate.registry, "revision", return_value=recorded):
            slots, _ = run.plan()
            self.assertEqual(orchestrate.summarize(run, slots)["suites_commit"], recorded)
        with patch.object(orchestrate.registry, "revision", return_value="b" * 40):
            self.refused(orchestrate.Run(self.run_dir), "recorded its suites directory")

    def test_a_suite_that_changes_while_it_is_staged_is_refused_and_leaves_no_view(self):
        run = orchestrate.Run(self.run_dir)
        stage = run.stage

        def racing(source_root, destination, *rest):
            stage(source_root, destination, *rest)
            write(self.fixtures / "ladder/s1/cases/a.json", {"case_id": "swapped", "split": "train"})

        with patch.object(run, "stage", side_effect=racing), self.assertRaisesRegex(SystemExit, "changed while run hostile staged it"):
            run.plan()
        self.assertFalse((self.run_dir / "views/s1").exists())
        self.assertFalse((self.run_dir / "stamps/s1.json").exists())
        self.assertFalse((self.run_dir / "slots").exists())

    def test_the_summary_publishes_the_revision_the_plan_validated(self):
        write(self.fixtures / ".gitignore", "")
        for arguments in (["init", "--quiet"], ["add", "--all"],
                          ["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false",
                           "commit", "--quiet", "--message", "suites"]):
            subprocess.run(["git", "-C", str(self.fixtures), *arguments], check=True, capture_output=True)
        head = subprocess.check_output(["git", "-C", str(self.fixtures), "rev-parse", "HEAD"], text=True).strip()
        write(self.run_dir / "run.json", {**self.config, "suites_commit": head})
        run = orchestrate.Run(self.run_dir)
        slots, suites = run.plan()
        self.assertFalse((suites["s1"]["view"] / ".git").exists())
        self.assertEqual(orchestrate.summarize(run, slots)["suites_commit"], head)
        self.assertEqual(json.loads((self.run_dir / "plan.json").read_text())["suites_commit"], head)
        with patch.object(orchestrate.Run, "docker", return_value=""), patch("builtins.print"):
            orchestrate.status(self.run_dir)
        self.assertEqual(json.loads((self.run_dir / "summary.json").read_text())["suites_commit"], head)
        subprocess.run(["git", "-C", str(self.fixtures), "config", "status.showUntrackedFiles", "no"], check=True)
        write(self.fixtures / "ladder/s2/untracked.txt", "outside the selected suite")
        with self.assertRaisesRegex(SystemExit, f"at commit {head}, which before its views are staged is at commit {head}-dirty"):
            orchestrate.Run(self.run_dir).plan()

    def test_suite_ids_never_collide_with_the_orchestrators_stamps_or_staging(self):
        ids = ["desk", "desk.stamp.json", "desk.tmp", "desk.json", "desk.json.tmp"]
        for suite in ids:
            write(self.fixtures / f"desks/{suite}/suite.json", {"id": suite, "title": suite, "coverage": []})
            write(self.fixtures / f"desks/{suite}/pack_config.json",
                  {"eval_definitions": [{"definition_id": f"{suite}-definition", "cases": ["./cases/a.json"]}]})
            write(self.fixtures / f"desks/{suite}/cases/a.json", {"case_id": "only", "split": "train"})
        write(self.run_dir / "run.json", {**self.config, "suites": ids, "order": "lexical"})
        for _ in range(2):
            slots, suites = orchestrate.Run(self.run_dir).plan()
            self.assertEqual(slots, [f"{suite}.only.t0" for suite in ids])
            for suite in ids:
                view = suites[suite]["view"]
                self.assertEqual(view, self.run_dir.resolve() / "views" / suite)
                self.assertEqual(json.loads((view / f"desks/{suite}/suite.json").read_text())["id"], suite)
                self.assertTrue((self.run_dir / "stamps" / f"{suite}.json").is_file())
        self.assertEqual(sorted(path.name for path in (self.run_dir / "views").iterdir()), sorted(ids))
        self.assertEqual(sorted(path.name for path in (self.run_dir / "stamps").iterdir()),
                         sorted(f"{suite}.json" for suite in ids))
        self.assertEqual(list((self.run_dir / "tmp").iterdir()), [])

    def test_named_suites_are_planned_without_the_default_list(self):
        write(self.matrix, {"default": ["s1", "absent-from-this-checkout"]})
        slots, _ = orchestrate.Run(self.run_dir).plan()
        self.assertEqual(slots, ["s1.s1-case.t0"])
        write(self.matrix, "{not json")
        self.assertEqual(orchestrate.Run(self.run_dir).plan()[0], slots)
        write(self.run_dir / "run.json", {**self.config, "suites": ["absent-from-this-checkout"]})
        with self.assertRaisesRegex(SystemExit, "unknown suite 'absent-from-this-checkout'"):
            orchestrate.Run(self.run_dir).plan()
        write(self.matrix, {"default": ["s1", "absent-from-this-checkout"]})
        write(self.run_dir / "run.json", {**self.config, "suites": ["all"]})
        with self.assertRaisesRegex(SystemExit, "default names no suite.json"):
            orchestrate.Run(self.run_dir).plan()

    def test_no_view_or_override_carries_grader_vectors_or_a_git_directory(self):
        for root in (self.fixtures / "ladder/s1", self.run_dir / "overrides/subject"):
            write(root / "vectors/s1-case.json", {"expected": "answer"})
            write(root / ".git/HEAD", "ref: refs/heads/main\n")
            write(root / "fixtures/vectors/embedding.json", [0.5])
            write(root / "manifest.json", {"assets": ["pack_config.json", "vectors/s1-case.json", ".git/HEAD",
                                                      "fixtures/vectors/embedding.json"]})
        write(self.run_dir / "overrides/subject/pack_config.json", {"agents": []})
        run = orchestrate.Run(self.run_dir)
        start, suites = self.started(run)
        mounts = [start[index + 1] for index, argument in enumerate(start) if argument == "--mount"]
        staged = self.run_dir.resolve() / "overrides-staged/view"
        self.assertIn(f"type=bind,src={staged},dst=/overrides,readonly", mounts)
        self.assertFalse(any(f"src={self.run_dir.resolve() / 'overrides'}," in mount for mount in mounts))
        for root in (suites["s1"]["view"] / "ladder/s1", staged / "subject"):
            with self.subTest(root=root):
                self.assertFalse((root / "vectors").exists())
                self.assertFalse((root / ".git").exists())
                self.assertTrue((root / "fixtures/vectors/embedding.json").is_file())
                self.assertEqual(json.loads((root / "manifest.json").read_text())["assets"],
                                 ["pack_config.json", "fixtures/vectors/embedding.json"])
                self.assertFalse(any("answer" in path.read_text() for path in root.rglob("*") if path.is_file()))
        write(self.run_dir / "overrides/definition/pack_config.json",
              {"eval_definitions": [{"definition_id": "s1-definition", "cases": ["./cases/a.json"]}]})
        write(self.run_dir / "overrides/definition/cases/a.json", {"case_id": "s1-case", "split": "train"})
        write(self.run_dir / "overrides/definition/vectors/s1-case.json", {"expected": "answer"})
        write(self.run_dir / "overrides/definition/.git/HEAD", "ref: refs/heads/main\n")
        with self.assertRaisesRegex(SystemExit, "overrides: run hostile planned its slots from a view"):
            orchestrate.Run(self.run_dir).plan()
        orchestrate.shutil.rmtree(self.run_dir / "overrides-staged")
        orchestrate.Run(self.run_dir).plan()
        for name in ("definition", "subject"):
            self.assertFalse((staged / name / "vectors").exists())
            self.assertFalse((staged / name / ".git").exists())

    def test_a_run_without_its_suites_is_refused_before_any_slot(self):
        orchestrate.shutil.rmtree(self.fixtures)
        with self.assertRaisesRegex(SystemExit, "has no suites at"):
            orchestrate.Run(self.run_dir).plan()
        self.assertFalse((self.run_dir / "slots").exists())

    def test_the_default_list_falls_back_to_the_one_staged_with_the_run(self):
        self.matrix.unlink()
        write(self.run_dir / "source/scripts/evals/matrix.json", {"default": ["s2"]})
        write(self.run_dir / "run.json", {**self.config, "suites": ["all"]})
        slots, _ = orchestrate.Run(self.run_dir).plan()
        self.assertEqual(slots, ["s2.s2-case.t0"])

    def test_the_summary_records_where_the_suites_came_from(self):
        run = orchestrate.Run(self.run_dir)
        slots, _ = run.plan()
        summary = orchestrate.summarize(run, slots)
        self.assertEqual((summary["suites_dir"], summary["suites_commit"]), (str(self.fixtures), None))

    def test_a_case_id_that_is_not_a_plain_name_is_refused_before_any_mount(self):
        for case_id in ("a,dst=/etc", "../a", "a b", "a\nb", ""):
            write(self.fixtures / "ladder/s1/cases/a.json",
                  {"case_id": case_id, "split": "train"})
            with self.assertRaises(ValueError, msg=case_id):
                orchestrate.Run(self.run_dir).plan()
        self.assertFalse((self.run_dir / "slots").exists())

    def test_names_that_reach_docker_must_be_plain(self):
        for key, value in (("name", "a,b"), ("image", "gents eval"), ("suites", ["s1,dst=/"]),
                           ("image_id", "gents-eval:abc"), ("image_id", IMAGE_ID + "a"),
                           ("limits", {"disk": "1g,uid=0", "trial_secs": 60}), ("command_execution", "yes"),
                           ("cpuset_pool", "4-7 --privileged"), ("cpuset_pool", "7-4"),
                           ("cpuset_per_slice", 0), ("cpuset_per_slice", -1),
                           ("cpuset_per_slice", True), ("cpuset_per_slice", "2"),
                           ("per_trial", 0),
                           ("per_trial", "2"), ("order", "random"), ("export_jsonl", "yes"),
                           ("suites_dir", "suites"), ("suites_dir", 7)):
            write(self.run_dir / "run.json", {**self.config, key: value})
            with self.assertRaises(ValueError, msg=key):
                orchestrate.Run(self.run_dir)
        with self.assertRaises(ValueError):
            orchestrate.mount_path("/data/runs/a,dst=/etc")

    def test_a_missing_image_pin_is_refused(self):
        config = self.config.copy()
        config.pop("image_id")
        write(self.run_dir / "run.json", config)
        with self.assertRaisesRegex(ValueError, "has no pinned image ID"):
            orchestrate.Run(self.run_dir)

    def test_an_attempt_uses_the_recorded_local_image_even_if_the_tag_changes(self):
        write(self.run_dir / "run.json", {**self.config, "image": "gents-eval:retagged"})
        run = orchestrate.Run(self.run_dir)
        slots, suites = run.plan()
        absent = subprocess.CalledProcessError(125, "docker run")
        with patch.object(run, "docker", return_value=""), patch.object(orchestrate.subprocess, "run") as docker:
            docker.side_effect = [absent, None]
            with self.assertRaises(subprocess.CalledProcessError):
                run.run_slot(slots[0], run.replicas[0], Mock(), suites["s1"], None)
        start = docker.call_args_list[0].args[0]
        self.assertEqual(start[:2], ["docker", "run"])
        self.assertEqual(start[-3:-1], [IMAGE_ID, "sleep"])
        self.assertIn("--pull=never", start)

    def test_an_attempt_and_its_summary_use_the_recorded_agent_memory_setting(self):
        write(self.run_dir / "run.json", {**self.config, "agent_memory": "off"})
        run = orchestrate.Run(self.run_dir)
        slots, suites = run.plan()
        with patch.object(run, "docker", return_value=""), patch.object(orchestrate.subprocess, "run") as docker:
            docker.side_effect = [subprocess.CalledProcessError(125, "docker run"), None]
            with self.assertRaises(subprocess.CalledProcessError):
                run.run_slot(slots[0], run.replicas[0], Mock(), suites["s1"], None)
        self.assertIn("GENTS_EVAL_AGENT_MEMORY=off", docker.call_args_list[0].args[0])
        self.assertEqual(orchestrate.summarize(run, slots)["agent_memory"], "off")

    def test_each_running_attempt_has_its_own_cpu_slice_from_the_pool(self):
        write(self.run_dir / "run.json", {**self.config, "cpuset_pool": "4-13"})
        run = orchestrate.Run(self.run_dir)
        self.assertEqual(run.cpuset_per_slice, 1)
        self.assertEqual(run.cpuset_slices(), ["4,5,6,7", "8,9,10,11"])
        run.config["cpuset_pool"] = "auto"
        run.docker = lambda *args: "10\n"
        self.assertEqual(run.cpuset_slices(), ["4,5,6,7"])
        run.docker = lambda *args: "6\n"
        with self.assertRaises(ValueError):
            run.cpuset_slices()
        run.config["cpuset_pool"] = "off"
        self.assertIsNone(run.cpuset_slices())

    def test_cpuset_per_slice_tiles_round_robin_and_scales_admission(self):
        base = {**self.config, "cpuset_pool": "4-5",
                "limits": {**self.config["limits"], "cpus": "1"}}
        write(self.run_dir / "run.json", {**base, "cpuset_per_slice": 2})
        run = orchestrate.Run(self.run_dir)
        self.assertEqual(run.cpuset_slices(), ["4", "5", "4", "5"])
        run.config["cpuset_pool"] = "off"
        self.assertIsNone(run.cpuset_slices())

        for label, extra, expected_at_once, expected_cpusets, expected_log in (
            ("default-1", {"per_replica": 4, "trials": 4}, 2, ["4", "5"], "cpusets 4 5"),
            ("tiled-2-full", {"per_replica": 4, "trials": 4, "cpuset_per_slice": 2}, 4,
             ["4", "4", "5", "5"], "cpusets 4 (2x2: 4 5)"),
            ("tiled-2-capped", {"per_replica": 4, "trials": 3, "max_running": 3, "cpuset_per_slice": 2}, 3,
             ["4", "4", "5"], "cpusets 4 (2x2: 4 5)"),
            ("tiled-2-dedicated-first", {"per_replica": 2, "trials": 2, "cpuset_per_slice": 2}, 2,
             ["4", "5"], "cpusets 4 (2x2: 4 5)"),
        ):
            with self.subTest(case=label):
                for name in ("slots", "plan.json", "summary.json", "summary.txt"):
                    path = self.run_dir / name
                    path.unlink(missing_ok=True) if path.is_file() else orchestrate.shutil.rmtree(path, ignore_errors=True)
                write(self.run_dir / "run.json", {**base, **extra})
                run = orchestrate.Run(self.run_dir)
                barrier = Barrier(expected_at_once, timeout=5)
                active = 0
                peak = 0
                first_wave_cpus = []
                lock = orchestrate.threading.Lock()
                logs = []

                def fake_run_slot(slot_id, replica, relays, suite, cpus):
                    nonlocal active, peak
                    with lock:
                        active += 1
                        peak = max(peak, active)
                        in_first_wave = len(first_wave_cpus) < expected_at_once
                        if in_first_wave:
                            first_wave_cpus.append(cpus)
                    try:
                        if in_first_wave:
                            barrier.wait()
                    finally:
                        with lock:
                            active -= 1
                    write(run.dir / "slots" / slot_id / "state.json", {"state": "done", "attempt": 1})

                with patch.object(orchestrate.signal, "signal"), \
                     patch.object(orchestrate.resource, "setrlimit"), \
                     patch.object(orchestrate, "Relays", return_value=Mock()), \
                     patch.object(orchestrate, "log", side_effect=logs.append), \
                     patch.object(run, "docker", return_value=IMAGE_ID), \
                     patch.object(run, "replica_ready", return_value=True), \
                     patch.object(run, "run_slot", side_effect=fake_run_slot):
                    run.execute()

                self.assertEqual(peak, expected_at_once)
                self.assertEqual(sorted(first_wave_cpus), expected_cpusets)
                self.assertTrue(any(f"at most {expected_at_once} at once" in line and expected_log in line
                                    for line in logs), logs)

    def test_a_suite_sees_only_its_own_fixtures(self):
        slots, suites = orchestrate.Run(self.run_dir).plan()
        self.assertEqual(slots, ["s1.s1-case.t0"])
        view = suites["s1"]["view"]
        self.assertTrue((view / "ladder/s1/cases/a.json").is_file())
        self.assertFalse((view / "ladder/s2").exists())

    def test_suite_view_filters_cases_strictly_to_requested_splits(self):
        src = self.fixtures / "ladder/s1"
        write(src / "README.md", "# s1\n")
        write(src / "fixtures/seed.txt", "fixture-data\n")
        write(src / "cases/train_case.json", {"case_id": "train-case", "split": "train"})
        write(src / "cases/val_case.json", {"case_id": "val-case", "split": "validation"})
        write(src / "cases/held_case.json", {"case_id": "held-case", "split": "held_out"})
        write(src / "cases/unreferenced_held.json", {"case_id": "orphan-held", "split": "held_out"})
        write(src / "vectors/held_case.json", {"case_id": "held-case", "expected": "held-out answer"})
        write(src / "vectors/train_case.json", {"case_id": "train-case", "expected": "train answer"})
        write(src / "fixtures/vectors/embedding.json", [0.5])
        (src / "cases/a.json").unlink()
        write(src / "pack_config.json", {
            "eval_definitions": [{
                "definition_id": "s1-definition",
                "cases": [
                    "./cases/train_case.json",
                    "./cases/val_case.json",
                    "./cases/held_case.json",
                ],
            }]
        })
        write(src / "manifest.json", {
            "manifest_version": 1,
            "name": "s1",
            "version": "1.0.0",
            "description": "s1",
            "authors": ["test"],
            "tags": ["eval"],
            "assets": [
                "README.md",
                "pack_config.json",
                "cases/train_case.json",
                "cases/val_case.json",
                "cases/held_case.json",
                "vectors/train_case.json",
            ],
            "config": "pack_config.json",
        })

        for splits, expected_cases, expected_files in (
            (["train"], ["./cases/train_case.json"], ["train_case.json"]),
            (["validation"], ["./cases/val_case.json"], ["val_case.json"]),
            (["train", "validation"], ["./cases/train_case.json", "./cases/val_case.json"],
             ["train_case.json", "val_case.json"]),
            (["held_out"], ["./cases/held_case.json"], ["held_case.json"]),
        ):
            with self.subTest(splits=splits):
                if (self.run_dir / "slots").exists():
                    orchestrate.shutil.rmtree(self.run_dir / "slots")
                self.assertEqual(list((self.run_dir / "tmp").iterdir()) if (self.run_dir / "tmp").exists() else [], [])
                write(self.run_dir / "run.json", {**self.config, "splits": splits})
                _, suites = orchestrate.Run(self.run_dir).plan()
                suite_dir = suites["s1"]["view"] / "ladder/s1"
                present_case_files = sorted(p.name for p in (suite_dir / "cases").glob("*.json"))
                self.assertEqual(present_case_files, expected_files)
                for path in (suite_dir / "cases").rglob("*.json"):
                    self.assertIn(json.loads(path.read_text())["split"], splits)
                if "held_out" not in splits:
                    self.assertFalse((suite_dir / "cases/held_case.json").exists())
                self.assertFalse((suite_dir / "cases/unreferenced_held.json").exists())
                pack_config = json.loads((suite_dir / "pack_config.json").read_text())
                self.assertEqual(pack_config["eval_definitions"][0]["cases"], expected_cases)
                manifest = json.loads((suite_dir / "manifest.json").read_text())
                expected_assets = ["README.md", "pack_config.json"] + [f"cases/{name}" for name in expected_files]
                self.assertEqual(manifest["assets"], expected_assets)
                self.assertTrue((suite_dir / "suite.json").is_file())
                self.assertTrue((suite_dir / "README.md").is_file())
                self.assertEqual((suite_dir / "fixtures/seed.txt").read_text(), "fixture-data\n")
                self.assertFalse((suite_dir / "vectors").exists())
                self.assertTrue((suite_dir / "fixtures/vectors/embedding.json").is_file())
                self.assertFalse(any("answer" in path.read_text() for path in suite_dir.rglob("*") if path.is_file()))

        # overrides/definition is also filtered to the requested splits before mounting.
        override_def = self.run_dir / "overrides" / "definition"
        write(override_def / "pack_config.json", {
            "eval_definitions": [{
                "definition_id": "s1-definition",
                "cases": ["./cases/train_case.json", "./cases/held_case.json"],
            }]
        })
        write(override_def / "cases/train_case.json", {"case_id": "train-case", "split": "train"})
        write(override_def / "cases/held_case.json", {"case_id": "held-case", "split": "held_out"})
        write(override_def / "vectors/held_case.json", {"case_id": "held-case", "expected": "held-out answer"})
        write(self.run_dir / "run.json", {**self.config, "splits": ["train"]})
        run = orchestrate.Run(self.run_dir)
        start = Barrier(8)

        def mount_override():
            start.wait()
            return run.overrides()

        with patch.object(run, "stage_filtered_definition", wraps=run.stage_filtered_definition) as stage:
            with ThreadPoolExecutor(max_workers=8) as pool:
                workers = [pool.submit(mount_override) for _ in range(8)]
                mounts = workers[0].result()
                self.assertTrue(all(worker.result() == mounts for worker in workers))
            stage.assert_called_once()
        self.assertEqual(len(mounts), 2)
        self.assertIn("overrides-staged/view", mounts[1])
        override_view = self.run_dir / "overrides-staged" / "view" / "definition"
        self.assertTrue((override_view / "cases/train_case.json").is_file())
        self.assertFalse((override_view / "cases/held_case.json").exists())
        self.assertFalse((override_view / "vectors").exists())
        self.assertEqual(run.plan()[0], ["s1.train-case.t0"])

        for bad_splits in ([], ["unknown"], "train"):
            with self.subTest(bad_splits=bad_splits):
                write(self.run_dir / "run.json", {**self.config, "splits": bad_splits})
                with self.assertRaises(ValueError):
                    orchestrate.Run(self.run_dir)

    def test_case_selection_keeps_only_named_cases_in_selected_splits(self):
        root = self.fixtures / "ladder/s1"
        write(root / "cases/b.json", {"case_id": "other", "split": "train"})
        write(root / "pack_config.json",
              {"eval_definitions": [{"definition_id": "s1-definition", "cases": ["./cases/a.json", "./cases/b.json"]}]})
        write(self.run_dir / "run.json", {**self.config, "cases": ["other"], "trials": 2})
        slots, _ = orchestrate.Run(self.run_dir).plan()
        self.assertEqual(slots, ["s1.other.t0", "s1.other.t1"])

    def test_missing_or_excluded_cases_cannot_start_a_partial_run(self):
        for config in ({"cases": ["s1-case", "absent"]}, {"cases": ["s1-case"], "splits": ["held_out"]}):
            with self.subTest(config=config):
                write(self.run_dir / "run.json", {**self.config, **config})
                with self.assertRaisesRegex(SystemExit, "cases absent"):
                    orchestrate.Run(self.run_dir).plan()
                self.assertFalse((self.run_dir / "slots").exists())

    def done_with(self, slot_id, export):
        write(self.run_dir / "slots" / slot_id / "state.json",
              {"state": "done", "attempt": 1, "run_id": "run-1", "export": str(export)})

    def test_a_hostile_export_never_breaks_the_summary(self):
        run = orchestrate.Run(self.run_dir)
        slots, _ = run.plan()
        export = self.run_dir / "slots" / slots[0] / "attempts" / "1" / "eval"
        report = export / "home/eval/runs/run-1/report.json"
        self.done_with(slots[0], export)
        for hostile in ("not json", json.dumps({"report": {"cells": []}}), json.dumps([1, 2])):
            write(report, hostile)
            summary = orchestrate.summarize(run, slots)
            self.assertEqual(summary["slots"][0]["state"], "unreadable", hostile)
        report.unlink()
        report.symlink_to(self.run_dir / "run.json")
        self.assertEqual(orchestrate.summarize(run, slots)["slots"][0]["state"], "unreadable")
        report.unlink()
        write(report, {"report": {"cells": [{"counts": {"pass": 1}, "usage": {"input_tokens": 5, "output_tokens": 2},
                                             "slots": [{"case_id": "s1-case", "class": "pass", "score_bp": 10000,
                                                        "verdicts": [{"check": "x" * 500}]}]}]}})
        summary = orchestrate.summarize(run, slots)
        self.assertEqual(summary["image_id"], IMAGE_ID)
        entry = summary["slots"][0]
        self.assertEqual((entry["state"], entry["class"], entry["input_tokens"]), ("done", "pass", 5))
        self.assertLessEqual(len(entry["verdicts"][0]["check"]), 130)
        self.assertEqual(summary["results"], "unauthenticated")
        write(self.run_dir / "slots" / slots[0] / "state.json", "{broken")
        self.assertEqual(orchestrate.summarize(run, slots)["slots"][0]["state"], "unreadable")

    def test_settling_an_attempt_trusts_nothing_the_trial_wrote(self):
        run = orchestrate.Run(self.run_dir)
        slots, _ = run.plan()
        (run.dir / "logs" / slots[0]).mkdir(parents=True)
        export = run.dir / "slots" / slots[0] / "attempts" / "1" / "eval"
        export.mkdir(parents=True)
        (export / "result.json").symlink_to(run.dir / "run.json")
        run.settle(slots[0], 1, 0, "exited", export)
        self.assertEqual(run.state(slots[0])["state"], "exit 0")
        (export / "result.json").unlink()
        write(export / "result.json", {"exit_code": 0, "run_ids": ["../../../etc"]})
        run.settle(slots[0], 1, 0, "exited", export)
        self.assertNotEqual(run.state(slots[0])["state"], "done")
        write(export / "result.json", {"exit_code": 0, "run_ids": ["run-1"]})
        run.settle(slots[0], 1, 137, "timed out", export)
        self.assertEqual(run.state(slots[0])["state"], "timed out")
        run.settle(slots[0], 1, 0, "exited", export)
        self.assertEqual(run.state(slots[0])["state"], "done")
        run.settle(slots[0], 2, orchestrate.NOTHING_RAN, "exited", None)
        self.assertEqual(run.state(slots[0])["state"], "exit 3")

    def test_resume_checks_pinned_image_and_launch_fails_on_orchestrator_error(self):
        script = pathlib.Path(__file__).resolve().parents[1] / "run-container.sh"
        bin_dir = self.run_dir.parent / "bin"
        bin_dir.mkdir()
        docker = bin_dir / "docker"
        docker.write_text("#!/usr/bin/env bash\n[ \"${FAKE_DOCKER_MISSING:-0}\" = 1 ] && exit 1\nexit 0\n")
        docker.chmod(0o755)
        setsid = bin_dir / "setsid"
        setsid.write_text("#!/usr/bin/env bash\nexec \"$@\"\n")
        setsid.chmod(0o755)
        launcher = self.run_dir / "launcher" / "orchestrate.py"
        write(launcher, "import sys; print('boom on launch'); sys.exit(2)\n")
        env = dict(
            os.environ,
            PATH=f"{bin_dir}:{os.environ['PATH']}",
            GENTS_EVAL_CONTAINER_HOST="local",
            GENTS_EVAL_CONTAINER_ROOT=str(self.run_dir.parent),
        )
        missing = subprocess.run(
            ["bash", str(script), "resume", "--name", self.run_dir.name],
            env={**env, "FAKE_DOCKER_MISSING": "1"},
            capture_output=True,
            text=True,
        )
        self.assertEqual(missing.returncode, 2, missing.stderr)
        self.assertIn("is missing on local", missing.stderr)
        self.assertFalse((self.run_dir / "orchestrator.log").exists())

        failed = subprocess.run(
            ["bash", str(script), "resume", "--name", self.run_dir.name],
            env=env,
            capture_output=True,
            text=True,
        )
        self.assertNotEqual(failed.returncode, 0, failed.stderr)
        self.assertIn("boom on launch", failed.stderr)

    def test_lpt_orders_heavier_cases_first_with_deterministic_tie_breaking_and_lexical_opt_out(self):
        fixtures = self.fixtures
        write(self.matrix, {"default": ["s1", "s2"]})
        write(fixtures / "ladder/s1/pack_config.json",
              {"eval_definitions": [{"definition_id": "s1-definition",
                                     "cases": ["./cases/fast.json", "./cases/tie-a.json"]}]})
        write(fixtures / "ladder/s1/cases/fast.json", {
            "case_id": "a-fast", "split": "train",
            "stages": [{"stage_id": "s1", "prompt": "hi", "checks": [{}]}],
        })
        write(fixtures / "ladder/s1/cases/tie-a.json", {
            "case_id": "tie-a", "split": "train",
            "stages": [
                {"stage_id": "s1", "prompt": "p1", "settle": True, "checks": [{}, {}]},
                {"stage_id": "s2", "seed": {}, "settle": True, "checks": [{}]},
            ],
        })
        write(fixtures / "ladder/s2/pack_config.json",
              {"eval_definitions": [{"definition_id": "s2-definition",
                                     "cases": ["./cases/tie-b.json", "./cases/heavy.json"]}]})
        write(fixtures / "ladder/s2/cases/tie-b.json", {
            "case_id": "tie-b", "split": "train",
            "stages": [
                {"stage_id": "s1", "prompt": "p1", "settle": True, "checks": [{}, {}]},
                {"stage_id": "s2", "seed": {}, "settle": True, "checks": [{}]},
            ],
        })
        write(fixtures / "ladder/s2/cases/heavy.json", {
            "case_id": "z-heavy", "split": "train",
            "stages": [
                {"stage_id": "s1", "prompt": "build", "continuation": {"max": 2}, "settle": True, "checks": [{}, {}]},
                {"stage_id": "s2", "seed": {}, "deadline_secs": 900, "settle": True, "checks": [{}, {}]},
                {"stage_id": "s3", "prompt": "verify", "settle": True, "checks": [{}, {}]},
            ],
        })
        write(self.run_dir / "run.json", {**self.config, "suites": ["s1", "s2"], "trials": 2})
        lpt_slots, _ = orchestrate.Run(self.run_dir).plan()
        self.assertEqual(lpt_slots, [
            "s2.z-heavy.t0", "s2.z-heavy.t1",
            "s1.tie-a.t0", "s2.tie-b.t0",
            "s1.tie-a.t1", "s2.tie-b.t1",
            "s1.a-fast.t0", "s1.a-fast.t1",
        ])

        write(self.run_dir / "run.json", {**self.config, "suites": ["s1", "s2"], "trials": 2, "order": "lexical"})
        lexical_slots, _ = orchestrate.Run(self.run_dir).plan()
        self.assertEqual(lexical_slots, [
            "s1.a-fast.t0", "s1.a-fast.t1",
            "s1.tie-a.t0", "s1.tie-a.t1",
            "s2.tie-b.t0", "s2.tie-b.t1",
            "s2.z-heavy.t0", "s2.z-heavy.t1",
        ])

    def test_lpt_retries_keep_heavy_slot_ahead_of_light_tail_slots(self):
        fixtures = self.fixtures
        write(fixtures / "ladder/s1/pack_config.json",
              {"eval_definitions": [{"definition_id": "s1-definition",
                                     "cases": ["./cases/fast.json", "./cases/heavy.json"]}]})
        write(fixtures / "ladder/s1/cases/fast.json", {
            "case_id": "fast", "split": "train",
            "stages": [{"stage_id": "s1", "prompt": "hi", "checks": [{}]}],
        })
        write(fixtures / "ladder/s1/cases/heavy.json", {
            "case_id": "heavy", "split": "train",
            "stages": [
                {"stage_id": "s1", "prompt": "p1", "continuation": {"max": 2}, "settle": True, "checks": [{}, {}]},
                {"stage_id": "s2", "seed": {}, "deadline_secs": 900, "settle": True, "checks": [{}, {}]},
            ],
        })
        write(self.run_dir / "run.json", {**self.config, "suites": ["s1"], "trials": 1})
        run = orchestrate.Run(self.run_dir)
        slots, suites = run.plan()
        self.assertEqual(slots, ["s1.heavy.t0", "s1.fast.t0"])
        run.admission = orchestrate.threading.BoundedSemaphore(1)
        work = orchestrate.queue.PriorityQueue()
        for index, slot_id in enumerate(slots):
            work.put((run.slot_priority(slot_id, 0, index), index, slot_id))
        order = []

        def fake_run_slot(slot_id, replica, relays, suite, cpus):
            order.append(slot_id)
            attempt = order.count(slot_id)
            state = "exit 1" if slot_id == "s1.heavy.t0" and attempt == 1 else "done"
            write(run.dir / "slots" / slot_id / "state.json", {"state": state, "attempt": attempt})

        with patch.object(run, "replica_ready", return_value=True), patch.object(run, "run_slot", side_effect=fake_run_slot):
            run.worker(run.replicas[0], work, Mock(), suites)
        self.assertEqual(order, ["s1.heavy.t0", "s1.heavy.t0", "s1.fast.t0"])

        # An unhealthy replica puts its popped slot back with its LPT tuple priority intact.
        work_requeue = orchestrate.queue.PriorityQueue()
        for index, slot_id in enumerate(slots):
            work_requeue.put((run.slot_priority(slot_id, 0, index), index, slot_id))
        with patch.object(run, "replica_ready", return_value=False):
            run.worker(run.replicas[0], work_requeue, Mock(), suites)
        drained = []
        while not work_requeue.empty():
            drained.append(work_requeue.get_nowait()[2])
        self.assertEqual(drained, ["s1.heavy.t0", "s1.fast.t0"])

    def test_inline_export_flag_passes_env_and_collects_valid_jsonl_without_breaking_verdict(self):
        write(self.run_dir / "run.json", {**self.config, "export_jsonl": True})
        run = orchestrate.Run(self.run_dir)
        slots, suites = run.plan()
        slot_id = slots[0]
        absent = subprocess.CalledProcessError(125, "docker run")
        with patch.object(run, "docker", return_value=""), patch.object(orchestrate.subprocess, "run") as docker:
            docker.side_effect = [absent, None]
            with self.assertRaises(subprocess.CalledProcessError):
                run.run_slot(slot_id, run.replicas[0], Mock(), suites["s1"], None)
        start = docker.call_args_list[0].args[0]
        self.assertIn("GENTS_EVAL_EXPORT_JSONL=1", start)
        self.assertIn(f"GENTS_EVAL_EXPORT_TIMEOUT_SECS={orchestrate.INLINE_EXPORT_TIMEOUT_SECS}", start)
        expected_sleep = str(self.config["limits"]["trial_secs"] + orchestrate.INLINE_EXPORT_MARGIN_SECS + orchestrate.EXPORT_MARGIN_SECS)
        self.assertEqual(start[-1], expected_sleep)

        (run.dir / "logs" / slot_id).mkdir(parents=True, exist_ok=True)
        export = run.dir / "slots" / slot_id / "attempts" / "1" / "eval"
        write(export / "result.json", {"exit_code": 0, "run_ids": ["run-1"]})
        # Raw U+2028/U+2029 inside JSON strings (as serde_json emits) must not split lines.
        payload = json.dumps({"run_id": "run-1", "case_id": "s1-case", "note": "a\u2028b\u2029c", "stages": []}, ensure_ascii=False) + "\n"
        write(export / "export.jsonl", payload)
        run.settle(slot_id, 1, 0, "exited", export)
        state = run.state(slot_id)
        self.assertEqual(state["state"], "done")
        self.assertEqual(state["export_jsonl"], f"exports/{slot_id}.jsonl")
        self.assertNotIn("export_jsonl_error", state)
        exported_path = run.dir / "exports" / f"{slot_id}.jsonl"
        self.assertEqual(exported_path.read_text(encoding="utf-8"), payload)
        self.assertFalse((run.dir / "exports" / f"{slot_id}.jsonl.tmp").exists())

        # A missing, symlinked, wrong-run-id, or malformed export.jsonl must never invalidate
        # done state, and must clear any stale exported file without manual cleanup.
        for label, setup in (
            ("missing", lambda path: path.unlink(missing_ok=True)),
            ("malformed", lambda path: path.write_text("not-json\n")),
            ("empty", lambda path: path.write_text("\n")),
            ("wrong-run-id", lambda path: path.write_text(json.dumps({"run_id": "other-run"}) + "\n")),
            ("symlink", lambda path: (path.unlink(missing_ok=True), path.symlink_to(self.run_dir / "run.json"))),
        ):
            with self.subTest(case=label):
                setup(export / "export.jsonl")
                run.settle(slot_id, 1, 0, "exited", export)
                state = run.state(slot_id)
                self.assertEqual(state["state"], "done")
                self.assertNotIn("export_jsonl", state)
                self.assertIn("export_jsonl_error", state)
                self.assertFalse(exported_path.exists())

    def test_inline_export_is_disabled_by_default(self):
        run = orchestrate.Run(self.run_dir)
        slots, suites = run.plan()
        slot_id = slots[0]
        absent = subprocess.CalledProcessError(125, "docker run")
        with patch.object(run, "docker", return_value=""), patch.object(orchestrate.subprocess, "run") as docker:
            docker.side_effect = [absent, None]
            with self.assertRaises(subprocess.CalledProcessError):
                run.run_slot(slot_id, run.replicas[0], Mock(), suites["s1"], None)
        start = docker.call_args_list[0].args[0]
        self.assertNotIn("GENTS_EVAL_EXPORT_JSONL=1", start)

        (run.dir / "logs" / slot_id).mkdir(parents=True, exist_ok=True)
        export = run.dir / "slots" / slot_id / "attempts" / "1" / "eval"
        write(export / "result.json", {"exit_code": 0, "run_ids": ["run-1"]})
        write(export / "export.jsonl", json.dumps({"run_id": "run-1"}) + "\n")
        run.settle(slot_id, 1, 0, "exited", export)
        self.assertEqual(run.state(slot_id)["state"], "done")
        self.assertFalse((run.dir / "exports").exists())

    def test_stage_usage_counts_follow_ups_and_keeps_unreported_usage_unknown(self):
        write(self.run_dir / "run.json", {**self.config, "export_jsonl": True})
        run = orchestrate.Run(self.run_dir)
        (slot_id,), _ = run.plan()
        (run.dir / "logs" / slot_id).mkdir(parents=True)
        export = self.run_dir / "slots" / slot_id / "attempts" / "1" / "eval"
        write(export / "result.json", {"exit_code": 0, "run_ids": ["run-1"]})
        write(export / "home/eval/runs/run-1/report.json", {"report": {"cells": [
            {"counts": {}, "usage": {"input_tokens": 250}, "slots": [
                {"case_id": "s1-case", "class": "pass", "score_bp": 10000}]}
        ]}})

        def request(request_id, calls, input_tokens, output_tokens, children=()):
            return {"request_id": request_id, "tool_calls": {"total": calls},
                    "usage": {"input_tokens": input_tokens, "output_tokens": output_tokens},
                    "child_requests": [{"transcript": child} for child in children]}

        child = request("child", 3, 50, None)
        huge_child = request("huge-child", 1, 2**64 - 1, 1)
        record = {"run_id": "run-1", "case_id": "s1-case", "split": "train", "stages": [
            {"stage_id": "build app", "transcript": request("build", 2, 100, 40, [child, child])},
            {"stage_id": "exercise", "transcript": request("exercise", 0, 0, 0)},
            {"stage_id": "missing", "transcript": request("missing", 2, 100, 40, [None])},
            {"stage_id": "overflow", "transcript": request("overflow", 1, 2, 1, [huge_child])},
            {"stage_id": "   ", "transcript": request("blank", 1, 1, 1)},
        ]}
        expected = [
            {"stage_id": "build app", "tool_calls": 5, "input_tokens": 150, "output_tokens": None},
            {"stage_id": "exercise", "tool_calls": 0, "input_tokens": 0, "output_tokens": 0},
            {"stage_id": "missing", "tool_calls": None, "input_tokens": None, "output_tokens": None},
            {"stage_id": "overflow", "tool_calls": 2, "input_tokens": None, "output_tokens": 2},
        ]
        for case, usage in (("s1-case", expected), ("another-case", None)):
            write(export / "export.jsonl", {**record, "case_id": case})
            run.settle(slot_id, 1, 0, "exited", export)
            slot = orchestrate.summarize(run, [slot_id])["slots"][0]
            self.assertEqual(slot["class"], "pass")
            self.assertEqual(slot["input_tokens"], 250)
            self.assertEqual(slot.get("stage_usage"), usage)
        with self.assertRaises(orchestrate.Untrusted):
            orchestrate.validated_jsonl(json.dumps({"run_id": None}).encode() + b"\n", None)

    def test_start_records_order_export_and_agent_memory(self):
        script = pathlib.Path(__file__).resolve().parents[1] / "run-container.sh"
        repo = pathlib.Path(__file__).resolve().parents[3]
        head = subprocess.check_output(["git", "-C", str(repo), "rev-parse", "HEAD"], text=True).strip()
        bin_dir = self.run_dir.parent / "bin"
        bin_dir.mkdir(exist_ok=True)
        docker = bin_dir / "docker"
        docker.write_text(f"#!/usr/bin/env bash\necho '{IMAGE_ID} {head}'\n")
        docker.chmod(0o755)
        setsid = bin_dir / "setsid"
        setsid.write_text("#!/usr/bin/env bash\nprintf '{}' > summary.json\nexit 0\n")
        setsid.chmod(0o755)
        target = self.run_dir / "targets" / "replica-a.json"
        env = dict(
            os.environ,
            PATH=f"{bin_dir}:{os.environ['PATH']}",
            GENTS_EVAL_CONTAINER_HOST="local",
            GENTS_EVAL_CONTAINER_ROOT=str(self.run_dir.parent),
        )
        bad_order = subprocess.run(
            ["bash", str(script), "start", "--name", "bad-order", "--image", "gents-eval:abc",
             "--target", str(target), "--order", "bogus", "--suites-dir", str(self.fixtures)],
            env=env, capture_output=True, text=True,
        )
        self.assertEqual(bad_order.returncode, 2)

        for bad_cps in ("0", "-1", "two"):
            with self.subTest(cpuset_per_slice=bad_cps):
                bad = subprocess.run(
                    ["bash", str(script), "start", "--name", "bad-cps", "--image", "gents-eval:abc",
                     "--target", str(target), "--cpuset-per-slice", bad_cps, "--suites-dir", str(self.fixtures)],
                    env=env, capture_output=True, text=True,
                )
                self.assertEqual(bad.returncode, 2)

        for arguments, named in (([], {}), (["--suites-dir", str(self.run_dir / "absent")], {}),
                                 ([], {"GENTS_EVAL_SUITES_DIR": str(self.run_dir / "absent")})):
            with self.subTest(arguments=arguments, named=named):
                unnamed = subprocess.run(
                    ["bash", str(script), "start", "--name", "no-suites", "--image", "gents-eval:abc",
                     "--target", str(target), *arguments],
                    env={**env, **named}, capture_output=True, text=True,
                )
                self.assertEqual(unnamed.returncode, 2, unnamed.stderr)
                self.assertRegex(unnamed.stderr, "pass --suites-dir DIR or set GENTS_EVAL_SUITES_DIR|no suites directory")
                self.assertFalse((self.run_dir.parent / "no-suites").exists())

        started = subprocess.run(
            ["bash", str(script), "start", "--name", "with-flags", "--image", "gents-eval:abc",
             "--target", str(target), "--suite", "workflows", "--order", "lexical", "--export-jsonl", "--agent-memory", "off",
             "--cpuset-per-slice", "2", "--suites-dir", str(self.fixtures)],
            env={**env, "GENTS_EVAL_SUITES_DIR": str(self.run_dir / "absent")}, capture_output=True, text=True,
        )
        self.assertEqual(started.returncode, 0, started.stderr)
        staged = self.run_dir.parent / "with-flags" / "run.json"
        self.assertTrue(staged.is_file(), started.stderr)
        cfg = json.loads(staged.read_text())
        self.assertEqual((cfg["suites_dir"], cfg["suites_commit"]), (str(self.fixtures.resolve()), None))
        self.assertEqual(sorted(path.relative_to(staged.parent / "source").as_posix()
                                for path in (staged.parent / "source").rglob("*") if path.is_file()),
                         ["scripts/evals/matrix.json"])
        self.assertEqual(cfg["order"], "lexical")
        self.assertTrue(cfg["export_jsonl"])
        self.assertEqual(cfg["agent_memory"], "off")
        self.assertEqual(cfg["cpuset_per_slice"], 2)

        defaulted = subprocess.run(
            ["bash", str(script), "start", "--name", "default-flags", "--image", "gents-eval:abc",
             "--target", str(target), "--suite", "workflows"],
            env={**env, "GENTS_EVAL_SUITES_DIR": str(self.fixtures)}, capture_output=True, text=True,
        )
        self.assertEqual(defaulted.returncode, 0, defaulted.stderr)
        staged_default = self.run_dir.parent / "default-flags" / "run.json"
        self.assertTrue(staged_default.is_file(), defaulted.stderr)
        cfg_default = json.loads(staged_default.read_text())
        self.assertEqual(cfg_default["suites_dir"], str(self.fixtures.resolve()))
        self.assertEqual(cfg_default["order"], "lpt")
        self.assertFalse(cfg_default["export_jsonl"])
        self.assertEqual(cfg_default["agent_memory"], "default")
        self.assertEqual(cfg_default["cpuset_per_slice"], 1)

    def test_start_records_untracked_suites_as_dirty_and_refuses_a_failed_git_status(self):
        script = pathlib.Path(__file__).resolve().parents[1] / "run-container.sh"
        repo = pathlib.Path(__file__).resolve().parents[3]
        head = subprocess.check_output(["git", "-C", str(repo), "rev-parse", "HEAD"], text=True).strip()
        bin_dir = self.run_dir.parent / "bin-revision"
        bin_dir.mkdir()
        for name, body in (("docker", f"echo '{IMAGE_ID} {head}'\n"), ("setsid", "printf '{}' > summary.json\nexit 0\n")):
            (bin_dir / name).write_text("#!/usr/bin/env bash\n" + body)
            (bin_dir / name).chmod(0o755)
        for arguments in (["init", "--quiet"], ["add", "--all"],
                          ["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false",
                           "commit", "--quiet", "--message", "suites"],
                          ["config", "status.showUntrackedFiles", "no"]):
            subprocess.run(["git", "-C", str(self.fixtures), *arguments], check=True, capture_output=True)
        suites_head = subprocess.check_output(["git", "-C", str(self.fixtures), "rev-parse", "HEAD"], text=True).strip()
        env = dict(os.environ, PATH=f"{bin_dir}:{os.environ['PATH']}", GENTS_EVAL_CONTAINER_HOST="local",
                   GENTS_EVAL_CONTAINER_ROOT=str(self.run_dir.parent), GENTS_EVAL_SUITES_DIR=str(self.fixtures))

        def start(name, **extra):
            return subprocess.run(
                ["bash", str(script), "start", "--name", name, "--image", "gents-eval:abc",
                 "--target", str(self.run_dir / "targets" / "replica-a.json"), "--suite", "s1"],
                env={**env, **extra}, capture_output=True, text=True)

        def recorded(name):
            return json.loads((self.run_dir.parent / name / "run.json").read_text())["suites_commit"]

        self.assertEqual(start("clean").returncode, 0)
        self.assertEqual(recorded("clean"), suites_head)
        self.assertEqual(recorded("clean"), orchestrate.registry.revision(self.fixtures))
        write(self.fixtures / "ladder/s1/vectors/untracked.json", {"expected": "answer"})
        self.assertEqual(start("untracked").returncode, 0)
        self.assertEqual(recorded("untracked"), f"{suites_head}-dirty")
        self.assertEqual(recorded("untracked"), orchestrate.registry.revision(self.fixtures))

        real_git = orchestrate.shutil.which("git")
        failing = self.run_dir.parent / "bin-failing-git"
        failing.mkdir()
        (failing / "git").write_text(f"#!/usr/bin/env bash\n[ \"$1\" = status ] && exit 128\nexec {real_git} \"$@\"\n")
        (failing / "git").chmod(0o755)
        refused = start("unknown", PATH=f"{failing}:{env['PATH']}")
        self.assertEqual(refused.returncode, 2, refused.stderr)
        self.assertIn("git status failed", refused.stderr)
        self.assertFalse((self.run_dir.parent / "unknown").exists())

    def test_start_accepts_pulled_registry_image_and_hints_pull_when_missing(self):
        script = pathlib.Path(__file__).resolve().parents[1] / "run-container.sh"
        repo = pathlib.Path(__file__).resolve().parents[3]
        head = subprocess.check_output(["git", "-C", str(repo), "rev-parse", "HEAD"], text=True).strip()
        image = "ghcr.io/gents-ai/gents-eval:v1.0.0-rc4"
        bin_dir = self.run_dir.parent / "bin-registry"
        bin_dir.mkdir(exist_ok=True)
        docker = bin_dir / "docker"
        docker.write_text(
            "#!/usr/bin/env bash\n"
            "[ \"${FAKE_DOCKER_MISSING:-0}\" = 1 ] && exit 1\n"
            f"echo '{IMAGE_ID} {head}'\n"
        )
        docker.chmod(0o755)
        setsid = bin_dir / "setsid"
        setsid.write_text("#!/usr/bin/env bash\nprintf '{}' > summary.json\nexit 0\n")
        setsid.chmod(0o755)
        target = self.run_dir / "targets" / "replica-a.json"
        env = dict(
            os.environ,
            PATH=f"{bin_dir}:{os.environ['PATH']}",
            GENTS_EVAL_CONTAINER_HOST="local",
            GENTS_EVAL_CONTAINER_ROOT=str(self.run_dir.parent),
            GENTS_EVAL_SUITES_DIR=str(self.fixtures),
        )
        missing = subprocess.run(
            ["bash", str(script), "start", "--name", "missing-registry", "--image", image,
             "--target", str(target), "--suite", "workflows"],
            env={**env, "FAKE_DOCKER_MISSING": "1"}, capture_output=True, text=True,
        )
        self.assertEqual(missing.returncode, 2)
        self.assertIn(f"docker pull {image}", missing.stderr)

        started = subprocess.run(
            ["bash", str(script), "start", "--name", "registry-image", "--image", image,
             "--target", str(target), "--suite", "workflows"],
            env=env, capture_output=True, text=True,
        )
        self.assertEqual(started.returncode, 0, started.stderr)
        run = orchestrate.Run(self.run_dir.parent / "registry-image")
        self.assertEqual(run.config["image"], image)
        self.assertEqual(run.config["image_commit"], head)

    def test_disk_budget_is_split_across_eval_and_workspace_tmpfs(self):
        eval_disk, workspace_disk = orchestrate.disk_budget_split("2g")
        self.assertEqual(eval_disk + workspace_disk, orchestrate.size_bytes("2g"))
        run = orchestrate.Run(self.run_dir)
        slots, suites = run.plan()
        absent = subprocess.CalledProcessError(125, "docker run")
        with patch.object(run, "docker", return_value=""), patch.object(orchestrate.subprocess, "run") as docker:
            docker.side_effect = [absent, None]
            with self.assertRaises(subprocess.CalledProcessError):
                run.run_slot(slots[0], run.replicas[0], Mock(), suites["s1"], None)
        start = docker.call_args_list[0].args[0]
        tmpfs = [start[i + 1] for i, arg in enumerate(start) if arg == "--tmpfs"]
        eval_mount = next(spec for spec in tmpfs if spec.startswith("/eval:"))
        ws_mount = next(spec for spec in tmpfs if spec.startswith("/workspace:"))
        expected_eval, expected_ws = orchestrate.disk_budget_split(self.config["limits"]["disk"])
        self.assertIn(f"size={expected_eval},", eval_mount)
        self.assertIn(f"size={expected_ws},", ws_mount)

    def test_export_retains_workspace_under_the_retained_trial_directory(self):
        def make_tar(files):
            buf = io.BytesIO()
            with tarfile.open(fileobj=buf, mode="w") as archive:
                for name, data in files:
                    info = tarfile.TarInfo(name=name)
                    info.size = len(data)
                    archive.addfile(info, io.BytesIO(data))
            buf.seek(0)
            return buf

        run = orchestrate.Run(self.run_dir)
        eval_tar = make_tar([("home/eval/runs/r1/trials/t1/evidence.json", b"{}")])
        ws_tar = make_tar([("output.txt", b"hello workspace")])

        class FakeProc:
            def __init__(self, stream):
                self.stdout = stream
            def kill(self):
                pass
            def wait(self):
                return 0

        logs = self.run_dir / "logs" / "slot-1"
        logs.mkdir(parents=True)
        dest = self.run_dir / "slots" / "slot-1" / "attempts" / "1"
        with patch.object(orchestrate.subprocess, "Popen", side_effect=[FakeProc(eval_tar), FakeProc(ws_tar)]):
            exported = run.export("container-1", dest, logs, self.config["limits"])
        retained_ws = exported / "home/eval/runs/r1/trials/t1/workspace/output.txt"
        self.assertTrue(retained_ws.is_file())
        self.assertEqual(retained_ws.read_bytes(), b"hello workspace")


if __name__ == "__main__":
    unittest.main()
