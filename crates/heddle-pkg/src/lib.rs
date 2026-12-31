//! Project manifests: the per-project `heddle.json` file.
//!
//! The manifest states facts about a build that the compiler cannot infer from source.
//! Today it can mark target variables and target lists `private`: not observable from
//! outside the project, so an unused private variable or list may be dropped by the
//! optimizer. An unmarked variable or list is public even when no block references it,
//! because a test runner or an external tool can read it from the trace, so the default is
//! conservative.
//!
//! ```json
//! {
//!   "private_variables": {
//!     "Cat": ["scratch"],
//!     "Stage": ["internal_counter"]
//!   },
//!   "private_lists": {
//!     "Cat": ["scratch_queue"]
//!   },
//!   "dependencies": {
//!     "vec": { "path": "../vec" }
//!   }
//! }
//! ```
//!
//! A `dependencies` entry names a path dependency: a directory of Heddle source
//! (resolved relative to the directory containing `heddle.json`) whose `.hd`
//! files join the project's source set, so `use dep/lib.{answer}` resolves a
//! dependency module the same way it resolves a local one. Or a registry
//! dependency: `{"version": "^0.2.1"}` (optional `"registry": "local"`), a
//! SemVer constraint (see [`version`]) resolved against a local directory
//! registry by [`registry::resolve`].
//!
//! Target, variable and list names are the names Scratch stores in `project.json`: `Stage`
//! for the stage, the sprite's name for a sprite, and the declared name (a scalarised
//! struct leaf is its flattened name, for example `position.x`).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::Value as Json;

/// The deterministic `heddle.lock` lockfile: resolution of the manifest's
/// dependencies into a byte-identical record (see [`lock`]).
pub mod lock;

/// A local directory registry and the deterministic backtracking resolver
/// (see [`registry`]).
pub mod registry;

/// Semantic versions and version constraints (see [`version`]).
pub mod version;

pub use version::{Constraint, Version};

/// The manifest file name a project directory may carry.
pub const MANIFEST_FILE: &str = "heddle.json";

/// One dependency of a project: either a directory of source on disk, or a
/// version constraint resolved against a registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Dependency {
    /// A path dependency: a directory of Heddle source, as written in the
    /// manifest. Relative paths resolve against the directory containing
    /// `heddle.json`.
    Path(PathBuf),
    /// A registry dependency: a named registry (only `"local"` exists) and
    /// the raw, already-validated constraint string (see
    /// [`Constraint::parse`]). The raw string is stored so the manifest
    /// JSON round-trips exactly as written.
    Registry {
        /// The registry name (`"local"` for the local directory registry).
        registry: String,
        /// The version constraint, e.g. `^0.2.1`.
        version: String,
    },
}

impl Dependency {
    /// The path of a path dependency, or `None` for a registry dependency.
    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::Path(path) => Some(path),
            Self::Registry { .. } => None,
        }
    }

    /// Whether this is a registry dependency.
    #[must_use]
    pub fn is_registry(&self) -> bool {
        matches!(self, Self::Registry { .. })
    }
}

/// A parsed project manifest.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Manifest {
    private_variables: BTreeMap<String, BTreeSet<String>>,
    private_lists: BTreeMap<String, BTreeSet<String>>,
    dependencies: BTreeMap<String, Dependency>,
}

/// Parses one `{"<target>": ["<name>", ...]}` map from the manifest object.
fn parse_marks(
    object: &serde_json::Map<String, Json>,
    key: &str,
    kind: &str,
) -> Result<BTreeMap<String, BTreeSet<String>>, ManifestError> {
    let mut marks = BTreeMap::new();
    let Some(entry) = object.get(key) else {
        return Ok(marks);
    };
    let targets = entry.as_object().ok_or_else(|| {
        ManifestError::Parse(format!(
            "`{key}` must be an object mapping target names to {kind} lists"
        ))
    })?;
    for (target, names) in targets {
        let list = names.as_array().ok_or_else(|| {
            ManifestError::Parse(format!("`{key}.{target}` must be an array of {kind} names"))
        })?;
        let mut set = BTreeSet::new();
        for (index, name) in list.iter().enumerate() {
            let name = name.as_str().ok_or_else(|| {
                ManifestError::Parse(format!("`{key}.{target}[{index}]` must be a string"))
            })?;
            set.insert(name.to_owned());
        }
        if !set.is_empty() {
            marks.insert(target.clone(), set);
        }
    }
    Ok(marks)
}

