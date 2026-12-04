"""Run the FROZEN tools/ui_capture.py unmodified, but with its SCREENS output directory
redirected, so the regression run cannot overwrite the accepted artifacts/screens/ evidence.

ui_capture.py writes artifacts/screens/<label>.txt and ui_log.txt regardless of --json-out;
SCREENS is a module global, so importing the module and rebinding it is enough. The module
file itself is never touched (its sha256 is pinned by tools/m2_baseline.py).

  python artifacts/gpu_load/ui_capture_redirected.py <screens_dir> [ui_capture args...]
"""
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent.parent
sys.path.insert(0, str(REPO / "tools"))
import ui_capture as u  # noqa: E402

dest = Path(sys.argv[1]).resolve()
accepted = (REPO / "artifacts" / "screens").resolve()
if dest == accepted or accepted in dest.parents:
    raise SystemExit("refusing to redirect into the accepted artifacts/screens evidence")
u.SCREENS = dest
sys.argv = [sys.argv[0]] + sys.argv[2:]
sys.exit(u.main())
