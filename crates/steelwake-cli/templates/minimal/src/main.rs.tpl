//! Entry point. `cargo run` serves; `cargo run -- routes|openapi|describe|check` inspect the
//! declared app without starting it (this is what the `steelwake` CLI calls).

#[tokio::main]
async fn main() -> std::process::ExitCode {
    steelwake::cli::run({{lib_name}}::app(), {{lib_name}}::cli_options()).await
}