/// Parses the `dependencies` object from the manifest object.
fn parse_dependencies(
    object: &serde_json::Map<String, Json>,
) -> Result<BTreeMap<String, Dependency>, ManifestError> {
    let mut dependencies = BTreeMap::new();
    let Some(entry) = object.get("dependencies") else {
        return Ok(dependencies);
    };
    let deps = entry.as_object().ok_or_else(|| {
        ManifestError::Parse(
            "`dependencies` must be an object mapping dependency names to dependency objects"
                .to_owned(),
        )
    })?;
    for (name, value) in deps {
        let dep_object = value.as_object().ok_or_else(|| {
            ManifestError::Parse(format!(
                "`dependencies.{name}` must be an object with a `path` or `version` key"
            ))
        })?;
        for key in dep_object.keys() {
            if key != "path" && key != "version" && key != "registry" {
                return Err(ManifestError::Parse(format!(
                    "unknown dependency key `{key}` in `{name}`"
                )));
            }
        }
        let has_path = dep_object.contains_key("path");
        let has_version = dep_object.contains_key("version");
        if has_path && has_version {
            return Err(ManifestError::Parse(format!(
                "`dependencies.{name}` must not have both `path` and `version`"
            )));
        }
        if !has_path && !has_version {
            return Err(ManifestError::Parse(format!(
                "`dependencies.{name}` must have a `path` or a `version`"
            )));
        }
        if has_path {
            if dep_object.contains_key("registry") {
                return Err(ManifestError::Parse(format!(
                    "`dependencies.{name}.registry` is only allowed with a `version` dependency"
                )));
            }
            let path_value = dep_object.get("path").ok_or_else(|| {
                ManifestError::Parse(format!("`dependencies.{name}` must have a `path`"))
            })?;
            let path = path_value.as_str().ok_or_else(|| {
                ManifestError::Parse(format!("`dependencies.{name}.path` must be a string"))
            })?;
            if path.is_empty() {
                return Err(ManifestError::Parse(format!(
                    "`dependencies.{name}.path` must not be empty"
                )));
            }
            dependencies.insert(name.clone(), Dependency::Path(PathBuf::from(path)));
        } else {
            let version_value = dep_object.get("version").ok_or_else(|| {
                ManifestError::Parse(format!("`dependencies.{name}` must have a `version`"))
            })?;
            let version = version_value.as_str().ok_or_else(|| {
                ManifestError::Parse(format!("`dependencies.{name}.version` must be a string"))
            })?;
            if version.is_empty() {
                return Err(ManifestError::Parse(format!(
                    "`dependencies.{name}.version` must not be empty"
                )));
            }
            Constraint::parse(version).map_err(|error| {
                ManifestError::Parse(format!("`dependencies.{name}.version` {version}: {error}"))
            })?;
            let registry = match dep_object.get("registry") {
                Some(value) => {
                    let text = value.as_str().ok_or_else(|| {
                        ManifestError::Parse(format!(
                            "`dependencies.{name}.registry` must be a string"
                        ))
                    })?;
                    if text != "local" {
                        return Err(ManifestError::Parse(format!(
                            "unknown registry `{text}` in dependency `{name}`"
                        )));
                    }
                    text.to_owned()
                }
                None => "local".to_owned(),
            };
            dependencies.insert(
                name.clone(),
                Dependency::Registry {
                    registry,
                    version: version.to_owned(),
                },
            );
        }
    }
    Ok(dependencies)
}

