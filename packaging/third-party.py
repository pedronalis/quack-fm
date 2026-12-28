#!/usr/bin/env python3
"""Prints the licences of everything compiled into the program: its crates and the Geist fonts."""
import json
import pathlib
import subprocess

meta = json.loads(subprocess.check_output(
    ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", "x86_64-unknown-linux-gnu"]))
packages = {p["id"]: p for p in meta["packages"]}
nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}

# What the program links: normal dependencies, from our own crates down.
linked, queue = set(), list(meta["workspace_members"])
while queue:
    package = queue.pop()
    if package not in linked:
        linked.add(package)
        queue += [d["pkg"] for d in nodes[package]["deps"] if any(k["kind"] is None for k in d["dep_kinds"])]

texts = {}
for package in sorted((packages[i] for i in linked - set(meta["workspace_members"])), key=lambda p: (p["name"], p["version"])):
    folder = pathlib.Path(package["manifest_path"]).parent
    files = sorted(f for f in folder.iterdir()
                   if f.is_file() and f.name.upper().startswith(("LICENSE", "LICENCE", "COPYING", "COPYRIGHT", "NOTICE", "UNLICENSE")))
    text = "\n\n".join(f.read_text(errors="replace").strip() for f in files)
    credit = f'{package["name"]} {package["version"]} ({package["license"]}) {package["repository"] or ""}'.strip()
    texts.setdefault(text or "See the project's page for the text of its licence.", []).append(credit)

root = pathlib.Path(__file__).resolve().parent.parent
print("Quack includes the work of the projects below, each under its own licence.\n")
print("=" * 78 + "\nGeist and Geist Mono (SIL Open Font License 1.1)\n\n" + (root / "assets/fonts/Geist-LICENSE.txt").read_text().strip())
for text, credits in sorted(texts.items(), key=lambda item: item[1]):
    print("\n" + "=" * 78 + "\n" + "\n".join(credits) + "\n\n" + text)
