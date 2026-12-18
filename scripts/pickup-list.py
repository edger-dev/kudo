#!/usr/bin/env python3
# implements: c6bda142a15c84d2e05cdf1c4e05b3f23085f4f7d3245e78a7a0258a83a9c39c@c6bda142a15c84d2e05cdf1c4e05b3f23085f4f7d3245e78a7a0258a83a9c39c

import json
import os
import re
import subprocess
import sys
from datetime import date, datetime, timezone
from zoneinfo import ZoneInfo

from case_backend import field, find_tracker, load_cases, section

TZ_NAME = os.environ.get("PICKUP_TZ", "Asia/Shanghai")
try:
    TZ = ZoneInfo(TZ_NAME)
except Exception:
    TZ, TZ_NAME = timezone.utc, "UTC"


def hook_input():
    if sys.stdin is None or sys.stdin.isatty():
        return {}
    try:
        data = json.load(sys.stdin)
        return data if isinstance(data, dict) else {}
    except Exception:
        return {}


def as_of(block, fallback):
    match = re.search(r"_as of_?\s+(\d{4}-\d{2}-\d{2})(?:\s+(\d{2}:\d{2}))?", block or "")
    if match:
        return match.group(1) + (" " + match.group(2) if match.group(2) else "")
    return (fallback or "")[:10]


def open_checks(root):
    path = root / ".claude" / "scripts" / "checks.py"
    try:
        result = subprocess.run(
            [sys.executable, str(path), "list"], capture_output=True, text=True, timeout=20, cwd=root
        )
    except Exception:
        return None
    found = {}
    for line in result.stdout.splitlines():
        match = re.match(r"(chk-[\w-]+)\s+due (\S+)( \(overdue [^)]*\))?", line)
        if match:
            found[match.group(1)] = (match.group(2), bool(match.group(3)))
    return found


def waiting_status(state, checks):
    ids = re.findall(r"\bchk-[\w-]+", state)
    if not ids or checks is None:
        return "waiting", "no check to evaluate" if not ids else "checks unreadable"
    notes, ready = [], False
    for check_id in ids:
        if check_id not in checks:
            ready = True
            notes.append(f"{check_id} is closed")
        elif checks[check_id][1]:
            ready = True
            notes.append(f"{check_id} is overdue (due {checks[check_id][0]})")
        else:
            notes.append(f"{check_id} due {checks[check_id][0]}")
    return ("ready" if ready else "waiting"), "; ".join(notes)


def age_days(when):
    try:
        return (date.today() - datetime.strptime(when[:10], "%Y-%m-%d").date()).days
    except ValueError:
        return None


def record(case, checks):
    block = section(case.get("body"), "State")
    state = field(block, "state") if block is not None else ""
    word = (state.split() or [""])[0].lower().strip("—-:")
    waiting, note = waiting_status(state, checks) if word == "waiting" else ("", "")
    when = as_of(block, case.get("updatedAt")) if block is not None else ""
    return {
        "id": case["id"],
        "kino_id": case.get("kino_id"),
        "title": case["title"],
        "status": case.get("status", "open"),
        "state": state,
        "word": word,
        "as_of": when,
        "age_days": age_days(when),
        "waiting": waiting,
        "check_note": note,
        "next_action": field(block, "next_action"),
        "shelved": case.get("priority") == "deferred" or "shelved:" in state,
        "has_state": block is not None,
    }


def selected(rows, args):
    want_all = "--all" in args
    only_shelved = "--shelved" in args
    only_waiting = "--waiting" in args
    rows = [row for row in rows if row["has_state"] and row["state"]]
    if only_shelved:
        return [row for row in rows if row["shelved"]]
    if only_waiting:
        return [row for row in rows if row["word"] == "waiting"]
    if want_all:
        return rows
    return [
        row for row in rows
        if row["word"] in ("parked", "active", "waiting")
        and not row["shelved"]
        and (row["word"] != "waiting" or row["waiting"] == "ready")
    ]


