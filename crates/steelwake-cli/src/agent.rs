//! `steelwake manifest`: generate, check and page through the agent manifest (`.steelwake/manifest.json`).
//!
//! `generate` and `check --trust` run the project's own binary (its `manifest` subcommand), which
//! is a trust boundary, so they need `--trust`. `check` without it and `show` only read files: the
//! stored manifest and a hash of the project's sources. Nothing here starts the app.

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};
use steelwake::manifest::{Freshness, Manifest, ManifestTest, SCHEMA_VERSION, page, sha256_hex};

use crate::output::CliError;
use crate::project::Project;
use crate::scaffold;

pub(crate) const MANIFEST_PATH: &str = ".steelwake/manifest.json";
const MAX_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;
const MAX_SOURCE_FILES: usize = 5_000;
const MAX_SOURCE_FILE_BYTES: u64 = 4 * 1024 * 1024;
const SKIPPED_DIRS: [&str; 5] = ["target", ".git", ".steelwake", "node_modules", ".idea"];

/// For callers that never cancel (the command line).
pub(crate) static NOT_CANCELLED: AtomicBool = AtomicBool::new(false);

/// One tracked source file: relative path (always `/`) and its bytes' hash. `cancel` is checked before every file, so a
/// caller that gave up (a deadline, a cancelled request) stops the walk instead of leaving it running on a thread.
fn collect_sources(root: &Path, cancel: &AtomicBool) -> Result<Vec<(String, String)>, CliError> {
    fn walk(
        root: &Path,
        dir: &Path,
        out: &mut Vec<(String, String)>,
        cancel: &AtomicBool,
    ) -> Result<(), CliError> {
        let entries = fs::read_dir(dir).map_err(|e| {
            CliError::operation(
                "SWKC-220",
                format!("cannot read `{}`: {}", dir.display(), e.kind()),
            )
        })?;
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue; // never followed, never hashed
            }
            if meta.is_dir() {
                let skip = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_none_or(|n| SKIPPED_DIRS.contains(&n));
                if !skip {
                    walk(root, &path, out, cancel)?;
                }
            } else if meta.is_file() {
                add(root, &path, meta.len(), out, cancel)?;
            }
            if out.len() > MAX_SOURCE_FILES {
                return Err(CliError::operation(
                    "SWKC-221",
                    format!("more than {MAX_SOURCE_FILES} source files; refusing to fingerprint"),
                ));
            }
        }
        Ok(())
    }
    fn add(
        root: &Path,
        path: &Path,
        len: u64,
        out: &mut Vec<(String, String)>,
        cancel: &AtomicBool,
    ) -> Result<(), CliError> {
        if cancel.load(Ordering::Relaxed) {
            return Err(CliError::operation(
                "SWKC-220",
                "fingerprinting was cancelled",
            ));
        }
        if len > MAX_SOURCE_FILE_BYTES {
            return Err(CliError::operation(
                "SWKC-221",
                format!(
                    "`{}` is larger than 4 MiB; refusing to fingerprint",
                    path.display()
                ),
            ));
        }
        let bytes = fs::read(path).map_err(|e| {
            CliError::operation(
                "SWKC-220",
                format!("cannot read `{}`: {}", path.display(), e.kind()),
            )
        })?;
        let rel = path
            .strip_prefix(root)
            .unwrap_or(path)
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        out.push((rel, sha256_hex(&bytes)));
        Ok(())
    }

    let mut files = Vec::new();
    for name in ["Cargo.toml", "Cargo.lock", "steelwake.toml", "build.rs"] {
        let path = root.join(name);
        if let Ok(meta) = fs::symlink_metadata(&path)
            && meta.is_file()
        {
            add(root, &path, meta.len(), &mut files, cancel)?;
        }
    }
    for dir in ["src", "tests"] {
        let path = root.join(dir);
        if fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
            walk(root, &path, &mut files, cancel)?;
        }
    }
    files.sort();
    Ok(files)
}

/// SHA-256 over the sorted `path NUL hash` lines of the tracked sources.
pub(crate) fn source_fingerprint(root: &Path, cancel: &AtomicBool) -> Result<String, CliError> {
    let mut text = String::new();
    for (path, hash) in collect_sources(root, cancel)? {
        text.push_str(&format!("{path}\0{hash}\n"));
    }
    Ok(sha256_hex(text.as_bytes()))
}

