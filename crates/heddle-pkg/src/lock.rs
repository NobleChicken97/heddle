//! The `heddle.lock` lockfile: a deterministic record of a project's
//! dependencies (format version 2; version 1 still parses).
//!
//! [`resolve`] walks every dependency declared in a
//! [`Manifest`](super::Manifest) — path dependencies as written, registry
//! dependencies at the version the [`registry`]'s resolver assigned —
//! collects its `.hd` files recursively, and
//! records each package's manifest path, its sorted relative file list, and a
//! source digest. The digest is FNV-1a 64 over, for each file in sorted
//! order, the file's forward-slash relative path, a NUL byte, the file
//! bytes, and a NUL byte; it deliberately excludes the package name, the
//! manifest path and every absolute path, so the same source tree hashes
//! identically on any machine. [`Lockfile::to_json`] emits pretty 2-space
//! JSON with LF newlines and a trailing newline, so two resolutions of the
//! same tree are byte-identical.
//!
//! The lockfile is an integrity and reproducibility record only: `heddle
//! lock --check` proves it still matches the dependency sources, and
//! ordinary builds do not require one yet (they read path dependencies
//! live), but `heddle build --locked` and the MCP `heddle_build` tool with
//! `locked: true` refuse to build when it is missing or stale.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value as Json;

use super::registry::{LocalRegistry, ResolvedKind};
use super::{Manifest, Version};

/// The lockfile name written next to `heddle.json`.
pub const LOCK_FILE: &str = "heddle.lock";

/// The lockfile format version [`Lockfile::to_json`] emits. Version 1
/// (path packages only, no `kind`) is still accepted by [`Lockfile::parse`].
pub const LOCK_VERSION: u32 = 2;

/// A resolved lockfile: every dependency of a manifest, in name order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lockfile {
    packages: Vec<LockedPackage>,
}

/// How one locked package is sourced (its `kind` in the lockfile).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockedPackageKind {
    /// A path dependency: `path` is the manifest path exactly as written,
    /// normalised to forward slashes so the bytes are identical on every
    /// platform.
    Path {
        /// The forward-slash manifest path.
        path: String,
    },
    /// A registry dependency pinned by the resolver.
    Registry {
        /// The registry name (`"local"`).
        registry: String,
        /// The assigned version, canonical SemVer text.
        version: String,
    },
}

/// One locked dependency.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedPackage {
    /// The dependency name as declared in the manifest.
    pub name: String,
    /// How the package is sourced.
    pub kind: LockedPackageKind,
    /// Sixteen lowercase hex digits: the FNV-1a 64 digest of the package's
    /// files (see the module docs).
    pub source: String,
    /// `.hd` files relative to the package root, forward slashes, sorted.
    pub files: Vec<String>,
}

impl Lockfile {
    /// The locked packages, in dependency-name order.
    #[must_use]
    pub fn packages(&self) -> &[LockedPackage] {
        &self.packages
    }

