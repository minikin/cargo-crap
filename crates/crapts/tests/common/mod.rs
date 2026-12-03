#![allow(
    dead_code,
    reason = "each test crate that includes this module uses a different subset"
)]

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::LazyLock;

const PUBLISHED: &str = "https://raw.githubusercontent.com/minikin/cargo-crap/main/schemas/";

fn repository_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Serves published schema URLs from this checkout, so a test needs no
/// network and checks the schemas being changed rather than those on main.
struct LocalSchemas;

impl jsonschema::Retrieve for LocalSchemas {
    fn retrieve(
        &self,
        uri: &jsonschema::Uri<String>,
    ) -> Result<serde_json::Value, Box<dyn std::error::Error + Send + Sync>> {
        let file = uri
            .as_str()
            .strip_prefix(PUBLISHED)
            .ok_or_else(|| format!("not a published schema: {}", uri.as_str()))?;
        let path = repository_root().join("schemas").join(file);
        Ok(serde_json::from_str(&std::fs::read_to_string(path)?)?)
    }
}

pub fn compile(path: &str) -> jsonschema::Validator {
    let raw = std::fs::read_to_string(repository_root().join(path))
        .unwrap_or_else(|e| panic!("read {path}: {e}"));
    let value: serde_json::Value = serde_json::from_str(&raw).expect("schema must be valid JSON");
    jsonschema::options()
        .with_retriever(LocalSchemas)
        .build(&value)
        .unwrap_or_else(|e| panic!("{path} must compile: {e}"))
}

pub const GIT_ENVIRONMENT_OVERRIDES: [&str; 24] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_REFERENCE_BACKEND",
    "GIT_CONFIG",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_PARAMETERS",
    "GIT_ATTR_SOURCE",
    "GIT_DEFAULT_HASH",
    "GIT_DEFAULT_REF_FORMAT",
    "GIT_NAMESPACE",
    "GIT_LITERAL_PATHSPECS",
    "GIT_GLOB_PATHSPECS",
    "GIT_NOGLOB_PATHSPECS",
    "GIT_ICASE_PATHSPECS",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_INDEX_VERSION",
    "GIT_EXTERNAL_DIFF",
    "GIT_CEILING_DIRECTORIES",
    "GIT_SHALLOW_FILE",
    "GIT_GRAFT_FILE",
];

// An empty directory rather than an empty `GIT_TEMPLATE_DIR`: Windows
// does not reliably keep an empty environment variable.
static GIT_TEMPLATE: LazyLock<PathBuf> = LazyLock::new(|| {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join("git-isolation-template");
    std::fs::create_dir_all(&path).unwrap_or_else(|e| panic!("create {}: {e}", path.display()));
    path
});

