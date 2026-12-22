//! A throwaway Git repository for the `--base` tests: the sources of spec 63,
//! a commit `B` on `main`, and the branch `feat` checked out from it.

#![allow(
    dead_code,
    reason = "each test crate that includes this module uses a different subset"
)]

use std::path::{Path, PathBuf};
use std::process::Command;

/// `fn name` whose body is `cc - 1` lines `if x == i { return i; }` and a
/// final `0`, so its complexity is `cc`.
pub fn function(
    name: &str,
    cc: usize,
) -> String {
    use std::fmt::Write as _;
    let mut source = format!("pub fn {name}(x: i32) -> i32 {{\n");
    for i in 1..cc {
        writeln!(source, "    if x == {i} {{ return {i}; }}").expect("a String");
    }
    source.push_str("    0\n}\n");
    source
}

/// `src/lib.rs` at `B`: `hot` (CC 5) on lines 1 to 7, `edge` (CC 3) on lines
/// 9 to 13 and `cold` (CC 1) on lines 15 to 17.
pub fn library() -> String {
    [function("hot", 5), function("edge", 3), function("cold", 1)].join("\n")
}

/// `text` with the path separators a report writes on Windows as slashes.
pub fn slashed(text: &str) -> String {
    text.replace('\\', "/")
}

/// The `entries` of `section`, their files [`slashed`].
pub fn slashed_entries(section: &serde_json::Value) -> serde_json::Value {
    let mut entries = section["entries"].clone();
    for entry in entries.as_array_mut().expect("entries") {
        entry["file"] = slashed(entry["file"].as_str().expect("a file")).into();
    }
    entries
}

pub struct Repo {
    dir: tempfile::TempDir,
    /// The commit `B`.
    pub base: String,
}

impl Repo {
    /// `B` holds `src/lib.rs` as [`library`] gives it and a `README.md`.
    pub fn new() -> Self {
        Self::with(&[("src/lib.rs", &library()), ("README.md", "readme\n")])
    }

    /// `B` holds `files`.
    pub fn with(files: &[(&str, &str)]) -> Self {
        let mut repo = Self {
            dir: tempfile::tempdir().expect("temp dir"),
            base: String::new(),
        };
        repo.git(&["init", "-q", "-b", "main"]);
        repo.git(&["config", "core.autocrlf", "false"]);
        for (path, content) in files {
            repo.write(path, content);
        }
        repo.commit("B");
        repo.base = repo.git(&["rev-parse", "HEAD"]);
        repo.git(&["checkout", "-q", "-b", "feat"]);
        repo
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    pub fn write(
        &self,
        path: &str,
        content: &str,
    ) {
        let file = self.path().join(path);
        std::fs::create_dir_all(file.parent().expect("a parent")).expect("mkdir");
        std::fs::write(file, content).expect("write");
    }

    pub fn read(
        &self,
        path: &str,
    ) -> String {
        std::fs::read_to_string(self.path().join(path)).expect("read")
    }

    /// Replaces the only occurrence of `old` in `path`.
    pub fn edit(
        &self,
        path: &str,
        old: &str,
        new: &str,
    ) {
        let text = self.read(path);
        assert_eq!(text.matches(old).count(), 1, "{old:?} in {path}");
        self.write(path, &text.replacen(old, new, 1));
    }

    pub fn append(
        &self,
        path: &str,
        source: &str,
    ) {
        let text = self.read(path);
        self.write(path, &format!("{text}\n{source}"));
    }

    /// Gives `edge` one more branch: CC 4, CRAP 20 without coverage.
    pub fn grow_edge(&self) {
        let edge = function("edge", 3);
        self.edit("src/lib.rs", &edge, &function("edge", 4));
    }

    pub fn edit_cold(&self) {
        let cold = function("cold", 1);
        self.edit("src/lib.rs", &cold, &cold.replace("    0\n", "    7\n"));
    }

    pub fn commit(
        &self,
        message: &str,
    ) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", message]);
    }

    pub fn git(
        &self,
        args: &[&str],
    ) -> String {
        let (ok, text) = self.try_git(args);
        assert!(ok, "git {args:?}: {text}");
        text
    }

    pub fn try_git(
        &self,
        args: &[&str],
    ) -> (bool, String) {
        let mut command = Command::new("git");
        for (key, value) in isolation() {
            command.env(key, value);
        }
        let out = command
            .args(["-c", "user.name=t", "-c", "user.email=t@example.test"])
            .args(args)
            .current_dir(self.path())
            .output()
            .expect("git runs");
        let text = if out.status.success() {
            &out.stdout
        } else {
            &out.stderr
        };
        let text = String::from_utf8_lossy(text).trim().to_owned();
        (out.status.success(), text)
    }

    /// cargo-crap in the repository, with its cache outside the worktree.
    pub fn crap(&self) -> assert_cmd::Command {
        crap_in(self.path())
    }
}

/// Reads no user or system Git configuration.
fn isolation() -> [(&'static str, PathBuf); 2] {
    let absent = Path::new(env!("CARGO_TARGET_TMPDIR")).join("no-git-config");
    [
        ("GIT_CONFIG_GLOBAL", absent.clone()),
        ("GIT_CONFIG_SYSTEM", absent),
    ]
}

pub fn crap_in(dir: &Path) -> assert_cmd::Command {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let cache = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("base-cache")
        .join(format!("{}-{n}", std::process::id()));
    let mut cmd = assert_cmd::Command::cargo_bin("cargo-crap").expect("binary must be built");
    cmd.current_dir(dir)
        .env_remove("COLUMNS")
        .env_remove("GITHUB_SERVER_URL")
        .env_remove("GITHUB_REPOSITORY")
        .env_remove("GITHUB_SHA")
        .env("CARGO_TARGET_DIR", cache);
    for (key, value) in isolation() {
        cmd.env(key, value);
    }
    cmd
}

/// The report a run printed, whatever its exit status.
pub struct Ran {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

pub fn ran(cmd: &mut assert_cmd::Command) -> Ran {
    let out = cmd.output().expect("cargo-crap runs");
    Ran {
        code: out.status.code().expect("an exit status"),
        stdout: String::from_utf8(out.stdout).expect("utf-8 stdout"),
        stderr: String::from_utf8(out.stderr).expect("utf-8 stderr"),
    }
}

impl Ran {
    pub fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|e| panic!("{e}: {}\n{}", self.stdout, self.stderr))
    }
}

/// A Cargo workspace with members `one` and `two`, each holding `fn work(3)`.
pub fn workspace() -> Repo {
    let manifest = |name: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n")
    };
    let work = function("work", 3);
    Repo::with(&[
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"one\", \"two\"]\nresolver = \"2\"\n",
        ),
        ("one/Cargo.toml", &manifest("one")),
        ("one/src/lib.rs", &work),
        ("two/Cargo.toml", &manifest("two")),
        ("two/src/lib.rs", &work),
    ])
}
