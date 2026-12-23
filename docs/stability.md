# Versioning and stability

What you can rely on between releases, and what has to be true before Steelwake is called production-ready.

## Versions

* **Patch releases (`0.y.z`)** do not break code that compiles against an earlier `0.y` release. CI compares the public API of every published
  crate with its latest release on crates.io.
* **Minor releases (`0.y`)** may break the API. Every breaking change is listed in the [changelog](changelog.md) with what to change.
* **1.0** will follow Semantic Versioning: no breaking change without a new major version, and deprecated items stay for at least one minor release.

All crates share one version number. Use the same version of all of them.

## What counts as the public API

* Every documented public item of the published crates.
* Error codes: never reused or renumbered, also before 1.0.
* The `--format json` envelope and the exit codes of the CLI, the manifest schema and the configuration keys: they change only with a decision record.

Not covered: `testing` features, log messages, the text of error details, the exact bytes of generated files, and performance.

The minimum supported Rust version (1.85 for the libraries, 1.88 for the CLI) can rise in a minor release, not in a patch release.

## What is missing for "production-ready"

| Requirement | State |
|---|---|
| A security audit by a person or company outside the project | not done |
| A real service running on Steelwake for weeks, with its problems written down | not done |
| A minor release without breaking changes, then 1.0 | 0.2.0 had none; 1.0 is not done |
| A long fuzzing campaign (hours per target, repeated) | see [verification status](verification-status.md) |
| Amazon S3 and a production OpenID Connect provider tested | not done |

Until then Steelwake is a developer preview: try it, report problems, and do not put it in front of data you cannot lose.
