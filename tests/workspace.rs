//! The Cargo workspace: its members, its lock, the standalone packages
//! beside it and what cargo-crap's published package holds. Every check is
//! a cargo call on the filesystem and reads no git metadata, because
//! cargo-mutants runs the tests in a scratch copy without `.git`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn cargo(
    dir: &Path,
    args: &[&str],
) -> String {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let output = Command::new(&cargo)
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap_or_else(|e| panic!("running {cargo} {args:?}: {e}"));
    assert!(
        output.status.success(),
        "{cargo} {args:?} in {} failed: {}\n{}",
        dir.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("utf-8 cargo output")
}

fn metadata(
    dir: &Path,
    extra: &[&str],
) -> Value {
    let mut args = vec!["metadata", "--no-deps", "--format-version", "1"];
    args.extend_from_slice(extra);
    serde_json::from_str(&cargo(dir, &args)).expect("cargo metadata prints JSON")
}

fn manifest(dir: &Path) -> toml::Table {
    let path = dir.join("Cargo.toml");
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("reading {}: {e}", path.display()))
        .parse()
        .unwrap_or_else(|e| panic!("{} is not TOML: {e}", path.display()))
}

fn package<'a>(
    metadata: &'a Value,
    name: &str,
) -> &'a Value {
    metadata["packages"]
        .as_array()
        .expect("packages array")
        .iter()
        .find(|p| p["name"] == name)
        .unwrap_or_else(|| panic!("no package {name} in cargo metadata"))
}

fn member_names(metadata: &Value) -> Vec<String> {
    let members = metadata["workspace_members"]
        .as_array()
        .expect("workspace_members array");
    let mut names: Vec<String> = metadata["packages"]
        .as_array()
        .expect("packages array")
        .iter()
        .filter(|p| members.contains(&p["id"]))
        .map(|p| p["name"].as_str().expect("package name").to_owned())
        .collect();
    names.sort();
    names
}

fn same_dir(
    a: &Path,
    b: &Path,
) -> bool {
    a.canonicalize().expect("canonical path") == b.canonicalize().expect("canonical path")
}

