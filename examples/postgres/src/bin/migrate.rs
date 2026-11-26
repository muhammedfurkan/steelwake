//! The explicit migration command: `example-postgres-migrate status|up [--allow-production]`.
//!
//! Reads `DATABASE_URL`. Refuses `up` when `STEELWAKE_ENV=production` unless `--allow-production` is
//! given. Prints versions, never connection details. Exit codes: 0 ok, 1 failed, 2 refused/usage.

use std::process::ExitCode;

use steelwake_postgres::Postgres;

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (command, flags) = match args.split_first() {
        Some((c, f)) if c == "status" || c == "up" => (c.as_str(), f),
        _ => {
            eprintln!("usage: example-postgres-migrate status|up [--allow-production]");
            return ExitCode::from(2);
        }
    };
    let allow_production = flags.iter().any(|f| f == "--allow-production");
    if flags.iter().any(|f| f != "--allow-production") {
        eprintln!("unknown option; usage: example-postgres-migrate status|up [--allow-production]");
        return ExitCode::from(2);
    }
    let config = match example_postgres::config_from_env() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{}", e.detail());
            return ExitCode::from(2);
        }
    };
    if command == "up" && config.production && !allow_production {
        eprintln!(
            "refusing to migrate a production database; pass --allow-production to do it on purpose"
        );
        return ExitCode::from(2);
    }
    let pg = match Postgres::connect(&config).await {
        Ok(pg) => pg,
        Err(e) => {
            eprintln!("{}", e.detail());
            return ExitCode::from(1);
        }
    };
    let migrations = example_postgres::migrations();
    let result = if command == "up" {
        match migrations.up(&pg).await {
            Ok(report) => {
                println!(
                    "applied {:?}; {} already applied",
                    report.applied, report.already_applied
                );
                Ok(())
            }
            Err(e) => Err(e),
        }
    } else {
        migrations.status(&pg).await.map(|statuses| {
            for s in statuses {
                let state = if s.checksum_mismatch {
                    "CHANGED"
                } else if s.applied {
                    "applied"
                } else {
                    "pending"
                };
                println!("{:>4} {:<8} {}", s.version, state, s.description);
            }
        })
    };
    pg.close().await;
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(1)
        }
    }
}
