//! Project scaffolding: name validation, path containment, symlink and overwrite protection,
//! atomic writes and dry runs. Templates are embedded, versioned with the binary, deterministic.

use std::fs;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) const RUST_KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
    "false", "fn", "for", "gen", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut",
    "pub", "ref", "return", "self", "static", "struct", "super", "trait", "true", "type", "unsafe",
    "use", "where", "while", "abstract", "become", "box", "do", "final", "macro", "override",
    "priv", "try", "typeof", "unsized", "virtual", "yield",
];

/// Names that would shadow or confuse well-known crates and tools.
const RESERVED_CRATES: &[&str] = &[
    "std",
    "core",
    "alloc",
    "test",
    "proc_macro",
    "steelwake",
    "build",
    "deps",
    "examples",
    "target",
    "cargo",
    "rustc",
];

/// Validates a package name for `new`.
pub(crate) fn validate_project_name(name: &str) -> Result<(), String> {
    let mut chars = name.chars();
    let first_ok = matches!(chars.next(), Some(c) if c.is_ascii_lowercase());
    if !first_ok
        || !name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
    {
        return Err(format!(
            "`{name}` is not a valid project name: use lowercase ASCII letters, digits, `-` and `_`, starting with a letter"
        ));
    }
    if name.len() > 64 {
        return Err("project names are limited to 64 characters".into());
    }
    if name.ends_with('-') || name.ends_with('_') || name.contains("--") {
        return Err(format!("`{name}` has a dangling or doubled separator"));
    }
    let lib = name.replace('-', "_");
    if RUST_KEYWORDS.contains(&lib.as_str()) || RESERVED_CRATES.contains(&lib.as_str()) {
        return Err(format!(
            "`{name}` is a Rust keyword or a reserved crate name"
        ));
    }
    Ok(())
}

/// Validates a `snake_case` Rust module/identifier name for `make`.
pub(crate) fn validate_module_name(name: &str) -> Result<(), String> {
    let ok = matches!(name.chars().next(), Some(c) if c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && !name.ends_with('_')
        && !name.contains("__")
        && name.len() <= 64;
    if !ok {
        return Err(format!(
            "`{name}` is not a valid module name: use snake_case ASCII (a-z, 0-9, `_`), starting with a letter"
        ));
    }
    if RUST_KEYWORDS.contains(&name) || name == "mod" || name == "root" {
        return Err(format!("`{name}` is a Rust keyword or reserved"));
    }
    Ok(())
}

/// One file to create.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlannedFile {
    /// Path relative to the project root, with `/` separators.
    pub(crate) path: String,
    pub(crate) contents: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Template {
    Minimal,
    Modular,
}

struct Raw(&'static str, &'static str);

const MINIMAL: &[Raw] = &[
    Raw(
        "Cargo.toml",
        include_str!("../templates/minimal/Cargo.toml.tpl"),
    ),
    Raw(
        "src/main.rs",
        include_str!("../templates/minimal/src/main.rs.tpl"),
    ),
    Raw(
        "src/lib.rs",
        include_str!("../templates/minimal/src/lib.rs.tpl"),
    ),
    Raw(
        "tests/app.rs",
        include_str!("../templates/minimal/tests/app.rs.tpl"),
    ),
    Raw(
        "README.md",
        include_str!("../templates/common/README.md.tpl"),
    ),
    Raw(
        "AGENTS.md",
        include_str!("../templates/common/AGENTS.md.tpl"),
    ),
    Raw(
        ".env.example",
        include_str!("../templates/common/env.example.tpl"),
    ),
    Raw(
        ".gitignore",
        include_str!("../templates/common/gitignore.tpl"),
    ),
    Raw(
        "steelwake.toml",
        include_str!("../templates/common/steelwake.toml.tpl"),
    ),
];

const MODULAR: &[Raw] = &[
    Raw(
        "Cargo.toml",
        include_str!("../templates/modular/Cargo.toml.tpl"),
    ),
    Raw(
        "src/main.rs",
        include_str!("../templates/modular/src/main.rs.tpl"),
    ),
    Raw(
        "src/lib.rs",
        include_str!("../templates/modular/src/lib.rs.tpl"),
    ),
    Raw(
        "src/modules/mod.rs",
        include_str!("../templates/modular/src/modules/mod.rs.tpl"),
    ),
    Raw(
        "src/modules/users.rs",
        include_str!("../templates/modular/src/modules/users.rs.tpl"),
    ),
    Raw(
        "tests/app.rs",
        include_str!("../templates/modular/tests/app.rs.tpl"),
    ),
    Raw(
        "README.md",
        include_str!("../templates/common/README.md.tpl"),
    ),
    Raw(
        "AGENTS.md",
        include_str!("../templates/common/AGENTS.md.tpl"),
    ),
    Raw(
        ".env.example",
        include_str!("../templates/common/env.example.tpl"),
    ),
    Raw(
        ".gitignore",
        include_str!("../templates/common/gitignore.tpl"),
    ),
    Raw(
        "steelwake.toml",
        include_str!("../templates/common/steelwake.toml.tpl"),
    ),
];

/// Escapes a path for use inside a TOML basic string.
fn toml_string(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"")
}