def description(row):
    if row["word"] == "waiting":
        return "check ready" if row["waiting"] == "ready" else "waiting"
    age = "?" if row["age_days"] is None else f"{row['age_days']}d"
    return f"{row['word']} {age}" if row["word"] in ("parked", "active") else row["word"]


def brief(rows):
    ready = selected(rows, [])
    ready.sort(key=lambda row: row["as_of"], reverse=True)
    ready.sort(key=lambda row: row["waiting"] != "ready")
    waiting = sum(row["word"] == "waiting" and row["waiting"] != "ready" for row in rows)
    shelved = sum(row["shelved"] for row in rows)
    lines = [f"Cases · resume with /pickup <id> · times {datetime.now(TZ).strftime('%Z')}"]
    lines.append(" ready" if ready else " ready: none")
    for row in ready:
        lines.append(f"  {row['id']:<24} {description(row):<18} {row['title']}")
    tail = [f"{waiting} waiting" if waiting else "", f"{shelved} shelved" if shelved else ""]
    tail = " · ".join(item for item in tail if item)
    if tail:
        lines.append(f" + {tail}: use --waiting | --shelved")
    return "\n".join(lines)


def main():
    args = sys.argv[1:]
    banner = "--banner" in args
    hook = hook_input() if banner else {}
    tracker = find_tracker(hook.get("cwd") or os.environ.get("CLAUDE_PROJECT_DIR") or os.getcwd())
    if tracker is None:
        if banner:
            return 0
        print("pickup-list: no supported tracker at or above the current directory", file=sys.stderr)
        return 1
    try:
        cases = load_cases(tracker)
    except Exception as error:
        if banner:
            return 0
        print(f"pickup-list: cannot read {tracker.kind} cases ({error})", file=sys.stderr)
        return 1
    checks = open_checks(tracker.root) if tracker.kind == "beans" else None
    rows = [record(case, checks) for case in cases]
    if "--brief" in args or banner:
        text = brief(rows)
        print(json.dumps({"systemMessage": text}) if banner else text)
        return 0
    if "--nostate" in args:
        malformed = [row for row in rows if row["has_state"] and not row["state"]]
        for row in malformed:
            print(f"{row['id']}  ·  {row['status']}  ·  {row['title']}")
        return 0
    chosen = selected(rows, args)
    chosen.sort(key=lambda row: row["as_of"], reverse=True)
    if "--json" in args:
        print(json.dumps(chosen, ensure_ascii=False, indent=1))
        return 0
    if not chosen:
        print("nothing here" if ("--shelved" in args or "--waiting" in args) else "nothing parked or active with a State block")
    for row in chosen:
        age = "?" if row["age_days"] is None else f"{row['age_days']}d"
        mark = "◆ " if row["waiting"] == "ready" else ""
        print(f"{mark}{row['id']}  ·  {age}  ·  {row['title'][:100]}")
        print(f"    state: {row['state'][:100]}")
        if row["check_note"]:
            print(f"    check: {row['check_note'][:120]}")
        if row["next_action"]:
            print(f"    next:  {row['next_action'][:140]}")
        print()
    waiting = sum(row["word"] == "waiting" and row["waiting"] != "ready" for row in rows)
    shelved = sum(row["shelved"] for row in rows)
    malformed = sum(row["has_state"] and not row["state"] for row in rows)
    no_state = sum(not row["has_state"] and row["status"] == "in-progress" for row in rows)
    if waiting and not ("--waiting" in args or "--all" in args):
        print(f"{waiting} waiting on a check or reply, not due yet: use --waiting")
    if shelved and not ("--shelved" in args or "--all" in args):
        print(f"{shelved} shelved: use --shelved")
    if malformed:
        print(f"{malformed} cases have a State without a `state:` line: use --nostate")
    if no_state:
        print(f"{no_state} in-progress cases have no State block")
    return 0


if __name__ == "__main__":
    if "--banner" in sys.argv[1:]:
        try:
            sys.exit(main())
        except Exception:
            sys.exit(0)
    sys.exit(main())
