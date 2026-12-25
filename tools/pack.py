"""Packs a mod folder as a .smod: python -I tools/pack.py MOD OUT"""
import sys, zipfile
from pathlib import Path
mod, out = Path(sys.argv[1]), Path(sys.argv[2])
out.parent.mkdir(parents=True, exist_ok=True)
files = sorted(p for p in mod.rglob("*") if p.is_file() and p.name not in ("Cargo.lock", "page.toml")
               and not any(part in ("target", "page") or part.startswith(".") for part in p.relative_to(mod).parts))
with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as z:
    for p in files:
        # A fixed date: the same files are the same package, which the store then builds once.
        info = zipfile.ZipInfo(p.relative_to(mod).as_posix(), (1980, 1, 1, 0, 0, 0))
        info.compress_type = zipfile.ZIP_DEFLATED
        z.writestr(info, p.read_bytes())
print(f"{out}: {len(files)} files, {out.stat().st_size} bytes")
