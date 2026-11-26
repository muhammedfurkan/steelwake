# Documentation

Source of the developer documentation (Sphinx, Read the Docs theme). English pages live here, the Turkish edition in `tr/`.

```bash
pip install -r docs/requirements.txt
sphinx-build -b html -W --keep-going docs docs/_build/html
sphinx-build -b html -W --keep-going docs/tr docs/_build/html/tr
```
