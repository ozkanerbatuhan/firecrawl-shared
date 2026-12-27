"""manage.py on and off, against a config file in a temporary folder. Runs on every operating system.

Usage: python -m unittest discover -s tests/unit
"""
import argparse
import contextlib
import io
import json
import pathlib
import sys
import tempfile
import unittest
from unittest import mock

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[2] / "scripts"))
import manage  # noqa: E402

OLD = {"command": "firecrawl-local", "args": ["mcp"], "env": {"FIRECRAWL_API_KEY": "fc-old"}}
OTHER = {"command": "other-server", "args": []}


def flipped(data, _seal):
    """Stands in for the Windows encryption: unreadable, and undone by a second pass."""
    return bytes(byte ^ 0x5A for byte in data)


class SwitchTest(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = pathlib.Path(folder.name)
        self.config = self.folder / ".claude.json"
        for name, value in {
            "BACKUPS": self.folder / "backups",
            "dpapi": flipped,
            "stored": lambda: {"apiKey": "fc-new", "token": "t" * 64},
            "wait_until_up": lambda *_: {"status": "ok"},
        }.items():
            patch = mock.patch.object(manage, name, value)
            patch.start()
            self.addCleanup(patch.stop)

    def write(self, config):
        self.config.write_bytes(manage.dump(config).encode("utf-8"))
        return self.config.read_bytes()

    def run_quietly(self, action, **options):
        with contextlib.redirect_stdout(io.StringIO()) as printed:
            action(argparse.Namespace(config=self.config, **options))
        return printed.getvalue()

    def servers(self):
        return json.loads(self.config.read_text(encoding="utf-8")).get("mcpServers")

    def test_on_changes_only_the_firecrawl_entry_and_off_puts_it_back(self):
        before = self.write({"theme": "dark", "mcpServers": {"other": OTHER, "firecrawl": OLD}, "note": "ığü"})
        self.run_quietly(manage.switch_on)
        self.assertEqual(self.servers()["other"], OTHER)
        self.assertEqual(self.servers()["firecrawl"]["url"], manage.URL)
        self.assertNotIn("fc-old", self.config.read_text(encoding="utf-8"))
        self.run_quietly(manage.switch_off, backup=None)
        self.assertEqual(self.config.read_bytes(), before)

    def test_on_works_without_a_firecrawl_entry_and_off_takes_it_out(self):
        for config in ({"theme": "dark", "mcpServers": {"other": OTHER}}, {"theme": "dark"}):
            with self.subTest(config=config):
                self.write(config)
                self.run_quietly(manage.switch_on)
                self.assertEqual(self.servers()["firecrawl"]["url"], manage.URL)
                backup = max((self.folder / "backups").iterdir())
                self.run_quietly(manage.switch_off, backup=backup)
                self.assertNotIn("firecrawl", self.servers())
                backup.unlink()

    def test_on_replaces_the_hosted_server(self):
        self.write({"mcpServers": {"firecrawl": {"type": "http", "url": "https://mcp.example/v2/mcp"}}})
        self.run_quietly(manage.switch_on)
        self.assertEqual(self.servers()["firecrawl"]["url"], manage.URL)

    def test_a_second_on_changes_nothing(self):
        self.write({"mcpServers": {"firecrawl": OLD}})
        self.run_quietly(manage.switch_on)
        after = self.config.read_bytes()
        with self.assertRaises(SystemExit):
            self.run_quietly(manage.switch_on)
        self.assertEqual(self.config.read_bytes(), after)

    def test_a_config_in_another_layout_is_left_alone(self):
        self.config.write_text('{"mcpServers":{"firecrawl":{}}}', encoding="utf-8")
        before = self.config.read_bytes()
        with self.assertRaises(SystemExit):
            self.run_quietly(manage.switch_on)
        self.assertEqual(self.config.read_bytes(), before)

    def install(self, kept, environment):
        """What install hands to `store`, and what it prints, with nothing really installed."""
        program = self.folder / "new.exe"
        program.write_bytes(b"program")
        done = mock.Mock(return_value=argparse.Namespace(returncode=0, stderr="", stdout=""))
        fakes = {
            "FOLDER": self.folder / "installed", "EXE": self.folder / "installed" / "firecrawl-shared.exe", "run": done,
            "stored": lambda: kept, "stop_server": lambda: None, "register_task": lambda: "never",
        }
        with mock.patch.multiple(manage, **fakes), mock.patch.dict(manage.os.environ, environment):
            if "FIRECRAWL_API_KEY" not in environment:
                manage.os.environ.pop("FIRECRAWL_API_KEY", None)
            printed = self.run_quietly(manage.install, exe=program)
        return done.call_args_list[0].kwargs["env"], printed

    def test_install_works_without_a_key(self):
        self.write({"theme": "dark"})
        env, printed = self.install({}, {})
        self.assertEqual(env["FIRECRAWL_API_KEY"], "")
        self.assertEqual(len(env["FIRECRAWL_SHARED_TOKEN"]), 64)
        self.assertIn("no Firecrawl key", printed)

    def test_a_key_can_be_added_later_and_the_token_stays(self):
        self.write({"theme": "dark"})
        env, printed = self.install({"apiKey": None, "token": "t" * 64}, {"FIRECRAWL_API_KEY": "fc-later"})
        self.assertEqual((env["FIRECRAWL_API_KEY"], env["FIRECRAWL_SHARED_TOKEN"]), ("fc-later", "t" * 64))
        self.assertNotIn("no Firecrawl key", printed)

    def test_installing_again_keeps_the_stored_key(self):
        self.write({"theme": "dark"})
        env, _ = self.install({"apiKey": "fc-kept", "token": "t" * 64}, {})
        self.assertEqual(env["FIRECRAWL_API_KEY"], "fc-kept")

    def test_a_missing_config_is_explained(self):
        with self.assertRaisesRegex(SystemExit, "start Claude Code once"):
            self.run_quietly(manage.switch_on)

    def test_the_backup_does_not_show_the_key(self):
        self.write({"mcpServers": {"firecrawl": OLD}})
        self.run_quietly(manage.switch_on)
        for backup in (self.folder / "backups").iterdir():
            self.assertNotIn(b"fc-old", backup.read_bytes())


if __name__ == "__main__":
    unittest.main()