    /// Serialises the lockfile deterministically: pretty 2-space JSON, LF
    /// newlines, a trailing newline, `version` first and packages in name
    /// order. Package keys are alphabetical: `files`, `kind`, `name`, then
    /// `path` (path packages) or `registry`/`source`/`version` (registry
    /// packages). The empty lockfile is exactly
    /// `"{\n  \"version\": 2,\n  \"packages\": []\n}\n"`.
    #[must_use]
    pub fn to_json(&self) -> String {
        fn json_string(text: &str) -> String {
            // Serialising a string cannot fail; fall back to a quoted empty
            // string rather than panic (AGENTS.md invariant 6).
            serde_json::to_string(text).unwrap_or_else(|_| "\"\"".to_owned())
        }

        let mut out = String::from("{\n  \"version\": 2,\n  \"packages\": ");
        if self.packages.is_empty() {
            out.push_str("[]\n");
        } else {
            out.push_str("[\n");
            for (package_index, package) in self.packages.iter().enumerate() {
                out.push_str("    {\n");
                if package.files.is_empty() {
                    out.push_str("      \"files\": [],\n");
                } else {
                    out.push_str("      \"files\": [\n");
                    for (file_index, file) in package.files.iter().enumerate() {
                        out.push_str("        ");
                        out.push_str(&json_string(file));
                        if file_index + 1 < package.files.len() {
                            out.push(',');
                        }
                        out.push('\n');
                    }
                    out.push_str("      ],\n");
                }
                match &package.kind {
                    LockedPackageKind::Path { path } => {
                        out.push_str("      \"kind\": \"path\",\n");
                        out.push_str(&format!(
                            "      \"name\": {},\n",
                            json_string(&package.name)
                        ));
                        out.push_str(&format!("      \"path\": {},\n", json_string(path)));
                        out.push_str(&format!(
                            "      \"source\": {}\n",
                            json_string(&package.source)
                        ));
                    }
                    LockedPackageKind::Registry { registry, version } => {
                        out.push_str("      \"kind\": \"registry\",\n");
                        out.push_str(&format!(
                            "      \"name\": {},\n",
                            json_string(&package.name)
                        ));
                        out.push_str(&format!("      \"registry\": {},\n", json_string(registry)));
                        out.push_str(&format!(
                            "      \"source\": {},\n",
                            json_string(&package.source)
                        ));
                        out.push_str(&format!("      \"version\": {}\n", json_string(version)));
                    }
                }
                out.push_str("    }");
                if package_index + 1 < self.packages.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            out.push_str("  ]\n");
        }
        out.push_str("}\n");
        out
    }

    /// Parses a lockfile strictly: `version` must be 1 or 2, only
    /// `version`/`packages` are allowed at the top level, and every package
    /// object must carry exactly the fields its `kind` requires. A version
    /// 1 package has no `kind` (it defaults to a path package) and must not
    /// carry `registry`/`version` fields; a version 2 package must carry a
    /// `kind`.
    ///
    /// # Errors
    ///
    /// Returns [`LockError::Parse`] when the text is not valid JSON or does
    /// not match the lockfile shape.
    pub fn parse(text: &str) -> Result<Self, LockError> {
        let json: Json = serde_json::from_str(text)
            .map_err(|error| LockError::Parse(format!("not valid JSON: {error}")))?;
        let object = json
            .as_object()
            .ok_or_else(|| LockError::Parse("the lockfile must be a JSON object".to_owned()))?;
        for key in object.keys() {
            if key != "version" && key != "packages" {
                return Err(LockError::Parse(format!("unknown lockfile key `{key}`")));
            }
        }
        let version = object
            .get("version")
            .ok_or_else(|| LockError::Parse("`version` is required".to_owned()))?;
        let lock_version = match version.as_u64() {
            Some(1) => 1,
            Some(2) => 2,
            Some(other) => {
                return Err(LockError::Parse(format!(
                    "unsupported lockfile version {other}"
                )));
            }
            None => {
                return Err(LockError::Parse(
                    "`version` must be the number 1 or 2".to_owned(),
                ));
            }
        };
        let packages_value = object
            .get("packages")
            .ok_or_else(|| LockError::Parse("`packages` is required".to_owned()))?;
        let packages_array = packages_value
            .as_array()
            .ok_or_else(|| LockError::Parse("`packages` must be an array".to_owned()))?;

        let mut packages = Vec::with_capacity(packages_array.len());
        for (index, entry) in packages_array.iter().enumerate() {
            packages.push(parse_package(entry, index, lock_version)?);
        }
        Ok(Self { packages })
    }

    /// Reads and parses the lockfile at `path`.
    ///
    /// # Errors
    ///
    /// Returns [`LockError::Read`] if the file cannot be read and
    /// [`LockError::Parse`] if it is not a valid lockfile.
    pub fn load(path: &Path) -> Result<Self, LockError> {
        let text = fs::read_to_string(path).map_err(|error| LockError::Read {
            path: path.to_path_buf(),
            message: error.to_string(),
        })?;
        Self::parse(&text)
    }
}

fn parse_package(
    entry: &Json,
    index: usize,
    lock_version: u64,
) -> Result<LockedPackage, LockError> {
    let object = entry
        .as_object()
        .ok_or_else(|| LockError::Parse(format!("`packages[{index}]` must be an object")))?;
    for key in object.keys() {
        if key != "name"
            && key != "path"
            && key != "source"
            && key != "files"
            && key != "kind"
            && key != "registry"
            && key != "version"
        {
            return Err(LockError::Parse(format!(
                "unknown lockfile key `{key}` in `packages[{index}]`"
            )));
        }
    }
    let string_field = |key: &str| -> Result<String, LockError> {
        let value = object
            .get(key)
            .ok_or_else(|| LockError::Parse(format!("`packages[{index}]` must have a `{key}`")))?;
        let text = value.as_str().ok_or_else(|| {
            LockError::Parse(format!("`packages[{index}].{key}` must be a string"))
        })?;
        if text.is_empty() {
            return Err(LockError::Parse(format!(
                "`packages[{index}].{key}` must not be empty"
            )));
        }
        Ok(text.to_owned())
    };
    let name = string_field("name")?;
    let source = string_field("source")?;

    // The `kind` decides which remaining fields the package must and must
    // not carry. Version 1 predates `kind`: a missing kind is a path
    // package there, and only there.
    let kind_text: Option<String> = match object.get("kind") {
        Some(value) => {
            let text = value.as_str().ok_or_else(|| {
                LockError::Parse(format!("`packages[{index}].kind` must be a string"))
            })?;
            if text.is_empty() {
                return Err(LockError::Parse(format!(
                    "`packages[{index}].kind` must not be empty"
                )));
            }
            Some(text.to_owned())
        }
        None => None,
    };
    let forbid = |key: &str| -> Result<(), LockError> {
        if object.contains_key(key) {
            return Err(LockError::Parse(format!(
                "`packages[{index}]` must not have a `{key}`"
            )));
        }
        Ok(())
    };
    let kind = match kind_text.as_deref() {
        None if lock_version == 1 => {
            forbid("registry")?;
            forbid("version")?;
            LockedPackageKind::Path {
                path: string_field("path")?,
            }
        }
        Some("path") => {
            forbid("registry")?;
            forbid("version")?;
            LockedPackageKind::Path {
                path: string_field("path")?,
            }
        }
        Some("registry") => {
            if lock_version == 1 {
                return Err(LockError::Parse(format!(
                    "`packages[{index}]`: a registry package requires lockfile version 2"
                )));
            }
            forbid("path")?;
            let registry = string_field("registry")?;
            let version = string_field("version")?;
            Version::parse(&version).map_err(|error| {
                LockError::Parse(format!("`packages[{index}].version` {version}: {error}"))
            })?;
            LockedPackageKind::Registry { registry, version }
        }
        Some(other) => {
            return Err(LockError::Parse(format!(
                "unknown lockfile kind `{other}` in `packages[{index}]`"
            )));
        }
        None => {
            return Err(LockError::Parse(format!(
                "`packages[{index}]` must have a `kind`"
            )));
        }
    };
    let files_value = object
        .get("files")
        .ok_or_else(|| LockError::Parse(format!("`packages[{index}]` must have a `files`")))?;
    let files_array = files_value
        .as_array()
        .ok_or_else(|| LockError::Parse(format!("`packages[{index}].files` must be an array")))?;
    let mut files = Vec::with_capacity(files_array.len());
    for (file_index, file) in files_array.iter().enumerate() {
        let text = file.as_str().ok_or_else(|| {
            LockError::Parse(format!(
                "`packages[{index}].files[{file_index}]` must be a string"
            ))
        })?;
        if text.is_empty() {
            return Err(LockError::Parse(format!(
                "`packages[{index}].files[{file_index}]` must not be empty"
            )));
        }
        files.push(text.to_owned());
    }
    Ok(LockedPackage {
        name,
        kind,
        source,
        files,
    })
}

/// Resolves a manifest's dependencies into a lockfile.
///
/// The manifest is first resolved with [`registry::resolve`] over
/// `registry` (path dependencies as written; registry dependencies at
/// their assigned versions), then each resolved package is walked in name
/// order. A path package keeps the version 1 rules: its directory resolves
/// against `manifest_dir`, and a filesystem root or a directory containing
/// the project is rejected. A registry package instead must canonicalise
/// inside the canonical registry root. A missing directory, a
/// non-directory, or a directory without any `.hd` file is an error naming
/// the dependency.
///
/// # Errors
///
/// Returns a [`LockError`] naming the offending dependency,
/// [`LockError::Resolve`] when registry resolution itself fails, or
/// [`LockError::Read`] for an I/O error while walking or reading a source
/// file.
pub fn resolve(
    manifest: &Manifest,
    manifest_dir: &Path,
    registry: Option<&LocalRegistry>,
) -> Result<Lockfile, LockError> {
    let resolution = super::registry::resolve(manifest, manifest_dir, registry)
        .map_err(|error| LockError::Resolve(error.to_string()))?;
    let canonical_registry_root =
        registry.and_then(|registry| fs::canonicalize(registry.root()).ok());
    let canonical_manifest_dir = fs::canonicalize(manifest_dir).ok();
    let mut packages = Vec::with_capacity(resolution.packages.len());
    for (name, package) in &resolution.packages {
        let resolved = package.root.clone();
        if !resolved.exists() {
            return Err(LockError::MissingDependency {
                dependency: name.clone(),
                path: resolved,
            });
        }
        if !resolved.is_dir() {
            return Err(LockError::NotDirectory {
                dependency: name.clone(),
                path: resolved,
            });
        }
        let canonical = fs::canonicalize(&resolved).map_err(|error| LockError::Read {
            path: resolved.clone(),
            message: error.to_string(),
        })?;
        let locked_kind = match &package.kind {
            ResolvedKind::Path { path } => {
                if canonical.parent().is_none() {
                    return Err(LockError::RootDependency {
                        dependency: name.clone(),
                        path: resolved,
                    });
                }
                if canonical_manifest_dir
                    .as_deref()
                    .is_some_and(|project| project.starts_with(&canonical))
                {
                    return Err(LockError::ContainsProject {
                        dependency: name.clone(),
                        path: resolved,
                    });
                }
                LockedPackageKind::Path {
                    path: forward_slashes(path),
                }
            }
            ResolvedKind::Registry {
                registry: registry_name,
                version,
            } => {
                let inside = canonical_registry_root
                    .as_deref()
                    .is_some_and(|root| canonical.starts_with(root));
                if !inside {
                    return Err(LockError::OutsideRegistry {
                        dependency: name.clone(),
                        path: resolved,
                    });
                }
                LockedPackageKind::Registry {
                    registry: registry_name.clone(),
                    version: version.to_string(),
                }
            }
        };
        let mut found: Vec<(String, PathBuf)> = Vec::new();
        let mut walk = WalkState {
            entries: 0,
            files: 0,
            total_bytes: 0,
        };
        collect_hd_files(&resolved, &resolved, 0, &mut walk, &mut found)?;
        if found.is_empty() {
            return Err(LockError::NoSources {
                dependency: name.clone(),
            });
        }
        // Sort by the forward-slash relative path: that path is what the
        // lockfile lists and what the digest covers, so both agree.
        found.sort_by(|left, right| left.0.cmp(&right.0));

        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        let mut files = Vec::with_capacity(found.len());
        for (relative, full_path) in &found {
            let bytes = fs::read(full_path).map_err(|error| LockError::Read {
                path: full_path.clone(),
                message: error.to_string(),
            })?;
            fnv1a_into(&mut hash, relative.as_bytes());
            fnv1a_into(&mut hash, &[0]);
            fnv1a_into(&mut hash, &bytes);
            fnv1a_into(&mut hash, &[0]);
            files.push(relative.clone());
        }
        packages.push(LockedPackage {
            name: name.clone(),
            kind: locked_kind,
            source: format!("{hash:016x}"),
            files,
        });
    }
    Ok(Lockfile { packages })
}

/// Concise `added:`/`removed:`/`changed:` lines comparing an existing
/// lockfile (`current`) with a freshly resolved one (`fresh`), in name
/// order within each group (added first, then removed, then changed).
/// Identical lockfiles yield no lines. This is the one comparison shared
/// by `heddle lock --check`, `heddle build --locked` and the MCP
/// `heddle_build` tool's `locked` mode, so all three name the same
/// packages the same way.
#[must_use]
pub fn differences(current: &Lockfile, fresh: &Lockfile) -> Vec<String> {
    let current_by_name: BTreeMap<&str, &LockedPackage> = current
        .packages
        .iter()
        .map(|package| (package.name.as_str(), package))
        .collect();
    let fresh_by_name: BTreeMap<&str, &LockedPackage> = fresh
        .packages
        .iter()
        .map(|package| (package.name.as_str(), package))
        .collect();

    let mut lines = Vec::new();
    for name in fresh_by_name.keys() {
        if !current_by_name.contains_key(name) {
            lines.push(format!("  added: {name}"));
        }
    }
    for name in current_by_name.keys() {
        if !fresh_by_name.contains_key(name) {
            lines.push(format!("  removed: {name}"));
        }
    }
    for (name, package) in &fresh_by_name {
        if current_by_name
            .get(name)
            .is_some_and(|old| *old != *package)
        {
            lines.push(format!("  changed: {name}"));
        }
    }
    lines
}

/// FNV-1a 64 over `bytes`, continuing `hash`. Local to this crate on
/// purpose: `heddle-pkg` must not depend on compiler crates, and this is the
/// same digest `heddle-ir`'s id space uses.
fn fnv1a_into(hash: &mut u64, bytes: &[u8]) {
    for byte in bytes {
        *hash ^= u64::from(*byte);
        *hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
}

/// `path` with every Windows separator turned into `/`, for a
/// machine-independent path. Joining components by hand would double the
/// separator after a drive prefix (`C:` + `/` + `/` + `Users`), so this
/// rewrites the platform string directly.
fn forward_slashes(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Walk limits for one dependency: the same order of magnitude as the
/// compiler's `collect_sources` caps, so a hostile or accidental manifest
/// cannot make resolution hang or exhaust memory.
const MAX_DEPTH: usize = 32;
const MAX_ENTRIES: usize = 20_000;
const MAX_FILES: usize = 2_000;
const MAX_FILE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 256 * 1024 * 1024;

/// Running counters for one dependency walk.
struct WalkState {
    entries: usize,
    files: usize,
    total_bytes: u64,
}

/// Collects `(relative forward-slash path, full path)` for every `.hd` file
/// under `dir`, walking entries in deterministic (path-string) order. Every
/// subdirectory is descended into; symlinked directories are not followed
/// (their entries report as non-directories), so a link loop cannot hang
/// resolution. Depth, entry, file and size limits return an error instead.
fn collect_hd_files(
    root: &Path,
    dir: &Path,
    depth: usize,
    walk: &mut WalkState,
    out: &mut Vec<(String, PathBuf)>,
) -> Result<(), LockError> {
    if depth > MAX_DEPTH {
        return Err(LockError::Limit(format!(
            "directory nesting exceeds {MAX_DEPTH} under {}",
            root.display()
        )));
    }
    let entries = fs::read_dir(dir).map_err(|error| LockError::Read {
        path: dir.to_path_buf(),
        message: error.to_string(),
    })?;
    let mut paths: Vec<PathBuf> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| LockError::Read {
            path: dir.to_path_buf(),
            message: error.to_string(),
        })?;
        paths.push(entry.path());
    }
    paths.sort_by_key(|path| path.to_string_lossy().into_owned());
    for path in paths {
        walk.entries += 1;
        if walk.entries > MAX_ENTRIES {
            return Err(LockError::Limit(format!(
                "more than {MAX_ENTRIES} entries under {}",
                root.display()
            )));
        }
        // Decide directory-ness from the entry itself (symlinks are not
        // followed), mirroring `collect_sources` in the driver.
        let entry_is_dir = path
            .symlink_metadata()
            .map(|metadata| metadata.file_type().is_dir())
            .unwrap_or(false);
        if entry_is_dir {
            collect_hd_files(root, &path, depth + 1, walk, out)?;
        } else if path.extension().is_some_and(|ext| ext == "hd") {
            let size = fs::metadata(&path)
                .map(|metadata| metadata.len())
                .unwrap_or(0);
            if size > MAX_FILE_BYTES {
                return Err(LockError::Limit(format!(
                    "source file exceeds {MAX_FILE_BYTES} bytes: {}",
                    path.display()
                )));
            }
            walk.total_bytes = walk.total_bytes.saturating_add(size);
            if walk.total_bytes > MAX_TOTAL_BYTES {
                return Err(LockError::Limit(format!(
                    "total source size under {} exceeds {MAX_TOTAL_BYTES} bytes",
                    root.display()
                )));
            }
            walk.files += 1;
            if walk.files > MAX_FILES {
                return Err(LockError::Limit(format!(
                    "more than {MAX_FILES} source files under {}",
                    root.display()
                )));
            }
            let relative = path.strip_prefix(root).unwrap_or(&path);
            out.push((forward_slashes(relative), path));
        }
    }
    Ok(())
}

/// Why a lockfile could not be resolved, read or parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockError {
    /// A dependency directory does not exist.
    MissingDependency {
        /// The dependency name as declared in the manifest.
        dependency: String,
        /// The resolved dependency path that is missing.
        path: PathBuf,
    },
    /// A dependency path exists but is not a directory.
    NotDirectory {
        /// The dependency name as declared in the manifest.
        dependency: String,
        /// The resolved dependency path that is not a directory.
        path: PathBuf,
    },
    /// A dependency directory contains no `.hd` files.
    NoSources {
        /// The dependency name as declared in the manifest.
        dependency: String,
    },
    /// A dependency path resolves to a filesystem root.
    RootDependency {
        /// The dependency name as declared in the manifest.
        dependency: String,
        /// The resolved dependency path.
        path: PathBuf,
    },
    /// A dependency directory contains the project itself (an ancestor of the
    /// manifest directory, or the manifest directory itself).
    ContainsProject {
        /// The dependency name as declared in the manifest.
        dependency: String,
        /// The resolved dependency path.
        path: PathBuf,
    },
    /// A registry package's root canonicalises outside the registry root.
    OutsideRegistry {
        /// The dependency name.
        dependency: String,
        /// The resolved package root.
        path: PathBuf,
    },
    /// Registry resolution failed (conflict, missing registry, bad data).
    Resolve(String),
    /// Walking a dependency exceeded a depth, entry, file or size limit.
    Limit(String),
    /// A file or directory could not be read.
    Read {
        /// The path that failed.
        path: PathBuf,
        /// The underlying I/O error.
        message: String,
    },
    /// The text is not a valid lockfile.
    Parse(String),
}

