#!/usr/bin/env python3
"""Checks internal links and #fragments in the built Sphinx sites (HTML only; the rustdoc pages under api/ are not scanned,
but links into them are checked when api/ exists).

  python3 scripts/check-docs-links.py docs/_build/html docs/_build/html/tr
"""
import sys
from html.parser import HTMLParser
from pathlib import Path
from urllib.parse import unquote, urldefrag, urlparse

SKIP_FILES = {"genindex.html", "search.html"}
SKIP_DIRS = {"_sources", "_static", "_images", "api"}


class Page(HTMLParser):
    def __init__(self):
        super().__init__()
        self.ids, self.links = set(), []

    def handle_starttag(self, tag, attrs):
        a = dict(attrs)
        if a.get("id"):
            self.ids.add(a["id"])
        if tag == "a" and a.get("name"):
            self.ids.add(a["name"])
        if tag == "a" and a.get("href"):
            self.links.append(a["href"])


def load(path, cache):
    if path not in cache:
        p = Page()
        p.feed(path.read_text(errors="replace"))
        cache[path] = p
    return cache[path]


def main(roots):
    cache, bad, checked = {}, [], 0
    api = Path(roots[0]).resolve() / "api"  # rustdoc is copied in by the workflow after the books are built
    api_present = api.exists()
    for root in map(Path, roots):
        skip_dirs = {root / d for d in SKIP_DIRS} | ({root / "tr"} if root.name != "tr" else set())
        for page in sorted(root.rglob("*.html")):
            if page.name in SKIP_FILES or any(d in page.parents for d in skip_dirs):
                continue
            for href in load(page, cache).links:
                u = urlparse(href)
                if u.scheme or u.netloc or href.startswith(("mailto:", "javascript:")):
                    continue
                path_part, frag = urldefrag(href)
                target = page if not path_part else (page.parent / unquote(path_part)).resolve()
                if not api_present and (api == target or api in target.parents):
                    continue
                if target.is_dir():
                    target = target / "index.html"
                checked += 1
                if not target.exists():
                    bad.append(f"{page}: {href} -> missing file")
                elif frag and target.suffix == ".html" and target.name not in SKIP_FILES and frag not in load(target, cache).ids:
                    bad.append(f"{page}: {href} -> no such anchor")
    for b in bad:
        print("BROKEN", b)
    print(f"{checked} internal links checked, {len(bad)} broken")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:] or ["docs/_build/html"]))
