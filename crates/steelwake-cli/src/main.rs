//! The `steelwake` command-line tool.
//!
//! Exit codes: `0` success, `1` operation failed, `2` invalid arguments or configuration,
//! `3` validation failed. With `--format json`, stdout carries a stable envelope
//! (`{"ok", "command", "data"|"error"}`); diagnostics always go to stderr. Child processes are
//! spawned with argv (never a shell). Nothing here installs dependencies or touches credentials.

mod agent;
mod dev;
mod doctor;
mod make;
mod mcp;
mod output;
mod project;
mod scaffold;
mod signals;

use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use clap::{Parser, Subcommand, ValueEnum};
use serde_json::{Value, json};

use crate::output::{CliError, Out};
use crate::scaffold::{PlannedFile, Template};

#[derive(Parser)]
#[command(
    name = "steelwake",
    version,
    about = "Steelwake: scaffold, inspect and run Steelwake projects",
    propagate_version = true
)]
struct Cli {
    /// Output format. `json` prints a stable envelope on stdout.
    #[arg(long, global = true, value_enum, default_value = "human")]
    format: Format,
    /// Suppress human output and progress lines.
    #[arg(long, short, global = true)]
    quiet: bool,
    /// Show what a mutating command would do without changing anything.
    #[arg(long, global = true)]
    dry_run: bool,
    /// The project directory.
    #[arg(long, global = true, default_value = ".")]
    project: PathBuf,
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Clone, Copy, ValueEnum)]
enum Format {
    Human,
    Json,
}

#[derive(Clone, Copy, ValueEnum)]
enum TemplateArg {
    Minimal,
    Modular,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create a project from a template.
    New {
        /// Project name (lowercase letters, digits, `-`, `_`).
        name: String,
        #[arg(long, value_enum, default_value = "minimal")]
        template: TemplateArg,
        /// Path to a Steelwake checkout. Required until Steelwake is published.
        #[arg(long)]
        steelwake_path: Option<PathBuf>,
        /// Directory to create the project in (default: the current directory).
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Allow writing into a non-empty directory, overwriting files.
        #[arg(long)]
        force: bool,
    },
    /// Create code inside an existing project.
    Make {
        #[command(subcommand)]
        what: MakeCmd,
    },
    /// List the declared routes (the app is not started).
    Routes,
    /// List the declared modules (the app is not started).
    Modules,
    /// Validate the declared app without starting it.
    Check,
    /// Check the toolchain, the project and its configuration.
    Doctor {
        /// Skip compiling and running the project's `check`.
        #[arg(long)]
        no_build: bool,
    },
    /// Generate artifacts from the declared app.
    Generate {
        #[command(subcommand)]
        what: GenerateCmd,
    },
    /// The agent manifest (`.steelwake/manifest.json`).
    Manifest {
        #[command(subcommand)]
        what: ManifestCmd,
    },
    /// Model Context Protocol server over stdio (stdout carries protocol messages only).
    Mcp {
        #[command(subcommand)]
        what: McpCmd,
    },
    /// Rebuild and restart on file changes.
    Dev {
        #[arg(long, default_value_t = 3000)]
        port: u16,
        /// Extra arguments forwarded to `cargo build` (after `--`).
        #[arg(last = true)]
        cargo_args: Vec<String>,
    },
    /// Run `cargo build` in the project (arguments after `--` are forwarded).
    Build {
        #[arg(last = true)]
        cargo_args: Vec<String>,
    },
    /// Run `cargo test` in the project (arguments after `--` are forwarded).
    Test {
        #[arg(last = true)]
        cargo_args: Vec<String>,
    },
}

#[derive(Subcommand)]
enum ManifestCmd {
    /// Write `.steelwake/manifest.json`. Compiles and runs the project, so it needs `--trust`.
    Generate {
        /// You trust this project's code to be compiled and run.
        #[arg(long)]
        trust: bool,
    },
    /// Is the stored manifest current? Reads files only; with `--trust` also regenerates to detect drift.
    Check {
        /// You trust this project's code to be compiled and run (enables the drift check).
        #[arg(long)]
        trust: bool,
    },
    /// Summary of the stored manifest, or one bounded page of a section. Reads files only.
    Show {
        /// modules, routes, providers, plugins, errors, tests, schemas or warnings.
        #[arg(long)]
        section: Option<String>,
        /// Items per page (default 50, at most 200).
        #[arg(long)]
        limit: Option<usize>,
        /// The `next_cursor` of the previous page.
        #[arg(long)]
        cursor: Option<String>,
    },
}

