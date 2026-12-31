import unittest

from pr_scope import documentation_only, lanes, validation_scope


class PullRequestLanes(unittest.TestCase):
    def test_docs_classification_requires_a_complete_nonempty_docs_diff(self):
        self.assertTrue(documentation_only(["README.md", "app/ox-mobile/README.md", "docs/desktop/keys.md"]))
        for paths in ([], ["src/main.rs", "docs/README.md"], ["app/packaging/macos-download.md"]):
            self.assertFalse(documentation_only(paths))

    def test_root_readme_selects_no_platform_lanes(self):
        flags = lanes(["README.md"], False)
        self.assertFalse(any(flags.values()))

    def test_integrated_code_candidate_checks_every_unsigned_release_target(self):
        paths = ["app/ci/claude-protocol.sh"]
        self.assertFalse(validation_scope(paths, "pull_request", False)["full"])
        candidate = validation_scope(paths, "merge_group", False)
        self.assertTrue(all(candidate[k] for k in ("native", "packages", "mac_package", "full", "mobile")))
        self.assertFalse(candidate["docs_only"])
        self.assertTrue(validation_scope(["app/ox-mobile/README.md"], "merge_group", False)["docs_only"])
        self.assertTrue(validation_scope(["README.md", *paths], "merge_group", False)["full"])

    def test_native_code_and_its_fixtures_get_native_tests(self):
        for path in ("app/ox-host/src/engine.rs", "src/workers/jobs.rs",
                     "app/ox-desk-core/tests/fixtures/claude-link.sh",
                     "evals/test_evals.py"):
            with self.subTest(path=path):
                flags = lanes([path], False)
                self.assertTrue(flags["native"])
                self.assertFalse(flags["packages"])

    def test_window_tests_select_the_linux_package(self):
        # test-bin.sh hands the package's scripts their test executables.
        for path in ("app/tests/mixed_runtime_window.py", "app/ci/test-bin.sh"):
            with self.subTest(path=path):
                flags = lanes([path], False)
                self.assertTrue(flags["packages"])
                self.assertFalse(flags["full"])

    def test_the_full_ci_label_selects_the_legs_main_builds(self):
        # The macOS package runs the desktop tests, so no focused job repeats them.
        self.assertEqual(lanes(["README.md"], True),
                         {"native": True, "packages": True, "mac_package": True,
                          "focused": [], "full": True, "mobile": True, "corrections": True})

    def test_only_the_inputs_of_corrections_run_the_clients_for_them(self):
        for path in ("app/ox-pty/src/correction.rs", "app/ox-pty/examples/terminal_drive.rs",
                     "app/common/terminal_record.rs", "app/ox-host-web/src/operator.rs",
                     "app/tests/stock_terminal_replace.py", ".github/workflows/ci.yml"):
            with self.subTest(path=path):
                self.assertTrue(lanes([path], False)["corrections"])
        for path in ("app/ox-mobile/src/terminal.rs", "app/ox-host-web/src/client.rs", "src/main.rs"):
            with self.subTest(path=path):
                self.assertFalse(lanes([path], False)["corrections"])
        self.assertTrue(validation_scope(["src/main.rs"], "merge_group", False)["corrections"])

    def test_mobile_and_shared_inputs_select_mobile_checks(self):
        for path in ("app/ox-mobile/src/mobile.rs", "app/Cargo.lock", "app/common/home_scene.rs", "app/ox-worktree/src/checkpoint.rs",
                     "src/desktop_state.rs", "src/managed_install.rs", "app/ox-desk-core/src/store/replica/transport.rs",
                     "app/ox-host-web/src/client.rs", ".github/workflows/mobile.yml"):
            with self.subTest(path=path):
                self.assertTrue(lanes([path], False)["mobile"])
        self.assertFalse(lanes(["app/ox-desktop/src/main.rs"], False)["mobile"])

    def test_protocol_recovery_selects_shared_checks(self):
        for path in ("app/common/protocol_update.rs", "app/common/protocol_update_task.rs"):
            with self.subTest(path=path):
                flags = lanes([path], False)
                self.assertTrue(flags["mobile"])
                self.assertIn("macos-26", flags["focused"])
                self.assertIn("ubuntu-24.04", flags["focused"])

    def test_shared_packaging_selects_both_platforms(self):
        for path in ("app/package.sh", "app/packaging/Info.plist", "install.sh",
                     "src/update.rs", "src/update/desktop.rs", "src/managed_install.rs",
                     ".github/workflows/desktop.yml", "app/tests/packaged-window.swift",
                     "app/ox-desk-probe/src/gate.py", "app/gate.toml",
                     "app/ci/build-oxa.sh", "app/tests/host_oxa_session.py", "src/oxa_host.rs"):
            with self.subTest(path=path):
                flags = lanes([path], False)
                self.assertTrue(flags["packages"] and flags["mac_package"])
                self.assertFalse(flags["focused"])

    def test_unrelated_cli_source_does_not_schedule_macos_or_mobile(self):
        flags = lanes(["src/picker.rs"], False)
        self.assertNotIn("macos-26", flags["focused"])
        self.assertFalse(flags["mobile"])

    def test_macos_implements_the_desktop_platform_paths(self):
        for path in ("app/ox-desktop/src/platform.rs", "app/ox-desktop/src/platform/probe.rs",
                     "app/ox-desktop/src/terminal.rs"):
            with self.subTest(path=path):
                flags = lanes([path], False)
                self.assertEqual(flags["focused"], ["macos-26"])
                self.assertFalse(flags["packages"])

    def test_host_fixture_inputs_run_the_linux_lane(self):
        for path in ("app/ox-host/src/engine.rs", "app/ox-host-web/tests/native_client.py",
                     "app/ox-host-web/tests/iroh_fixture.py", "app/ox-host-web/tests/check.sh"):
            with self.subTest(path=path):
                flags = lanes([path], False)
                self.assertEqual(flags["focused"], ["ubuntu-24.04"])
                self.assertFalse(flags["packages"])

    def test_build_inputs_exercise_both_consumers(self):
        for path in ("Cargo.lock", "app/Cargo.lock", "app/ox-desktop/Cargo.toml",
                     "app/ox-pty/build.rs", "build.rs", "app/.cargo/config.toml",
                     "src/claude_models.rs", "app/ox-desk-core/src/host_protocol.rs"):
            with self.subTest(path=path):
                flags = lanes([path], False)
                self.assertTrue(flags["native"])
                self.assertCountEqual(flags["focused"], ["macos-26", "ubuntu-24.04"])
                self.assertFalse(flags["packages"])

    def test_linux_window_package_still_needs_a_separate_macos_gui_check(self):
        flags = lanes(["app/tests/mixed_runtime_window.py", "app/ox-desktop/src/main.rs",
                       "app/ox-host-web/tests/native_client.py"], False)
        self.assertTrue(flags["packages"])
        self.assertFalse(flags["mac_package"])
        self.assertEqual(flags["focused"], ["macos-26"])

    def test_ci_workflow_or_selector_runs_focused_jobs_even_when_packaging_runs(self):
        for path in (".github/workflows/ci.yml", "app/ci/pr_scope.py"):
            with self.subTest(path=path):
                flags = lanes([path, "app/package.sh"], False)
                self.assertTrue(flags["packages"] and flags["mac_package"])
                self.assertCountEqual(flags["focused"], ["macos-26", "ubuntu-24.04"])

    def test_stock_client_download_changes_run_every_package_runner(self):
        for path in ("app/ci/npm.sh", ".github/actions/stock-client-downloads/action.yml",
                     ".github/actions/upload-artifact/action.yml"):
            with self.subTest(path=path):
                flags = lanes([path], False)
                self.assertTrue(flags["packages"] and flags["mac_package"])

    def test_apt_changes_run_in_the_linux_package_lane(self):
        for path in ("app/ci/apt-update.sh", "app/ci/apt_archives.py", "app/ci/test_apt_archives.py"):
            flags = lanes([path], False)
            self.assertTrue(flags["packages"])
            self.assertFalse(flags["mac_package"])