/// A path as Cargo wants it in a manifest: forward slashes and no Windows verbatim prefix (`canonicalize` returns
/// `\\?\C:\...`, which Cargo rejects as a path URL).
fn plain_path(display: &str) -> String {
    let slashed = display.replace('\\', "/");
    if let Some(rest) = slashed.strip_prefix("//?/UNC/") {
        format!("//{rest}")
    } else if let Some(rest) = slashed.strip_prefix("//?/") {
        rest.to_owned()
    } else {
        slashed
    }
}

/// Renders the template. With `steelwake_root` the generated project depends on that checkout by path; without it, on the
/// crates.io release matching this command-line tool (`major.minor` of its own version).
pub(crate) fn render(
    template: Template,
    name: &str,
    steelwake_root: Option<&Path>,
) -> Vec<PlannedFile> {
    let (steelwake_source, testing_source) = match steelwake_root {
        Some(root) => {
            let root = toml_string(&plain_path(&root.display().to_string()));
            (
                format!("path = \"{root}/crates/steelwake\""),
                format!("path = \"{root}/crates/steelwake-testing\""),
            )
        }
        None => {
            let version = registry_requirement();
            (
                format!("version = \"{version}\""),
                format!("version = \"{version}\""),
            )
        }
    };
    let files = match template {
        Template::Minimal => MINIMAL,
        Template::Modular => MODULAR,
    };
    files
        .iter()
        .map(|Raw(path, body)| PlannedFile {
            path: (*path).to_owned(),
            contents: body
                .replace("{{name}}", name)
                .replace("{{lib_name}}", &name.replace('-', "_"))
                .replace("{{steelwake_source}}", &steelwake_source)
                .replace("{{steelwake_testing_source}}", &testing_source),
        })
        .collect()
}

/// The version requirement generated projects use for the published crates: this tool's own `major.minor`
/// (pre-1.0 minor releases are the compatibility boundary).
fn registry_requirement() -> String {
    let mut parts = env!("CARGO_PKG_VERSION").split('.');
    let major = parts.next().unwrap_or("0");
    let minor = parts.next().unwrap_or("1");
    format!("{major}.{minor}")
}

/// Rejects anything that could escape `base`: absolute paths, `..`, and symlinks on the way.
pub(crate) fn contained_target(base: &Path, name: &str) -> Result<PathBuf, String> {
    let rel = Path::new(name);
    if rel.components().count() != 1
        || !matches!(rel.components().next(), Some(Component::Normal(_)))
    {
        return Err(format!(
            "`{name}` must be a single directory name, not a path"
        ));
    }
    let base_meta = fs::symlink_metadata(base)
        .map_err(|e| format!("cannot access `{}`: {}", base.display(), e.kind()))?;
    if !base_meta.is_dir() {
        return Err(format!("`{}` is not a directory", base.display()));
    }
    let target = base.join(name);
    if let Ok(meta) = fs::symlink_metadata(&target) {
        if meta.file_type().is_symlink() {
            return Err(format!(
                "`{}` is a symbolic link; refusing to write through it",
                target.display()
            ));
        }
    }
    Ok(target)
}

/// Whether `dir` exists and has any entries.
pub(crate) fn non_empty(dir: &Path) -> bool {
    fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_some())
}