impl fmt::Display for LockError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingDependency { dependency, path } => {
                write!(
                    formatter,
                    "dependency `{dependency}`: {} does not exist",
                    path.display()
                )
            }
            Self::NotDirectory { dependency, path } => write!(
                formatter,
                "dependency `{dependency}`: {} is not a directory",
                path.display()
            ),
            Self::NoSources { dependency } => {
                write!(formatter, "dependency `{dependency}` has no .hd files")
            }
            Self::RootDependency { dependency, path } => write!(
                formatter,
                "dependency `{dependency}`: {} is a filesystem root",
                path.display()
            ),
            Self::ContainsProject { dependency, path } => write!(
                formatter,
                "dependency `{dependency}`: {} contains the project directory",
                path.display()
            ),
            Self::OutsideRegistry { dependency, path } => write!(
                formatter,
                "dependency `{dependency}`: {} is outside the registry",
                path.display()
            ),
            Self::Resolve(message) => write!(formatter, "{message}"),
            Self::Limit(message) => write!(formatter, "{message}"),
            Self::Read { path, message } => write!(formatter, "{}: {message}", path.display()),
            Self::Parse(message) => write!(formatter, "invalid lockfile: {message}"),
        }
    }
}

impl std::error::Error for LockError {}

#[cfg(test)]
mod tests {
    use super::{LOCK_FILE, LockError, LockedPackage, Lockfile, differences, resolve};
    use crate::Manifest;
    use std::fs;
    use std::path::{Path, PathBuf};

