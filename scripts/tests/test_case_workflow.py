# implements: c6bda142a15c84d2e05cdf1c4e05b3f23085f4f7d3245e78a7a0258a83a9c39c@c6bda142a15c84d2e05cdf1c4e05b3f23085f4f7d3245e78a7a0258a83a9c39c

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parents[1]
SKILLS = SCRIPTS.parent / ".claude" / "skills"
PICKUP = SCRIPTS / "pickup-list.py"
CONTEXT = SCRIPTS / "case-context.py"
OPEN_ID = "a" * 64
CLOSED_ID = "b" * 64


def run(script, cwd, *args, stdin="", env=None):
    return subprocess.run(
        [sys.executable, str(script), *args],
        cwd=cwd,
        input=stdin,
        text=True,
        capture_output=True,
        env=env,
        timeout=10,
    )


def state(title="Example case", next_action="continue the case"):
    return (
        f"# {title}\n\n## State\n"
        "_as of 2026-12-18 13:44 CST_\n"
        "state:       parked — ready\n"
        f"next_action: {next_action}\n\n"
        "## Handover\nstopped:     at the test fixture\ndo next:     continue\n"
    )


class CaseWorkflowTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.bin = self.root / "bin"
        self.bin.mkdir()
        self.env = os.environ.copy()
        self.env["PATH"] = f"{self.bin}:{self.env['PATH']}"
        self.env["XDG_RUNTIME_DIR"] = str(self.root / "runtime")

    def tearDown(self):
        self.tmp.cleanup()

    def executable(self, name, body):
        path = self.bin / name
        path.write_text("#!/usr/bin/env python3\n" + body)
        path.chmod(0o755)

    def beans_repo(self):
        (self.root / ".beans.yml").write_text("path: .beans\nprefix: flakes-\nid_length: 4\n")
        (self.root / ".beans").mkdir()
        (self.root / ".beans" / "flakes-abcd--example-case.md").write_text(
            "---\ntitle: Example case\nstatus: in-progress\n---\n" + state()
        )
        records = [
            {
                "id": "flakes-abcd",
                "title": "Example case",
                "status": "in-progress",
                "priority": "normal",
                "updatedAt": "2026-12-18T05:44:00Z",
                "body": state(),
            },
            {
                "id": "flakes-efgh",
                "title": "No state",
                "status": "todo",
                "priority": "normal",
                "updatedAt": "2026-12-18T05:45:00Z",
                "body": "# No state\n",
            },
        ]
        self.env["FAKE_BEANS_JSON"] = json.dumps({"beans": records})
        self.executable("beans", 'import os\nprint(os.environ["FAKE_BEANS_JSON"])\n')

    def kinora_repo(self):
        (self.root / ".kinora" / "roots" / "tasks").mkdir(parents=True)
        (self.root / ".kinora" / "config.styx").write_text("roots { tasks { policy \"never\" } }\n")
        (self.root / ".kinora" / "store").mkdir()
        (self.root / ".kinora" / "store" / f"{OPEN_ID}.md").write_text(state("Open kino"))
        (self.root / ".kinora" / "store" / f"{CLOSED_ID}.md").write_text(state("Closed kino"))
        records = [
            {"id": OPEN_ID, "versions": [OPEN_ID], "name": "open-case", "kind": "markdown", "roots": ["tasks"]},
            {"id": CLOSED_ID, "versions": [CLOSED_ID], "name": "closed-case", "kind": "markdown", "roots": ["tasks"]},
        ]
        listing = (
            "{kind root}\n"
            f'{{id {OPEN_ID}, version {OPEN_ID}, kind markdown, metadata {{name open-case, status::resolved false}}, note "", head_ts 2026-12-18T05:44:00Z}}\n'
            f'{{id {CLOSED_ID}, version {CLOSED_ID}, kind markdown, metadata {{name closed-case, status::resolved true}}, note "", head_ts 2026-12-18T05:45:00Z}}\n'
        )
        (self.root / ".kinora" / "roots" / "tasks" / "001-test.styxl").write_text(listing)
        self.env["FAKE_KINORA_JSON"] = json.dumps(records)
        self.executable(
            "kinora",
            "import json, os, sys\n"
            "from pathlib import Path\n"
            "root = Path.cwd()\n"
            "if sys.argv[1:] == ['list', 'tasks', '--json']:\n"
            "    print(os.environ['FAKE_KINORA_JSON'])\n"
            "elif sys.argv[1] == 'resolve':\n"
            "    wanted = sys.argv[2]\n"
            "    records = json.loads(os.environ['FAKE_KINORA_JSON'])\n"
            "    match = next(r for r in records if wanted in (r['id'], r['name']))\n"
            "    print((root / '.kinora' / 'store' / (match['id'] + '.md')).read_text())\n"
            "else:\n"
            "    raise SystemExit(2)\n",
        )

    def test_beans_ready_list(self):
        self.beans_repo()
        result = run(PICKUP, self.root, "--json", env=self.env)
        self.assertEqual(result.returncode, 0, result.stderr)
        rows = json.loads(result.stdout)
        self.assertEqual([row["id"] for row in rows], ["flakes-abcd"])
        self.assertEqual(rows[0]["next_action"], "continue the case")

    def test_kinora_ready_list_excludes_resolved(self):
        self.kinora_repo()
        result = run(PICKUP, self.root, "--json", env=self.env)
        self.assertEqual(result.returncode, 0, result.stderr)
        rows = json.loads(result.stdout)
        self.assertEqual([row["id"] for row in rows], ["open-case"])
        self.assertEqual(rows[0]["kino_id"], OPEN_ID)
        self.assertEqual(rows[0]["title"], "Open kino")

    def test_brief_orders_newest_ready_cases_first(self):
        self.beans_repo()
        records = json.loads(self.env["FAKE_BEANS_JSON"])["beans"]
        newer = dict(records[0])
        newer["id"] = "flakes-new1"
        newer["title"] = "Newer case"
        newer["body"] = state("Newer case").replace("2026-12-18", "2026-12-19")
        records.append(newer)
        self.env["FAKE_BEANS_JSON"] = json.dumps({"beans": records})
        result = run(PICKUP, self.root, "--brief", env=self.env)
        self.assertLess(result.stdout.index("flakes-new1"), result.stdout.index("flakes-abcd"))

    def test_kinora_banner(self):
        self.kinora_repo()
        payload = json.dumps({"cwd": str(self.root)})
        result = run(PICKUP, self.root, "--banner", stdin=payload, env=self.env)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("open-case", json.loads(result.stdout)["systemMessage"])

    def test_beans_context_lookup_and_prompt_dedup(self):
        self.beans_repo()
        explicit = run(CONTEXT, self.root, "--bean", "flakes-abcd", env=self.env)
        self.assertEqual(explicit.returncode, 0, explicit.stderr)
        self.assertIn("state:       parked", explicit.stdout)
        self.assertIn("## Handover", explicit.stdout)
        payload = json.dumps({"cwd": str(self.root), "session_id": "one", "prompt": "continue flakes-abcd"})
        first = run(CONTEXT, self.root, stdin=payload, env=self.env)
        second = run(CONTEXT, self.root, stdin=payload, env=self.env)
        self.assertIn("flakes-abcd", first.stdout)
        self.assertIn("additionalContext", first.stdout)
        self.assertEqual(second.stdout, "")

    def test_kinora_context_by_name_and_prompt_id(self):
        self.kinora_repo()
        explicit = run(CONTEXT, self.root, "--case", "open-case", env=self.env)
        self.assertEqual(explicit.returncode, 0, explicit.stderr)
        self.assertIn("Open kino", explicit.stdout)
        payload = json.dumps({"cwd": str(self.root), "session_id": "two", "prompt": f"continue kino://{OPEN_ID}"})
        hooked = run(CONTEXT, self.root, stdin=payload, env=self.env)
        self.assertIn("Open kino", hooked.stdout)

    def test_skill_descriptions_have_no_unquoted_mapping_colons(self):
        for path in SKILLS.glob("*/SKILL.md"):
            frontmatter = path.read_text().split("---", 2)[1]
            for line in frontmatter.splitlines():
                if line.startswith("description:"):
                    self.assertNotIn(": ", line.removeprefix("description:"), path)

    def test_hooks_are_quiet_without_a_tracker(self):
        hooked = run(CONTEXT, self.root, stdin="{}", env=self.env)
        banner = run(PICKUP, self.root, "--banner", stdin="{}", env=self.env)
        self.assertEqual((hooked.returncode, hooked.stdout), (0, ""))
        self.assertEqual((banner.returncode, banner.stdout), (0, ""))
        direct = run(PICKUP, self.root, env=self.env)
        self.assertEqual(direct.returncode, 1)
        self.assertIn("no supported tracker", direct.stderr)


if __name__ == "__main__":
    unittest.main()
