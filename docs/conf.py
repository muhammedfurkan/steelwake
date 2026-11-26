"""Sphinx configuration for the Steelwake developer documentation (English; the Turkish book is docs/tr).

Build:  pip install -r docs/requirements.txt
        sphinx-build -b html -W --keep-going docs docs/_build/html
        sphinx-build -b html -W --keep-going docs/tr docs/_build/html/tr
"""
import re

from docutils import nodes, utils

project = "Steelwake"
author = "Steelwake contributors"
copyright = "Steelwake contributors, MIT licence"
language = "en"

extensions = ["myst_parser", "sphinx.ext.githubpages"]

source_suffix = {".md": "markdown"}
root_doc = "index"
exclude_patterns = ["_build", "book", "tr", "schemas", "requirements.txt", "README.md"]

# The one expected miss is the link to the rustdoc API reference, which the Pages workflow copies in after the build;
# scripts/check-docs-links.py checks it on the finished site.
suppress_warnings = ["myst.xref_missing"]
myst_heading_anchors = 4
myst_enable_extensions = ["colon_fence"]

html_theme = "sphinx_rtd_theme"
html_theme_options = {
    "collapse_navigation": False,
    "navigation_depth": 3,
    "sticky_navigation": True,
    "titles_only": False,
}
html_title = "Steelwake developer documentation"
html_static_path = ["_static"]
html_js_files = ["lang-switch.js"]
html_show_sourcelink = False
html_context = {
    "display_github": True,
    "github_user": "muhammedfurkan",
    "github_repo": "steelwake",
    "github_version": "main",
    "conf_py_path": "/docs/",
}

# The guide pages are also compiled as Rust doc tests (see crates/steelwake/src/lib.rs), so they keep mdBook's conventions:
# `rust,no_run` style fence attributes and `# ` hidden lines. Sphinx needs a plain lexer name and should not show the hidden lines.
_FENCE = re.compile(r"^(?P<indent>[ \t]*)(?P<fence>`{3,}|~{3,})(?P<info>[^\n]*)\n(?P<body>.*?)^(?P=indent)(?P=fence)[ \t]*$", re.S | re.M)


def _tidy_fence(match):
    info = match.group("info").strip()
    body = match.group("body")
    if info.startswith("rust"):
        body = "".join(
            line for line in body.splitlines(keepends=True) if not re.match(r"^\s*#(\s.*)?$", line.rstrip("\n")) or line.lstrip().startswith(("#[", "#!["))
        )
        info = "rust"
    elif "," in info and not info.startswith("{"):
        info = info.split(",", 1)[0]
    return f"{match.group('indent')}{match.group('fence')}{info}\n{body}{match.group('indent')}{match.group('fence')}"


# Links to pages of the other edition or to the rustdoc output (`../errors.html`, `api/steelwake/index.html`) are plain site links,
# not documents of this build. MyST would turn them into broken `#anchor` links, so they become an `ext` role.
_SITE_LINK = re.compile(r"\[(?P<text>[^\]]+)\]\((?P<uri>(?:\.\./|\./|api/)[^)\s:]*\.html)(?P<frag>#[^)\s]*)?\)")


def _site_link(match):
    text = match.group("text").replace("`", "")
    return f"{{ext}}`{text} <{match.group('uri')}{match.group('frag') or ''}>`"


def _source_read(app, docname, source):
    text, pos, out = source[0], 0, []
    for fence in _FENCE.finditer(text):
        out.append(_SITE_LINK.sub(_site_link, text[pos : fence.start()]))
        out.append(_tidy_fence(fence))
        pos = fence.end()
    out.append(_SITE_LINK.sub(_site_link, text[pos:]))
    source[0] = "".join(out)


def _ext_role(name, rawtext, text, lineno, inliner, options=None, content=None):
    match = re.match(r"(?s)(.+?)\s*<([^>]+)>$", text)
    title, uri = (match.group(1), match.group(2)) if match else (text, text)
    return [nodes.reference(rawtext, utils.unescape(title), refuri=uri)], []


def setup(app):
    app.connect("source-read", _source_read)
    app.add_role("ext", _ext_role)