/// Distinguishes the temp files of concurrent [`write_atomic`] calls in one process.
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// Writes `contents` to `path` atomically (temp file in the same directory, then rename), after
/// checking that no existing component of the parent chain below `root` is a symlink.
pub(crate) fn write_atomic(
    root: &Path,
    path: &Path,
    contents: &str,
    overwrite: bool,
) -> Result<(), String> {
    let parent = path.parent().ok_or("path has no parent")?;
    let rel_parent = parent
        .strip_prefix(root)
        .map_err(|_| format!("`{}` escapes the project directory", path.display()))?;
    let mut walk = root.to_path_buf();
    for component in rel_parent.components() {
        walk.push(component);
        match fs::symlink_metadata(&walk) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(format!(
                    "`{}` is a symbolic link; refusing to write through it",
                    walk.display()
                ));
            }
            Ok(_) => {}
            Err(_) => fs::create_dir(&walk)
                .map_err(|e| format!("cannot create `{}`: {}", walk.display(), e.kind()))?,
        }
    }
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(format!(
                "`{}` is a symbolic link; refusing to write through it",
                path.display()
            ));
        }
        Ok(_) if !overwrite => {
            return Err(format!(
                "`{}` already exists (use --force to overwrite)",
                path.display()
            ));
        }
        _ => {}
    }
    let file_name = path
        .file_name()
        .ok_or("path has no file name")?
        .to_string_lossy();
    // Process id plus a per-process counter: concurrent writers (threads of one process, or several processes) never share a temp file.
    let temp = parent.join(format!(
        ".{file_name}.steelwake-tmp-{}-{}",
        std::process::id(),
        NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| -> std::io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(contents.as_bytes())?;
        file.sync_all()?;
        fs::rename(&temp, path)
    })();
    if let Err(e) = result {
        let _ = fs::remove_file(&temp);
        return Err(format!("cannot write `{}`: {}", path.display(), e.kind()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_atomic_writes_to_one_file_do_not_collide() {
        // Regression: the temp name was only per process, so two writers shared (and deleted) one temp file.
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        std::fs::write(root.join("f.rs"), "old").unwrap();
        let threads: Vec<_> = (0..8)
            .map(|t| {
                let root = root.clone();
                std::thread::spawn(move || {
                    for i in 0..50 {
                        let body = format!("writer {t} round {i}");
                        write_atomic(&root, &root.join("f.rs"), &body, true).unwrap();
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        assert!(
            std::fs::read_to_string(root.join("f.rs"))
                .unwrap()
                .starts_with("writer")
        );
        let leftovers: Vec<_> = std::fs::read_dir(&root)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains("steelwake-tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn project_names() {
        for ok in ["app", "my-app", "my_app2", "a"] {
            assert!(validate_project_name(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "App",
            "1app",
            "my app",
            "../x",
            "a/b",
            "fn",
            "match",
            "test",
            "steelwake",
            "app-",
            "a--b",
            "ünï",
            &"a".repeat(65),
            "std",
        ] {
            assert!(validate_project_name(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn module_names() {
        for ok in ["users", "user_accounts", "v2"] {
            assert!(validate_module_name(ok).is_ok(), "{ok}");
        }
        for bad in [
            "", "Users", "2fast", "a-b", "mod", "type", "a__b", "x_", "root", "../up",
        ] {
            assert!(validate_module_name(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn target_must_be_one_plain_name() {
        let dir = std::env::temp_dir();
        for bad in ["a/b", "../x", "/abs", ".", "..", "a/../b"] {
            assert!(contained_target(&dir, bad).is_err(), "{bad}");
        }
        assert!(contained_target(&dir, "fine").is_ok());
    }

    #[test]
    fn manifest_paths_lose_the_windows_verbatim_prefix() {
        assert_eq!(plain_path(r"\\?\D:\a\steelwake"), "D:/a/steelwake");
        assert_eq!(plain_path(r"\\?\UNC\srv\share\x"), "//srv/share/x");
        assert_eq!(plain_path("/home/me/steelwake"), "/home/me/steelwake");
        assert_eq!(plain_path(r"C:\Users\me"), "C:/Users/me");
    }
}