#[derive(Subcommand)]
enum McpCmd {
    /// Serve the project over MCP. Read-only tools only, unless you opt in.
    Serve {
        /// Also expose `generate_module` (writes files; dry run by default).
        #[arg(long)]
        allow_write: bool,
        /// Also expose `run_tests` and `validate_project` (compile and run the project's code, offline).
        #[arg(long)]
        allow_exec: bool,
        /// Deadline for one command run by `run_tests`/`validate_project`.
        #[arg(long, default_value_t = 300)]
        exec_timeout_secs: u64,
    },
}

#[derive(Subcommand)]
enum MakeCmd {
    /// Add `src/modules/NAME.rs` and register it in the marked block of `src/modules/mod.rs`.
    Module { name: String },
}

#[derive(Subcommand)]
enum GenerateCmd {
    /// The `OpenAPI` 3.1 document (stdout, or a generated file with --out).
    Openapi {
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// A TypeScript client from the `OpenAPI` document (default `sdk/client.ts`).
    Typescript {
        #[arg(long)]
        out: Option<PathBuf>,
    },
}

fn command_name(cmd: &Cmd) -> &'static str {
    match cmd {
        Cmd::New { .. } => "new",
        Cmd::Make { .. } => "make module",
        Cmd::Routes => "routes",
        Cmd::Modules => "modules",
        Cmd::Check => "check",
        Cmd::Doctor { .. } => "doctor",
        Cmd::Generate {
            what: GenerateCmd::Openapi { .. },
        } => "generate openapi",
        Cmd::Generate {
            what: GenerateCmd::Typescript { .. },
        } => "generate typescript",
        Cmd::Manifest {
            what: ManifestCmd::Generate { .. },
        } => "manifest generate",
        Cmd::Manifest {
            what: ManifestCmd::Check { .. },
        } => "manifest check",
        Cmd::Manifest {
            what: ManifestCmd::Show { .. },
        } => "manifest show",
        Cmd::Mcp { .. } => "mcp serve",
        Cmd::Dev { .. } => "dev",
        Cmd::Build { .. } => "build",
        Cmd::Test { .. } => "test",
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let out = Out {
        json: matches!(cli.format, Format::Json),
        quiet: cli.quiet,
    };
    let name = command_name(&cli.command);
    match execute(&cli, out).await {
        Ok(code) => code,
        Err(error) => out.failure(name, &error),
    }
}

async fn execute(cli: &Cli, out: Out) -> Result<ExitCode, CliError> {
    let name = command_name(&cli.command);
    match &cli.command {
        Cmd::New {
            name: project_name,
            template,
            steelwake_path,
            dir,
            force,
        } => run_new(
            cli,
            out,
            project_name,
            *template,
            steelwake_path.as_deref(),
            dir.as_deref(),
            *force,
        ),
        Cmd::Make {
            what: MakeCmd::Module { name: module },
        } => run_make_module(cli, out, module),
        Cmd::Routes => run_routes(cli, out),
        Cmd::Modules => run_modules(cli, out),
        Cmd::Manifest { what } => run_manifest(cli, out, what),
        Cmd::Mcp {
            what:
                McpCmd::Serve {
                    allow_write,
                    allow_exec,
                    exec_timeout_secs,
                },
        } => Ok(run_mcp(cli, *allow_write, *allow_exec, *exec_timeout_secs).await),
        Cmd::Check => {
            let project = project::locate(&cli.project)?;
            announce_project_run(out, "check");
            let data = project.run_app_json(&["check"])?;
            Ok(out.success(name, &data, "the declared app is valid"))
        }
        Cmd::Doctor { no_build } => run_doctor(cli, out, *no_build),
        Cmd::Generate { what } => run_generate(cli, out, what),
        Cmd::Dev { port, cargo_args } => {
            let project = project::locate(&cli.project)?;
            announce_project_run(out, "dev");
            dev::run(project, *port, cargo_args.clone(), out).await?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Build { cargo_args } => cargo_passthrough("build", cli, cargo_args, out),
        Cmd::Test { cargo_args } => cargo_passthrough("test", cli, cargo_args, out),
    }
}

/// Only `manifest generate` asks for `--trust`, but these commands also compile and run the project (build scripts,
/// proc macros, its `main`). Say so on stderr, once, before it happens.
fn announce_project_run(out: Out, command: &str) {
    out.note(&format!(
        "steelwake {command}: compiling and running this project's code (cargo run); only use it on projects you trust"
    ));
}

fn run_new(
    cli: &Cli,
    out: Out,
    project_name: &str,
    template: TemplateArg,
    steelwake_path: Option<&Path>,
    dir: Option<&Path>,
    force: bool,
) -> Result<ExitCode, CliError> {
    let template = match template {
        TemplateArg::Minimal => Template::Minimal,
        TemplateArg::Modular => Template::Modular,
    };
    let data = cmd_new(
        project_name,
        template,
        steelwake_path,
        dir,
        force,
        cli.dry_run,
    )?;
    let human = format!(
        "{} {} ({} files){}",
        if cli.dry_run {
            "would create"
        } else {
            "created"
        },
        data["project"].as_str().unwrap_or(""),
        data["files"].as_array().map_or(0, Vec::len),
        if cli.dry_run {
            "\n".to_owned() + &list(&data["files"])
        } else {
            String::new()
        }
    );
    Ok(out.success(command_name(&cli.command), &data, &human))
}

fn run_make_module(cli: &Cli, out: Out, module: &str) -> Result<ExitCode, CliError> {
    let project = project::locate(&cli.project)?;
    let plan = make::plan_module(&project.root, module)?;
    if !cli.dry_run {
        make::apply(&project.root, &plan)?;
    }
    let data = json!({"created": plan.module_path, "edited": plan.registry_path, "added": plan.added, "dry_run": cli.dry_run});
    let human = format!(
        "{} {}\n{} {}\n  + {}\n  + {}",
        if cli.dry_run {
            "would create"
        } else {
            "created"
        },
        plan.module_path,
        if cli.dry_run { "would edit" } else { "edited" },
        plan.registry_path,
        plan.added[0],
        plan.added[1]
    );
    Ok(out.success(command_name(&cli.command), &data, &human))
}

fn run_routes(cli: &Cli, out: Out) -> Result<ExitCode, CliError> {
    let project = project::locate(&cli.project)?;
    announce_project_run(out, "routes");
    let data = project.run_app_json(&["routes"])?;
    let mut human = String::new();
    for route in data["routes"].as_array().into_iter().flatten() {
        human.push_str(&format!(
            "{:<7} {:<40} {}\n",
            route["method"].as_str().unwrap_or(""),
            route["path"].as_str().unwrap_or(""),
            route["operation_id"].as_str().unwrap_or("-")
        ));
    }
    Ok(out.success(command_name(&cli.command), &data, human.trim_end()))
}

fn run_modules(cli: &Cli, out: Out) -> Result<ExitCode, CliError> {
    let project = project::locate(&cli.project)?;
    announce_project_run(out, "modules");
    let descriptor = project.run_app_json(&["describe"])?;
    let data = json!({"modules": descriptor["modules"]});
    let human: Vec<String> = descriptor["modules"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| {
            format!(
                "{:<20} prefix={}",
                m["id"].as_str().unwrap_or(""),
                m["prefix"].as_str().unwrap_or("")
            )
        })
        .collect();
    Ok(out.success(command_name(&cli.command), &data, &human.join("\n")))
}

fn run_manifest(cli: &Cli, out: Out, what: &ManifestCmd) -> Result<ExitCode, CliError> {
    let name = command_name(&cli.command);
    let project = project::locate(&cli.project)?;
    match what {
        ManifestCmd::Generate { trust } => {
            let data = agent::generate(&project, *trust, cli.dry_run)?;
            let human = format!(
                "{} {} (revision {}, {} routes, {} warnings)",
                data["outcome"].as_str().unwrap_or(""),
                agent::MANIFEST_PATH,
                data["revision"].as_str().unwrap_or("-"),
                data["routes"],
                data["warnings"]
            );
            Ok(out.success(name, &data, &human))
        }
        ManifestCmd::Check { trust } => {
            let data = agent::check(&project, *trust)?;
            Ok(out.success(name, &data, "the manifest is fresh"))
        }
        ManifestCmd::Show {
            section,
            limit,
            cursor,
        } => {
            let data = agent::show(
                &project.root,
                section.as_deref(),
                *limit,
                cursor.as_deref(),
                &agent::NOT_CANCELLED,
            )?;
            let human = serde_json::to_string_pretty(&data).unwrap_or_default();
            Ok(out.success(name, &data, &human))
        }
    }
}

async fn run_mcp(
    cli: &Cli,
    allow_write: bool,
    allow_exec: bool,
    exec_timeout_secs: u64,
) -> ExitCode {
    // stdout belongs to the protocol: failures here go to stderr only.
    let project = match project::locate(&cli.project) {
        Ok(project) => project,
        Err(error) => {
            eprintln!("error[{}]: {}", error.code, error.message);
            return ExitCode::from(error.exit);
        }
    };
    mcp::serve(mcp::Options {
        root: project.root,
        project_name: project.name,
        allow_write,
        allow_exec,
        exec_timeout: std::time::Duration::from_secs(exec_timeout_secs.clamp(1, 3600)),
    })
    .await
}

fn run_doctor(cli: &Cli, out: Out, no_build: bool) -> Result<ExitCode, CliError> {
    let name = command_name(&cli.command);
    let project = project::locate(&cli.project)?;
    if !no_build {
        announce_project_run(out, "doctor");
    }
    let checks = doctor::run(&project, no_build);
    let failed = checks.iter().filter(|c| c["status"] == "fail").count();
    let human: Vec<String> = checks
        .iter()
        .map(|c| {
            format!(
                "{:<5} {:<18} {}",
                c["status"].as_str().unwrap_or(""),
                c["name"].as_str().unwrap_or(""),
                c["message"].as_str().unwrap_or("")
            )
        })
        .collect();
    let data = json!({"checks": checks, "failed": failed});
    if failed > 0 {
        if out.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({"ok": false, "command": name, "data": data}))
                    .unwrap_or_default()
            );
        } else {
            println!("{}", human.join("\n"));
        }
        eprintln!("error[SWKC-050]: {failed} check(s) failed");
        return Ok(ExitCode::from(3));
    }
    Ok(out.success(name, &data, &human.join("\n")))
}