    /// A unique scratch tree under the system temp dir, cleared first so a
    /// crashed earlier run cannot leak state into this one. Tests remove it
    /// again.
    fn temp_tree(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("heddle-pkg-lock-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    /// `base/app` is the manifest directory and `base/dep` its `../dep`
    /// dependency, with a nested module tree:
    /// `lib.hd`, `lib/a.hd`, `lib/b.hd`.
    fn dep_tree(tag: &str) -> (PathBuf, PathBuf) {
        let base = temp_tree(tag);
        let app = base.join("app");
        let dep = base.join("dep");
        fs::create_dir_all(app.join("src")).expect("app dir");
        fs::create_dir_all(dep.join("lib")).expect("dep dir");
        fs::write(dep.join("lib.hd"), "module dep/lib\n").expect("dep root source");
        fs::write(dep.join("lib").join("a.hd"), "module dep/lib/a\n").expect("dep a source");
        fs::write(dep.join("lib").join("b.hd"), "module dep/lib/b\n").expect("dep b source");
        fs::write(dep.join("notes.txt"), "not a source\n").expect("ignored file");
        (app, dep)
    }

    fn manifest_with_dep(path: &str) -> Manifest {
        let text = format!(r#"{{"dependencies":{{"dep":{{"path":"{path}"}}}}}}"#);
        Manifest::parse(&text).expect("valid manifest")
    }

    #[test]
    fn resolve_lists_sorted_forward_slash_files_and_a_hex_source() {
        let (app, _dep) = dep_tree("nested");
        let manifest = manifest_with_dep("../dep");
        let lock = resolve(&manifest, &app, None).expect("resolves");
        assert_eq!(lock.packages().len(), 1);
        let package = &lock.packages()[0];
        assert_eq!(package.name, "dep");
        assert_eq!(
            package.kind,
            super::LockedPackageKind::Path {
                path: "../dep".to_owned()
            }
        );
        assert_eq!(package.files, ["lib.hd", "lib/a.hd", "lib/b.hd"]);
        assert_eq!(package.source.len(), 16);
        assert!(package.source.chars().all(hex_check), "{}", package.source);
        let _ = fs::remove_dir_all(app.parent().expect("base"));
    }

    fn hex_check(c: char) -> bool {
        c.is_ascii_digit() || ('a'..='f').contains(&c)
    }

    #[test]
    fn two_resolves_of_the_same_tree_are_byte_identical() {
        let (app, _dep) = dep_tree("identical");
        let manifest = manifest_with_dep("../dep");
        let first = resolve(&manifest, &app, None).expect("first resolve");
        let second = resolve(&manifest, &app, None).expect("second resolve");
        assert_eq!(first, second);
        assert_eq!(first.to_json(), second.to_json());
        // The exact serialised shape, with the digest filled from the
        // resolve so the layout is pinned independently of the hash.
        let expected = format!(
            "{{\n  \"version\": 2,\n  \"packages\": [\n    {{\n      \"files\": [\n        \"lib.hd\",\n        \"lib/a.hd\",\n        \"lib/b.hd\"\n      ],\n      \"kind\": \"path\",\n      \"name\": \"dep\",\n      \"path\": \"../dep\",\n      \"source\": \"{}\"\n    }}\n  ]\n}}\n",
            first.packages()[0].source
        );
        assert_eq!(first.to_json(), expected);
        let _ = fs::remove_dir_all(app.parent().expect("base"));
    }

    #[test]
    fn editing_or_adding_a_file_changes_the_source_digest() {
        let (app, dep) = dep_tree("digest");
        let manifest = manifest_with_dep("../dep");
        let before = resolve(&manifest, &app, None).expect("resolves");
        let source_before = before.packages()[0].source.clone();

        fs::write(
            dep.join("lib").join("a.hd"),
            "module dep/lib/a\n// changed\n",
        )
        .expect("edit dep source");
        let edited = resolve(&manifest, &app, None).expect("resolves after edit");
        assert_ne!(edited.packages()[0].source, source_before);
        assert_eq!(edited.packages()[0].files, before.packages()[0].files);

        fs::write(dep.join("lib").join("c.hd"), "module dep/lib/c\n").expect("new dep source");
        let grown = resolve(&manifest, &app, None).expect("resolves after add");
        assert_ne!(grown.packages()[0].source, edited.packages()[0].source);
        assert_eq!(
            grown.packages()[0].files,
            ["lib.hd", "lib/a.hd", "lib/b.hd", "lib/c.hd"]
        );
        let _ = fs::remove_dir_all(app.parent().expect("base"));
    }

    #[test]
    fn missing_non_directory_and_sourceless_dependencies_are_named() {
        let base = temp_tree("errors");
        let app = base.join("app");
        fs::create_dir_all(&app).expect("app dir");

        let missing = resolve(&manifest_with_dep("../gone"), &app, None)
            .expect_err("missing dependency must fail");
        assert_eq!(
            missing,
            LockError::MissingDependency {
                dependency: "dep".to_owned(),
                path: app.join("../gone"),
            }
        );
        assert!(
            missing.to_string().contains("dependency `dep`"),
            "{missing}"
        );

        let file_dep = base.join("afile");
        fs::write(&file_dep, "not a directory").expect("file dep");
        let not_dir = resolve(&manifest_with_dep("../afile"), &app, None)
            .expect_err("file dependency must fail");
        assert!(
            matches!(not_dir, LockError::NotDirectory { .. }),
            "{not_dir}"
        );
        assert!(
            not_dir.to_string().contains("dependency `dep`"),
            "{not_dir}"
        );

        let empty_dep = base.join("empty");
        fs::create_dir_all(empty_dep.join("sub")).expect("empty dep dir");
        fs::write(empty_dep.join("readme.txt"), "no sources").expect("non-source file");
        let no_sources = resolve(&manifest_with_dep("../empty"), &app, None)
            .expect_err("sourceless dependency must fail");
        assert_eq!(
            no_sources,
            LockError::NoSources {
                dependency: "dep".to_owned()
            }
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_lockfile_round_trips_through_parse() {
        let (app, _dep) = dep_tree("roundtrip");
        let manifest = manifest_with_dep("../dep");
        let lock = resolve(&manifest, &app, None).expect("resolves");
        let reparsed = Lockfile::parse(&lock.to_json()).expect("to_json output parses");
        assert_eq!(reparsed, lock);
        let _ = fs::remove_dir_all(app.parent().expect("base"));
    }

    #[test]
    fn bad_lockfiles_are_rejected() {
        for text in [
            "not json",
            "[]",
            r#"{"version":3,"packages":[]}"#,
            r#"{"version":"1","packages":[]}"#,
            r#"{"packages":[]}"#,
            r#"{"version":1}"#,
            r#"{"version":1,"packages":[],"extra":true}"#,
            r#"{"version":1,"packages":{}}"#,
            r#"{"version":1,"packages":[{"name":"dep","path":"../dep","source":"x"}]}"#,
            r#"{"version":1,"packages":[{"name":"dep","path":"../dep","source":"x","files":[],"extra":1}]}"#,
            r#"{"version":1,"packages":[{"name":1,"path":"../dep","source":"x","files":[]}]}"#,
            r#"{"version":1,"packages":[{"name":"dep","path":"../dep","source":"x","files":[1]}]}"#,
            // Version 2 requires a `kind`; version 1 forbids registry fields.
            r#"{"version":2,"packages":[{"name":"dep","path":"../dep","source":"x","files":[]}]}"#,
            r#"{"version":2,"packages":[{"name":"dep","kind":"bogus","path":"../dep","source":"x","files":[]}]}"#,
            r#"{"version":2,"packages":[{"name":"dep","kind":"registry","path":"../dep","registry":"local","version":"0.2.1","source":"x","files":[]}]}"#,
            r#"{"version":2,"packages":[{"name":"dep","kind":"registry","registry":"local","source":"x","files":[]}]}"#,
            r#"{"version":2,"packages":[{"name":"dep","kind":"registry","registry":"local","version":"0.2","source":"x","files":[]}]}"#,
            r#"{"version":2,"packages":[{"name":"dep","kind":"path","registry":"local","path":"../dep","source":"x","files":[]}]}"#,
            r#"{"version":1,"packages":[{"name":"dep","kind":"registry","registry":"local","version":"0.2.1","source":"x","files":[]}]}"#,
            r#"{"version":1,"packages":[{"name":"dep","registry":"local","path":"../dep","source":"x","files":[]}]}"#,
        ] {
            assert!(
                matches!(Lockfile::parse(text), Err(LockError::Parse(_))),
                "`{text}` must be rejected"
            );
        }
        let bad_version = Lockfile::parse(r#"{"version":3,"packages":[]}"#)
            .expect_err("version 3 must be rejected");
        assert!(
            bad_version
                .to_string()
                .contains("unsupported lockfile version 3"),
            "{bad_version}"
        );
    }

    #[test]
    fn a_version_1_lockfile_parses_as_path_packages() {
        let text = "{\n  \"version\": 1,\n  \"packages\": [\n    {\n      \"files\": [\n        \"lib.hd\"\n      ],\n      \"name\": \"dep\",\n      \"path\": \"../dep\",\n      \"source\": \"0123456789abcdef\"\n    }\n  ]\n}\n";
        let parsed = Lockfile::parse(text).expect("v1 parses");
        assert_eq!(
            parsed.packages(),
            [locked_package("dep", "0123456789abcdef")]
        );
        assert_eq!(
            parsed.packages()[0].kind,
            super::LockedPackageKind::Path {
                path: "../dep".to_owned()
            }
        );
        // An explicit `"kind": "path"` in a v1 file is also accepted.
        let with_kind = Lockfile::parse(
            r#"{"version":1,"packages":[{"name":"dep","kind":"path","path":"../dep","source":"x","files":[]}]}"#,
        )
        .expect("v1 with kind parses");
        assert_eq!(with_kind.packages()[0].kind, parsed.packages()[0].kind);
        // Re-emitting upgrades to version 2 with the kind spelled out.
        assert!(parsed.to_json().contains("\"version\": 2"));
        assert!(parsed.to_json().contains("\"kind\": \"path\""));
    }

    #[test]
    fn a_registry_package_serialises_exactly_and_round_trips() {
        let lock = Lockfile {
            packages: vec![locked_registry_package("math", "0.2.1", "0123456789abcdef")],
        };
        let expected = "{\n  \"version\": 2,\n  \"packages\": [\n    {\n      \"files\": [\n        \"lib.hd\"\n      ],\n      \"kind\": \"registry\",\n      \"name\": \"math\",\n      \"registry\": \"local\",\n      \"source\": \"0123456789abcdef\",\n      \"version\": \"0.2.1\"\n    }\n  ]\n}\n";
        assert_eq!(lock.to_json(), expected);
        let reparsed = Lockfile::parse(expected).expect("v2 registry parses");
        assert_eq!(reparsed, lock);
    }

    #[test]
    fn resolve_with_a_registry_writes_path_and_registry_packages() {
        let base = temp_tree("registryresolve");
        let app = base.join("app");
        let dep = base.join("dep");
        let registry_root = base.join("registry");
        fs::create_dir_all(app.join("src")).expect("app dir");
        fs::create_dir_all(dep.join("lib")).expect("dep dir");
        fs::write(dep.join("lib.hd"), "module dep/lib\n").expect("dep source");
        for version in ["0.2.0", "0.2.1"] {
            let dir = registry_root.join("math").join(version);
            fs::create_dir_all(&dir).expect("registry package dir");
            fs::write(dir.join("lib.hd"), "module math/lib\n").expect("registry source");
        }
        let manifest = Manifest::parse(
            r#"{"dependencies":{"dep":{"path":"../dep"},"math":{"version":"^0.2"}}}"#,
        )
        .expect("valid manifest");
        let registry = crate::registry::LocalRegistry::new(&registry_root);
        let lock = resolve(&manifest, &app, Some(&registry)).expect("resolves");
        assert_eq!(lock.packages().len(), 2);
        // Name order: dep, then math.
        assert_eq!(
            lock.packages()[0].kind,
            super::LockedPackageKind::Path {
                path: "../dep".to_owned()
            }
        );
        assert_eq!(
            lock.packages()[1].kind,
            super::LockedPackageKind::Registry {
                registry: "local".to_owned(),
                version: "0.2.1".to_owned(),
            }
        );
        assert_eq!(lock.packages()[1].files, ["lib.hd"]);
        assert!(lock.to_json().contains("\"kind\": \"registry\""));
        let reparsed = Lockfile::parse(&lock.to_json()).expect("lock round-trips");
        assert_eq!(reparsed, lock);
        // Deterministic: a second resolve is byte-identical.
        let again = resolve(&manifest, &app, Some(&registry)).expect("resolves again");
        assert_eq!(again.to_json(), lock.to_json());

        // Editing the registry package source changes its digest.
        let before = lock.packages()[1].source.clone();
        fs::write(
            registry_root.join("math").join("0.2.1").join("lib.hd"),
            "module math/lib\n// changed\n",
        )
        .expect("edit registry source");
        let edited = resolve(&manifest, &app, Some(&registry)).expect("resolves after edit");
        assert_ne!(edited.packages()[1].source, before);
        assert_eq!(
            differences(&lock, &edited),
            ["  changed: math"],
            "digest edit names only the registry package"
        );

        // Tightening the constraint so a different version is picked shows
        // as `changed: math` too (version is part of the package record).
        let tighter = Manifest::parse(
            r#"{"dependencies":{"dep":{"path":"../dep"},"math":{"version":"=0.2.0"}}}"#,
        )
        .expect("valid manifest");
        let repinned = resolve(&tighter, &app, Some(&registry)).expect("repinned");
        assert_eq!(
            repinned.packages()[1].kind,
            super::LockedPackageKind::Registry {
                registry: "local".to_owned(),
                version: "0.2.0".to_owned(),
            }
        );
        assert_eq!(differences(&lock, &repinned), ["  changed: math"]);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn differences_notice_a_kind_or_version_change() {
        let current = Lockfile {
            packages: vec![locked_registry_package("math", "0.2.0", "aaaa")],
        };
        let repinned = Lockfile {
            packages: vec![locked_registry_package("math", "0.2.1", "aaaa")],
        };
        assert_eq!(differences(&current, &repinned), ["  changed: math"]);
        let as_path = Lockfile {
            packages: vec![locked_package("math", "aaaa")],
        };
        assert_eq!(differences(&current, &as_path), ["  changed: math"]);
    }

    #[test]
    fn forward_slashes_keeps_windows_drive_paths_single_slashed() {
        assert_eq!(super::forward_slashes(Path::new("../dep")), "../dep");
        #[cfg(windows)]
        assert_eq!(
            super::forward_slashes(Path::new(r"C:\Users\a\dep")),
            "C:/Users/a/dep"
        );
    }

    #[test]
    fn dependency_that_is_root_or_contains_the_project_is_rejected() {
        let (app, _dep) = dep_tree("roots");
        let mut manifest = Manifest::default();

        manifest.set_dependency("dep", PathBuf::from(".."));
        let error = resolve(&manifest, &app, None).expect_err("parent directory must fail");
        assert!(
            matches!(error, LockError::ContainsProject { .. }),
            "{error}"
        );
        assert!(error.to_string().contains("contains the project directory"));

        manifest.set_dependency("dep", PathBuf::from("."));
        let error = resolve(&manifest, &app, None).expect_err("self dependency must fail");
        assert!(
            matches!(error, LockError::ContainsProject { .. }),
            "{error}"
        );

        let root = if cfg!(windows) {
            let current = std::env::current_dir().expect("cwd");
            let mut root = PathBuf::new();
            for component in current.components().take(2) {
                root.push(component.as_os_str());
            }
            root
        } else {
            PathBuf::from("/")
        };
        manifest.set_dependency("dep", root);
        let error = resolve(&manifest, &app, None).expect_err("filesystem root must fail");
        assert!(matches!(error, LockError::RootDependency { .. }), "{error}");
        assert!(error.to_string().contains("is a filesystem root"));

        let _ = std::fs::remove_dir_all(app.parent().expect("base"));
    }

    #[test]
    fn an_empty_manifest_gives_the_exact_empty_lockfile() {
        let lock = resolve(&Manifest::default(), Path::new("anywhere"), None)
            .expect("no dependencies resolves");
        assert!(lock.packages().is_empty());
        assert_eq!(
            lock.to_json(),
            "{\n  \"version\": 2,\n  \"packages\": []\n}\n"
        );
        assert_eq!(Lockfile::default().to_json(), lock.to_json());
        assert_eq!(LOCK_FILE, "heddle.lock");
    }

    fn locked_package(name: &str, source: &str) -> LockedPackage {
        LockedPackage {
            name: name.to_owned(),
            kind: super::LockedPackageKind::Path {
                path: "../dep".to_owned(),
            },
            source: source.to_owned(),
            files: vec!["lib.hd".to_owned()],
        }
    }

    fn locked_registry_package(name: &str, version: &str, source: &str) -> LockedPackage {
        LockedPackage {
            name: name.to_owned(),
            kind: super::LockedPackageKind::Registry {
                registry: "local".to_owned(),
                version: version.to_owned(),
            },
            source: source.to_owned(),
            files: vec!["lib.hd".to_owned()],
        }
    }

    #[test]
    fn differences_is_empty_for_identical_lockfiles() {
        let lock = Lockfile {
            packages: vec![locked_package("dep", "aaaa")],
        };
        assert!(differences(&lock, &lock.clone()).is_empty());
        assert!(differences(&Lockfile::default(), &Lockfile::default()).is_empty());
    }

    #[test]
    fn differences_names_added_removed_and_changed_in_name_order() {
        let current = Lockfile {
            packages: vec![
                locked_package("changed", "old"),
                locked_package("removed-b", "x"),
                locked_package("removed-a", "x"),
                locked_package("same", "keep"),
            ],
        };
        let fresh = Lockfile {
            packages: vec![
                locked_package("added-b", "x"),
                locked_package("added-a", "x"),
                locked_package("changed", "new"),
                locked_package("same", "keep"),
            ],
        };
        assert_eq!(
            differences(&current, &fresh),
            [
                "  added: added-a",
                "  added: added-b",
                "  removed: removed-a",
                "  removed: removed-b",
                "  changed: changed",
            ]
        );
        // The mirror image swaps added and removed; changed stays changed.
        assert_eq!(
            differences(&fresh, &current),
            [
                "  added: removed-a",
                "  added: removed-b",
                "  removed: added-a",
                "  removed: added-b",
                "  changed: changed",
            ]
        );
    }
}
