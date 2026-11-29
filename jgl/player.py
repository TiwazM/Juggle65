"""Build the MEGA65 player PRG with ACME and patch in the file name."""
import os
import re
import shutil
import subprocess
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
ASM = os.path.join(HERE, "..", "player", "juggle65.asm")
LINE_S = 0.02 / 312          # one PAL raster line (64.1 us)


def throttle_ticks(mb_per_s):
    """1/8 raster lines for one 512-byte sector at mb_per_s (emulated card)."""
    return max(1, int(round(512 / (mb_per_s * 1e6) / LINE_S * 8)))


def assemble(out_prg, bench=False, verify=False, throttle=0.0, labels=None, sdbench=False,
             codebook=False):
    acme = shutil.which("acme")
    if not acme:
        raise SystemExit("acme not found (brew install acme)")
    args = [acme, "-f", "cbm", "-o", out_prg]
    if labels:
        args += ["-l", labels]
    if bench:
        args.append("-DBENCH=1")
    if verify:
        args.append("-DVERIFY=1")
    if throttle:
        args.append(f"-DTHROTTLE={throttle_ticks(throttle)}")
    if sdbench:
        args.append("-DSDBENCH=1")
    if codebook:
        args.append("-DCODEBOOK=1")
    # extra assembler settings for experiments, e.g. JGL_ASM_DEFINES="-DCPU_MAX=32"
    args += os.environ.get("JGL_ASM_DEFINES", "").split()
    args.append(os.path.abspath(ASM))
    r = subprocess.run(args, capture_output=True, text=True, cwd=os.path.dirname(ASM))
    if r.returncode:
        raise SystemExit("acme failed:\n" + r.stdout + r.stderr)


def symbols(lbl_path):
    syms = {}
    for line in open(lbl_path):
        m = re.match(r"\s*(\w+)\s*=\s*\$([0-9a-fA-F]+)", line)
        if m:
            syms[m.group(1)] = int(m.group(2), 16)
    return syms


def build_player(out_prg, filename="VIDEO.JGL", bench=False, verify=False, throttle=0.0,
                 sdbench=False, codebook=False):
    """Assemble and patch the file name.  Returns the symbol table."""
    out_prg = os.path.abspath(out_prg)
    name = filename.upper().encode("ascii")
    if len(name) > 62 or b"/" in name:
        raise SystemExit("file name must be a plain name of up to 62 characters")
    with tempfile.TemporaryDirectory() as td:
        lbl = os.path.join(td, "p.lbl")
        assemble(out_prg, bench, verify, throttle, lbl, sdbench, codebook)
        syms = symbols(lbl)
    data = bytearray(open(out_prg, "rb").read())
    load = data[0] | (data[1] << 8)
    off = 2 + syms["fname"] - load
    assert data[off:off + 9] == b"VIDEO.JGL"
    data[off:off + 64] = name.ljust(64, b"\0")
    with open(out_prg, "wb") as f:
        f.write(data)
    return syms
