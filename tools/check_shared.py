"""Checks that the files shared with the PC client are the same: python -I tools/check_shared.py PC_CLIENT CLIENT"""
import sys
from pathlib import Path
pc, ours = Path(sys.argv[1]), Path(sys.argv[2])
# voice.rs: ours also logs the voice packets it can't read; copy PC fixes to it by hand.
own = {"src/talk.rs", "src/srv.rs", "src/horizon/crash_tests.rs", "src/voice.rs", "src/horizon.rs", "src/screen.rs", "src/lib.rs", "assets/voicechat_client/lang/en_us.json", "assets/voicechat_client/textures/gui/sprites/icons/close.png"} | {f"assets/voicechat_client/textures/gui/sprites/hud/talk_button{n}.png" for n in ("", "_pressed", "_muted")} | {f"assets/voicechat_client/textures/gui/sprites/hud/menu_button{n}.png" for n in ("", "_pressed")}
names = lambda top: {p.relative_to(top).as_posix() for d in ("src", "assets") for p in (top / d).rglob("*") if p.is_file()}
a, b = names(pc), names(ours)
bad = sorted(((a ^ b) - own) | {n for n in a & b - own if (pc / n).read_bytes() != (ours / n).read_bytes()})
print("differs:", bad) if bad else print(f"{len(a - own)} shared files are identical")
sys.exit(bool(bad))