/// `#[test]` / `#[tokio::test]` functions found by a textual scan of `src/` and `tests/`.
fn scan_tests(root: &Path, module_ids: &[(String, String)]) -> Result<Vec<ManifestTest>, CliError> {
    let mut tests = Vec::new();
    for (path, _) in collect_sources(root, &NOT_CANCELLED)? {
        if !path.ends_with(".rs") || !(path.starts_with("src/") || path.starts_with("tests/")) {
            continue;
        }
        let Ok(text) = fs::read_to_string(root.join(&path)) else {
            continue;
        };
        let stem = Path::new(&path)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let module_id = module_ids
            .iter()
            .find(|(id, name)| id == stem || name == stem)
            .map(|(id, _)| id.clone());
        let mut pending = false;
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with("#[test]")
                || line.starts_with("#[tokio::test")
                || line.starts_with("#[test ")
            {
                pending = true;
                continue;
            }
            if !pending || line.starts_with("#[") || line.starts_with("//") || line.is_empty() {
                continue;
            }
            pending = false;
            let rest = line.strip_prefix("pub ").unwrap_or(line);
            let rest = rest.strip_prefix("async ").unwrap_or(rest);
            if let Some(after) = rest.strip_prefix("fn ")
                && let Some(name) = after.split('(').next()
                && !name.is_empty()
            {
                tests.push(ManifestTest {
                    id: format!("{path}::{}", name.trim()),
                    path: path.clone(),
                    module_id: module_id.clone(),
                });
            }
        }
    }
    Ok(tests)
}

/// Runs the project (`manifest`), then adds the name, tests and source fingerprint and seals it.
pub(crate) fn build(project: &Project) -> Result<Manifest, CliError> {
    let text = project.run_app(&["manifest"])?;
    let mut manifest: Manifest = serde_json::from_str(&text).map_err(|_| {
        CliError::operation(
            "SWKC-013",
            "the project printed a manifest that cannot be read; was it built against this Steelwake version?",
        )
    })?;
    manifest.project.name = project.name.clone();
    let modules: Vec<(String, String)> = manifest
        .modules
        .iter()
        .map(|m| (m.id.clone(), m.name.clone()))
        .collect();
    manifest.tests = scan_tests(&project.root, &modules)?;
    manifest.push_warning(
        "MAN-W004",
        "Tests come from a textual scan of #[test] attributes, so macro-generated tests are not listed and module_id is inferred from the file name.",
        None,
    );
    let source = source_fingerprint(&project.root, &NOT_CANCELLED)?;
    Ok(manifest.seal(Some(source)))
}

fn require_trust(trust: bool, what: &str) -> Result<(), CliError> {
    if trust {
        return Ok(());
    }
    Err(CliError::usage(
        "SWKC-200",
        format!(
            "{what} compiles and runs this project's code. Pass --trust if you trust it; `manifest show` and `manifest check` (without --trust) only read files."
        ),
    ))
}

/// Reads and parses `.steelwake/manifest.json` (no symlinks, bounded size).
pub(crate) fn read_stored(root: &Path) -> Result<Manifest, CliError> {
    let path = root.join(MANIFEST_PATH);
    let meta = fs::symlink_metadata(&path).map_err(|_| {
        CliError::validation(
            "SWKC-211",
            format!("no manifest at {MANIFEST_PATH}; run `steelwake manifest generate --trust`"),
        )
    })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(CliError::validation(
            "SWKC-213",
            format!("{MANIFEST_PATH} is not a regular file"),
        ));
    }
    if meta.len() > MAX_MANIFEST_BYTES {
        return Err(CliError::validation(
            "SWKC-213",
            format!("{MANIFEST_PATH} is larger than 16 MiB"),
        ));
    }
    let text = fs::read_to_string(&path).map_err(|e| {
        CliError::operation(
            "SWKC-220",
            format!("cannot read the manifest: {}", e.kind()),
        )
    })?;
    let manifest: Manifest = serde_json::from_str(&text).map_err(|e| {
        CliError::validation(
            "SWKC-213",
            format!("{MANIFEST_PATH} is not a valid v{SCHEMA_VERSION} manifest: {e}"),
        )
    })?;
    Ok(manifest)
}

