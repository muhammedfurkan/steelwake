//! `make module`: creates a module file and edits only the marked registry blocks.

use std::path::Path;

use crate::output::CliError;
use crate::scaffold::{validate_module_name, write_atomic};

const MODULES_BEGIN: &str = "// steelwake:modules:begin";
const MODULES_END: &str = "// steelwake:modules:end";
const REGISTER_BEGIN: &str = "    // steelwake:register:begin";
const REGISTER_END: &str = "    // steelwake:register:end";

pub(crate) struct ModulePlan {
    pub(crate) module_path: String,
    pub(crate) module_source: String,
    pub(crate) registry_path: String,
    pub(crate) registry_source: String,
    pub(crate) added: Vec<String>,
}

fn block<'a>(text: &'a str, begin: &str, end: &str) -> Result<(usize, usize, &'a str), CliError> {
    let marker_error = || {
        CliError::validation(
            "SWKC-030",
            format!(
                "`src/modules/mod.rs` must contain exactly one `{}` and one `{}` marker (refusing to guess where to edit)",
                begin.trim(),
                end.trim()
            ),
        )
    };
    if text.matches(begin).count() != 1 || text.matches(end).count() != 1 {
        return Err(marker_error());
    }
    let b = text.find(begin).ok_or_else(marker_error)? + begin.len();
    let e = text.find(end).ok_or_else(marker_error)?;
    if e < b {
        return Err(marker_error());
    }
    Ok((b, e, &text[b..e]))
}

/// Parses the lines of a block, requiring each to match `parse`; returns the sorted set with `new` added.
fn merged(
    inner: &str,
    parse: impl Fn(&str) -> Option<String>,
    new: &str,
    what: &str,
) -> Result<Vec<String>, CliError> {
    let mut names = Vec::new();
    for line in inner.lines().map(str::trim).filter(|l| !l.is_empty()) {
        match parse(line) {
            Some(name) => names.push(name),
            None => {
                return Err(CliError::validation(
                    "SWKC-031",
                    format!(
                        "the {what} block contains a line the tool did not write (`{line}`); move it outside the markers"
                    ),
                ));
            }
        }
    }
    if names.iter().any(|n| n == new) {
        return Err(CliError::operation(
            "SWKC-032",
            format!("module `{new}` is already registered"),
        ));
    }
    names.push(new.to_owned());
    names.sort();
    names.dedup();
    Ok(names)
}

pub(crate) fn plan_module(root: &Path, name: &str) -> Result<ModulePlan, CliError> {
    validate_module_name(name).map_err(|m| CliError::usage("SWKC-020", m))?;
    let registry = root.join("src/modules/mod.rs");
    let text = std::fs::read_to_string(&registry)
        .map_err(|_| CliError::validation("SWKC-033", "this project has no `src/modules/mod.rs`; scaffold it with `steelwake new --template modular`"))?;
    if root.join(format!("src/modules/{name}.rs")).exists() {
        return Err(CliError::operation(
            "SWKC-034",
            format!("`src/modules/{name}.rs` already exists; refusing to overwrite it"),
        ));
    }

    let (mb, me, minner) = block(&text, MODULES_BEGIN, MODULES_END)?;
    let mods = merged(
        minner,
        |l| {
            l.strip_prefix("pub mod ")?
                .strip_suffix(';')
                .map(str::to_owned)
        },
        name,
        "modules",
    )?;
    let rebuilt_mods: String = format!(
        "\n{}\n",
        mods.iter()
            .map(|m| format!("pub mod {m};"))
            .collect::<Vec<_>>()
            .join("\n")
    );

    let mut out = String::new();
    out.push_str(&text[..mb]);
    out.push_str(&rebuilt_mods);
    out.push_str(&text[me..]);

    let (rb, re, rinner) = block(&out, REGISTER_BEGIN, REGISTER_END)?;
    let regs = merged(
        rinner,
        |l| {
            l.strip_prefix("app.register(")?
                .strip_suffix("::module())?;")
                .map(str::to_owned)
        },
        name,
        "register",
    )?;
    let rebuilt_regs: String = format!(
        "\n{}\n",
        regs.iter()
            .map(|m| format!("    app.register({m}::module())?;"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    let mut final_text = String::new();
    final_text.push_str(&out[..rb]);
    final_text.push_str(&rebuilt_regs);
    final_text.push_str(&out[re..]);

    let module_source = format!(
        "//! The `{name}` module: a prefix, its routes, and (later) its private providers.\n\nuse steelwake::prelude::*;\n\n/// The module definition.\npub fn module() -> Module {{\n    Module::new(\"{name}\")\n        .prefix(\"/{name}\")\n        .get(\"/\", || async {{ \"{name}\" }})\n}}\n"
    );
    Ok(ModulePlan {
        module_path: format!("src/modules/{name}.rs"),
        module_source,
        registry_path: "src/modules/mod.rs".into(),
        registry_source: final_text,
        added: vec![
            format!("pub mod {name};"),
            format!("app.register({name}::module())?;"),
        ],
    })
}

/// Writes the module file, then the registry. If the registry write fails, the module file is removed again, so the
/// project is left as it was and a retry does not trip over its own leftovers (SWKC-034).
pub(crate) fn apply(root: &Path, plan: &ModulePlan) -> Result<(), CliError> {
    let module_file = root.join(&plan.module_path);
    write_atomic(root, &module_file, &plan.module_source, false)
        .map_err(|m| CliError::operation("SWKC-035", m))?;
    write_atomic(
        root,
        &root.join(&plan.registry_path),
        &plan.registry_source,
        true,
    )
    .map_err(|m| {
        let _ = std::fs::remove_file(&module_file);
        CliError::operation("SWKC-035", m)
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_failed_registry_write_removes_the_module_file_so_a_retry_works() {
        // Regression: the module file was written first and left behind when the registry write failed (SWKC-034 on retry).
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("src/modules")).unwrap();
        let registry = "// steelwake:modules:begin\n// steelwake:modules:end\nfn register() {\n    // steelwake:register:begin\n    // steelwake:register:end\n}\n";
        std::fs::write(root.join("real-mod.rs"), registry).unwrap();
        // A symlinked registry is readable (so planning works) but write_atomic refuses to write through it.
        std::os::unix::fs::symlink(root.join("real-mod.rs"), root.join("src/modules/mod.rs"))
            .unwrap();

        let plan = plan_module(&root, "orders").unwrap();
        assert!(apply(&root, &plan).is_err());
        assert!(
            !root.join("src/modules/orders.rs").exists(),
            "the half-applied module file was left behind"
        );

        std::fs::remove_file(root.join("src/modules/mod.rs")).unwrap();
        std::fs::write(root.join("src/modules/mod.rs"), registry).unwrap();
        let plan = plan_module(&root, "orders").unwrap();
        apply(&root, &plan).unwrap();
        assert!(root.join("src/modules/orders.rs").is_file());
    }
}
