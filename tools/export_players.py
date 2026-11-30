#!/usr/bin/env python3
"""Assemble the player builds the Rust app embeds (rust/jgl/players/).

Run after changing player/juggle65.asm or player/menu.asm; CI checks the
files are current.  Each player build opens VIDEO.JGL; the app patches in the
real file name.  JUGGLE65.PRG is the menu, which plays any .JGL in its folder.
"""
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, ".."))
from jgl.player import build_menu, build_player  # noqa: E402

OUT = os.path.join(HERE, "..", "rust", "jgl", "players")
os.makedirs(OUT, exist_ok=True)
for name, kw in (("PLAYER", {}), ("VERIFY", {"verify": True}), ("BENCH", {"bench": True}),
                 ("PLAYERCB", {"codebook": True}), ("VERIFYCB", {"verify": True, "codebook": True}),
                 ("BENCHCB", {"bench": True, "codebook": True})):
    path = os.path.join(OUT, name + ".PRG")
    build_player(path, "VIDEO.JGL", **kw)
    data = open(path, "rb").read()
    assert data.count(b"VIDEO.JGL") == 1, name
    print(path, len(data))
path = os.path.join(OUT, "JUGGLE65.PRG")
build_menu(path)
print(path, os.path.getsize(path))