fn run_generate(cli: &Cli, out: Out, what: &GenerateCmd) -> Result<ExitCode, CliError> {
    let name = command_name(&cli.command);
    let project = project::locate(&cli.project)?;
    announce_project_run(out, "generate");
    let document = project.run_app_json(&["openapi"])?;
    match what {
        GenerateCmd::Openapi { out: target } => match target {
            None => Ok(out.success(
                name,
                &document,
                &steelwake::openapi::to_pretty_json(&document),
            )),
            Some(rel) => {
                let outcome = write_generated(
                    &project.root,
                    rel,
                    &steelwake::openapi::to_pretty_json(&document),
                    cli.dry_run,
                )?;
                Ok(out.success(
                    name,
                    &json!({"file": rel, "outcome": outcome, "dry_run": cli.dry_run}),
                    &format!("{outcome}: {}", rel.display()),
                ))
            }
        },
        GenerateCmd::Typescript { out: target } => {
            let rel = target
                .clone()
                .unwrap_or_else(|| PathBuf::from("sdk/client.ts"));
            let client = steelwake::sdk::typescript(&document)
                .map_err(|m| CliError::validation("SWKC-060", m))?;
            for warning in &client.warnings {
                out.note(&format!("warning: {warning}"));
            }
            let outcome = write_generated(&project.root, &rel, &client.code, cli.dry_run)?;
            let data = json!({"file": rel, "outcome": outcome, "warnings": client.warnings, "dry_run": cli.dry_run});
            Ok(out.success(name, &data, &format!("{outcome}: {}", rel.display())))
        }
    }
}

