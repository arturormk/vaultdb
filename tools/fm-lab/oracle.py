"""Independent check of fm-lab results with ruamel.yaml.

    fm-lab torture <vault> --oracle cases.jsonl
    uv run --with ruamel.yaml python -I tools/fm-lab/oracle.py cases.jsonl

Each JSONL line holds a frontmatter text and the value tree that
vaultdb-frontmatter expects a YAML 1.2 loader to produce. This script loads the
text with ruamel.yaml (pure-Python, YAML 1.2) and compares. Run it on both the
original files ("before": checks our parser and resolver) and the edited files
("after": checks the edits).
"""

import datetime
import json
import math
import sys
from collections import Counter

from ruamel.yaml import YAML


def conv(v):
    """ruamel value -> the JSON encoding used by fm-lab."""
    if v is None:
        return None
    if isinstance(v, bool):
        return v
    if isinstance(v, int):
        return {"int": str(v)}
    if isinstance(v, float):
        return {"float": v}
    if isinstance(v, (datetime.date, datetime.datetime)):
        return {"date": v}
    if isinstance(v, str):
        return v
    if isinstance(v, list):
        return [conv(x) for x in v]
    if isinstance(v, dict):
        return {"map": [[str(k) if not isinstance(k, bool) else str(k).lower(), conv(x)] for k, x in v.items()]}
    return {"unknown": repr(v)}


def same(exp, got, path="$"):
    """Return None if equal, else a description of the first difference."""
    if isinstance(exp, dict) and "float" in exp:
        if not (isinstance(got, dict) and "float" in got):
            return f"{path}: expected float {exp}, got {got!r}"
        e = {".inf": math.inf, "-.inf": -math.inf, ".nan": math.nan}.get(exp["float"])
        e = float(exp["float"]) if e is None else e
        g = got["float"]
        if (math.isnan(e) and math.isnan(g)) or e == g:
            return None
        return f"{path}: float {e} != {g}"
    if isinstance(exp, dict) and "date" in exp:
        if not (isinstance(got, dict) and "date" in got):
            return f"{path}: expected date {exp['date']}, got {got!r}"
        if got["date"].isoformat()[:10] != exp["date"][:10]:
            return f"{path}: date {exp['date']} != {got['date']}"
        return None
    if isinstance(exp, dict) and "map" in exp:
        if not (isinstance(got, dict) and "map" in got):
            return f"{path}: expected map, got {got!r}"
        if [k for k, _ in exp["map"]] != [k for k, _ in got["map"]]:
            return f"{path}: keys {[k for k, _ in exp['map']]} != {[k for k, _ in got['map']]}"
        for (k, e), (_, g) in zip(exp["map"], got["map"]):
            d = same(e, g, f"{path}.{k}")
            if d:
                return d
        return None
    if isinstance(exp, list):
        if not isinstance(got, list) or len(exp) != len(got):
            return f"{path}: expected list {exp!r}, got {got!r}"
        for i, (e, g) in enumerate(zip(exp, got)):
            d = same(e, g, f"{path}[{i}]")
            if d:
                return d
        return None
    return None if exp == got else f"{path}: expected {exp!r}, got {got!r}"


def has_alias(exp):
    if isinstance(exp, dict):
        return "alias" in exp or any(has_alias(v) for _, v in exp.get("map", []))
    if isinstance(exp, list):
        return any(has_alias(v) for v in exp)
    return False


def main(path):
    yaml = YAML(typ="safe", pure=True)
    stats = Counter()
    problems = []
    with open(path, encoding="utf-8") as f:
        for line in f:
            case = json.loads(line)
            stage, exp = case["stage"], case["expected"]
            if has_alias(exp):
                stats[f"{stage}: skipped (alias)"] += 1
                continue
            try:
                got = yaml.load(case["yaml"])
            except Exception as e:  # noqa: BLE001 - report any loader failure
                stats[f"{stage}: ruamel cannot load"] += 1
                problems.append(f"{case['path']} [{stage}]: ruamel error: {str(e).splitlines()[0]}")
                continue
            got = conv({} if got is None else got)
            diff = same(exp, got)
            if diff:
                stats[f"{stage}: MISMATCH"] += 1
                problems.append(f"{case['path']} [{stage}]: {diff}")
            else:
                stats[f"{stage}: agree"] += 1
    for k in sorted(stats):
        print(f"{stats[k]:>7}  {k}")
    for p in problems[:40]:
        print("  " + p)
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1]))
