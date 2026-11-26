# {{name}}

A Steelwake application (the framework name is provisional).

```bash
cargo run                 # serve on http://127.0.0.1:3000
cargo test                # run the tests (in-process, no network needed)
cargo run -- routes       # list the declared routes (nothing is started)
cargo run -- openapi      # print the OpenAPI 3.1 document
cargo run -- check        # validate the declarations
```

With the `steelwake` CLI installed: `steelwake dev`, `steelwake routes`, `steelwake doctor`, `steelwake make module NAME`.

Configuration lives in `steelwake.toml` and `STEELWAKE_*` environment variables (see `.env.example`).
Secrets belong in the environment, never in `steelwake.toml`.
