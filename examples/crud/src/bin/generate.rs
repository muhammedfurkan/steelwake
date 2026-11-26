//! Regenerates `openapi.json` and `sdk/client.ts` from the declared app (offline: nothing is
//! initialised and no socket is opened). Hand-written files at those paths are never overwritten.
//!
//! `cargo run -p example-crud --bin example-crud-generate`

use std::path::PathBuf;

use steelwake::prelude::*;
use steelwake::{openapi, sdk};

fn main() -> Result<()> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let descriptor = example_crud::app()?.describe()?;
    let document = openapi::generate(&descriptor, &example_crud::openapi_options());
    let client = sdk::typescript(&document).map_err(AppError::internal)?;
    for warning in &client.warnings {
        eprintln!("warning: {warning}");
    }
    let outcomes = [
        (
            root.join("openapi.json"),
            openapi::to_pretty_json(&document),
        ),
        (root.join("sdk/client.ts"), client.code),
    ];
    for (path, content) in outcomes {
        let outcome = sdk::write_generated(&path, &content).map_err(AppError::internal)?;
        println!("{outcome:?}: {}", path.display());
    }
    Ok(())
}