pub(crate) fn generate(project: &Project, trust: bool, dry_run: bool) -> Result<Value, CliError> {
    require_trust(trust, "`manifest generate`")?;
    let manifest = build(project)?;
    let json = manifest.to_json();
    let path = project.root.join(MANIFEST_PATH);
    let outcome = match fs::read_to_string(&path) {
        Ok(existing) if existing == json => "unchanged",
        Ok(existing) => {
            let ours = serde_json::from_str::<Manifest>(&existing).is_ok();
            if !ours {
                return Err(CliError::operation(
                    "SWKC-214",
                    format!(
                        "{MANIFEST_PATH} exists and is not a Steelwake manifest; refusing to overwrite it"
                    ),
                ));
            }
            "updated"
        }
        Err(_) => "created",
    };
    if !dry_run && outcome != "unchanged" {
        scaffold::write_atomic(&project.root, &path, &json, true)
            .map_err(|m| CliError::operation("SWKC-215", m))?;
    }
    let fingerprint = manifest.fingerprint.as_ref();
    Ok(json!({
        "path": MANIFEST_PATH,
        "outcome": outcome,
        "dry_run": dry_run,
        "revision": fingerprint.map(|f| f.generated_revision.clone()),
        "routes": manifest.routes.len(),
        "modules": manifest.modules.len(),
        "warnings": manifest.warnings.len(),
    }))
}

pub(crate) fn check(project: &Project, trust: bool) -> Result<Value, CliError> {
    let stored = read_stored(&project.root)?;
    let current = source_fingerprint(&project.root, &NOT_CANCELLED)?;
    let mut reasons = match stored.freshness(Some(&current)) {
        Freshness::Fresh => Vec::new(),
        Freshness::Stale(reasons) => reasons,
    };
    let mut drift_checked = false;
    if trust {
        drift_checked = true;
        let fresh = build(project)?;
        let (a, b) = (
            stored.fingerprint.as_ref().map(|f| f.descriptor.as_str()),
            fresh.fingerprint.as_ref().map(|f| f.descriptor.as_str()),
        );
        if a != b {
            reasons.push(
                "the declared app differs from the stored manifest (regenerate with `steelwake manifest generate --trust`)"
                    .to_owned(),
            );
        }
    }
    if reasons.is_empty() {
        Ok(json!({
            "status": "fresh",
            "revision": stored.fingerprint.map(|f| f.generated_revision),
            "drift_checked": drift_checked,
        }))
    } else {
        Err(CliError::validation(
            "SWKC-210",
            format!("the manifest is stale: {}", reasons.join("; ")),
        ))
    }
}

pub(crate) fn show(
    root: &Path,
    section: Option<&str>,
    limit: Option<usize>,
    cursor: Option<&str>,
    cancel: &AtomicBool,
) -> Result<Value, CliError> {
    let stored = read_stored(root)?;
    match section {
        Some(section) => page(&stored, section, limit, cursor)
            .map_err(|e| CliError::usage("SWKC-201", e.to_string())),
        None => {
            let current = source_fingerprint(root, cancel).ok();
            let (status, reasons) = match stored.freshness(current.as_deref()) {
                Freshness::Fresh => ("fresh", Vec::new()),
                Freshness::Stale(reasons) => ("stale", reasons),
            };
            Ok(json!({
                "schema_version": stored.schema_version,
                "framework_version": stored.framework_version,
                "project": stored.project.name,
                "freshness": status,
                "stale_reasons": reasons,
                "revision": stored.fingerprint.as_ref().map(|f| f.generated_revision.clone()),
                "counts": {
                    "modules": stored.modules.len(),
                    "routes": stored.routes.len(),
                    "providers": stored.providers.len(),
                    "plugins": stored.plugins.len(),
                    "errors": stored.errors.len(),
                    "tests": stored.tests.len(),
                    "schemas": stored.schemas.len(),
                    "warnings": stored.warnings.len(),
                },
                "sections": steelwake::manifest::SECTIONS,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cancelled_fingerprint_stops_before_reading_more_files() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("src")).unwrap();
        for n in 0..5 {
            fs::write(dir.path().join(format!("src/f{n}.rs")), "fn main() {}").unwrap();
        }
        let cancelled = AtomicBool::new(true);
        let error = source_fingerprint(dir.path(), &cancelled).unwrap_err();
        assert_eq!(error.code, "SWKC-220");
        assert!(error.message.contains("cancelled"));
        let first = source_fingerprint(dir.path(), &NOT_CANCELLED).unwrap();
        assert_eq!(
            first,
            source_fingerprint(dir.path(), &AtomicBool::new(false)).unwrap()
        );
    }
}
