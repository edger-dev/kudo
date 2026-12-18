# implements: c6bda142a15c84d2e05cdf1c4e05b3f23085f4f7d3245e78a7a0258a83a9c39c@c6bda142a15c84d2e05cdf1c4e05b3f23085f4f7d3245e78a7a0258a83a9c39c

import json
import re
import subprocess
from dataclasses import dataclass
from pathlib import Path

QUERY = '{ beans(filter:{excludeStatus:["completed","scrapped"]}) { id title status priority updatedAt body } }'


@dataclass(frozen=True)
class Tracker:
    root: Path
    kind: str


def find_tracker(start):
    path = Path(start or Path.cwd()).resolve()
    for directory in (path, *path.parents):
        if (directory / ".beans.yml").is_file():
            return Tracker(directory, "beans")
        if (directory / ".kinora" / "config.styx").is_file():
            return Tracker(directory, "kinora")
    return None


def beans_config(root):
    text = (root / ".beans.yml").read_text(errors="ignore")

    def get(key, default):
        match = re.search(rf"^\s*{key}:\s*['\"]?([^'\"\s#]+)", text, re.M)
        return match.group(1) if match else default

    try:
        length = int(get("id_length", "4"))
    except ValueError:
        length = 4
    prefix = get("prefix", "")
    if not prefix:
        return None
    return root / get("path", ".beans"), re.compile(rf"\b{re.escape(prefix)}[a-z0-9]{{{length}}}\b")


def section(body, name):
    match = re.search(rf"^## {re.escape(name)}\s*\n(.*?)(?=^## |\Z)", body or "", re.S | re.M)
    return match.group(1).strip() if match else None


def field(block, name):
    match = re.search(rf"^{name}:\s*(.+?)\s*$", block or "", re.M)
    return match.group(1) if match else ""


def title(body, fallback):
    match = re.search(r"^#\s+(.+?)\s*$", body or "", re.M)
    return match.group(1) if match else fallback


def frontmatter(body, key):
    match = re.search(rf"^{key}:\s*'?(.*?)'?\s*$", (body or "").split("\n---", 2)[0], re.M)
    return match.group(1) if match else "?"


def run_json(command, root):
    result = subprocess.run(command, cwd=root, capture_output=True, text=True, check=True, timeout=20)
    return json.loads(result.stdout)


def kinora_metadata(root):
    files = sorted((root / ".kinora" / "roots" / "tasks").glob("*.styxl"))
    if not files:
        return {}
    found = {}
    pattern = re.compile(r"^\{id ([0-9a-f]{64}),.*metadata \{(.*?)\}, note.*head_ts (\S+?)(?:,|\})")
    for path in files:
        for line in path.read_text(errors="ignore").splitlines():
            match = pattern.search(line)
            if match:
                kino_id, metadata, head_ts = match.groups()
                found[kino_id] = {"resolved": "status::resolved true" in metadata, "updatedAt": head_ts}
    return found


def resolve_kinora(root, name_or_id):
    result = subprocess.run(
        ["kinora", "resolve", name_or_id], cwd=root, capture_output=True, text=True, check=True, timeout=20
    )
    return result.stdout


def kinora_records(root):
    listed = run_json(["kinora", "list", "tasks", "--json"], root)
    metadata = kinora_metadata(root)
    records = []
    for item in listed:
        kino_id = item["id"]
        if metadata.get(kino_id, {}).get("resolved", False):
            continue
        body = resolve_kinora(root, kino_id)
        name = item.get("name") or kino_id
        records.append({
            "id": name,
            "kino_id": kino_id,
            "title": title(body, name),
            "status": "open",
            "priority": "normal",
            "updatedAt": metadata.get(kino_id, {}).get("updatedAt", ""),
            "body": body,
        })
    return records


def load_cases(tracker):
    if tracker.kind == "beans":
        return run_json(["beans", "query", "--json", QUERY], tracker.root)["beans"]
    return kinora_records(tracker.root)


def find_case(tracker, identifier):
    if tracker.kind == "kinora":
        listed = run_json(["kinora", "list", "tasks", "--json"], tracker.root)
        item = next((item for item in listed if identifier in (item["id"], item.get("name"))), None)
        if item is None:
            return None
        body = resolve_kinora(tracker.root, item["id"])
        name = item.get("name") or identifier
        return {
            "id": name,
            "kino_id": item["id"],
            "title": title(body, name),
            "status": "open",
            "body": body,
        }
    config = beans_config(tracker.root)
    if config is None:
        return None
    bean_dir, _ = config
    hits = sorted(bean_dir.glob(f"**/{identifier}--*.md"))
    if not hits:
        return None
    path = hits[0]
    body = path.read_text(errors="ignore")
    return {
        "id": identifier,
        "title": frontmatter(body, "title"),
        "status": frontmatter(body, "status"),
        "body": body,
        "path": path,
    }
