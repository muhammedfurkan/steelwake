## Summary

## Checklist
- [ ] `./scripts/gate.sh` passes (and `cargo deny check`, and the MSRV check if a library changed)
- [ ] Tests added or updated, including a regression test for a bug fix
- [ ] Public contract changed? An ADR, updated fixtures and docs are included
- [ ] `docs/errors.md` regenerated if error codes changed (`python3 scripts/gen-error-reference.py`)
- [ ] No secrets, credentials or machine-local files
