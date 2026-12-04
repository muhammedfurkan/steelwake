# steelwake-cli

The `steelwake` command-line tool: scaffolding, introspection and the dev loop.

> **Status: 0.1 developer preview.** Experimental and not production-ready; the API can change between 0.x releases.
> No human or third-party security audit has taken place ([SECURITY.md](https://github.com/muhammedfurkan/steelwake/blob/main/SECURITY.md)).

## What it provides

* `steelwake new` scaffolds a project; `steelwake dev` runs a rebuild-and-restart loop.
* Introspection for people and coding agents: manifest, routes, OpenAPI 3.1 and a generated TypeScript client.
* `--format json` prints a stable envelope on stdout; diagnostics go to stderr. Exit codes: `0` ok, `1` failed, `2` bad arguments, `3` validation failed.

Requires Rust 1.88 or newer (the framework crates need 1.85). Installs the `steelwake` binary:

```sh
cargo install steelwake-cli --locked
```

## Documentation

* Guide: <https://muhammedfurkan.github.io/steelwake/>
* Error codes: <https://muhammedfurkan.github.io/steelwake/errors.html>
* Source: <https://github.com/muhammedfurkan/steelwake>

## License

MIT.
