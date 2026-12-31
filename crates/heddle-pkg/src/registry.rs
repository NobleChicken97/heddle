//! A local directory registry and the deterministic resolver over it.
//!
//! Layout: `<registry_root>/<name>/<version>/`, where each version directory
//! is a package root holding `.hd` files and an optional `heddle.json`
//! [`Manifest`](super::Manifest) whose registry dependencies are the
//! package's transitive requirements. A path dependency inside a registry
//! package's manifest is an error: a registry package must be relocatable,
//! so everything it needs must come from the registry too.
//!
//! [`resolve`] assigns exactly one version per package name across the
//! whole graph. Root path dependencies are kept as-is (and satisfy any
//! registry constraint on the same name by override). Registry constraints
//! accumulate per name and are assigned in name order, highest candidate
//! first, with chronological backtracking: when a choice leads to a dead
//! end deeper in the graph, the most recent choice is revised to its next
//! candidate before any earlier choice is. The first complete assignment
//! found wins, so the same manifest and registry always resolve to the
//! same versions. Cycles are accepted when the accumulated constraints
//! hold for the already-assigned version.
//!
//! This module never reads environment variables: callers pass the registry
//! root explicitly (`--registry-dir`, `HEDDLE_REGISTRY_DIR`, or the home
//! default, in that precedence — see the CLI).

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use super::version::{Constraint, Version};
use super::{Dependency, Manifest, ManifestError};

/// Why a registry directory could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistryError {
    /// The registry root itself does not exist.
    RootNotFound {
        /// The missing registry root.
        root: PathBuf,
    },
    /// A package or version name is unsafe to join onto the registry root
    /// (empty, `.`/`..`, or containing a path separator).
    InvalidName {
        /// The offending name or version text.
        name: String,
    },
    /// A directory under a package is named neither as a version nor
    /// ignorable: an error naming it, so a typo like `0.2` or `latest`
    /// cannot silently hide a release.
    InvalidVersionDir {
        /// The package whose directory was scanned.
        package: String,
        /// The offending directory name.
        entry: String,
    },
    /// A file or directory could not be read.
    Read {
        /// The path that failed.
        path: PathBuf,
        /// The underlying I/O error.
        message: String,
    },
    /// A registry package's `heddle.json` is not a valid manifest.
    Manifest {
        /// The package manifest path.
        path: PathBuf,
        /// The manifest error text.
        message: String,
    },
}

impl fmt::Display for RegistryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RootNotFound { root } => {
                write!(
                    formatter,
                    "registry directory {} does not exist",
                    root.display()
                )
            }
            Self::InvalidName { name } => {
                write!(formatter, "invalid registry package name `{name}`")
            }
            Self::InvalidVersionDir { package, entry } => write!(
                formatter,
                "registry package `{package}`: `{entry}` is not a valid version directory"
            ),
            Self::Read { path, message } => write!(formatter, "{}: {message}", path.display()),
            Self::Manifest { path, message } => {
                write!(formatter, "{}: {message}", path.display())
            }
        }
    }
}

impl std::error::Error for RegistryError {}

/// Rejects a package name that could escape the registry root when joined.
fn validate_package_name(name: &str) -> Result<(), RegistryError> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains(':')
    {
        return Err(RegistryError::InvalidName {
            name: name.to_owned(),
        });
    }
    Ok(())
}

/// A registry rooted at a local directory (`<root>/<name>/<version>/`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalRegistry {
    root: PathBuf,
}

impl LocalRegistry {
    /// A registry rooted at `root` (not checked until queried, so a missing
    /// root only errors when a registry dependency actually needs it).
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The registry root directory.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Whether the registry root exists as a directory.
    #[must_use]
    pub fn root_exists(&self) -> bool {
        self.root.is_dir()
    }

    /// The directory of one package version: `<root>/<name>/<version>`.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError::InvalidName`] for an unsafe package name.
    pub fn package_root(&self, name: &str, version: &Version) -> Result<PathBuf, RegistryError> {
        validate_package_name(name)?;
        Ok(self.root.join(name).join(version.to_string()))
    }

