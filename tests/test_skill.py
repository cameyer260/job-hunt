"""Offline checks for the optional agent skill, using isolated home directories."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


PROJECT = Path(__file__).resolve().parents[1]
INSTALLER = PROJECT / "scripts/install-skill.py"


class SkillTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name).resolve()
        self.config = self.home / "preferences/job-hunt/config.toml"
        self.config.parent.mkdir(parents=True)
        self.config.write_text('[paths]\ndata_dir = "~/my tracker"\n')
        self.skill = self.home / ".agents/skills/job-hunt"
        self.env = dict(HOME=str(self.home), XDG_CONFIG_HOME=str(self.config.parent.parent),
                        XDG_STATE_HOME=str(self.home / "state"), CODEX_HOME=str(self.home / "custom-codex"))

    def invoke(self, script, *args, check=True):
        return subprocess.run([sys.executable, str(script), *args], check=check, cwd=self.home,
                              env=self.env, capture_output=True, text=True)

    def report(self, *args):
        result = self.invoke(self.skill / "scripts/summary.py", *args)
        return json.loads(result.stdout)

    def test_copy_and_links_are_reusable(self):
        for _ in range(2):
            self.invoke(INSTALLER, "codex", "claude", "--skills-dir", "my agent/skills")
        self.assertFalse(self.skill.is_symlink())
        for root in ["custom-codex", ".claude", "my agent"]:
            dest = self.home / root / "skills/job-hunt"
            self.assertTrue(dest.is_symlink())
            self.assertEqual(dest.resolve(), self.skill)
            self.assertTrue((dest / "agents/openai.yaml").is_file())
            self.assertTrue((dest / "SKILL.md").is_file())

    def test_all_only_links_detected_harnesses(self):
        (self.home / ".pi/agent").mkdir(parents=True)
        self.invoke(INSTALLER, "--all")
        self.assertTrue((self.home / ".pi/agent/skills/job-hunt").samefile(self.skill))
        self.assertFalse((self.home / ".claude").exists())

    def test_existing_customizations_are_preserved(self):
        self.invoke(INSTALLER)
        entry = self.skill / "SKILL.md"
        entry.write_text("local edits")
        result = self.invoke(INSTALLER, "codex", check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(entry.read_text(), "local edits")
        self.assertFalse((self.home / "custom-codex").exists())

    def test_existing_alternate_link_causes_no_partial_install(self):
        link = self.home / ".claude/skills/job-hunt"
        link.parent.mkdir(parents=True)
        link.symlink_to(self.home / "missing")
        result = self.invoke(INSTALLER, "claude", "codex", check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(link.readlink(), self.home / "missing")
        self.assertFalse(self.skill.exists())
        self.assertFalse((self.home / "custom-codex").exists())

    def test_empty_tracker_and_scan_only_report(self):
        self.invoke(INSTALLER)
        empty = self.report()
        self.assertEqual(len(empty["missing_files"]), 3)
        self.assertEqual(empty["jobs"], [])
        self.assertEqual(empty["applications"], 0)
        data = self.home / "my tracker"
        self.assertFalse(data.exists())
        data.mkdir()
        (data / "postings.csv").write_text(
            "company,title,locations,seasons,posted,first_seen,status,url,sources,remote,notes\n"
            "A,Intern,NY,2027,2026-09-11,2026-10-02,new,https://a.test,ats:A,false,private\n"
            "B,Intern,CA,2027,2026-09-05,2026-10-03,new,https://b.test,simplify,true,private\n"
        )
        result = self.report("--newest", "--limit", "1")
        self.assertEqual(result["jobs"][0]["company"], "B")
        self.assertNotIn("notes", result["jobs"][0])
        self.assertEqual(result["saved_only_new_postings"], 1)
        self.assertEqual(result["missing_files"], ["outreach.csv", "applications.csv"])
        self.assertEqual(self.report("--posted")["jobs"][0]["company"], "A")
        self.assertEqual(self.report("--remote")["matching_new_postings"], 1)
        self.assertEqual(self.report("--since", "2026-11-01")["jobs"], [])