fn list(files: &Value) -> String {
    files
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|f| format!("  {f}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn cmd_new(
    name: &str,
    template: Template,
    steelwake_path: Option<&Path>,
    dir: Option<&Path>,
    force: bool,
    dry_run: bool,
) -> Result<Value, CliError> {
    scaffold::validate_project_name(name).map_err(|m| CliError::usage("SWKC-100", m))?;
    let steelwake_path = steelwake_path.ok_or_else(|| {
        CliError::usage("SWKC-101", "Steelwake is not published yet: pass `--steelwake-path <checkout>` (the directory containing `crates/steelwake`)")
    })?;
    let steelwake_root = steelwake_path
        .canonicalize()
        .ok()
        .filter(|root| root.join("crates/steelwake/Cargo.toml").is_file())
        .ok_or_else(|| {
            CliError::usage(
                "SWKC-102",
                format!(
                    "`{}` does not contain `crates/steelwake/Cargo.toml`",
                    steelwake_path.display()
                ),
            )
        })?;
    let base = match dir {
        Some(d) => d.to_path_buf(),
        None => std::env::current_dir().map_err(|e| {
            CliError::operation(
                "SWKC-103",
                format!("cannot read the current directory: {}", e.kind()),
            )
        })?,
    };
    let target =
        scaffold::contained_target(&base, name).map_err(|m| CliError::usage("SWKC-104", m))?;
    if target.exists() && scaffold::non_empty(&target) && !force {
        return Err(CliError::operation(
            "SWKC-105",
            format!(
                "`{}` already exists and is not empty (use --force to write into it)",
                target.display()
            ),
        ));
    }
    let files: Vec<PlannedFile> = scaffold::render(template, name, &steelwake_root);
    if !dry_run {
        if !target.exists() {
            std::fs::create_dir(&target).map_err(|e| {
                CliError::operation(
                    "SWKC-106",
                    format!("cannot create `{}`: {}", target.display(), e.kind()),
                )
            })?;
        }
        for file in &files {
            scaffold::write_atomic(&target, &target.join(&file.path), &file.contents, force)
                .map_err(|m| CliError::operation("SWKC-107", m))?;
        }
    }
    Ok(json!({
        "project": target,
        "template": match template { Template::Minimal => "minimal", Template::Modular => "modular" },
        "files": files.iter().map(|f| f.path.clone()).collect::<Vec<_>>(),
        "dry_run": dry_run,
    }))
}

/// Writes a generated file under the project, refusing traversal, symlinks and hand-written files.
fn write_generated(
    root: &Path,
    rel: &Path,
    content: &str,
    dry_run: bool,
) -> Result<&'static str, CliError> {
    if rel.components().any(|c| !matches!(c, Component::Normal(_))) {
        return Err(CliError::usage(
            "SWKC-110",
            format!(
                "`{}` must be a relative path inside the project (no `..` or absolute paths)",
                rel.display()
            ),
        ));
    }
    let path = root.join(rel);
    let existing = std::fs::read_to_string(&path).ok();
    let outcome = match &existing {
        Some(text) if text == content => "unchanged",
        Some(text) => {
            if !text.starts_with(steelwake::sdk::GENERATED_MARKER)
                && !text.contains("\"x-steelwake-generated\": true")
            {
                return Err(CliError::operation(
                    "SWKC-111",
                    format!(
                        "`{}` exists and is not a generated file; refusing to overwrite it",
                        rel.display()
                    ),
                ));
            }
            "updated"
        }
        None => "created",
    };
    if !dry_run && outcome != "unchanged" {
        scaffold::write_atomic(root, &path, content, true)
            .map_err(|m| CliError::operation("SWKC-112", m))?;
    }
    Ok(outcome)
}

fn cargo_passthrough(
    sub: &str,
    cli: &Cli,
    args: &[String],
    out: Out,
) -> Result<ExitCode, CliError> {
    let project = project::locate(&cli.project)?;
    let status = Command::new("cargo")
        .arg(sub)
        .arg("--manifest-path")
        .arg(project.manifest())
        .args(args)
        .stdin(Stdio::null())
        .status()
        .map_err(|e| {
            CliError::operation("SWKC-120", format!("could not run cargo: {}", e.kind()))
        })?;
    if status.success() {
        Ok(out.success(sub, &json!({"status": 0}), ""))
    } else {
        Err(CliError::operation(
            "SWKC-121",
            format!(
                "`cargo {sub}` failed with {}",
                status
                    .code()
                    .map_or("a signal".to_owned(), |c| format!("exit code {c}"))
            ),
        ))
    }
}