fn core_version() -> String {
    manifest(&root().join("crates/cargo-crap-core"))["package"]["version"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn check_binstall(
    pkg: &Value,
    prefix: &str,
) {
    let name = pkg["name"].as_str().unwrap();
    let base = format!("{{ repo }}/releases/download/{prefix}{{ version }}/{name}-{{ target }}");
    let config = &pkg["metadata"]["binstall"];
    assert_eq!(config["pkg-url"], format!("{base}.tar.gz"));
    assert_eq!(config["bin-dir"], format!("{name}{{ binary-ext }}"));
    assert_eq!(config["pkg-fmt"], "tgz");
    let windows = &config["overrides"]["x86_64-pc-windows-msvc"];
    assert_eq!(windows["pkg-url"], format!("{base}.zip"));
    assert_eq!(windows["pkg-fmt"], "zip");
}

#[test]
fn workspace_crates_carry_publishable_metadata_and_crapts_binstall_urls() {
    let meta = metadata(&root(), &["--locked"]);
    for name in ["cargo-crap-core", "crapts"] {
        let pkg = package(&meta, name);
        assert_eq!(pkg["publish"], Value::Null, "{name}");
        for field in ["description", "repository", "homepage", "license"] {
            assert!(
                pkg[field].as_str().is_some_and(|v| !v.is_empty()),
                "{name}.{field}"
            );
        }
        assert_eq!(pkg["documentation"], format!("https://docs.rs/{name}"));
        for field in ["keywords", "categories"] {
            assert!(!pkg[field].as_array().unwrap().is_empty(), "{name}.{field}");
        }
        assert!(
            root()
                .join("crates")
                .join(name)
                .join("CHANGELOG.md")
                .is_file()
        );
    }
    let core = package(&meta, "cargo-crap-core");
    assert!(
        core["dependencies"]
            .as_array()
            .unwrap()
            .iter()
            .all(|d| d["name"] != "cargo-crap-core")
    );
    check_binstall(package(&meta, "crapts"), "crapts-v");
}

#[test]
fn cargo_crap_keeps_its_recorded_reports_and_binstall_urls_unchanged() {
    check_binstall(
        package(&metadata(&root(), &["--locked"]), "cargo-crap"),
        "v",
    );
}

#[test]
fn unpacked_core_passes_its_library_tests_offline() {
    let scratch = tempfile::tempdir().unwrap();
    let target = scratch.path().join("target");
    let build = target.to_str().unwrap();
    cargo(
        &root(),
        &[
            "package",
            "--locked",
            "--offline",
            "-p",
            "cargo-crap-core",
            "--allow-dirty",
            "--target-dir",
            build,
        ],
    );
    let stem = format!("cargo-crap-core-{}", core_version());
    let archive = target.join("package").join(format!("{stem}.crate"));
    assert!(
        Command::new("tar")
            .arg("-xzf")
            .arg(archive)
            .current_dir(scratch.path())
            .status()
            .unwrap()
            .success()
    );
    cargo(
        &scratch.path().join(stem),
        &["test", "--lib", "--offline", "--target-dir", build],
    );
}

#[test]
fn the_workspace_has_cargo_crap_and_cargo_crap_core() {
    let metadata = metadata(&root(), &["--locked"]);

    assert_eq!(
        member_names(&metadata),
        ["cargo-crap", "cargo-crap-core", "crapts"]
    );

    let core = package(&metadata, "cargo-crap-core");
    assert_eq!(core["version"], core_version());
    assert_eq!(core["edition"], "2024");
    assert_eq!(core["rust_version"], "1.88");

    // And cargo-crap's version differs from the core's. The goldens record
    // the report version as a placeholder only when it equals cargo-crap's,
    // so they catch a report stamped by the core only while the two differ.
    let tool = package(&metadata, "cargo-crap");
    assert_ne!(tool["version"], core["version"]);

    let root_manifest = manifest(&root());
    let shared = root_manifest["workspace"]["package"]
        .as_table()
        .expect("[workspace.package]");
    assert!(
        !shared.contains_key("version"),
        "[workspace.package] declares a version"
    );

    let featured: Vec<&String> = root_manifest["workspace"]["dependencies"]
        .as_table()
        .expect("[workspace.dependencies]")
        .iter()
        .filter(|(_, spec)| spec.get("features").is_some())
        .map(|(name, _)| name)
        .collect();
    assert!(
        featured.is_empty(),
        "[workspace.dependencies] entries with features: {featured:?}"
    );
}

#[test]
fn add_the_analysis_library_and_its_pinned_dependencies() {
    let metadata = metadata(&root(), &["--locked"]);
    let analysis = package(&metadata, "crapts");
    assert_eq!(analysis["rust_version"], "1.98");
    let targets = analysis["targets"].as_array().expect("library targets");
    assert!(
        targets
            .iter()
            .any(|t| t["kind"] == serde_json::json!(["lib"]))
    );
    let binaries: Vec<_> = targets
        .iter()
        .filter(|t| t["kind"] == serde_json::json!(["bin"]))
        .collect();
    assert_eq!(binaries.len(), 1);
    assert_eq!(binaries[0]["name"], "crapts");
    assert!(
        Path::new(binaries[0]["src_path"].as_str().unwrap()).ends_with("crates/crapts/src/main.rs")
    );

    let shared = manifest(&root());
    let member = manifest(&root().join("crates/crapts"));
    let parser_pins = [
        "oxc_allocator",
        "oxc_ast",
        "oxc_ast_visit",
        "oxc_parser",
        "oxc_span",
        "oxc_str",
        "oxc_syntax",
    ];
    let dependencies = analysis["dependencies"]
        .as_array()
        .expect("Cargo dependencies");
    let declared: BTreeSet<_> = dependencies
        .iter()
        .filter(|dep| dep["kind"] != "dev")
        .map(|dep| {
            dep["rename"]
                .as_str()
                .or_else(|| dep["name"].as_str())
                .expect("dependency name")
        })
        .collect();
    let required_helpers = [
        "cargo-crap-core",
        "clap",
        "toml",
        "globset",
        "libc",
        "serde",
        "serde_json",
        "sha2",
    ];
    let expected: BTreeSet<_> = parser_pins.into_iter().chain(required_helpers).collect();
    assert_eq!(declared, expected, "direct dependencies of crapts");
    let json = dependencies
        .iter()
        .find(|dep| dep["name"] == "serde_json")
        .unwrap();
    assert_eq!(json["features"], serde_json::json!(["raw_value"]));
    let sha2 = &shared["workspace"]["dependencies"]["sha2"];
    assert_eq!(sha2["version"].as_str(), Some("=0.10.9"));
    assert_eq!(sha2["default-features"].as_bool(), Some(false));
    for name in parser_pins {
        assert_eq!(
            shared["workspace"]["dependencies"][name].as_str(),
            Some("=0.159.0"),
            "{name}"
        );
    }
    for name in expected
        .into_iter()
        .filter(|name| *name != "cargo-crap-core")
    {
        assert_eq!(
            if name == "libc" {
                &member["target"]["cfg(unix)"]["dependencies"]
            } else {
                &member["dependencies"]
            }[name]["workspace"]
                .as_bool(),
            Some(true),
            "{name}"
        );
    }
}

#[derive(serde::Deserialize)]
struct LockedPackage {
    name: String,
    version: String,
    source: Option<String>,
    #[serde(default)]
    dependencies: Vec<String>,
}

impl LockedPackage {
    fn id(&self) -> String {
        let name_version = format!("{} {}", self.name, self.version);
        match &self.source {
            Some(source) => format!("{name_version} ({source})"),
            None => name_version,
        }
    }
}

fn resolve_locked<'a>(
    packages: &'a [LockedPackage],
    reference: &str,
) -> &'a LockedPackage {
    // Cargo adds a version, then a parenthesized source, only as needed to identify a dependency.
    let mut parts = reference.splitn(3, ' ');
    let name = parts.next().expect("package name");
    let version = parts.next();
    let source = parts.next().map(|s| {
        s.strip_prefix('(')
            .and_then(|s| s.strip_suffix(')'))
            .expect("parenthesized package source")
    });
    let mut matches = packages.iter().filter(|p| {
        p.name == name
            && version.is_none_or(|v| p.version == v)
            && source.is_none_or(|s| p.source.as_deref() == Some(s))
    });
    let package = matches
        .next()
        .unwrap_or_else(|| panic!("unresolved lockfile dependency {reference}"));
    assert!(
        matches.next().is_none(),
        "ambiguous lockfile dependency {reference}"
    );
    package
}

