# Copyright(c) The Maintainers of Nanvix.
# Licensed under the MIT License.

"""Unit tests for the release script (scripts/create-release.py)."""

from __future__ import annotations

import contextlib
import importlib.util
import io
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

_REPO_ROOT = Path(__file__).resolve().parent.parent


def _load_script():
    spec = importlib.util.spec_from_file_location(
        "create_release", _REPO_ROOT / "scripts" / "create-release.py"
    )
    if spec is None or spec.loader is None:
        raise ImportError("cannot load scripts/create-release.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


create_release = _load_script()


def _cargo_toml(version: str) -> str:
    return f'[workspace]\nmembers = []\n\n[workspace.package]\nversion = "{version}"\n'


def _git(cwd: Path, *args: str) -> str:
    proc = subprocess.run(
        ["git", *args], cwd=cwd, check=True, capture_output=True, text=True
    )
    return proc.stdout.strip()


def _write(root: Path, files: dict[str, str]) -> None:
    for rel, text in files.items():
        with open(root / rel, "w", encoding="utf-8", newline="\n") as handle:
            handle.write(text)


class CreateAndPushReleaseTest(unittest.TestCase):
    """Releases of a merge commit on a `dev` branch that moves under the release job.

    The remote `dev` branch lives in a bare repository. Commits land on it from an
    `upstream` clone, and the release job runs in a `job` clone checked out at the merge
    commit, like the `Create Release` CI job.
    """

    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)

        # Isolate git from the host configuration (commit signing, hooks, line endings).
        config = root / "gitconfig"
        config.write_text(
            "[user]\n\tname = Test\n\temail = test@example.com\n"
            "[commit]\n\tgpgsign = false\n"
            "[core]\n\tautocrlf = false\n",
            encoding="utf-8",
        )
        env = {"GIT_CONFIG_GLOBAL": str(config), "GIT_CONFIG_NOSYSTEM": "1"}
        patcher = mock.patch.dict(os.environ, env)
        patcher.start()
        self.addCleanup(patcher.stop)

        self.remote = root / "remote.git"
        self.upstream = root / "upstream"
        self.job = root / "job"
        _git(root, "init", "-q", "--bare", "-b", "dev", str(self.remote))
        _git(root, "init", "-q", "-b", "dev", str(self.upstream))
        _git(self.upstream, "remote", "add", "origin", str(self.remote))

        self._commit({"Cargo.toml": _cargo_toml("0.1.0"), "Cargo.lock": ""}, "Init")
        _git(self.upstream, "checkout", "-q", "-b", "feature")
        self._commit({"feature.txt": "feature\n"}, "Add feature")
        _git(self.upstream, "checkout", "-q", "dev")
        _git(self.upstream, "merge", "-q", "--no-ff", "-m", "Merge #1", "feature")
        _git(self.upstream, "push", "-q", "origin", "dev")
        self.merge = _git(self.upstream, "rev-parse", "HEAD")

        _git(root, "clone", "-q", str(self.remote), str(self.job))
        cwd = os.getcwd()
        os.chdir(self.job)
        self.addCleanup(os.chdir, cwd)

    def _commit(self, files: dict[str, str], message: str) -> str:
        _write(self.upstream, files)
        _git(self.upstream, "add", "-A")
        _git(self.upstream, "commit", "-q", "-m", message)
        return _git(self.upstream, "rev-parse", "HEAD")

    def _land(self, files: dict[str, str], message: str) -> str:
        """Lands a commit on the remote `dev` branch and returns it."""
        _git(self.upstream, "fetch", "-q", "origin")
        _git(self.upstream, "reset", "-q", "--hard", "origin/dev")
        commit = self._commit(files, message)
        _git(self.upstream, "push", "-q", "origin", "dev")
        return commit

    def _remote_git(self, *args: str) -> str:
        # Name the bare repository explicitly: hosts may set safe.bareRepository=explicit.
        return _git(self.job, f"--git-dir={self.remote}", *args)

    def _remote_tip(self) -> tuple[str, str, str]:
        """Returns the message, parent, and Cargo.toml of the remote `dev` tip."""
        return (
            self._remote_git("log", "-1", "--format=%B", "dev"),
            self._remote_git("rev-parse", "dev^"),
            self._remote_git("show", "dev:Cargo.toml") + "\n",
        )

    def _release(self, *flags: str, push: mock.Mock | None = None) -> mock.MagicMock:
        """Runs `create-release.py --push` and returns the mocked `time.sleep`."""
        argv = ["create-release.py", "--push", *(flags or ["--patch"])]
        with contextlib.ExitStack() as stack:
            stack.enter_context(mock.patch.object(sys, "argv", argv))
            stack.enter_context(mock.patch.object(create_release, "update_cargo_lock"))
            stack.enter_context(contextlib.redirect_stdout(io.StringIO()))
            stack.enter_context(contextlib.redirect_stderr(io.StringIO()))
            if push is not None:
                stack.enter_context(mock.patch.object(create_release, "git_push", push))
            sleep = stack.enter_context(mock.patch("time.sleep"))
            create_release.main()
        return sleep

    def _released(self, version: str) -> str:
        """Returns the message of the release commit of the merge commit."""
        return f"Nanvix {version}\n\nRelease-For: {self.merge}"

    def test_stale_checkout_releases_on_top_of_the_remote_tip(self) -> None:
        # Like a benchmark baseline commit: not a merge commit, so the merge check must
        # run on the checked out commit, before syncing with the remote.
        data = self._land({"data.csv": "1\n"}, "data: update benchmark baselines")

        sleep = self._release()

        self.assertEqual(
            self._remote_tip(), (self._released("0.1.1"), data, _cargo_toml("0.1.1"))
        )
        sleep.assert_not_called()

    def test_rejected_push_bumps_the_version_again_on_the_new_tip(self) -> None:
        real_push = create_release.git_push
        racing = []

        def push(branch: str) -> bool:
            # The release of another merge commit lands right before the first push,
            # which gets rejected.
            if not racing:
                files = {"Cargo.toml": _cargo_toml("0.1.1")}
                message = f"Nanvix 0.1.1\n\nRelease-For: {'a' * 40}"
                racing.append(self._land(files, message))
            return real_push(branch)

        sleep = self._release(push=mock.Mock(side_effect=push))

        self.assertEqual(
            self._remote_tip(),
            (self._released("0.1.2"), racing[0], _cargo_toml("0.1.2")),
        )
        sleep.assert_called_once_with(create_release._PUSH_BACKOFF_SECONDS)

    def test_rerun_of_a_successful_release_does_nothing(self) -> None:
        self._release()
        release = self._remote_git("rev-parse", "dev")
        # The re-run checks out the merge commit again.
        _git(self.job, "reset", "-q", "--hard", self.merge)
        push = mock.Mock(return_value=True)

        self._release(push=push)

        push.assert_not_called()
        self.assertEqual(self._remote_git("rev-parse", "dev"), release)

    def test_manual_release_records_no_merge_commit(self) -> None:
        # Even from a checkout of a released merge commit, a manual release is not skipped.
        self._release()
        _git(self.job, "reset", "-q", "--hard", self.merge)

        self._release("--minor", "--skip-merge-check", "--skip-ci")

        message, _, cargo_toml = self._remote_tip()
        self.assertEqual(
            (message, cargo_toml), ("Nanvix 0.2.0 [skip ci]", _cargo_toml("0.2.0"))
        )

    def test_gives_up_after_the_last_attempt(self) -> None:
        push = mock.Mock(return_value=False)

        with self.assertRaises(SystemExit) as raised:
            self._release(push=push)

        self.assertEqual(raised.exception.code, 1)
        self.assertEqual(push.call_count, create_release._PUSH_ATTEMPTS)
        self.assertEqual(self._remote_git("rev-parse", "dev"), self.merge)

    def test_refuses_to_release_a_commit_that_left_the_remote_branch(self) -> None:
        parent = f"{self.merge}^1"
        _git(self.upstream, "push", "-q", "-f", "origin", f"{parent}:refs/heads/dev")
        push = mock.Mock(return_value=True)

        with self.assertRaises(SystemExit) as raised:
            self._release(push=push)

        self.assertEqual(raised.exception.code, 1)
        push.assert_not_called()
        self.assertEqual(_git(self.job, "rev-parse", "HEAD"), self.merge)

    def test_refuses_to_discard_uncommitted_changes(self) -> None:
        _write(self.job, {"feature.txt": "local change\n"})
        push = mock.Mock(return_value=True)

        with self.assertRaises(SystemExit) as raised:
            self._release(push=push)

        self.assertEqual(raised.exception.code, 1)
        push.assert_not_called()
        self.assertEqual(
            (self.job / "feature.txt").read_text(encoding="utf-8"), "local change\n"
        )

    def test_refuses_to_overwrite_untracked_files(self) -> None:
        # The remote tip adds a file that is untracked in the checkout.
        self._land({"new.txt": "remote\n"}, "Add new.txt")
        _write(self.job, {"new.txt": "local\n"})
        push = mock.Mock(return_value=True)

        with self.assertRaises(SystemExit) as raised:
            self._release(push=push)

        self.assertEqual(raised.exception.code, 1)
        push.assert_not_called()
        self.assertEqual((self.job / "new.txt").read_text(encoding="utf-8"), "local\n")

    def test_finds_untracked_files_that_git_status_hides(self) -> None:
        # status.showUntrackedFiles=no hides untracked files from a plain `git status`.
        _git(self.job, "config", "status.showUntrackedFiles", "no")
        self._land({"new.txt": "remote\n"}, "Add new.txt")
        _write(self.job, {"new.txt": "local\n"})
        push = mock.Mock(return_value=True)

        with self.assertRaises(SystemExit) as raised:
            self._release(push=push)

        self.assertEqual(raised.exception.code, 1)
        push.assert_not_called()
        self.assertEqual((self.job / "new.txt").read_text(encoding="utf-8"), "local\n")


if __name__ == "__main__":
    unittest.main()
