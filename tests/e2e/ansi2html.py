#!/usr/bin/env python3
"""Turn a `tmux capture-pane -e -p` dump into a standalone HTML page (truecolor SGR only:
38;2 / 48;2, bold, reset), so headless Chromium can screenshot it. Test helper."""
import html, re, sys

src, dst = sys.argv[1], sys.argv[2]
title = sys.argv[3] if len(sys.argv) > 3 else src
BG, FG = "#07090f", "#d8e0f0"
out = []
for line in open(src, encoding="utf-8").read().split("\n"):
    fg, bg, bold, row = None, None, False, []
    for part in re.split(r"(\x1b\[[0-9;]*m)", line):
        if part.startswith("\x1b["):
            codes = [int(c) if c else 0 for c in part[2:-1].split(";")] or [0]
            i = 0
            while i < len(codes):
                c = codes[i]
                if c == 0:
                    fg, bg, bold = None, None, False
                elif c == 1:
                    bold = True
                elif c == 22:
                    bold = False
                elif c == 39:
                    fg = None
                elif c == 49:
                    bg = None
                elif c in (38, 48) and i + 4 < len(codes) and codes[i + 1] == 2:
                    col = "#%02x%02x%02x" % tuple(codes[i + 2:i + 5])
                    if c == 38:
                        fg = col
                    else:
                        bg = col
                    i += 4
                i += 1
        elif part:
            style = f"color:{fg or FG};" + (f"background:{bg};" if bg else "") + ("font-weight:700;" if bold else "")
            row.append(f'<span style="{style}">{html.escape(part)}</span>')
    out.append("".join(row))
page = f"""<!doctype html><meta charset="utf-8"><title>{html.escape(title)}</title>
<style>body{{margin:0;background:{BG}}}pre{{margin:0;padding:14px;font:14px/1.3 "JetBrains Mono","DejaVu Sans Mono",monospace;
color:{FG};background:{BG};white-space:pre}}</style><pre>{chr(10).join(out)}</pre>"""
open(dst, "w", encoding="utf-8").write(page)
