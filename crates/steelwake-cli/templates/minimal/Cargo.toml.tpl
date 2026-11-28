[package]
name = "{{name}}"
version = "0.1.0"
edition = "2024"
rust-version = "1.85"
publish = false

# Standalone project: do not join a parent Cargo workspace.
[workspace]

[lib]
name = "{{lib_name}}"
path = "src/lib.rs"

[[bin]]
name = "{{name}}"
path = "src/main.rs"

[dependencies]
steelwake = { {{steelwake_source}}, features = ["server"] }
serde = { version = "1", features = ["derive"] }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }

[dev-dependencies]
steelwake-testing = { {{steelwake_testing_source}} }
serde_json = "1"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