#[test]
fn the_lock_retains_the_spec_45_ids_and_adds_only_the_crapts_closure() {
    #[derive(serde::Deserialize)]
    struct Lockfile {
        package: Vec<LockedPackage>,
    }

    // Releases can change the first-party package versions recorded in this fixture.
    let base: BTreeSet<_> = include_str!("fixtures/spec45-package-ids.txt")
        .lines()
        .filter(|line| {
            !line.starts_with('#')
                && !line.starts_with("cargo-crap-core ")
                && !line.starts_with("cargo-crap ")
        })
        .collect();
    let lock: Lockfile = toml::from_str(
        &std::fs::read_to_string(root().join("Cargo.lock")).expect("read Cargo.lock"),
    )
    .expect("parse Cargo.lock");
    let current: BTreeSet<_> = lock.package.iter().map(LockedPackage::id).collect();

    let mut closure = BTreeSet::new();
    let mut pending = vec!["crapts"];
    while let Some(edge) = pending.pop() {
        let package = resolve_locked(&lock.package, edge);
        if closure.insert(package.id()) {
            pending.extend(package.dependencies.iter().map(String::as_str));
        }
    }

    for id in &base {
        assert!(current.contains(*id), "missing Spec 45 package ID: {id}");
    }
    for id in &current {
        assert!(
            id == &format!("cargo-crap {}", env!("CARGO_PKG_VERSION"))
                || base.contains(id.as_str())
                || closure.contains(id),
            "added package outside the crapts closure: {id}"
        );
    }
}

#[test]
fn the_crapts_library_uses_the_version_of_core_pinned_by_the_workspace() {
    let resolved: Value = serde_json::from_str(&cargo(
        &root(),
        &[
            "metadata",
            "--all-features",
            "--format-version",
            "1",
            "--locked",
        ],
    ))
    .expect("cargo metadata prints JSON");
    let core = package(&resolved, "cargo-crap-core");
    assert_eq!(core["version"], core_version());
    assert_eq!(core["source"], Value::Null, "the core comes from a path");
    assert!(same_dir(
        Path::new(core["manifest_path"].as_str().expect("manifest path"))
            .parent()
            .expect("manifest directory"),
        &root().join("crates/cargo-crap-core")
    ));
    let nodes = resolved["resolve"]["nodes"]
        .as_array()
        .expect("resolve nodes");
    let node_for = |id: &Value| {
        nodes
            .iter()
            .find(|node| &node["id"] == id)
            .expect("package resolve node")
    };
    for consumer in ["cargo-crap", "crapts"] {
        let pkg = package(&resolved, consumer);
        let edges: Vec<_> = pkg["dependencies"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|dep| dep["name"] == "cargo-crap-core")
            .collect();
        assert_eq!(edges.len(), 1, "{consumer} edges: {edges:?}");
        assert_eq!(
            edges[0]["req"],
            format!("={}", core_version()),
            "{consumer}"
        );
        assert_eq!(edges[0]["kind"], Value::Null);
        assert_eq!(edges[0]["optional"], false);
        let resolved_edges: Vec<_> = node_for(&pkg["id"])["deps"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|dep| dep["pkg"] == core["id"])
            .collect();
        assert_eq!(resolved_edges.len(), 1, "{consumer}");
        assert_eq!(
            resolved_edges[0]["dep_kinds"],
            serde_json::json!([{ "kind": null, "target": null }])
        );
    }
    let json_features = node_for(&package(&resolved, "serde_json")["id"])["features"]
        .as_array()
        .unwrap();
    assert!(json_features.iter().any(|f| f == "raw_value"));
    assert!(json_features.iter().all(|f| f != "preserve_order"));
}

#[test]
fn both_front_ends_lock_the_same_local_core() {
    let lock: toml::Table = std::fs::read_to_string(root().join("Cargo.lock"))
        .expect("reading Cargo.lock")
        .parse()
        .expect("Cargo.lock is TOML");
    let packages = lock["package"].as_array().expect("package array");
    let named = |name: &str| -> Vec<&toml::Table> {
        packages
            .iter()
            .filter_map(toml::Value::as_table)
            .filter(|p| p["name"].as_str() == Some(name))
            .collect()
    };
    let locked_core = named("cargo-crap-core");
    assert_eq!(
        locked_core.len(),
        1,
        "cargo-crap-core entries in Cargo.lock"
    );
    assert_eq!(
        locked_core[0]["version"].as_str(),
        Some(core_version().as_str())
    );
    assert!(
        locked_core[0].get("source").is_none(),
        "{:?}",
        locked_core[0]
    );
    let core_dependencies = locked_core[0]
        .get("dependencies")
        .and_then(toml::Value::as_array)
        .expect("cargo-crap-core lists its dependencies in Cargo.lock");
    assert!(
        core_dependencies.iter().any(|d| d.as_str() == Some("lcov")),
        "{core_dependencies:?}"
    );

    let tool = named("cargo-crap");
    assert_eq!(tool.len(), 1, "cargo-crap entries in Cargo.lock");
    assert_eq!(tool[0]["version"].as_str(), Some(env!("CARGO_PKG_VERSION")));
    for name in ["cargo-crap", "crapts"] {
        let package = named(name);
        assert_eq!(package.len(), 1, "{name} entries in Cargo.lock");
        assert!(
            package[0]["dependencies"]
                .as_array()
                .expect("locked dependencies")
                .iter()
                .any(|d| d.as_str() == Some("cargo-crap-core")),
            "{name} does not lock cargo-crap-core"
        );
    }
}