impl Manifest {
    /// Parses a manifest from JSON text.
    ///
    /// Unknown top-level keys, wrong value shapes and non-string names are errors, not
    /// ignored: a typo in a manifest must not silently leave a variable public.
    ///
    /// # Errors
    ///
    /// Returns [`ManifestError::Parse`] when the text is not valid JSON or does not match
    /// the manifest shape.
    pub fn parse(text: &str) -> Result<Self, ManifestError> {
        let json: Json = serde_json::from_str(text)
            .map_err(|error| ManifestError::Parse(format!("not valid JSON: {error}")))?;
        let object = json
            .as_object()
            .ok_or_else(|| ManifestError::Parse("the manifest must be a JSON object".to_owned()))?;
        for key in object.keys() {
            if key != "private_variables" && key != "private_lists" && key != "dependencies" {
                return Err(ManifestError::Parse(format!(
                    "unknown manifest key `{key}`"
                )));
            }
        }

        let private_variables = parse_marks(object, "private_variables", "variable")?;
        let private_lists = parse_marks(object, "private_lists", "list")?;
        let dependencies = parse_dependencies(object)?;
        Ok(Self {
            private_variables,
            private_lists,
            dependencies,
        })
    }

    /// Reads and parses the manifest at `path`.
    ///
    /// # Errors
    ///
    /// Returns [`ManifestError::Read`] if the file cannot be read and
    /// [`ManifestError::Parse`] if it is not a valid manifest.
    pub fn load(path: &Path) -> Result<Self, ManifestError> {
        let text = fs::read_to_string(path).map_err(|error| ManifestError::Read {
            path: path.to_path_buf(),
            message: error.to_string(),
        })?;
        Self::parse(&text)
    }

    /// Reads `heddle.json` from `dir`, or returns an empty manifest when there is none.
    ///
    /// A present-but-unreadable or malformed manifest is an error rather than an empty
    /// manifest: silently falling back would change the optimizer's behaviour behind the
    /// user's back.
    ///
    /// # Errors
    ///
    /// Returns [`ManifestError::Read`] for an I/O error other than "not found", and
    /// [`ManifestError::Parse`] for a malformed manifest.
    pub fn discover(dir: &Path) -> Result<Self, ManifestError> {
        let path = dir.join(MANIFEST_FILE);
        match fs::read_to_string(&path) {
            Ok(text) => Self::parse(&text),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(ManifestError::Read {
                path,
                message: error.to_string(),
            }),
        }
    }

    /// Every `(target, variable)` pair the manifest marks private, in deterministic order.
    pub fn private_variables(&self) -> impl Iterator<Item = (&str, &str)> {
        self.private_variables.iter().flat_map(|(target, names)| {
            names
                .iter()
                .map(move |name| (target.as_str(), name.as_str()))
        })
    }

    /// Whether the manifest marks `variable` on `target` private.
    #[must_use]
    pub fn marks_private(&self, target: &str, variable: &str) -> bool {
        self.private_variables
            .get(target)
            .is_some_and(|names| names.contains(variable))
    }

    /// Every `(target, list)` pair the manifest marks private, in deterministic order.
    pub fn private_lists(&self) -> impl Iterator<Item = (&str, &str)> {
        self.private_lists.iter().flat_map(|(target, names)| {
            names
                .iter()
                .map(move |name| (target.as_str(), name.as_str()))
        })
    }

    /// Whether the manifest marks `list` on `target` private.
    #[must_use]
    pub fn marks_list_private(&self, target: &str, list: &str) -> bool {
        self.private_lists
            .get(target)
            .is_some_and(|names| names.contains(list))
    }

    /// Every dependency by name, in deterministic (name) order.
    #[must_use]
    pub fn dependencies(&self) -> &BTreeMap<String, Dependency> {
        &self.dependencies
    }

    /// Records (or replaces) a path dependency.
    pub fn set_dependency(&mut self, name: impl Into<String>, path: impl Into<PathBuf>) {
        self.dependencies
            .insert(name.into(), Dependency::Path(path.into()));
    }

    /// Records (or replaces) a registry dependency on the `local` registry.
    ///
    /// `version` is the raw constraint string; it is stored as given (the
    /// caller validates it, as [`Self::parse`] does — an unvalidated string
    /// fails later at resolution with the constraint parse error).
    pub fn set_registry_dependency(&mut self, name: impl Into<String>, version: impl Into<String>) {
        self.dependencies.insert(
            name.into(),
            Dependency::Registry {
                registry: "local".to_owned(),
                version: version.into(),
            },
        );
    }