    /// Every version of `name` present in the registry, ascending.
    ///
    /// A missing package directory yields an empty list. A subdirectory
    /// whose name is not a valid [`Version`] is an error naming it;
    /// non-directory entries are ignored.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError::RootNotFound`] when the root is missing,
    /// [`RegistryError::InvalidVersionDir`] for a bad version directory,
    /// [`RegistryError::InvalidName`] for an unsafe name, or
    /// [`RegistryError::Read`] for an I/O error.
    pub fn versions(&self, name: &str) -> Result<Vec<Version>, RegistryError> {
        validate_package_name(name)?;
        if !self.root.is_dir() {
            return Err(RegistryError::RootNotFound {
                root: self.root.clone(),
            });
        }
        let package_dir = self.root.join(name);
        if !package_dir.exists() {
            return Ok(Vec::new());
        }
        if !package_dir.is_dir() {
            return Err(RegistryError::Read {
                path: package_dir,
                message: "is not a directory".to_owned(),
            });
        }
        let entries = fs::read_dir(&package_dir).map_err(|error| RegistryError::Read {
            path: package_dir.clone(),
            message: error.to_string(),
        })?;
        let mut versions = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| RegistryError::Read {
                path: package_dir.clone(),
                message: error.to_string(),
            })?;
            let is_dir = entry
                .metadata()
                .map(|metadata| metadata.is_dir())
                .unwrap_or(false);
            if !is_dir {
                continue;
            }
            let dir_name = entry.file_name().to_string_lossy().into_owned();
            match Version::parse(&dir_name) {
                Ok(version) => versions.push(version),
                Err(_) => {
                    return Err(RegistryError::InvalidVersionDir {
                        package: name.to_owned(),
                        entry: dir_name,
                    });
                }
            }
        }
        versions.sort();
        versions.dedup();
        Ok(versions)
    }

    /// The manifest of one package version; a missing `heddle.json` is the
    /// empty manifest (a package with bare `.hd` files).
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError::Manifest`] when a present manifest does not
    /// parse, and the other variants as [`Self::versions`].
    pub fn manifest(&self, name: &str, version: &Version) -> Result<Manifest, RegistryError> {
        let path = self.package_root(name, version)?.join(super::MANIFEST_FILE);
        match Manifest::load(&path) {
            Ok(manifest) => Ok(manifest),
            Err(ManifestError::Read {
                message,
                path: read_path,
            }) if read_path == path && is_not_found(&message) => Ok(Manifest::default()),
            Err(error) => Err(RegistryError::Manifest {
                path: path.clone(),
                message: error.to_string(),
            }),
        }
    }
}

/// Whether an OS error message means "not found" (the manifest absence
/// check); kept text-based because `Manifest::load` owns the `io::Error`.
fn is_not_found(message: &str) -> bool {
    message.contains("The system cannot find") || message.contains("No such file")
}

/// How one resolved package is sourced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedKind {
    /// A path dependency, at the manifest-relative path as written.
    Path {
        /// The dependency path exactly as written in the manifest.
        path: PathBuf,
    },
    /// A registry dependency pinned to one version.
    Registry {
        /// The registry name (`"local"`).
        registry: String,
        /// The assigned version.
        version: Version,
    },
}

/// One package pinned by a [`Resolution`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedPackage {
    /// The package name.
    pub name: String,
    /// How the package is sourced.
    pub kind: ResolvedKind,
    /// The package root directory: the manifest-relative join for a path
    /// dependency, `<registry>/<name>/<version>` for a registry one.
    pub root: PathBuf,
}

/// The result of [`resolve`]: one package per name, in name order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Resolution {
    /// Every resolved package by name.
    pub packages: BTreeMap<String, ResolvedPackage>,
}

impl Resolution {
    /// Every `(name, root)` pair in name order.
    #[must_use]
    pub fn roots(&self) -> Vec<(&String, &PathBuf)> {
        self.packages
            .iter()
            .map(|(name, package)| (name, &package.root))
            .collect()
    }
}

/// Why resolution could not produce an assignment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolveError {
    /// Registry dependencies exist but no registry root was supplied, or
    /// the supplied root does not exist.
    RegistryNotFound,
    /// No version of a package satisfies every accumulated constraint.
    Conflict {
        /// The package that could not be assigned.
        package: String,
        /// The accumulated constraints, as written.
        constraints: Vec<String>,
        /// Every version the registry offers for the package, ascending.
        available: Vec<Version>,
    },
    /// A dependency name cannot be used under the registry root.
    InvalidName {
        /// The offending name.
        name: String,
    },
    /// A registry package depends on a path: unrelocatable, so rejected.
    PathDependencyInRegistry {
        /// The registry package carrying the bad manifest.
        package: String,
        /// The version whose manifest was read.
        version: Version,
        /// The path dependency inside it.
        dependency: String,
    },
    /// A registry package manifest could not be read or parsed, or a
    /// constraint string (validated at manifest parse, so only reachable
    /// from a hand-built manifest) is invalid.
    Invalid(String),
    /// A registry read failed.
    Registry(RegistryError),
}

impl fmt::Display for ResolveError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RegistryNotFound => write!(
                formatter,
                "registry directory not found; pass --registry-dir or set HEDDLE_REGISTRY_DIR"
            ),
            Self::Conflict {
                package,
                constraints,
                available,
            } => {
                let available_text: Vec<String> =
                    available.iter().map(ToString::to_string).collect();
                write!(
                    formatter,
                    "dependency `{package}` could not be resolved: constraints [{}] match no available version [{}]",
                    constraints.join(", "),
                    available_text.join(", ")
                )
            }
            Self::InvalidName { name } => {
                write!(formatter, "invalid registry package name `{name}`")
            }
            Self::PathDependencyInRegistry {
                package,
                version,
                dependency,
            } => write!(
                formatter,
                "dependency `{package}` ({version}): dependency `{dependency}`: \
                 path dependencies are not allowed in a registry package"
            ),
            Self::Invalid(message) => write!(formatter, "{message}"),
            Self::Registry(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for ResolveError {}

impl From<RegistryError> for ResolveError {
    fn from(error: RegistryError) -> Self {
        match error {
            RegistryError::RootNotFound { .. } => Self::RegistryNotFound,
            other => Self::Registry(other),
        }
    }
}

fn parse_constraint(package: &str, text: &str) -> Result<Constraint, ResolveError> {
    Constraint::parse(text).map_err(|error| {
        ResolveError::Invalid(format!(
            "dependency `{package}`: invalid version constraint `{text}`: {error}"
        ))
    })
}

/// Resolves a manifest's dependencies to one package per name.
///
/// Path dependencies are kept as-is, rooted at `manifest_dir.join(path)`; a
/// root path dependency also satisfies (overrides) any transitive registry
/// constraint on the same name. Registry dependencies are assigned by
/// chronological backtracking in name order, highest satisfying version
/// first (see the module docs).
///
/// # Errors
///
/// Returns [`ResolveError::RegistryNotFound`] when the manifest (transitively)
/// needs a registry but `registry` is `None` or its root is missing,
/// [`ResolveError::Conflict`] naming the package, its accumulated
/// constraints and the available versions when no assignment exists, and
/// the other variants for malformed registry data.
pub fn resolve(
    manifest: &Manifest,
    manifest_dir: &Path,
    registry: Option<&LocalRegistry>,
) -> Result<Resolution, ResolveError> {
    let mut packages: BTreeMap<String, ResolvedPackage> = BTreeMap::new();
    let mut path_names: Vec<String> = Vec::new();
    let mut constraints: BTreeMap<String, Vec<Constraint>> = BTreeMap::new();
    let mut constraint_texts: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for (name, dependency) in manifest.dependencies() {
        match dependency {
            Dependency::Path(path) => {
                path_names.push(name.clone());
                packages.insert(
                    name.clone(),
                    ResolvedPackage {
                        name: name.clone(),
                        kind: ResolvedKind::Path { path: path.clone() },
                        root: manifest_dir.join(path),
                    },
                );
            }
            Dependency::Registry {
                registry: _,
                version,
            } => {
                validate_package_name(name)
                    .map_err(|_| ResolveError::InvalidName { name: name.clone() })?;
                let parsed = parse_constraint(name, version)?;
                constraints.entry(name.clone()).or_default().push(parsed);
                constraint_texts
                    .entry(name.clone())
                    .or_default()
                    .push(version.clone());
            }
        }
    }

    if constraints.is_empty() {
        return Ok(Resolution { packages });
    }
    let Some(registry) = registry else {
        return Err(ResolveError::RegistryNotFound);
    };
    if !registry.root_exists() {
        return Err(ResolveError::RegistryNotFound);
    }

    let assignment = search(
        registry,
        &path_names,
        &mut constraints,
        &mut constraint_texts,
        &BTreeMap::new(),
    )?;

    for (name, version) in assignment {
        let root = registry.package_root(&name, &version)?;
        packages.insert(
            name.clone(),
            ResolvedPackage {
                name,
                kind: ResolvedKind::Registry {
                    registry: "local".to_owned(),
                    version,
                },
                root,
            },
        );
    }
    Ok(Resolution { packages })
}

/// One step of the backtracking search: assign the first (name-ordered)
/// constrained package that has no version yet, trying its candidates from
/// highest to lowest. A [`ResolveError::Conflict`] from deeper in the graph
/// revises this level's choice (chronological backtracking); every other
/// error is fatal data corruption and propagates.
fn search(
    registry: &LocalRegistry,
    path_names: &[String],
    constraints: &mut BTreeMap<String, Vec<Constraint>>,
    constraint_texts: &mut BTreeMap<String, Vec<String>>,
    assignment: &BTreeMap<String, Version>,
) -> Result<BTreeMap<String, Version>, ResolveError> {
    let Some(name) = constraints
        .keys()
        .find(|name| !assignment.contains_key(*name) && !path_names.iter().any(|p| p == *name))
        .cloned()
    else {
        return Ok(assignment.clone());
    };

    let available = registry.versions(&name)?;
    let own = &constraints[&name];
    let mut candidates: Vec<Version> = available
        .iter()
        .filter(|version| own.iter().all(|constraint| constraint.matches(version)))
        .cloned()
        .collect();
    candidates.sort();
    candidates.reverse();

    let mut last_conflict: Option<ResolveError> = None;
    for candidate in candidates {
        // The candidate's own manifest contributes transitive constraints;
        // a path dependency inside it is a hard error, not a dead end.
        let package_manifest = registry.manifest(&name, &candidate)?;
        for dep_name in package_manifest.dependencies().keys() {
            if matches!(
                package_manifest.dependencies()[dep_name],
                Dependency::Path(_)
            ) {
                return Err(ResolveError::PathDependencyInRegistry {
                    package: name.clone(),
                    version: candidate.clone(),
                    dependency: dep_name.clone(),
                });
            }
        }

        let mut next_constraints = constraints.clone();
        let mut next_texts = constraint_texts.clone();
        let mut usable = true;
        for (dep_name, dependency) in package_manifest.dependencies() {
            let Dependency::Registry { version, .. } = dependency else {
                continue;
            };
            validate_package_name(dep_name).map_err(|_| ResolveError::InvalidName {
                name: dep_name.clone(),
            })?;
            let parsed = parse_constraint(dep_name, version)?;
            next_constraints
                .entry(dep_name.clone())
                .or_default()
                .push(parsed);
            next_texts
                .entry(dep_name.clone())
                .or_default()
                .push(version.clone());
            // A constraint landing on an already-assigned package (a cycle
            // or a diamond) must hold for the assigned version, or this
            // candidate is a dead end.
            if let Some(assigned) = assignment.get(dep_name).or(if dep_name == &name {
                Some(&candidate)
            } else {
                None
            }) {
                let all = &next_constraints[dep_name];
                if !all.iter().all(|constraint| constraint.matches(assigned)) {
                    usable = false;
                    last_conflict = Some(conflict(
                        dep_name,
                        &next_texts,
                        &registry.versions(dep_name)?,
                    ));
                    break;
                }
            }
        }
        if !usable {
            continue;
        }

        let mut next_assignment = assignment.clone();
        next_assignment.insert(name.clone(), candidate.clone());
        match search(
            registry,
            path_names,
            &mut next_constraints,
            &mut next_texts,
            &next_assignment,
        ) {
            Ok(done) => return Ok(done),
            Err(conflict @ ResolveError::Conflict { .. }) => {
                last_conflict = Some(conflict);
            }
            Err(other) => return Err(other),
        }
    }

    Err(last_conflict.unwrap_or_else(|| conflict(&name, constraint_texts, &available)))
}

fn conflict(
    name: &str,
    constraint_texts: &BTreeMap<String, Vec<String>>,
    available: &[Version],
) -> ResolveError {
    ResolveError::Conflict {
        package: name.to_owned(),
        constraints: constraint_texts.get(name).cloned().unwrap_or_default(),
        available: available.to_vec(),
    }
}

#[cfg(test)]
mod tests {
    use super::{LocalRegistry, ResolveError, ResolvedKind, resolve};
    use crate::Manifest;
    use crate::version::Version;
    use std::fs;
    use std::path::{Path, PathBuf};

    fn temp_base(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("heddle-pkg-registry-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("registry base");
        dir
    }

    /// Creates `<registry>/<name>/<version>/lib.hd` plus an optional
    /// `heddle.json` manifest text.
    fn add_package(registry_root: &Path, name: &str, version: &str, manifest: Option<&str>) {
        let dir = registry_root.join(name).join(version);
        fs::create_dir_all(&dir).expect("package dir");
        fs::write(dir.join("lib.hd"), format!("module {name}/lib\n")).expect("package source");
        if let Some(text) = manifest {
            fs::write(dir.join("heddle.json"), text).expect("package manifest");
        }
    }

    fn registry_manifest(deps: &str) -> String {
        format!(r#"{{"dependencies":{deps}}}"#)
    }

    fn root_manifest(deps: &str) -> Manifest {
        Manifest::parse(&format!(r#"{{"dependencies":{deps}}}"#)).expect("root manifest")
    }

    fn pinned(resolution: &super::Resolution, name: &str) -> Version {
        match &resolution.packages[name].kind {
            ResolvedKind::Registry { version, .. } => version.clone(),
            other => panic!("{name} is not a registry pin: {other:?}"),
        }
    }

    #[test]
    fn versions_lists_ascending_and_ignores_files() {
        let base = temp_base("versions");
        let root = base.join("registry");
        add_package(&root, "math", "0.2.1", None);
        add_package(&root, "math", "0.2.0", None);
        add_package(&root, "math", "0.3.0", None);
        fs::write(root.join("math").join("README.md"), "hi\n").expect("stray file");
        let registry = LocalRegistry::new(&root);
        let versions: Vec<String> = registry
            .versions("math")
            .expect("versions")
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(versions, ["0.2.0", "0.2.1", "0.3.0"]);
        // A missing package is an empty list, not an error.
        assert!(
            registry
                .versions("gone")
                .expect("missing package")
                .is_empty()
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn an_invalid_version_directory_is_an_error_naming_it() {
        let base = temp_base("badverdir");
        let root = base.join("registry");
        add_package(&root, "math", "0.2.0", None);
        fs::create_dir_all(root.join("math").join("latest")).expect("bad version dir");
        let registry = LocalRegistry::new(&root);
        let error = registry.versions("math").expect_err("bad dir must fail");
        assert!(error.to_string().contains("`latest`"), "{error}");
        assert!(error.to_string().contains("math"), "{error}");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn unsafe_package_names_are_rejected_before_joining() {
        let registry = LocalRegistry::new("anywhere");
        for name in ["", ".", "..", "../escape", "a/b", "a\\b", "C:x"] {
            assert!(
                registry.versions(name).is_err(),
                "`{name}` must be rejected"
            );
        }
    }

    #[test]
    fn the_highest_matching_version_wins() {
        let base = temp_base("highest");
        let root = base.join("registry");
        for version in ["0.2.0", "0.2.1", "0.3.0", "1.0.0"] {
            add_package(&root, "math", version, None);
        }
        let registry = LocalRegistry::new(&root);
        let manifest = root_manifest(r#"{"math":{"version":"^0.2"}}"#);
        let resolution = resolve(&manifest, &base, Some(&registry)).expect("resolves");
        // ^0.2 is >=0.2.0 <0.3.0: 0.2.1, not 0.3.0.
        assert_eq!(pinned(&resolution, "math").to_string(), "0.2.1");
        assert_eq!(
            resolution.packages["math"].root,
            root.join("math").join("0.2.1")
        );
        let roots = resolution.roots();
        assert_eq!(roots.len(), 1);
        assert_eq!(roots[0].0, "math");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn transitive_dependencies_are_resolved() {
        let base = temp_base("transitive");
        let root = base.join("registry");
        add_package(&root, "vec", "0.1.0", None);
        add_package(&root, "vec", "0.1.5", None);
        add_package(
            &root,
            "math",
            "0.2.0",
            Some(&registry_manifest(r#"{"vec":{"version":"^0.1"}}"#)),
        );
        let registry = LocalRegistry::new(&root);
        let manifest = root_manifest(r#"{"math":{"version":"^0.2"}}"#);
        let resolution = resolve(&manifest, &base, Some(&registry)).expect("resolves");
        assert_eq!(pinned(&resolution, "math").to_string(), "0.2.0");
        assert_eq!(pinned(&resolution, "vec").to_string(), "0.1.5");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn backtracking_revises_the_most_recent_choice() {
        // a (only 1.0.0) needs c >=2.0.0; b 2.0.0 needs c <2.0.0 but b 1.0.0
        // accepts anything. Name order assigns a, then b: b 2.0.0 dead-ends
        // on c, so the search must backtrack b to 1.0.0 and let c be 2.0.0.
        let base = temp_base("backtrack");
        let root = base.join("registry");
        add_package(&root, "c", "1.0.0", None);
        add_package(&root, "c", "2.0.0", None);
        add_package(
            &root,
            "a",
            "1.0.0",
            Some(&registry_manifest(r#"{"c":{"version":">=2.0.0"}}"#)),
        );
        add_package(
            &root,
            "b",
            "2.0.0",
            Some(&registry_manifest(r#"{"c":{"version":"<2.0.0"}}"#)),
        );
        add_package(
            &root,
            "b",
            "1.0.0",
            Some(&registry_manifest(r#"{"c":{"version":">=1.0.0"}}"#)),
        );
        let registry = LocalRegistry::new(&root);
        let manifest = root_manifest(r#"{"a":{"version":"^1"},"b":{"version":">=1.0.0"}}"#);
        let resolution =
            resolve(&manifest, &base, Some(&registry)).expect("backtracked resolution");
        assert_eq!(pinned(&resolution, "a").to_string(), "1.0.0");
        assert_eq!(pinned(&resolution, "b").to_string(), "1.0.0");
        assert_eq!(pinned(&resolution, "c").to_string(), "2.0.0");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn an_unresolvable_diamond_names_package_constraints_and_versions() {
        let base = temp_base("conflict");
        let root = base.join("registry");
        add_package(&root, "c", "1.0.0", None);
        add_package(&root, "c", "2.0.0", None);
        add_package(
            &root,
            "a",
            "1.0.0",
            Some(&registry_manifest(r#"{"c":{"version":">=2.0.0"}}"#)),
        );
        add_package(
            &root,
            "b",
            "1.0.0",
            Some(&registry_manifest(r#"{"c":{"version":"<2.0.0"}}"#)),
        );
        let registry = LocalRegistry::new(&root);
        let manifest = root_manifest(r#"{"a":{"version":"^1"},"b":{"version":"^1"}}"#);
        let error = resolve(&manifest, &base, Some(&registry)).expect_err("conflict must fail");
        assert!(
            matches!(error, ResolveError::Conflict { ref package, .. } if package == "c"),
            "{error}"
        );
        let text = error.to_string();
        assert!(text.contains("`c`"), "{text}");
        assert!(text.contains(">=2.0.0"), "{text}");
        assert!(text.contains("<2.0.0"), "{text}");
        assert!(text.contains("1.0.0"), "{text}");
        assert!(text.contains("2.0.0"), "{text}");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn cyclic_dependencies_are_accepted_when_constraints_hold() {
        let base = temp_base("cycle");
        let root = base.join("registry");
        add_package(
            &root,
            "a",
            "1.0.0",
            Some(&registry_manifest(r#"{"b":{"version":"^1"}}"#)),
        );
        add_package(
            &root,
            "b",
            "1.0.0",
            Some(&registry_manifest(r#"{"a":{"version":"^1"}}"#)),
        );
        let registry = LocalRegistry::new(&root);
        let manifest = root_manifest(r#"{"a":{"version":"^1"}}"#);
        let resolution = resolve(&manifest, &base, Some(&registry)).expect("cycle resolves");
        assert_eq!(pinned(&resolution, "a").to_string(), "1.0.0");
        assert_eq!(pinned(&resolution, "b").to_string(), "1.0.0");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_path_dependency_inside_a_registry_package_is_an_error() {
        let base = temp_base("pathinregistry");
        let root = base.join("registry");
        add_package(
            &root,
            "a",
            "1.0.0",
            Some(&registry_manifest(r#"{"local":{"path":"../local"}}"#)),
        );
        let registry = LocalRegistry::new(&root);
        let manifest = root_manifest(r#"{"a":{"version":"^1"}}"#);
        let error = resolve(&manifest, &base, Some(&registry)).expect_err("path dep must fail");
        let text = error.to_string();
        assert!(
            text.contains("path dependencies are not allowed in a registry package"),
            "{text}"
        );
        assert!(text.contains("`local`"), "{text}");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_missing_registry_root_is_the_documented_error() {
        let base = temp_base("missingroot");
        let manifest = root_manifest(r#"{"math":{"version":"^0.2"}}"#);
        for registry in [
            None,
            Some(LocalRegistry::new(base.join("no-such-registry"))),
        ] {
            let error = resolve(&manifest, &base, registry.as_ref())
                .expect_err("missing registry must fail");
            assert_eq!(
                error.to_string(),
                "registry directory not found; pass --registry-dir or set HEDDLE_REGISTRY_DIR"
            );
        }
        // A path-only manifest needs no registry at all.
        let path_only = root_manifest(r#"{"dep":{"path":"../dep"}}"#);
        let resolution = resolve(&path_only, &base, None).expect("path-only resolves");
        assert!(matches!(
            resolution.packages["dep"].kind,
            ResolvedKind::Path { .. }
        ));
        assert_eq!(resolution.packages["dep"].root, base.join("../dep"));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_missing_package_is_a_conflict_with_no_available_versions() {
        let base = temp_base("missingpkg");
        let root = base.join("registry");
        fs::create_dir_all(&root).expect("registry root");
        let registry = LocalRegistry::new(&root);
        let manifest = root_manifest(r#"{"math":{"version":"^0.2"}}"#);
        let error = resolve(&manifest, &base, Some(&registry)).expect_err("missing pkg fails");
        let text = error.to_string();
        assert!(text.contains("`math`"), "{text}");
        assert!(text.contains("^0.2"), "{text}");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn resolution_is_deterministic_across_runs() {
        let base = temp_base("deterministic");
        let root = base.join("registry");
        for version in ["0.2.0", "0.2.1", "0.3.0"] {
            add_package(&root, "math", version, None);
        }
        let registry = LocalRegistry::new(&root);
        let manifest = root_manifest(r#"{"math":{"version":"^0.2"}}"#);
        let first = resolve(&manifest, &base, Some(&registry)).expect("first");
        let second = resolve(&manifest, &base, Some(&registry)).expect("second");
        assert_eq!(first, second);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_registry_package_manifest_defaults_when_absent() {
        let base = temp_base("bare");
        let root = base.join("registry");
        add_package(&root, "math", "0.2.0", None);
        let registry = LocalRegistry::new(&root);
        let manifest = registry
            .manifest("math", &Version::parse("0.2.0").expect("version"))
            .expect("bare manifest");
        assert!(manifest.is_empty());
        assert_eq!(manifest.dependencies().len(), 0, "bare package has no deps");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn root_path_dependencies_override_transitive_registry_constraints() {
        // The root pins `c` by path; a's registry constraint on c is
        // satisfied by the override and c is not looked up in the registry.
        let base = temp_base("override");
        let root = base.join("registry");
        add_package(
            &root,
            "a",
            "1.0.0",
            Some(&registry_manifest(r#"{"c":{"version":">=2.0.0"}}"#)),
        );
        let registry = LocalRegistry::new(&root);
        let mut manifest = root_manifest(r#"{"a":{"version":"^1"}}"#);
        manifest.set_dependency("c", "../c-local");
        let resolution = resolve(&manifest, &base, Some(&registry)).expect("resolves");
        assert_eq!(pinned(&resolution, "a").to_string(), "1.0.0");
        assert!(matches!(
            resolution.packages["c"].kind,
            ResolvedKind::Path { .. }
        ));
        assert_eq!(
            resolution.packages["c"].kind,
            ResolvedKind::Path {
                path: PathBuf::from("../c-local")
            }
        );
        let _ = fs::remove_dir_all(&base);
    }
}