/// Makes a fixture's `git` read no user, system, template or inherited
/// config, no system or user attributes and no user excludes file, and drops
/// inherited repository, attribute-source, new-repository, namespace,
/// pathspec, replace-object, index-version, external-diff, ceiling, shallow and graft
/// overrides, so a signing key, hook, ignore pattern, `GIT_DIR` or default
/// hash on the machine cannot change or fail a command in a throwaway
/// repository.
pub fn isolate_git(command: &mut Command) -> &mut Command {
    let scratch = Path::new(env!("CARGO_TARGET_TMPDIR"));
    // Never created: Git reads a missing file as empty, and a stray
    // `git config --global` fails instead of writing config the next
    // fixture would read.
    let absent = scratch.join("git-isolation-absent");
    for key in GIT_ENVIRONMENT_OVERRIDES {
        command.env_remove(key);
    }
    command
        .env("GIT_CONFIG_GLOBAL", absent.join("config"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_TEMPLATE_DIR", &*GIT_TEMPLATE)
        .env("GIT_CONFIG_COUNT", "3")
        .env("GIT_CONFIG_KEY_0", "core.excludesFile")
        .env("GIT_CONFIG_VALUE_0", absent.join("ignore"))
        .env("GIT_CONFIG_KEY_1", "core.attributesFile")
        .env("GIT_CONFIG_VALUE_1", absent.join("attributes"))
        // A host's file-system monitor would add a round trip to every fixture command.
        .env("GIT_CONFIG_KEY_2", "core.fsmonitor")
        .env("GIT_CONFIG_VALUE_2", "false")
}

/// `git` under [`isolate_git`].
pub fn git() -> Command {
    let mut command = Command::new("git");
    isolate_git(&mut command);
    command
}

const ISOLATED: &str = "CRAPTS_GIT_TEST_ISOLATED";

/// The path of the enclosing test inside its test binary, as `--exact`
/// matches it.
#[macro_export]
macro_rules! test_path {
    () => {{
        fn here() {}
        let path = std::any::type_name_of_val(&here);
        let path = path.strip_suffix("::here").expect("a function path");
        path.split_once("::").expect("a crate-relative path").1
    }};
}

/// Discovery runs in this process and inherits its environment, so the test
/// runs again in a child whose Git reads no user or system config: a global
/// ignore of `*.ts` cannot hide a fixture source.
#[macro_export]
macro_rules! isolate {
    () => {
        if !$crate::common::isolated($crate::test_path!(), &[]) {
            return;
        }
    };
}

/// True in the isolated child. In the parent it runs `test` again under
/// [`isolate_git`] plus `env`, asserts that it passed, and returns false.
pub fn isolated(
    test: &str,
    env: &[(&str, std::ffi::OsString)],
) -> bool {
    if std::env::var_os(ISOLATED).is_some() {
        return true;
    }
    let mut child = Command::new(std::env::current_exe().expect("test binary"));
    isolate_git(&mut child)
        .args([test, "--exact", "--test-threads=1"])
        .env(ISOLATED, "1")
        .envs(env.iter().map(|(name, value)| (name, value)));
    let output = child.output().expect("re-running the test binary");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("running 1 test"), "{test}: {stdout}");
    assert!(
        output.status.success(),
        "{test}: {stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    false
}

/// The crapts binary under [`isolate_git`]: discovery honors the user's
/// ignore files, so a global ignore of `*.ts` would otherwise hide every
/// fixture source. A test that sets Git variables after this call still
/// reaches the binary with them.
pub fn crapts() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_crapts"));
    isolate_git(&mut command);
    command
}

pub fn binary(cwd: &Path) -> Command {
    let mut cmd = crapts();
    cmd.current_dir(cwd);
    for key in [
        "GITHUB_REPOSITORY",
        "GITHUB_SERVER_URL",
        "GITHUB_SHA",
        "NO_COLOR",
        "FORCE_COLOR",
        "COLUMNS",
    ] {
        cmd.env_remove(key);
    }
    cmd
}

pub fn invoke(
    cwd: &Path,
    args: &[&str],
) -> Output {
    binary(cwd).args(args).output().unwrap()
}

pub fn check(
    out: &Output,
    code: i32,
) {
    assert_eq!(
        out.status.code(),
        Some(code),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

static REPORT: LazyLock<jsonschema::Validator> =
    LazyLock::new(|| compile("schemas/crapts/report-v1.json"));
static DELTA: LazyLock<jsonschema::Validator> =
    LazyLock::new(|| compile("schemas/crapts/delta-v1.json"));

fn validated(
    bytes: &[u8],
    validator: &jsonschema::Validator,
    file: &str,
) -> Value {
    let doc: Value = serde_json::from_slice(bytes).unwrap();
    let schema = doc["$schema"].as_str().unwrap_or_default();
    assert!(schema.ends_with(file), "{schema}");
    if let Err(error) = validator.validate(&doc) {
        panic!("{error}: {doc:#}");
    }
    doc
}

pub fn validated_report(bytes: &[u8]) -> Value {
    validated(bytes, &REPORT, "/crapts/report-v1.json")
}

pub fn validated_delta(bytes: &[u8]) -> Value {
    validated(bytes, &DELTA, "/crapts/delta-v1.json")
}

/// Wrapper runs the parser builds in a loop, each with `depth` wrappers:
/// postfix `!`, `as`, `satisfies`, instantiations, and last a mixed run of
/// `depth / 3` `!`s, as many instantiations and casts for the rest. The
/// mixed run puts its `!`s first, since a `!` after a cast's type parses as
/// a postfix type operator. `analyze::test_support` builds the same runs,
/// and `analyze::tests` checks the parsed shape of the mixed one.
/// `analysis::the_deep_runs_and_chains_have_the_checked_shapes` pins every
/// entry to the literals that `analyze::tests` pins the other copy to.
pub fn deep_wrapper_runs(depth: usize) -> [String; 5] {
    let third = depth / 3;
    let casts: String = [" as number", " satisfies number"]
        .into_iter()
        .cycle()
        .take(depth - 2 * third)
        .collect();
    [
        "!".repeat(depth),
        " as number".repeat(depth),
        " satisfies number".repeat(depth),
        "<<T>()=>T>".repeat(depth),
        format!("{}{}{casts}", "!".repeat(third), "<<T>()=>T>".repeat(third)),
    ]
}

/// Member, call, index, optional and tagged-template chains of `depth`
/// links, which the parser builds in a loop, and last a mixed chain of
/// `depth` links and `!`s. The mixed chain opens with `depth / 6` tagged
/// templates, each followed by a `!`, since a template after `?.` does not
/// parse, and cycles through `.p ! () [0] ! ?.p` for the rest, so about two
/// in five of its nodes are `!`s. `analyze::test_support` builds the same
/// chains, pinned with these by
/// `analysis::the_deep_runs_and_chains_have_the_checked_shapes`.
pub fn deep_link_chains(depth: usize) -> [String; 6] {
    let pairs = depth / 6;
    let links: String = [".p", "!", "()", "[0]", "!", "?.p"]
        .into_iter()
        .cycle()
        .take(depth - 2 * pairs)
        .collect();
    [
        ".p".repeat(depth),
        "()".repeat(depth),
        "[0]".repeat(depth),
        "?.p".repeat(depth),
        "`a`".repeat(depth),
        format!("{}{links}", "`a`!".repeat(pairs)),
    ]
}