    /// Whether the manifest marks nothing private and declares no dependency.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.private_variables.is_empty()
            && self.private_lists.is_empty()
            && self.dependencies.is_empty()
    }

    /// Serialises the manifest as pretty 2-space JSON with sorted keys and a
    /// trailing newline, so `heddle add` can rewrite `heddle.json`
    /// deterministically. Empty sections are omitted, so the empty manifest
    /// serialises as `"{}\n"`.
    ///
    /// `Manifest::parse(&manifest.to_json()) == manifest` for every manifest
    /// whose marks and dependency paths are non-empty (the only shape
    /// [`Self::parse`] produces).
    #[must_use]
    pub fn to_json(&self) -> String {
        fn marks_value(
            marks: &BTreeMap<String, BTreeSet<String>>,
        ) -> serde_json::Map<String, Json> {
            let mut object = serde_json::Map::new();
            for (target, names) in marks {
                if names.is_empty() {
                    continue;
                }
                let list: Vec<Json> = names
                    .iter()
                    .map(|name| Json::String(name.clone()))
                    .collect();
                object.insert(target.clone(), Json::Array(list));
            }
            object
        }

        let mut root = serde_json::Map::new();
        if !self.dependencies.is_empty() {
            let mut deps = serde_json::Map::new();
            for (name, dependency) in &self.dependencies {
                let mut dep_object = serde_json::Map::new();
                match dependency {
                    Dependency::Path(path) => {
                        dep_object.insert(
                            "path".to_owned(),
                            Json::String(path.to_string_lossy().into_owned()),
                        );
                    }
                    Dependency::Registry { registry, version } => {
                        // The `local` registry is the default and is omitted;
                        // any other registry name (only reachable via a
                        // hand-built manifest, since `parse` rejects it) is
                        // written so the JSON stays faithful.
                        if registry != "local" {
                            dep_object
                                .insert("registry".to_owned(), Json::String(registry.clone()));
                        }
                        dep_object.insert("version".to_owned(), Json::String(version.clone()));
                    }
                }
                deps.insert(name.clone(), Json::Object(dep_object));
            }
            root.insert("dependencies".to_owned(), Json::Object(deps));
        }
        let private_lists = marks_value(&self.private_lists);
        if !private_lists.is_empty() {
            root.insert("private_lists".to_owned(), Json::Object(private_lists));
        }
        let private_variables = marks_value(&self.private_variables);
        if !private_variables.is_empty() {
            root.insert(
                "private_variables".to_owned(),
                Json::Object(private_variables),
            );
        }
        // `serde_json::to_string_pretty` cannot fail for a `Value`; fall back
        // to the empty object rather than panic (AGENTS.md invariant 6).
        let pretty =
            serde_json::to_string_pretty(&Json::Object(root)).unwrap_or_else(|_| "{}".to_owned());
        format!("{pretty}\n")
    }
}

/// Why a manifest could not be read or parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestError {
    /// The file could not be read.
    Read {
        /// The manifest path that failed.
        path: PathBuf,
        /// The underlying I/O error.
        message: String,
    },
    /// The text is not a valid manifest.
    Parse(String),
}

impl fmt::Display for ManifestError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read { path, message } => write!(formatter, "{}: {message}", path.display()),
            Self::Parse(message) => write!(formatter, "invalid manifest: {message}"),
        }
    }
}

impl std::error::Error for ManifestError {}

#[cfg(test)]
mod tests {
    use super::{Dependency, MANIFEST_FILE, Manifest, ManifestError};
    use std::path::Path;

    #[test]
    fn a_manifest_parses_private_variables() {
        let manifest = Manifest::parse(
            r#"{"private_variables":{"Cat":["scratch","temp"],"Stage":["counter"]}}"#,
        )
        .expect("valid manifest");
        assert!(manifest.marks_private("Cat", "scratch"));
        assert!(manifest.marks_private("Cat", "temp"));
        assert!(manifest.marks_private("Stage", "counter"));
        assert!(!manifest.marks_private("Cat", "counter"));
        assert!(!manifest.marks_private("Dog", "scratch"));
        let pairs: Vec<(&str, &str)> = manifest.private_variables().collect();
        assert_eq!(
            pairs,
            vec![("Cat", "scratch"), ("Cat", "temp"), ("Stage", "counter")]
        );
    }