/// Every file below `dir`, as its path relative to `dir` with `/` separators.
fn files_under(dir: &Path) -> Vec<String> {
    fn walk(
        base: &Path,
        dir: &Path,
        found: &mut Vec<String>,
    ) {
        let entries =
            std::fs::read_dir(dir).unwrap_or_else(|e| panic!("reading {}: {e}", dir.display()));
        for entry in entries {
            let path = entry.expect("directory entry").path();
            if path.is_dir() {
                walk(base, &path, found);
            } else {
                let relative = path.strip_prefix(base).expect("under the base");
                found.push(relative.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    let mut found = Vec::new();
    walk(dir, dir, &mut found);
    found.sort();
    found
}

fn package_identity_reads(src: &Path) -> Vec<String> {
    files_under(src)
        .into_iter()
        .filter(|file| {
            std::fs::read_to_string(src.join(file))
                .unwrap_or_else(|e| panic!("reading {file}: {e}"))
                .contains("CARGO_PKG_")
        })
        .map(|file| format!("{file}: CARGO_PKG_"))
        .collect()
}

#[test]
fn core_source_cannot_read_cargo_s_package_identity() {
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src");
    std::fs::create_dir_all(src.join("report")).expect("fixture directories");
    std::fs::write(src.join("lib.rs"), "pub mod report;\n").expect("fixture lib.rs");
    std::fs::write(
        src.join("report/json.rs"),
        "pub const VERSION: &str = env!(\"CARGO_PKG_VERSION\");\n",
    )
    .expect("fixture json.rs");

    assert_eq!(package_identity_reads(&src), ["report/json.rs: CARGO_PKG_"]);

    assert_eq!(
        package_identity_reads(&root().join("crates/cargo-crap-core/src")),
        Vec::<String>::new()
    );
}

#[test]
fn the_example_packages_resolve_on_their_own() {
    for example in ["examples/hero-shop", "examples/triage-demo"] {
        let dir = root().join(example);
        assert!(
            !manifest(&dir).contains_key("workspace"),
            "{example} declares a workspace"
        );

        let root_dir = metadata(&dir, &[])["workspace_root"]
            .as_str()
            .expect("workspace_root")
            .to_owned();
        assert!(
            same_dir(Path::new(&root_dir), &dir),
            "{example} resolves into the workspace at {root_dir}"
        );
    }
}

#[test]
fn cargo_crap_s_published_package_holds_no_core_and_no_gate_script() {
    let listing = cargo(
        &root(),
        &["package", "--list", "-p", "cargo-crap", "--allow-dirty"],
    );
    let paths: Vec<String> = listing.lines().map(|l| l.replace('\\', "/")).collect();

    for expected in ["Cargo.toml", "src/main.rs", "src/lib.rs"] {
        assert!(
            paths.iter().any(|p| p == expected),
            "{expected} not packaged"
        );
    }

    let leaked: Vec<&String> = paths
        .iter()
        .filter(|p| {
            p.starts_with("crates/")
                || p.starts_with("actions/")
                || p.starts_with("scripts/action/crapts/")
                || p.starts_with("scripts/gates/")
                || p.starts_with("scripts/release/")
                || p.starts_with("scripts/corpus/")
                || *p == "scripts/action/test.sh"
                || p.starts_with("npm/")
        })
        .collect();
    assert!(leaked.is_empty(), "packaged: {leaked:?}");
}

#[test]
fn every_packaged_shell_script_ships_the_siblings_it_sources() {
    let listing = cargo(
        &root(),
        &["package", "--list", "-p", "cargo-crap", "--allow-dirty"],
    );
    let paths: BTreeSet<String> = listing.lines().map(|l| l.replace('\\', "/")).collect();
    let mut missing = Vec::new();
    for script in paths
        .iter()
        .filter(|p| Path::new(p).extension().is_some_and(|ext| ext == "sh"))
    {
        let text = std::fs::read_to_string(root().join(script))
            .unwrap_or_else(|e| panic!("reading {script}: {e}"));
        let dir = script.rsplit_once('/').map_or("", |(dir, _)| dir);
        for line in text.lines() {
            let Some(target) = line.trim_start().strip_prefix("source ") else {
                continue;
            };
            let name = target.trim().trim_matches('"').rsplit('/').next();
            let sibling = format!("{dir}/{}", name.unwrap_or_default());
            if !paths.contains(&sibling) {
                missing.push(format!("{script} sources {sibling}"));
            }
        }
    }
    assert!(missing.is_empty(), "not packaged: {missing:?}");
}

#[test]
fn mutants_of_the_core_run_the_whole_workspace_s_tests() {
    let path = root().join(".cargo/mutants.toml");
    let config: toml::Table = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("reading {}: {e}", path.display()))
        .parse()
        .expect(".cargo/mutants.toml is TOML");
    assert_eq!(
        config.get("test_workspace"),
        Some(&toml::Value::Boolean(true))
    );
}

#[test]
fn parser_dependencies_are_isolated_in_every_workspace_member() {
    for (name, required, forbidden) in [
        (
            "cargo-crap-core",
            &["lcov ", "comfy-table "][..],
            &["oxc_", "syn "][..],
        ),
        ("cargo-crap", &["syn ", "cargo-crap-core "], &["oxc_"]),
        (
            "crapts",
            &["oxc_parser ", "cargo-crap-core "],
            &["syn ", "cargo-crap "],
        ),
    ] {
        let tree = cargo(
            &root(),
            &[
                "tree",
                "-p",
                name,
                "--all-features",
                "--target",
                "all",
                "-e",
                "normal,build,no-proc-macro",
                "--prefix",
                "none",
                "--locked",
            ],
        );
        assert!(
            tree.lines()
                .next()
                .is_some_and(|line| line.starts_with(&format!("{name} "))),
            "{tree}"
        );
        for prefix in required {
            assert!(
                tree.lines().any(|line| line.starts_with(prefix)),
                "{name} missing {prefix}"
            );
        }
        for prefix in forbidden {
            assert!(
                tree.lines().all(|line| !line.starts_with(prefix)),
                "{name} links {prefix}"
            );
        }
    }
}

/// Every recorded seed file, by the package directory that replays it and
/// its path in that package. A new seed file joins this list in the change
/// that records it, and every workspace member has an entry.
const SEEDS: &[(&str, &[&str])] = &[
    (
        "",
        &[
            "proptest-regressions/complexity.txt",
            "proptest-regressions/duplicates/fingerprint.txt",
            "proptest-regressions/duplicates/normalize.txt",
            "proptest-regressions/signals/compute.txt",
            "tests/acceptance.proptest-regressions",
            "tests/golden/encode.proptest-regressions",
            "tests/golden/gates.proptest-regressions",
        ],
    ),
    (
        "crates/cargo-crap-core",
        &[
            "proptest-regressions/delta.txt",
            "proptest-regressions/duplicates/compare.txt",
            "proptest-regressions/duplicates/group.txt",
            "proptest-regressions/duplicates/novelty.txt",
            "proptest-regressions/duplicates/triage/budget.txt",
            "proptest-regressions/duplicates/triage/cache.txt",
            "proptest-regressions/report/duplicates.txt",
            "proptest-regressions/report/human.txt",
            "proptest-regressions/report/pr_comment.txt",
            "proptest-regressions/report/types.txt",
        ],
    ),
    ("crates/crapts", &["proptest-regressions/names.txt"]),
];

/// Proptest's persistence name. Under a package root, or under `tests/`
/// for a directory test target (`tests/<name>/main.rs`), it names the
/// directory that mirrors the sources below the nearest `main.rs` or `lib.rs`.
/// Beside a source file with neither above it, as an ordinary integration test
/// has, it is the seed file's extension.
const PERSISTENCE: &str = "proptest-regressions";

/// The seed files under `dir` that `keep` accepts, relative to `dir`.
/// Symlinks are not followed, proptest never writes through one, and a
/// directory holding its own `Cargo.toml` is a separate package whose seeds
/// are not this one's.
fn seed_files(
    dir: &Path,
    keep: fn(&Path) -> bool,
) -> Vec<String> {
    fn walk(
        base: &Path,
        dir: &Path,
        keep: fn(&Path) -> bool,
        found: &mut Vec<String>,
    ) {
        let entries =
            std::fs::read_dir(dir).unwrap_or_else(|e| panic!("reading {}: {e}", dir.display()));
        for entry in entries {
            let entry = entry.expect("directory entry");
            let kind = entry.file_type().expect("file type");
            let path = entry.path();
            let relative = path.strip_prefix(base).expect("under the base");
            if kind.is_dir() && !path.join("Cargo.toml").exists() {
                walk(base, &path, keep, found);
            } else if kind.is_file() && keep(relative) {
                found.push(relative.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    let mut found = Vec::new();
    if std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir()) {
        walk(dir, dir, keep, &mut found);
    }
    found
}

fn has_seed_extension(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension == PERSISTENCE)
}

/// The seed files recorded in the package rooted at `package`.
fn recorded_seeds(package: &Path) -> BTreeSet<String> {
    let units = seed_files(&package.join(PERSISTENCE), |_| true)
        .into_iter()
        .map(|seed| format!("{PERSISTENCE}/{seed}"));
    let integration = seed_files(&package.join("tests"), |seed| {
        seed.starts_with(PERSISTENCE) || has_seed_extension(seed)
    })
    .into_iter()
    .map(|seed| format!("tests/{seed}"));
    units.chain(integration).collect()
}

fn names_test(path: &syn::Path) -> bool {
    path.segments
        .last()
        .is_some_and(|segment| segment.ident == "test")
}

/// Whether the body of a `proptest!` invocation declares a function with a
/// test attribute. Without one the macro defines a plain function and
/// registers no test.
fn holds_test_function(tokens: proc_macro2::TokenStream) -> bool {
    use proc_macro2::{Delimiter, TokenTree};
    let mut tokens = tokens.into_iter().peekable();
    let mut tested = false;
    while let Some(token) = tokens.next() {
        match token {
            TokenTree::Punct(punct) if punct.as_char() == '#' => {
                if let Some(TokenTree::Group(attribute)) = tokens.peek()
                    && attribute.delimiter() == Delimiter::Bracket
                {
                    tested |= syn::parse2::<syn::Meta>(attribute.stream())
                        .is_ok_and(|meta| names_test(meta.path()));
                    tokens.next();
                }
            },
            TokenTree::Ident(ident) if ident == "fn" && tested => return true,
            TokenTree::Group(body) if body.delimiter() == Delimiter::Brace => tested = false,
            _ => {},
        }
    }
    false
}

/// Whether a `proptest!` invocation is the closure form, `|(x in s)| body`
/// with an optional leading config and `move`, which runs where it stands.
fn is_closure_form(tokens: proc_macro2::TokenStream) -> bool {
    use proc_macro2::{Delimiter, TokenTree};
    let tokens: Vec<TokenTree> = tokens.into_iter().collect();
    let bar = |token: &TokenTree| matches!(token, TokenTree::Punct(p) if p.as_char() == '|');
    tokens.windows(3).any(|window| {
        bar(&window[0])
            && matches!(&window[1], TokenTree::Group(g) if g.delimiter() == Delimiter::Parenthesis)
            && bar(&window[2])
    })
}

/// Whether `source` registers a property test: a `proptest!` invocation,
/// under any path, declaring a test function, or the closure form inside a
/// test function. A comment naming the macro, an empty invocation, a
/// function without a test attribute and a closure outside a test replay
/// nothing on their own.
fn declares_property(source: &str) -> bool {
    #[derive(Default)]
    struct Finder {
        in_test: bool,
        found: bool,
    }
    impl<'ast> syn::visit::Visit<'ast> for Finder {
        fn visit_item_fn(
            &mut self,
            item: &'ast syn::ItemFn,
        ) {
            let outer = self.in_test;
            self.in_test = item.attrs.iter().any(|attr| names_test(attr.path()));
            syn::visit::visit_item_fn(self, item);
            self.in_test = outer;
        }

        fn visit_macro(
            &mut self,
            mac: &'ast syn::Macro,
        ) {
            let named = mac
                .path
                .segments
                .last()
                .is_some_and(|segment| segment.ident == "proptest");
            self.found |= named
                && (holds_test_function(mac.tokens.clone())
                    || (self.in_test && is_closure_form(mac.tokens.clone())));
        }
    }
    syn::parse_file(source).is_ok_and(|file| {
        let mut finder = Finder::default();
        syn::visit::Visit::visit_file(&mut finder, &file);
        finder.found
    })
}

/// `path` below the directory `dir`, as a string relative to `dir`.
fn below<'a>(
    path: &'a str,
    dir: &str,
) -> Option<&'a str> {
    path.strip_prefix(dir)?.strip_prefix('/')
}

/// The directory test targets under `tests`: subdirectories holding a
/// `main.rs`, as Cargo discovers them.
fn directory_targets(tests: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(tests).map_or_else(
        |_| Vec::new(),
        |entries| {
            entries
                .map(|entry| entry.expect("directory entry").path())
                .filter(|target| target.join("main.rs").is_file())
                .collect()
        },
    )
}

/// The file whose properties replay `seed` in the package rooted at
/// `package`, when that file declares any. A seed under
/// `tests/proptest-regressions/` carries no target name, so any directory
/// target with a matching module may own it.
fn seed_owner(
    package: &Path,
    seed: &str,
) -> Option<PathBuf> {
    let candidates = if let Some(unit) = below(seed, PERSISTENCE) {
        vec![package.join("src").join(unit)]
    } else if let Some(module) = below(seed, "tests").and_then(|rest| below(rest, PERSISTENCE)) {
        directory_targets(&package.join("tests"))
            .into_iter()
            .map(|target| target.join(module))
            .collect()
    } else if below(seed, "tests").is_some() && has_seed_extension(Path::new(seed)) {
        vec![package.join(seed)]
    } else {
        Vec::new()
    };
    candidates
        .into_iter()
        .map(|candidate| candidate.with_extension("rs"))
        .find(|owner| std::fs::read_to_string(owner).is_ok_and(|source| declares_property(&source)))
}

#[derive(Debug, PartialEq, Eq)]
enum SeedProblem {
    Unlisted(String),
    NotRecorded(String),
    NoProperty(String),
}

impl std::fmt::Display for SeedProblem {
    fn fmt(
        &self,
        f: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        match self {
            Self::Unlisted(seed) => write!(f, "{seed} is recorded but not listed"),
            Self::NotRecorded(seed) => write!(f, "{seed} is listed but not recorded"),
            Self::NoProperty(seed) => write!(f, "no property replays {seed}"),
        }
    }
}

/// What is wrong with the seed files of the package rooted at `package`,
/// given the seeds `listed` for it.
fn seed_problems(
    package: &Path,
    listed: &[&str],
) -> Vec<SeedProblem> {
    let recorded = recorded_seeds(package);
    let listed: BTreeSet<String> = listed.iter().map(|&seed| seed.to_owned()).collect();
    let unlisted = recorded
        .difference(&listed)
        .map(|seed| SeedProblem::Unlisted(seed.clone()));
    let not_recorded = listed
        .difference(&recorded)
        .map(|seed| SeedProblem::NotRecorded(seed.clone()));
    let orphaned = listed
        .iter()
        .filter(|seed| seed_owner(package, seed).is_none())
        .map(|seed| SeedProblem::NoProperty(seed.clone()));
    unlisted.chain(not_recorded).chain(orphaned).collect()
}

#[test]
fn recorded_property_test_seeds_follow_the_tests_that_replay_them() {
    let metadata = metadata(&root(), &[]);
    let members = metadata["workspace_members"]
        .as_array()
        .expect("workspace_members array");
    let member_dirs: BTreeSet<PathBuf> = metadata["packages"]
        .as_array()
        .expect("packages array")
        .iter()
        .filter(|p| members.contains(&p["id"]))
        .map(|p| {
            Path::new(p["manifest_path"].as_str().expect("manifest path"))
                .parent()
                .expect("package directory")
                .canonicalize()
                .expect("package directory exists")
        })
        .collect();
    let listed_dirs: BTreeSet<PathBuf> = SEEDS
        .iter()
        .map(|(dir, _)| root().join(dir).canonicalize().expect("listed package"))
        .collect();
    assert_eq!(listed_dirs, member_dirs, "SEEDS names every member");
    assert_eq!(listed_dirs.len(), SEEDS.len(), "SEEDS names a member twice");

    for (dir, seeds) in SEEDS {
        assert!(
            seeds.windows(2).all(|pair| pair[0] < pair[1]),
            "the seeds listed for {dir:?} are not sorted and distinct"
        );
        let package = root().join(dir);
        let problems: Vec<String> = seed_problems(&package, seeds)
            .iter()
            .map(ToString::to_string)
            .collect();
        assert!(
            problems.is_empty(),
            "the seed files of {}: {problems:#?}",
            package.display()
        );
    }
}

const PROPERTY: &str = "proptest! {\n    #[test]\n    fn holds(x in 0..1u8) {}\n}\n";
const SEED: &str = "cc 00 # shrinks to x = 0\n";

fn package_with(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("temporary package");
    for (path, contents) in files {
        let path = dir.path().join(path);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("parent directory");
        std::fs::write(&path, contents).expect("package file");
    }
    dir
}

fn no_property(seed: &str) -> Vec<SeedProblem> {
    vec![SeedProblem::NoProperty(seed.to_owned())]
}

#[test]
fn a_seed_beside_an_integration_property_is_accepted() {
    let package = package_with(&[
        ("src/lib.rs", PROPERTY),
        ("proptest-regressions/lib.txt", SEED),
        ("tests/cli.rs", PROPERTY),
        ("tests/cli.proptest-regressions", SEED),
        ("tests/golden/encode.rs", PROPERTY),
        ("tests/golden/encode.proptest-regressions", SEED),
        ("tests/fixtures/sample/src/main.rs", "fn main() {}\n"),
    ]);
    assert_eq!(
        seed_problems(
            package.path(),
            &[
                "proptest-regressions/lib.txt",
                "tests/cli.proptest-regressions",
                "tests/golden/encode.proptest-regressions",
            ],
        ),
        []
    );
}

#[test]
fn an_unlisted_integration_seed_is_rejected() {
    let package = package_with(&[
        ("tests/cli.rs", PROPERTY),
        ("tests/cli.proptest-regressions", SEED),
    ]);
    assert_eq!(
        seed_problems(package.path(), &[]),
        [SeedProblem::Unlisted(
            "tests/cli.proptest-regressions".to_owned()
        )]
    );
}

#[test]
fn a_listed_seed_that_was_deleted_is_rejected() {
    let package = package_with(&[("tests/cli.rs", PROPERTY)]);
    assert_eq!(
        seed_problems(package.path(), &["tests/cli.proptest-regressions"]),
        [SeedProblem::NotRecorded(
            "tests/cli.proptest-regressions".to_owned()
        )]
    );
}

#[test]
fn an_integration_seed_without_its_test_file_is_rejected() {
    let package = package_with(&[("tests/gone.proptest-regressions", SEED)]);
    assert_eq!(
        seed_problems(package.path(), &["tests/gone.proptest-regressions"]),
        no_property("tests/gone.proptest-regressions")
    );
}

#[test]
fn an_integration_seed_whose_test_has_no_property_is_rejected() {
    let package = package_with(&[
        ("tests/cli.rs", "#[test]\nfn plain() {}\n"),
        ("tests/cli.proptest-regressions", SEED),
    ]);
    assert_eq!(
        seed_problems(package.path(), &["tests/cli.proptest-regressions"]),
        no_property("tests/cli.proptest-regressions")
    );
}

#[test]
fn a_unit_seed_without_its_module_is_rejected() {
    let package = package_with(&[("proptest-regressions/gone.txt", SEED)]);
    assert_eq!(
        seed_problems(package.path(), &["proptest-regressions/gone.txt"]),
        no_property("proptest-regressions/gone.txt")
    );
}

#[test]
fn a_property_is_a_proptest_invocation_holding_a_test_function() {
    for (shape, source) in [
        ("the bare macro", PROPERTY),
        (
            "a spaced macro name",
            "proptest ! {\n    #[test]\n    fn holds(x in 0..1u8) {}\n}\n",
        ),
        (
            "a qualified macro path",
            "mod tests {\n    proptest::proptest! {\n        #[test]\n        fn holds(x in 0..1u8) {}\n    }\n}\n",
        ),
        (
            "a config and attributes before the test attribute",
            "proptest! {\n    #![proptest_config(ProptestConfig::with_cases(1))]\n    #[ignore]\n    #[test]\n    fn holds(x in 0..1u8) {}\n}\n",
        ),
        (
            "a later function with the test attribute",
            "proptest! {\n    fn helper(x in 0..1u8) {}\n    #[test]\n    fn holds(x in 0..1u8) {}\n}\n",
        ),
        (
            "the closure form in a test",
            "#[test]\nfn holds() {\n    proptest!(|(x in 0..1u8)| { let _ = x; });\n}\n",
        ),
        (
            "the configured move closure form in a test",
            "#[test]\nfn holds() {\n    proptest!(ProptestConfig::with_cases(1), move |(x in 0..1u8)| {});\n}\n",
        ),
    ] {
        assert!(declares_property(source), "{shape}");
    }
    for (shape, source) in [
        (
            "a comment naming the macro",
            "// proptest! { fn holds(x in 0..1u8) {} }\n#[test]\nfn plain() {}\n",
        ),
        ("an empty invocation", "proptest! {}\n"),
        (
            "another macro holding a function",
            "prop_compose! {\n    fn pair()(x in 0..1u8) -> u8 { x }\n}\n",
        ),
        ("a file that does not parse", "proptest! { fn holds( }\n"),
        (
            "a function without a test attribute",
            "proptest! {\n    fn holds(x in 0..1u8) {}\n}\n",
        ),
        (
            "a cfg(test) attribute after a test outside the macro",
            "#[test]\nfn plain() {}\nproptest! {\n    #[cfg(test)]\n    fn holds(x in 0..1u8) {}\n}\n",
        ),
        (
            "the closure form outside a test",
            "fn helper() {\n    proptest!(|(x in 0..1u8)| {});\n}\n",
        ),
        (
            "the closure form in a function nested in a test",
            "#[test]\nfn plain() {\n    fn helper() {\n        proptest!(|(x in 0..1u8)| {});\n    }\n}\n",
        ),
    ] {
        assert!(!declares_property(source), "{shape}");
    }
}

#[cfg(unix)]
#[test]
fn a_seed_behind_a_symlinked_directory_is_not_recorded() {
    let elsewhere = package_with(&[("cli.proptest-regressions", SEED)]);
    let package = package_with(&[("tests/cli.rs", PROPERTY)]);
    std::os::unix::fs::symlink(elsewhere.path(), package.path().join("tests/linked"))
        .expect("symlinked directory");
    assert_eq!(recorded_seeds(package.path()), BTreeSet::new());

    let linked_root = package_with(&[]);
    std::os::unix::fs::symlink(elsewhere.path(), linked_root.path().join("tests"))
        .expect("symlinked tests directory");
    assert_eq!(recorded_seeds(linked_root.path()), BTreeSet::new());
}

#[test]
fn a_seed_of_a_nested_package_under_tests_is_not_recorded() {
    let package = package_with(&[
        ("tests/cli.rs", PROPERTY),
        ("tests/fixtures/crate/Cargo.toml", "[package]\n"),
        ("tests/fixtures/crate/tests/cli.rs", PROPERTY),
        ("tests/fixtures/crate/tests/cli.proptest-regressions", SEED),
        ("tests/fixtures/crate/tests/suite/main.rs", PROPERTY),
        (
            "tests/fixtures/crate/tests/proptest-regressions/main.txt",
            SEED,
        ),
    ]);
    assert_eq!(recorded_seeds(package.path()), BTreeSet::new());
}

#[test]
fn a_seed_of_a_directory_integration_target_is_accepted() {
    let package = package_with(&[
        ("tests/suite/main.rs", PROPERTY),
        ("tests/proptest-regressions/main.txt", SEED),
        ("tests/suite/props/laws.rs", PROPERTY),
        ("tests/proptest-regressions/props/laws.txt", SEED),
    ]);
    assert_eq!(
        seed_problems(
            package.path(),
            &[
                "tests/proptest-regressions/main.txt",
                "tests/proptest-regressions/props/laws.txt",
            ],
        ),
        []
    );
    assert_eq!(
        seed_problems(package.path(), &["tests/proptest-regressions/main.txt"]),
        [SeedProblem::Unlisted(
            "tests/proptest-regressions/props/laws.txt".to_owned()
        )]
    );
}

#[test]
fn a_directory_target_seed_without_its_module_is_rejected() {
    let package = package_with(&[
        ("tests/golden/encode.rs", PROPERTY),
        ("tests/suite/main.rs", "#[test]\nfn plain() {}\n"),
        ("tests/proptest-regressions/main.txt", SEED),
        ("tests/proptest-regressions/encode.txt", SEED),
    ]);
    let seeds = [
        "tests/proptest-regressions/encode.txt",
        "tests/proptest-regressions/main.txt",
    ];
    assert_eq!(
        seed_problems(package.path(), &seeds),
        [
            SeedProblem::NoProperty(seeds[0].to_owned()),
            SeedProblem::NoProperty(seeds[1].to_owned()),
        ]
    );
}

#[test]
fn crapts_s_published_package_holds_no_integration_test_seed() {
    let exclude = manifest(&root().join("crates/crapts"))["package"]["exclude"].clone();
    let probe = package_with(&[
        ("src/lib.rs", ""),
        ("tests/cli.proptest-regressions", SEED),
        ("tests/golden/encode.proptest-regressions", SEED),
        ("tests/proptest-regressions/main.txt", SEED),
        ("tests/fixtures/kept.json", "{}\n"),
    ]);
    let exclude = serde_json::to_string(
        &exclude
            .as_array()
            .expect("crapts lists its exclusions")
            .iter()
            .map(|glob| glob.as_str().expect("an exclusion glob"))
            .collect::<Vec<_>>(),
    )
    .expect("exclusions as a TOML array");
    std::fs::write(
        probe.path().join("Cargo.toml"),
        format!(
            "[package]\nname = \"probe\"\nversion = \"0.0.0\"\nedition = \"2021\"\nexclude = {exclude}\n\n[workspace]\n"
        ),
    )
    .expect("writing the probe manifest");

    let listing = cargo(probe.path(), &["package", "--list", "--allow-dirty"]);
    let paths: Vec<String> = listing.lines().map(|l| l.replace('\\', "/")).collect();
    assert!(
        paths.iter().any(|p| p == "tests/fixtures/kept.json"),
        "the probe packages nothing under tests/: {paths:?}"
    );
    let seeds: Vec<&String> = paths
        .iter()
        .filter(|p| p.ends_with(".proptest-regressions") || p.contains("proptest-regressions/"))
        .collect();
    assert!(seeds.is_empty(), "packaged: {seeds:?}");
}

#[test]
fn wrapper_version_stays_synchronized_with_crates_crapts() {
    let wrapper: Value =
        serde_json::from_slice(&std::fs::read(root().join("npm/crapts/package.json")).unwrap())
            .unwrap();
    let member = manifest(&root().join("crates/crapts"));
    let version = member["package"]["version"].as_str().unwrap();
    assert_eq!(wrapper["version"], version);
    let action = std::fs::read_to_string(root().join("actions/crapts/action.yml")).unwrap();
    let pin = action
        .lines()
        .skip_while(|line| *line != "inputs:")
        .skip(1)
        .take_while(|line| line.is_empty() || line.starts_with(' '))
        .skip_while(|line| *line != "  version:")
        .skip(1)
        .take_while(|line| line.starts_with("    "))
        .find_map(|line| line.strip_prefix("    default: "))
        .expect("actions/crapts/action.yml lacks inputs.version.default")
        .trim_matches(['\'', '"']);
    assert_eq!(
        pin, version,
        "actions/crapts/action.yml version pin mismatch"
    );
    let deps = wrapper["optionalDependencies"].as_object().unwrap();
    assert_eq!(deps.len(), 6);
    for suffix in [
        "darwin-arm64",
        "darwin-x64",
        "linux-x64-gnu",
        "linux-arm64-gnu",
        "linux-x64-musl",
        "win32-x64-msvc",
    ] {
        assert_eq!(deps[&format!("@minikin_/crapts-{suffix}")], version);
    }
    for script in ["preinstall", "install", "postinstall", "prepare"] {
        assert!(wrapper["scripts"].get(script).is_none());
    }
}
