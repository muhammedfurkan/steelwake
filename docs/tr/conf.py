"""Sphinx configuration for the Turkish edition (docs/tr). It reuses docs/conf.py and overrides what differs."""
from pathlib import Path

_here = Path(__file__).resolve().parent
exec(compile((_here.parent / "conf.py").read_text(), str(_here.parent / "conf.py"), "exec"))

language = "tr"
html_title = "Steelwake geliştirici dokümantasyonu"
exclude_patterns = ["_build", "conf.py"]
html_static_path = ["../_static"]
html_context = {**html_context, "conf_py_path": "/docs/tr/"}