    #[test]
    fn a_manifest_parses_private_lists() {
        let manifest =
            Manifest::parse(r#"{"private_lists":{"Cat":["queue","temp"],"Stage":["scratch"]}}"#)
                .expect("valid manifest");
        assert!(manifest.marks_list_private("Cat", "queue"));
        assert!(manifest.marks_list_private("Cat", "temp"));
        assert!(manifest.marks_list_private("Stage", "scratch"));
        assert!(!manifest.marks_list_private("Cat", "scratch"));
        assert!(!manifest.marks_list_private("Dog", "queue"));
        assert!(!manifest.marks_private("Cat", "queue"));
        assert!(!manifest.is_empty());
        let pairs: Vec<(&str, &str)> = manifest.private_lists().collect();
        assert_eq!(
            pairs,
            vec![("Cat", "queue"), ("Cat", "temp"), ("Stage", "scratch")]
        );
    }

    #[test]
    fn an_empty_manifest_marks_nothing_private() {
        for text in [
            "{}",
            r#"{"private_variables":{}}"#,
            r#"{"private_lists":{}}"#,
        ] {
            let manifest = Manifest::parse(text).expect("valid manifest");
            assert!(manifest.is_empty());
            assert!(!manifest.marks_private("Cat", "scratch"));
            assert!(!manifest.marks_list_private("Cat", "queue"));
        }
    }

    #[test]
    fn malformed_manifests_are_rejected() {
        for text in [
            "not json",
            "[]",
            r#"{"unknown":true}"#,
            r#"{"private_variables":[]}"#,
            r#"{"private_variables":{"Cat":"scratch"}}"#,
            r#"{"private_variables":{"Cat":[1]}}"#,
            r#"{"private_lists":[]}"#,
            r#"{"private_lists":{"Cat":"queue"}}"#,
            r#"{"private_lists":{"Cat":[1]}}"#,
        ] {
            assert!(
                matches!(Manifest::parse(text), Err(ManifestError::Parse(_))),
                "`{text}` must be rejected"
            );
        }
    }

    #[test]
    fn a_manifest_parses_path_dependencies() {
        let manifest = Manifest::parse(
            r#"{"dependencies":{"vec":{"path":"../vec"},"lib":{"path":"libs/lib"}}}"#,
        )
        .expect("valid manifest");
        assert_eq!(manifest.dependencies().len(), 2);
        assert_eq!(
            manifest.dependencies()["vec"],
            Dependency::Path(std::path::PathBuf::from("../vec"))
        );
        assert_eq!(
            manifest.dependencies()["lib"].path(),
            Some(Path::new("libs/lib"))
        );
        assert!(!manifest.dependencies()["vec"].is_registry());
        assert!(!manifest.is_empty());
    }

    #[test]
    fn malformed_dependencies_are_rejected() {
        for text in [
            r#"{"dependencies":[]}"#,
            r#"{"dependencies":{"vec":"../vec"}}"#,
            r#"{"dependencies":{"vec":{"path":"../vec","extra":true}}}"#,
            r#"{"dependencies":{"vec":{"path":1}}}"#,
            r#"{"dependencies":{"vec":{"path":""}}}"#,
            r#"{"dependencies":{"vec":{}}}"#,
            r#"{"dependencies":{"vec":{"other":"../vec"}}}"#,
            r#"{"dependencies":{"vec":{"path":"../vec","version":"^1.0.0"}}}"#,
            r#"{"dependencies":{"vec":{"path":"../vec","registry":"local"}}}"#,
            r#"{"dependencies":{"vec":{"version":""}}}"#,
            r#"{"dependencies":{"vec":{"version":1}}}"#,
            r#"{"dependencies":{"vec":{"version":"*"}}}"#,
            r#"{"dependencies":{"vec":{"version":"^1.0.0 || ^2.0.0"}}}"#,
            r#"{"dependencies":{"vec":{"version":"^1.0.0","extra":true}}}"#,
            r#"{"dependencies":{"vec":{"registry":"local"}}}"#,
        ] {
            assert!(
                matches!(Manifest::parse(text), Err(ManifestError::Parse(_))),
                "`{text}` must be rejected"
            );
        }
    }

    #[test]
    fn a_manifest_round_trips_through_to_json() {
        let manifest = Manifest::parse(
            r#"{"private_variables":{"Cat":["scratch"],"Stage":["counter"]},"private_lists":{"Cat":["queue"]},"dependencies":{"vec":{"path":"../vec"}}}"#,
        )
        .expect("valid manifest");
        let reparsed = Manifest::parse(&manifest.to_json()).expect("to_json output parses");
        assert_eq!(reparsed, manifest);
    }

    #[test]
    fn the_empty_manifest_serialises_as_an_empty_object() {
        assert_eq!(Manifest::default().to_json(), "{}\n");
        let with_dep = Manifest::parse(r#"{"dependencies":{"vec":{"path":"../vec"}}}"#)
            .expect("valid manifest");
        assert_eq!(
            with_dep.to_json(),
            "{\n  \"dependencies\": {\n    \"vec\": {\n      \"path\": \"../vec\"\n    }\n  }\n}\n"
        );
    }

    #[test]
    fn set_dependency_replaces_and_appears_in_to_json() {
        let mut manifest = Manifest::default();
        manifest.set_dependency("vec", "../vec");
        manifest.set_dependency("vec", "libs/vec");
        assert_eq!(manifest.dependencies().len(), 1);
        assert_eq!(
            manifest.dependencies()["vec"].path(),
            Some(Path::new("libs/vec"))
        );
        let reparsed = Manifest::parse(&manifest.to_json()).expect("to_json output parses");
        assert_eq!(reparsed, manifest);
    }

    #[test]
    fn a_manifest_parses_registry_dependencies() {
        let manifest = Manifest::parse(
            r#"{"dependencies":{"math":{"version":"^0.2.1"},"vec":{"path":"../vec"},"old":{"version":"~1.2","registry":"local"}}}"#,
        )
        .expect("valid manifest");
        assert_eq!(
            manifest.dependencies()["math"],
            Dependency::Registry {
                registry: "local".to_owned(),
                version: "^0.2.1".to_owned(),
            }
        );
        assert!(manifest.dependencies()["math"].is_registry());
        assert_eq!(manifest.dependencies()["math"].path(), None);
        assert_eq!(
            manifest.dependencies()["old"],
            Dependency::Registry {
                registry: "local".to_owned(),
                version: "~1.2".to_owned(),
            }
        );
        assert!(!manifest.is_empty());
        // Round-trips, with the default `local` registry omitted.
        let reparsed = Manifest::parse(&manifest.to_json()).expect("to_json output parses");
        assert_eq!(reparsed, manifest);
        assert!(
            !manifest.to_json().contains("\"registry\""),
            "{}",
            manifest.to_json()
        );
    }

    #[test]
    fn an_unknown_registry_is_rejected_by_name() {
        let error = Manifest::parse(
            r#"{"dependencies":{"math":{"version":"^0.2.1","registry":"central"}}}"#,
        )
        .expect_err("unknown registry must fail");
        assert!(
            matches!(&error, ManifestError::Parse(message) if message.contains("unknown registry `central`")),
            "{error}"
        );
    }

    #[test]
    fn set_registry_dependency_replaces_and_appears_in_to_json() {
        let mut manifest = Manifest::default();
        manifest.set_dependency("math", "../math");
        manifest.set_registry_dependency("math", "^0.2");
        assert_eq!(
            manifest.dependencies()["math"],
            Dependency::Registry {
                registry: "local".to_owned(),
                version: "^0.2".to_owned(),
            }
        );
        assert_eq!(
            manifest.to_json(),
            "{\n  \"dependencies\": {\n    \"math\": {\n      \"version\": \"^0.2\"\n    }\n  }\n}\n"
        );
        let reparsed = Manifest::parse(&manifest.to_json()).expect("to_json output parses");
        assert_eq!(reparsed, manifest);
        // And a path dependency replaces a registry one again.
        manifest.set_dependency("math", "libs/math");
        assert!(matches!(
            manifest.dependencies()["math"],
            Dependency::Path(_)
        ));
    }

    #[test]
    fn discovering_a_directory_without_a_manifest_gives_the_default() {
        let dir = Path::new("this-directory-does-not-exist-for-heddle-pkg-tests");
        assert!(!dir.join(MANIFEST_FILE).exists());
        let manifest = Manifest::discover(dir).expect("missing manifest is not an error");
        assert!(manifest.is_empty());
    }
}
