#!/usr/bin/env python3
# implements: c6bda142a15c84d2e05cdf1c4e05b3f23085f4f7d3245e78a7a0258a83a9c39c@c6bda142a15c84d2e05cdf1c4e05b3f23085f4f7d3245e78a7a0258a83a9c39c

import importlib.util
import json
import os
import re
import sys
from pathlib import Path

from case_backend import beans_config, find_case, find_tracker, section

MAX_CASES = 3


def seen_path(session_id):
    base = Path(os.environ.get("XDG_RUNTIME_DIR") or f"/tmp/claude-{os.getuid()}") / "case-context"
    base.mkdir(parents=True, exist_ok=True)
    return base / f"{re.sub(r'[^A-Za-z0-9-]', '', session_id) or 'nosession'}.json"


def open_checks(root, case_id):
    path = root / ".claude" / "scripts" / "checks.py"
    if not path.is_file():
        return []
    try:
        spec = importlib.util.spec_from_file_location("case_context_checks", path)
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        return [c for c in module.fold().values() if c.get("state") == "open" and c.get("bean") == case_id]
    except Exception:
        return []


def render(tracker, record):
    out = [f"### {record['id']} · {record.get('status', 'open')} · {record['title']}"]
    state = section(record["body"], "State")
    out.append(state or "(no `## State` block: write one at the top of the body before working on this case)")
    handover = section(record["body"], "Handover")
    if handover:
        out.append("## Handover\n" + handover)
    for check in open_checks(tracker.root, record["id"]):
        out.append(f"open check: {check['id']} due {check.get('due')} · {check.get('what', '')}")
    if record.get("path"):
        out.append(f"file: {record['path'].relative_to(tracker.root)}")
    elif record.get("kino_id"):
        out.append(f"kino: {record['kino_id']}")
    return "\n".join(out)


def lookup(tracker, identifiers):
    for identifier in identifiers:
        record = find_case(tracker, identifier)
        print(render(tracker, record) if record else f"### {identifier}: no such case")
        print()


def prompt_ids(tracker, prompt):
    if tracker.kind == "beans":
        config = beans_config(tracker.root)
        return list(dict.fromkeys(config[1].findall(prompt))) if config else []
    return list(dict.fromkeys(re.findall(r"(?<![0-9a-f])[0-9a-f]{64}(?![0-9a-f])", prompt)))


def main():
    if len(sys.argv) > 1 and sys.argv[1] in ("--bean", "--case"):
        identifiers = sys.argv[2:]
        if not identifiers:
            sys.exit(f"usage: case-context.py {sys.argv[1]} <id-or-name> [...]")
        tracker = find_tracker(os.getcwd())
        if tracker is None:
            sys.exit("case-context: no supported tracker at or above the current directory")
        lookup(tracker, identifiers)
        return
    try:
        data = json.load(sys.stdin)
    except Exception:
        return
    tracker = find_tracker(data.get("cwd") or os.environ.get("CLAUDE_PROJECT_DIR") or os.getcwd())
    if tracker is None:
        return
    identifiers = prompt_ids(tracker, data.get("prompt") or "")
    if not identifiers:
        return
    path = seen_path(data.get("session_id") or "")
    try:
        seen = set(json.loads(path.read_text()))
    except Exception:
        seen = set()
    blocks = []
    for identifier in identifiers:
        if identifier in seen or len(blocks) >= MAX_CASES:
            continue
        record = find_case(tracker, identifier)
        if record is None:
            continue
        blocks.append(render(tracker, record))
        seen.add(identifier)
    if not blocks:
        return
    try:
        path.write_text(json.dumps(sorted(seen)))
    except Exception:
        pass
    context = (
        "Case memory (injected once per session per case; protocol in the `case` skill). "
        "Start from this State and Handover; open read-next or the log only when the task needs it. "
        "Before switching away: replace its Handover, and rewrite State only if the case itself changed.\n\n"
        + "\n\n".join(blocks)
    )
    print(json.dumps({"hookSpecificOutput": {"hookEventName": "UserPromptSubmit", "additionalContext": context}}))


if __name__ == "__main__":
    if len(sys.argv) > 1 and sys.argv[1] in ("--bean", "--case"):
        main()
    else:
        try:
            main()
        except Exception:
            pass
        sys.exit(0)
