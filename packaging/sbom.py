#!/usr/bin/env python3
"""Writes a CycloneDX 1.5 software bill of materials for avowatt: every crate that goes into the
Linux build, with its version, licence, source and the checksum recorded in Cargo.lock.

    packaging/sbom.py OUT.json

Uses only the standard library and `cargo metadata`, so there is nothing to install.
"""

import json
import re
import subprocess
import sys
import uuid
from datetime import datetime, timezone
from pathlib import Path

TARGET = "x86_64-unknown-linux-gnu"
ROOT = Path(__file__).resolve().parent.parent


def lock_checksums(text):
    """(name, version) -> sha256 for every [[package]] in Cargo.lock that has one. Cargo.lock is
    plain `key = "value"` lines, so this needs no TOML library (Python 3.10 has none)."""
    out = {}
    for block in text.split("[[package]]")[1:]:
        field = lambda key: (m.group(1) if (m := re.search(rf'^{key} = "(.*)"$', block, re.M)) else None)
        if field("checksum"):
            out[(field("name"), field("version"))] = field("checksum")
    return out


def main():
    if len(sys.argv) != 2:
        sys.exit(__doc__.strip())
    meta = json.loads(
        subprocess.run(
            ["cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", TARGET],
            cwd=ROOT, check=True, capture_output=True, text=True,
        ).stdout
    )
    checksums = lock_checksums((ROOT / "Cargo.lock").read_text())
    by_id = {p["id"]: p for p in meta["packages"]}
    members = set(meta["workspace_members"])

    # What the compiler actually uses. `cargo metadata` also lists crates that sit in Cargo.lock
    # only for features avowatt doesn't turn on (ratatui's other backends), so ask `cargo tree`,
    # which reports normal and build dependencies and leaves out dev dependencies.
    tree = subprocess.run(
        ["cargo", "tree", "--locked", "--target", TARGET, "-e", "normal,build",
         "--prefix", "none", "--no-dedupe"],
        cwd=ROOT, check=True, capture_output=True, text=True,
    ).stdout
    used = {m.groups() for m in re.finditer(r"^(\S+) v(\S+)", tree, re.M)}
    graph = {n["id"]: n for n in meta["resolve"]["nodes"]}
    included = {i for i, p in by_id.items() if (p["name"], p["version"]) in used}
    assert included >= members, "every workspace crate should be in the tree"

    def ref(p):
        return f"pkg:cargo/{p['name']}@{p['version']}"

    app = next(by_id[m] for m in members if by_id[m]["name"] == "avowatt")
    components = []
    for pid in sorted(included - {app["id"]}, key=lambda i: (by_id[i]["name"], by_id[i]["version"])):
        p = by_id[pid]
        c = {
            "type": "library",
            "bom-ref": ref(p),
            "name": p["name"],
            "version": p["version"],
            "purl": ref(p),
        }
        if p.get("license"):
            c["licenses"] = [{"expression": p["license"]}]
        if checksums.get((p["name"], p["version"])):
            c["hashes"] = [{"alg": "SHA-256", "content": checksums[(p["name"], p["version"])]}]
        if p.get("repository"):
            c["externalReferences"] = [{"type": "vcs", "url": p["repository"]}]
        components.append(c)

    bom = {
        "bomFormat": "CycloneDX",
        "specVersion": "1.5",
        "serialNumber": f"urn:uuid:{uuid.uuid4()}",
        "version": 1,
        "metadata": {
            "timestamp": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
            "component": {
                "type": "application",
                "bom-ref": ref(app),
                "name": "avowatt",
                "version": app["version"],
                "licenses": [{"license": {"id": app["license"]}}],
                "purl": ref(app),
            },
            "properties": [{"name": "cargo:filter-platform", "value": TARGET}],
        },
        "components": components,
        "dependencies": [
            {
                "ref": ref(by_id[pid]),
                "dependsOn": sorted(
                    ref(by_id[d["pkg"]])
                    for d in graph[pid]["deps"]
                    if d["pkg"] in included and any(k["kind"] != "dev" for k in d["dep_kinds"])
                ),
            }
            for pid in sorted(included, key=lambda i: by_id[i]["name"])
        ],
    }
    Path(sys.argv[1]).write_text(json.dumps(bom, indent=2) + "\n")
    print(f"{len(components)} dependencies -> {sys.argv[1]}")


if __name__ == "__main__":
    main()
