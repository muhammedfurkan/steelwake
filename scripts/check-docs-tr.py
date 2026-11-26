#!/usr/bin/env python3
"""Checks that the Turkish book (docs/tr) stays structurally identical to the English one.

For every page that exists in both books it compares the fenced code blocks (comments stripped, so comments may be translated),
the heading levels in order and the number of table rows. It also checks that every page listed in the docs/tr/index.md toctrees exists.

  python3 scripts/check-docs-tr.py
"""
import re, sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
EN, TR = ROOT / "docs", ROOT / "docs" / "tr"
PROSE_FENCES = {"", "text", "mermaid", "txt", "{toctree}", "{include}"}  # diagrams and text art may carry translated labels


def strip_comments(lang, code):
    out = []
    for line in code.splitlines():
        if lang in {"bash", "sh", "shell", "console", "toml", "yaml", "yml", "python", "py", "dockerfile", "env", "ini"}:
            line = re.sub(r"(^|\s)#(\s.*)?$", "", line)
        else:
            line = re.sub(r"(^|\s)//.*$", "", line)
        line = " ".join(line.split())
        if line:
            out.append(line)
    return out


def parse(path):
    text = path.read_text()
    blocks, headings, table_rows = [], [], 0
    in_code, fence, lang, buf = False, "", "", []
    for raw in text.splitlines():
        line = raw.rstrip()
        m = re.match(r"^(\s*)(```+|~~~+)\s*([\w+-]*)", line)
        if m and not in_code:
            in_code, fence, lang, buf = True, m.group(2), m.group(3).lower(), []
            continue
        if in_code:
            if line.strip().startswith(fence):
                blocks.append((lang, buf))
                in_code = False
            else:
                buf.append(raw)
            continue
        h = re.match(r"^(#{1,6})\s+\S", line)
        if h:
            headings.append(len(h.group(1)))
        if line.lstrip().startswith("|"):
            table_rows += 1
    return blocks, headings, table_rows


def main():
    problems = []
    index = (TR / "index.md").read_text()
    for entry in re.findall(r"^.*<([^>]+)>\s*$", index, re.M):
        if not (TR / f"{entry}.md").exists():
            problems.append(f"docs/tr/index.md lists a missing page: {entry}")

    compared = 0
    for tr_page in sorted(TR.rglob("*.md")):
        rel = tr_page.relative_to(TR)
        if str(rel) in {"english-only.md", "conf.py"}:
            continue
        en_page = EN / rel
        if not en_page.exists():
            problems.append(f"{rel}: no English counterpart")
            continue
        compared += 1
        eb, eh, et = parse(en_page)
        tb, th, tt = parse(tr_page)
        if len(eb) != len(tb):
            problems.append(f"{rel}: {len(tb)} code blocks, English has {len(eb)}")
        else:
            for i, ((el, ec), (tl, tc)) in enumerate(zip(eb, tb), 1):
                if el != tl:
                    problems.append(f"{rel}: code block {i} language {tl!r} != {el!r}")
                elif el not in PROSE_FENCES and strip_comments(el, "\n".join(ec)) != strip_comments(tl, "\n".join(tc)):
                    problems.append(f"{rel}: code block {i} ({el}) differs from the English page")
        if eh != th:
            problems.append(f"{rel}: heading structure differs ({len(th)} headings, English has {len(eh)})")
        if et != tt:
            problems.append(f"{rel}: {tt} table rows, English has {et}")

    for p in problems:
        print("FAIL", p)
    print(f"{compared} Turkish pages compared, {len(problems)} problem(s)")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
