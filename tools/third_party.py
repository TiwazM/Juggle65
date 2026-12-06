#!/usr/bin/env python3
"""Licence texts of the Rust libraries inside the app and command-line tool.

  third_party.py OUT.TXT [--target TRIPLE]

Asks cargo which crates are linked for the target and collects the licence
files they come with: the MIT text where a crate offers MIT as a choice and
ships it, otherwise every licence file it has, plus the licences of bundled
fonts.  Identical texts are printed once.  Crates that ship no licence file
are listed under the standard MIT text (all but clipboard-win offer MIT; its
BSL-1.0 asks for no notice with compiled programs).
tools/package_app.py puts the result in every download.
"""
import argparse
import json
import os
import re
import subprocess

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
NAME = re.compile(r"^(licen[cs]e|copying|notice|copyright|unlicense)|licen[cs]e", re.I)
CODE = (".rs", ".toml", ".py", ".sh", ".json", ".yml", ".yaml")
NO_NOTICE = {"BSL-1.0"}                 # no notice needed with compiled programs
RULE = "=" * 78


def linked(target):
    """Packages linked into the workspace's programs (no build or test tools)."""
    cmd = ["cargo", "metadata", "--format-version", "1", "--locked"]
    if target:
        cmd += ["--filter-platform", target]
    m = json.loads(subprocess.run(cmd, cwd=os.path.join(ROOT, "rust"), check=True,
                                  stdout=subprocess.PIPE).stdout)
    nodes = {n["id"]: n for n in m["resolve"]["nodes"]}
    todo, seen = list(m["workspace_members"]), set()
    while todo:
        i = todo.pop()
        if i not in seen:
            seen.add(i)
            todo += [d["pkg"] for d in nodes[i]["deps"] if any(k["kind"] is None for k in d["dep_kinds"])]
    pkgs = [p for p in m["packages"] if p["id"] in seen and p["source"]]
    return sorted(pkgs, key=lambda p: (p["name"], p["version"]))


def licence_files(p):
    top = os.path.dirname(p["manifest_path"])
    found, fonts = [], []
    for fn in sorted(os.listdir(top)):
        path = os.path.join(top, fn)
        if os.path.isfile(path) and NAME.search(fn) and not fn.lower().endswith(CODE):
            found.append(path)
        elif os.path.isdir(path) and NAME.search(fn):
            found += [os.path.join(path, f) for f in sorted(os.listdir(path))
                      if os.path.isfile(os.path.join(path, f))]
        elif os.path.isdir(path) and fn == "fonts":
            fonts = [os.path.join(path, f) for f in sorted(os.listdir(path)) if f.lower().endswith(".txt")]
    choices = re.split(r"\s+OR\s+|/", p["license"] or "")
    if "MIT" in [c.strip() for c in choices] and " AND " not in p["license"]:
        mit = [f for f in found if "mit" in os.path.basename(f).lower()]
        notice = [f for f in found if re.match("notice|copyright", os.path.basename(f), re.I)]
        found = mit + [f for f in notice if f not in mit] if mit else found
    return found, fonts


def collect(target):
    texts, plain = {}, ["The Rust standard library (MIT OR Apache-2.0), the Rust Project Developers"]
    for p in linked(target):
        name = f"{p['name']} {p['version']}"
        found, fonts = licence_files(p)
        for path in found + fonts:
            text = open(path, encoding="utf-8", errors="replace").read().replace("\r\n", "\n").strip("\n")
            key = " ".join(text.split())
            label = name + (f" ({os.path.basename(path)})" if path in fonts else "")
            texts.setdefault(key, (text, []))[1].append(label)
        if not found:
            lic = p["license"] or ""
            if "MIT" not in lic and lic not in NO_NOTICE:
                raise SystemExit(f"{name} ({lic}) comes with no licence file: add its text here")
            who = ", ".join(re.sub(r"\s*<[^>]*>", "", a) for a in p["authors"]) or f"the {p['name']} authors"
            plain.append(f"{name} ({lic}), {who}" + (f", {p['repository']}" if p["repository"] else ""))
    return texts, plain


def write(out, target=None):
    texts, plain = collect(target)
    mit = open(os.path.join(ROOT, "LICENSE"), encoding="utf-8").read()
    mit = mit[mit.index("Permission is hereby"):].strip()
    with open(out, "w", encoding="utf-8") as f:
        f.write("Licences of the Rust libraries and fonts inside Juggle65 and its command-line\n"
                "tool (made by tools/third_party.py). Juggle65's own licence is in LICENSE.txt,\n"
                "FFmpeg's in FFMPEG-LICENSE.txt.\n")
        for text, names in texts.values():
            f.write(f"\n{RULE}\n" + "\n".join(names) + f"\n{RULE}\n\n{text}\n")
        f.write(f"\n{RULE}\nThese come without a licence file of their own. Those that offer the MIT\n"
                f"licence are used under it:\n\n" + "\n".join(plain) + f"\n{RULE}\n\n{mit}\n")
    return len(texts), len(plain)


if __name__ == "__main__":
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("out")
    ap.add_argument("--target", help="Rust target triple (default: every platform)")
    a = ap.parse_args()
    print(a.out, "%d texts, %d without a file" % write(a.out, a.target))
