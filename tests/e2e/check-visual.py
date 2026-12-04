"""Compare the stable text cells in the fixed-size tmux captures."""

import re
import sys
from pathlib import Path

SNAPSHOT = Path(sys.argv[1])
CSI = re.compile(r"\x1b\[[0-?]*[ -/]*[@-~]")
EXPECTED = {
    "home": ("s w a r m", "What are you working on?"),
    "project-empty": ("Tell the coordinator what you want", "← Projects"),
    "project-busy": ("Here is bold and code", "Offline mode", "on Fake Dev"),
    "thread": ("◆ Offline mode", "◆ Fake Dev", "Running tests"),
}

for name, labels in EXPECTED.items():
    text = (SNAPSHOT / f"{name}.ansi").read_text(encoding="utf-8")
    cells = "\n".join(line.rstrip() for line in CSI.sub("", text).splitlines())
    for label in labels:
        if label not in cells:
            sys.exit(f"{name}.ansi is missing stable terminal text {label!r}")
    (SNAPSHOT / f"{name}.txt").write_text(cells + "\n", encoding="utf-8")
