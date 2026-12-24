mod common;

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crapts::{DiscoveryOptions, ExcludePattern, GlobOrigin, Mode, Side, analyze, discover};
use tempfile::tempdir;

fn git(
    cwd: &Path,
    args: &[&str],
) {
    let output = common::git()
        .current_dir(cwd)
        .args(["-c", "core.fsmonitor=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn write(
    root: &Path,
    path: &str,
    contents: &str,
) {
    let file = root.join(path);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, contents).unwrap();
}

fn paths(names: &[&str]) -> Vec<PathBuf> {
    names.iter().map(PathBuf::from).collect()
}

fn files(
    cwd: &Path,
    roots: &[PathBuf],
) -> Vec<String> {
    discover(roots, &DiscoveryOptions::new(cwd))
        .unwrap()
        .files
        .into_iter()
        .map(|p| p.into_os_string().into_string().unwrap())
        .collect()
}

#[test]
fn discover_the_ordinary_git_file_set() {
    isolate!();
    let dir = tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]);
    for file in [
        "src/a.ts",
        "src/gone.ts",
        "src/b.js",
        "src/tmp.js",
        "src/embedded/child.ts",
        "src/sub/child.ts",
    ] {
        write(root, file, "");
    }
    git(root, &["add", "src/a.ts", "src/gone.ts"]);
    write(root, "src/replaced/old.ts", "");
    git(root, &["add", "src/replaced/old.ts"]);
    fs::remove_file(root.join("src/replaced/old.ts")).unwrap();
    fs::remove_dir(root.join("src/replaced")).unwrap();
    write(root, "src/replaced", "");
    fs::remove_file(root.join("src/gone.ts")).unwrap();
    write(root, ".gitignore", "src/tmp.js\nsrc/a.ts\nsrc/replaced\n");
    write(root, ".gitattributes", "src/a.ts linguist-generated=true\n");
    git(&root.join("src/embedded"), &["init", "-q"]);
    git(
        root,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            "160000,1234567890123456789012345678901234567890,src/sub",
        ],
    );
    let expected = ["src/a.ts", "src/b.js"];
    assert_eq!(files(root, &paths(&["src", "src/a.ts"])), expected);
    assert_eq!(files(root, &paths(&["src/a.ts", "src", "src"])), expected);
}

#[test]
fn retain_outer_index_files_beneath_a_nested_git_entry() {
    isolate!();
    let dir = tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]);
    write(root, "src/vendor/old.ts", "");
    write(root, "src/bad/old.ts", "");
    git(root, &["add", "src/vendor/old.ts", "src/bad/old.ts"]);
    git(&root.join("src/vendor"), &["init", "-q"]);
    write(root, "src/bad/.git", "bad marker");
    write(root, ".gitignore", ".git\n");
    assert_eq!(
        files(root, &paths(&["src"])),
        ["src/bad/old.ts", "src/vendor/old.ts"]
    );
    assert_eq!(
        files(root, &paths(&["src/vendor/old.ts"])),
        ["src/vendor/old.ts"]
    );
}

#[test]
fn resolve_input_roots_and_preserve_path_spelling() {
    isolate!();
    let dir = tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]);
    for file in ["pkg/[x]/a b.ts", "pkg/x/a b.ts", "shared/café.ts"] {
        write(root, file, "");
    }
    let cwd = root.join("pkg");
    let roots = paths(&["[x]", "[x]/a b.ts", "../shared"]);
    let expected = ["../shared/café.ts", "[x]/a b.ts"];
    assert_eq!(files(&cwd, &roots), expected);
    let absolute: Vec<_> = roots.iter().map(|path| cwd.join(path)).collect();
    assert_eq!(files(&cwd, &absolute), expected);
    assert_eq!(files(&cwd, &[]), ["[x]/a b.ts", "x/a b.ts"]);
    write(root, "pkg/a.ts", "");
    write(root, "pkg/a/x.ts", "");
    assert_eq!(files(&cwd, &paths(&["a", "a.ts"])), ["a.ts", "a/x.ts"]);
}

#[cfg(unix)]
#[test]
fn git_records_preserve_filename_bytes() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    isolate!();
    let dir = tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]);
    #[cfg(target_os = "linux")]
    let bytes = b"line\n\xff.ts".as_slice();
    #[cfg(not(target_os = "linux"))]
    let bytes = b"line\nend.ts".as_slice();
    let name = Path::new(OsStr::from_bytes(bytes));
    fs::write(root.join(name), "const kept = (x: number) => x").unwrap();
    let result = discover(&[], &DiscoveryOptions::new(root)).unwrap();
    assert_eq!(result.files, [name]);
    let row = analyze(
        name,
        &fs::read(root.join(name)).unwrap(),
        Mode::Strict(Side::Head),
    )
    .unwrap();
    assert_eq!(row.rows[0].name, "kept");
}

#[test]
fn analyze_suffix_only_filenames_as_discovered() {
    let dir = tempdir().unwrap();
    for (name, source) in [
        (".ts", "const f = (x: number) => x"),
        (".js", "const f = () => <b/>"),
    ] {
        write(dir.path(), name, source);
    }
    let paths = discover(&[], &DiscoveryOptions::new(dir.path()))
        .unwrap()
        .files;
    assert_eq!(paths, [Path::new(".js"), Path::new(".ts")]);
    for path in paths {
        let source = fs::read(dir.path().join(&path)).unwrap();
        let file = analyze(&path, &source, Mode::Strict(Side::Head)).unwrap();
        assert_eq!(file.rows[0].name, "f");
        assert_eq!(file.rows[0].file, path);
    }
}

#[cfg(unix)]
#[test]
fn an_ascii_source_suffix_identifies_a_non_utf8_filename() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let path = Path::new(OsStr::from_bytes(b"\xff.cts"));
    let file = analyze(path, b"function f(x: number) {}", Mode::Strict(Side::Head)).unwrap();
    assert_eq!(file.rows[0].file, path);
    assert_eq!(file.rows[0].name, "f");
}

#[test]
fn walk_when_a_gitfile_does_not_identify_a_worktree() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    write(root, ".git", "broken gitfile");
    write(root, "real/a.ts", "");
    assert_eq!(files(root, &[]), ["real/a.ts"]);
}

#[test]
fn sort_unicode_paths_in_utf16_order() {
    isolate!();
    let dir = tempdir().unwrap();
    let root = dir.path();
    write(root, "\u{10000}.ts", "");
    write(root, "\u{e000}.ts", "");
    assert_eq!(files(root, &[]), ["\u{10000}.ts", "\u{e000}.ts"]);
    git(root, &["init", "-q"]);
    assert_eq!(files(root, &[]), ["\u{10000}.ts", "\u{e000}.ts"]);
}

#[test]
fn a_hook_environment_cannot_redirect_the_discovery_index() {
    isolate!();
    let key = "CRAPTS_TEST_HOOK_CWD";
    if let Some(cwd) = std::env::var_os(key) {
        assert_eq!(files(Path::new(&cwd), &[]), ["mine.ts"]);
        return;
    }
    let ours = tempdir().unwrap();
    let theirs = tempdir().unwrap();
    for (root, name) in [(ours.path(), "mine.ts"), (theirs.path(), "other.ts")] {
        git(root, &["init", "-q"]);
        write(root, name, "");
        git(root, &["add", name]);
        write(root, ".gitignore", "*\n");
    }
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "a_hook_environment_cannot_redirect_the_discovery_index",
            "--nocapture",
        ])
        .env(key, ours.path())
        .env("GIT_DIR", theirs.path().join(".git"))
        .env("GIT_WORK_TREE", theirs.path())
        .env("GIT_INDEX_FILE", theirs.path().join(".git/index"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
}

fn walking_fixture(root: &Path) {
    for name in ["real/a.ts", ".git/info/a.ts", "deps/node_modules/a.ts"] {
        write(root, name, "");
    }
}

#[test]
fn match_path_globs_and_account_for_unused_exclusions() {
    isolate!();
    let dir = tempdir().unwrap();
    let cwd = dir.path();
    for name in [
        "src/.gen/a.ts",
        "src/A.ts",
        "pkg/src/.gen/b.ts",
        "src/tag.md",
        "dist/a.ts",
    ] {
        write(cwd, name, "");
    }
    let mut opts = DiscoveryOptions::new(cwd);
    opts.defaults = vec![flag("dist/**")];
    opts.excludes = [
        "src/*/[ab].{ts,js}",
        "**/.gen/a.ts",
        "src/?.ts",
        "src/tag.md",
        "dist/**",
        "absent/**",
    ]
    .map(flag)
    .to_vec();
    opts.excludes[3].origin = GlobOrigin::Config(PathBuf::from("report.toml"));
    opts.excludes.push(ExcludePattern {
        pattern: "absent/**".to_owned(),
        origin: GlobOrigin::Default,
        base_dir: PathBuf::from("."),
    });
    for use_git in [false, true] {
        if use_git {
            git(cwd, &["init", "-q"]);
        }
        let scan = discover(&[], &opts).unwrap();
        assert_eq!(scan.files, paths(&["pkg/src/.gen/b.ts"]));
        assert_eq!(scan.unused_excludes, opts.excludes[3..]);
    }
}

#[test]
fn path_globs_are_anchored_literal_and_case_sensitive() {
    let dir = tempdir().unwrap();
    let cwd = dir.path();
    for file in [
        "!direct.ts",
        "direct.ts",
        "a[1].ts",
        "a1.ts",
        "src/B.ts",
        "src/a.ts",
        "pkg/src/a.ts",
        "src/nested/a.ts",
    ] {
        write(cwd, file, "");
    }
    let mut opts = DiscoveryOptions::new(cwd);
    opts.excludes = [
        "!direct.ts",
        r"a\[1\].ts",
        "src/[a].ts",
        "src/?.ts",
        "src/*.ts",
        "src/*.js",
    ]
    .map(flag)
    .to_vec();
    let scan = discover(&[], &opts).unwrap();
    assert_eq!(
        scan.files,
        paths(&["a1.ts", "direct.ts", "pkg/src/a.ts", "src/nested/a.ts"])
    );
    assert_eq!(scan.unused_excludes, [flag("src/*.js")]);
    opts.excludes = vec![flag("src/b.ts")];
    assert!(
        discover(&[], &opts)
            .unwrap()
            .files
            .contains(&PathBuf::from("src/B.ts"))
    );
    opts.excludes = vec![flag("src?a.ts")];
    let question = discover(&[], &opts).unwrap();
    assert!(question.files.contains(&PathBuf::from("src/a.ts")));
    assert_eq!(question.unused_excludes, [flag("src?a.ts")]);
}

#[test]
fn apply_discovery_scope_to_current_and_old_git_paths() {
    isolate!();
    let dir = tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]);
    for file in [
        "src/live.ts",
        "src/cache/current.ts",
        "src/tracked.ts",
        "src/vendor/v.ts",
        "src/sub/v.ts",
        "src/gen/a.ts",
        "other/live.ts",
    ] {
        write(root, file, "");
    }
    git(root, &["add", "src/tracked.ts"]);
    fs::remove_file(root.join("src/tracked.ts")).unwrap();
    write(root, ".gitignore", "src/cache/**\nsrc/tracked.ts\n");
    git(&root.join("src/vendor"), &["init", "-q"]);
    git(
        root,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            "160000,1234567890123456789012345678901234567890,src/sub",
        ],
    );
    let mut opts = DiscoveryOptions::new(root);
    opts.excludes.push(flag("src/gen/**"));
    let result = discover(&paths(&["src"]), &opts).unwrap();
    for (path, kept) in [
        ("src/live.ts", true),
        ("src/old.ts", true),
        ("src/tracked.ts", true),
        ("src/cache/current.ts", false),
        ("src/cache/old.ts", false),
        ("src/vendor/old.ts", false),
        ("src/sub/old.ts", false),
        ("src/gen/old.ts", false),
        ("src/gone.test.ts", false),
        ("src/old.d.ts", false),
        ("other/old.ts", false),
        ("src2/old.ts", false),
        ("other/live.ts", false),
        ("src/live.md", false),
    ] {
        assert_eq!(result.scope.keeps(Path::new(path)).unwrap(), kept, "{path}");
    }
    assert!(result.scope.keeps(&root.join("src/old.ts")).unwrap());
    let file = discover(&paths(&["src/live.ts"]), &opts).unwrap();
    assert!(file.scope.keeps(Path::new("src/live.ts")).unwrap());
    assert!(!file.scope.keeps(Path::new("src/old.ts")).unwrap());
    assert!(!file.scope.keeps(Path::new("src/live.ts/child.ts")).unwrap());
}

#[test]
fn filesystem_scope_keeps_historical_siblings_and_prunes_walk_boundaries() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    write(root, "pkg/main.ts", "");
    write(root, "shared/a.ts", "");
    let mut opts = DiscoveryOptions::new(root.join("pkg"));
    opts.defaults.clear();
    let result = discover(&paths(&[".", "../shared"]), &opts).unwrap();
    for (path, kept) in [
        ("../shared/gone.ts", true),
        ("./old.ts", true),
        ("../other/old.ts", false),
        ("node_modules/old.ts", false),
        ("../shared/.git/old.ts", false),
        ("../shared/x.d.mts", false),
    ] {
        assert_eq!(result.scope.keeps(Path::new(path)).unwrap(), kept, "{path}");
    }
    write(root, "pkg/born-after.ts", "");
    assert!(!result.scope.keeps(Path::new("born-after.ts")).unwrap());
}

#[test]
fn an_ignore_check_failure_retains_the_candidate_and_command() {
    isolate!();
    let dir = tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]);
    write(root, "src/a.ts", "");
    let scan = discover(&paths(&["src"]), &DiscoveryOptions::new(root)).unwrap();
    write(root, ".git/index", "broken index");
    let error = scan.scope.keeps(Path::new("src/old.ts")).unwrap_err();
    assert_eq!(error.path(), Path::new("src/old.ts"));
    assert!(error.to_string().contains("git check-ignore"), "{error}");
}

#[cfg(any(unix, windows))]
#[test]
fn absent_paths_beneath_a_directory_link_are_outside_scope() {
    isolate!();
    let dir = tempdir().unwrap();
    let root = dir.path();
    write(root, "real/live.ts", "");
    if !link(&root.join("real"), &root.join("alias"), true) {
        return;
    }
    for use_git in [false, true] {
        if use_git {
            git(root, &["init", "-q"]);
        }
        let scan = discover(&[], &DiscoveryOptions::new(root)).unwrap();
        assert!(!scan.scope.keeps(Path::new("alias/old.ts")).unwrap());
        assert!(scan.scope.keeps(Path::new("real/old.ts")).unwrap());
        let link_scan = discover(&paths(&["alias"]), &DiscoveryOptions::new(root)).unwrap();
        assert!(!link_scan.scope.keeps(Path::new("alias/old.ts")).unwrap());
    }
}

#[cfg(any(unix, windows))]
#[test]
fn an_explicit_walk_root_below_a_link_keeps_former_children() {
    let dir = tempdir().unwrap();
    let cwd = dir.path();
    write(cwd, "real/sub/live.ts", "");
    if !link(&cwd.join("real"), &cwd.join("alias"), true) {
        return;
    }
    let scan = discover(&paths(&["alias/sub"]), &DiscoveryOptions::new(cwd)).unwrap();
    assert_eq!(scan.files, paths(&["alias/sub/live.ts"]));
    assert!(scan.scope.keeps(Path::new("alias/sub/old.ts")).unwrap());
}

fn without_exclusions(
    cwd: &Path,
    roots: &[PathBuf],
) -> Vec<PathBuf> {
    let mut options = DiscoveryOptions::new(cwd);
    options.defaults.clear();
    discover(roots, &options).unwrap().files
}

fn flag(pattern: &str) -> ExcludePattern {
    ExcludePattern {
        pattern: pattern.to_owned(),
        origin: GlobOrigin::Flag,
        base_dir: PathBuf::from("."),
    }
}

#[test]
fn select_the_eight_source_extensions_case_sensitively() {
    isolate!();
    let dir = tempdir().unwrap();
    let root = dir.path();
    for suffix in [
        "ts", "mts", "cts", "tsx", "js", "mjs", "cjs", "jsx", "json", "d.ts", "d.mts", "d.cts",
        "d.ts.js",
    ] {
        write(root, &format!("a.{suffix}"), "");
    }
    write(root, "b.TS", "");
    let expected = [
        "a.cjs",
        "a.cts",
        "a.d.ts.js",
        "a.js",
        "a.jsx",
        "a.mjs",
        "a.mts",
        "a.ts",
        "a.tsx",
    ];
    assert_eq!(files(root, &[]), expected);
    git(root, &["init", "-q"]);
    assert_eq!(files(root, &[]), expected);
}

#[test]
fn apply_default_and_caller_supplied_exclusions() {
    isolate!();
    let dir = tempdir().unwrap();
    let cwd = dir.path();
    git(cwd, &["init", "-q"]);
    let defaults = [
        "node_modules/p/a.js",
        "pkg/dist/a.ts",
        "build/b.ts",
        "coverage/a.js",
        "lib/a.test.ts",
        "a.spec.mts",
        "src/.hidden/test.stories.tsx",
        "src/a.min.js",
        "__tests__/a.cts",
        "src/__mocks__/a.jsx",
    ];
    for name in defaults.into_iter().chain(["src/main.ts", "src/gen/a.ts"]) {
        write(cwd, name, "");
        git(cwd, &["add", "-f", "--", name]);
    }
    let mut options = DiscoveryOptions::new(cwd);
    options.excludes.push(flag("src/gen/**"));
    assert_eq!(
        discover(&[], &options).unwrap().files,
        paths(&["src/main.ts"])
    );
    options.defaults.clear();
    let mut expected = paths(&defaults);
    expected.push(PathBuf::from("src/main.ts"));
    expected.sort_by(|a, b| a.as_os_str().cmp(b.as_os_str()));
    assert_eq!(discover(&[], &options).unwrap().files, expected);
    options.defaults.push(flag("src/main.ts"));
    assert_eq!(
        discover(&paths(&["src"]), &options).unwrap().files,
        paths(&[
            "src/.hidden/test.stories.tsx",
            "src/__mocks__/a.jsx",
            "src/a.min.js"
        ])
    );
}

#[test]
fn explicit_file_roots_use_the_same_filters_as_directory_roots() {
    isolate!();
    let dir = tempdir().unwrap();
    let cwd = dir.path();
    write(cwd, "only.json", "");
    write(cwd, "one.spec.ts", "");
    write(cwd, "valid.ts", "");
    let roots = paths(&["only.json", "one.spec.ts", "valid.ts"]);
    let mut options = DiscoveryOptions::new(cwd);
    options.excludes.push(flag("valid.ts"));
    assert_eq!(
        discover(&roots, &options).unwrap().files,
        Vec::<PathBuf>::new()
    );
    git(cwd, &["init", "-q"]);
    assert_eq!(
        discover(&roots, &options).unwrap().files,
        Vec::<PathBuf>::new()
    );
}

#[test]
fn an_invalid_replacement_default_names_the_pattern() {
    let dir = tempdir().unwrap();
    write(dir.path(), "one.ts", "");
    let mut options = DiscoveryOptions::new(dir.path());
    options.defaults = vec![flag("bad/[")];
    let error = discover(&paths(&["one.ts"]), &options).unwrap_err();
    assert_eq!(error.path(), Path::new(""));
    assert!(
        error.to_string().starts_with("invalid glob bad/["),
        "{error}"
    );
}

#[test]
fn walk_regular_files_outside_a_git_worktree() {
    let dir = tempdir().unwrap();
    let cwd = dir.path();
    walking_fixture(cwd);
    assert_eq!(
        without_exclusions(cwd, &paths(&["."])),
        paths(&["real/a.ts"])
    );
    assert_eq!(
        without_exclusions(
            cwd,
            &paths(&["real/a.ts", "real", "deps/node_modules/a.ts", ".git/info"])
        ),
        paths(&["real/a.ts"])
    );
    write(cwd, "shared/b.ts", "");
    assert_eq!(
        files(&cwd.join("real"), &paths(&[".", "../shared"])),
        ["../shared/b.ts", "a.ts"]
    );
    assert_eq!(files(cwd, &[cwd.join("real/a.ts")]), ["real/a.ts"]);
}

#[test]
fn a_bare_repository_does_not_supply_a_worktree() {
    isolate!();
    let dir = tempdir().unwrap();
    git(dir.path(), &["init", "--bare", "-q"]);
    write(dir.path(), "outside.ts", "");
    assert_eq!(files(dir.path(), &paths(&["outside.ts"])), ["outside.ts"]);
}

#[test]
fn walk_with_git_removed_from_path() {
    let key = "CRAPTS_TEST_WALK_WITHOUT_GIT";
    if let Some(directory) = std::env::var_os(key) {
        assert_eq!(
            without_exclusions(Path::new(&directory), &[]),
            paths(&["real/a.ts"])
        );
        return;
    }
    let dir = tempdir().unwrap();
    walking_fixture(dir.path());
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "walk_with_git_removed_from_path", "--nocapture"])
        .env(key, dir.path())
        .env("PATH", dir.path().join("no-git"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
}

#[cfg(unix)]
#[test]
fn an_unlaunchable_git_is_an_input_error() {
    use std::os::unix::fs::PermissionsExt;
    let key = "CRAPTS_TEST_UNLAUNCHABLE_GIT";
    if let Some(cwd) = std::env::var_os(key) {
        let error = discover(&[], &DiscoveryOptions::new(cwd)).unwrap_err();
        assert!(error.to_string().contains("git rev-parse"), "{error}");
        return;
    }
    let dir = tempdir().unwrap();
    write(dir.path(), "git", "");
    fs::set_permissions(dir.path().join("git"), fs::Permissions::from_mode(0o644)).unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "an_unlaunchable_git_is_an_input_error",
            "--nocapture",
        ])
        .env(key, dir.path())
        .env("PATH", dir.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
}

#[cfg(any(unix, windows))]
fn link(
    target: &Path,
    path: &Path,
    directory: bool,
) -> bool {
    #[cfg(unix)]
    let result = {
        let _ = directory;
        std::os::unix::fs::symlink(target, path)
    };
    #[cfg(windows)]
    let result = if directory {
        std::os::windows::fs::symlink_dir(target, path)
    } else {
        std::os::windows::fs::symlink_file(target, path)
    };
    #[cfg(windows)]
    if result
        .as_ref()
        .is_err_and(|e| e.raw_os_error() == Some(1314))
    {
        return false;
    }
    result.unwrap();
    true
}

#[cfg(any(unix, windows))]
#[test]
fn skip_symbolic_links_to_files_and_directories() {
    isolate!();
    for use_git in [false, true] {
        let dir = tempdir().unwrap();
        let cwd = dir.path();
        write(cwd, "real/a.ts", "");
        if !link(&cwd.join("real/a.ts"), &cwd.join("link.ts"), false) {
            return;
        }
        assert!(link(&cwd.join("real"), &cwd.join("alias"), true));
        if use_git {
            git(cwd, &["init", "-q"]);
        }
        assert_eq!(files(cwd, &[]), ["real/a.ts"]);
        assert_eq!(
            files(cwd, &paths(&["link.ts", "alias"])),
            Vec::<String>::new()
        );
        let expected = if use_git { vec![] } else { vec!["alias/a.ts"] };
        assert_eq!(files(cwd, &paths(&["alias/a.ts"])), expected);
    }
}

#[cfg(any(unix, windows))]
#[test]
fn retain_a_cached_file_reached_through_a_replaced_parent() {
    isolate!();
    let dir = tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]);
    write(root, "src/old/x.ts", "");
    git(root, &["add", "src/old/x.ts"]);
    fs::remove_file(root.join("src/old/x.ts")).unwrap();
    fs::remove_dir(root.join("src/old")).unwrap();
    write(root, "target/x.ts", "");
    if !link(&root.join("target"), &root.join("src/old"), true) {
        return;
    }
    assert_eq!(files(root, &paths(&["src"])), ["src/old/x.ts"]);
    write(root, "src/loop/x.ts", "");
    git(root, &["add", "src/loop/x.ts"]);
    fs::remove_file(root.join("src/loop/x.ts")).unwrap();
    fs::remove_dir(root.join("src/loop")).unwrap();
    let cyclic = root.join("src/loop");
    assert!(link(&cyclic, &cyclic, true));
    let error = discover(&paths(&["src"]), &DiscoveryOptions::new(root)).unwrap_err();
    assert!(error.path().ends_with("src/loop/x.ts"), "{error}");
}

#[cfg(any(unix, windows))]
fn check_alternate_absolute_root(
    cwd: &Path,
    alias: &Path,
    expected: &Path,
) {
    write(cwd, "src/a.ts", "");
    let root = alias.join("src/a.ts");
    let roots = [root.clone()];
    let opts = DiscoveryOptions::new(cwd);
    assert_eq!(discover(&roots, &opts).unwrap().files, [expected]);
    git(cwd, &["init", "-q"]);
    let error = discover(&roots, &opts).unwrap_err();
    assert_eq!(error.path(), root);
    assert!(
        error.to_string().contains("outside the repository"),
        "{error}"
    );
    assert!(
        error.to_string().contains(&cwd.display().to_string()),
        "{error}"
    );
}

#[cfg(any(unix, windows))]
#[test]
fn an_absolute_alias_above_the_scan_boundary_keeps_its_spelling() {
    let dir = tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    fs::create_dir_all(base.join("physical/repo")).unwrap();
    if !link(&base.join("physical"), &base.join("alias"), true) {
        return;
    }
    check_alternate_absolute_root(
        &base.join("physical/repo"),
        &base.join("alias/repo"),
        Path::new("../../alias/repo/src/a.ts"),
    );
    let walk_dir = tempdir().unwrap();
    let walk_base = walk_dir.path().canonicalize().unwrap();
    fs::create_dir_all(walk_base.join("physical/repo")).unwrap();
    assert!(link(
        &walk_base.join("physical"),
        &walk_base.join("alias"),
        true
    ));
    write(&walk_base.join("physical/repo"), "src/a.ts", "");
    assert_eq!(
        files(
            &walk_base.join("alias/repo"),
            &[walk_base.join("physical/repo/src/a.ts")]
        ),
        ["../../physical/repo/src/a.ts"]
    );
}

#[cfg(any(unix, windows))]
#[test]
fn a_git_invocation_alias_accepts_both_spellings_of_its_physical_roots() {
    isolate!();
    let dir = tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    git(&root, &["init", "-q"]);
    for name in [
        "packages/pkg/mine.ts",
        "packages/shared/physical.ts",
        "shared/logical.ts",
    ] {
        write(&root, name, "");
    }
    let alias = root.join("invoked");
    if !link(&root.join("packages/pkg"), &alias, true) {
        return;
    }
    for roots in [
        vec![alias.join("mine.ts"), PathBuf::from("../shared")],
        vec![
            root.join("packages/pkg/mine.ts"),
            root.join("packages/shared"),
        ],
    ] {
        assert_eq!(files(&alias, &roots), ["../shared/physical.ts", "mine.ts"]);
    }
}

#[cfg(target_os = "macos")]
#[test]
fn macos_tmp_and_private_tmp_preserve_the_invocation_spelling() {
    let dir = tempfile::tempdir_in("/private/tmp").unwrap();
    let name = dir.path().file_name().unwrap();
    let alias = Path::new("/tmp").join(name);
    let expected = Path::new("../../../tmp").join(name).join("src/a.ts");
    check_alternate_absolute_root(dir.path(), &alias, &expected);
}

#[test]
fn a_recursive_exclusion_cannot_consume_parent_directory_components() {
    isolate!();
    let dir = tempdir().unwrap();
    let cwd = dir.path().join("pkg");
    for file in [
        "pkg/in.ts",
        "shared/.cache/y.ts",
        "shared/a.test.ts",
        "shared/dist/b.ts",
        "shared/gen/g.ts",
        "shared/ok.ts",
    ] {
        write(dir.path(), file, "");
    }
    let roots = paths(&[".", "../shared"]);
    for use_git in [false, true] {
        if use_git {
            git(dir.path(), &["init", "-q"]);
        }
        let mut options = DiscoveryOptions::new(&cwd);
        options.excludes = ["**/gen/**", "**/ok.ts", "**/.*/**", ".*/**", "{..,x}/**"]
            .map(flag)
            .to_vec();
        let scan = discover(&roots, &options).unwrap();
        assert_eq!(
            scan.files,
            paths(&[
                "../shared/.cache/y.ts",
                "../shared/a.test.ts",
                "../shared/dist/b.ts",
                "../shared/gen/g.ts",
                "../shared/ok.ts",
                "in.ts"
            ])
        );
        assert_eq!(scan.unused_excludes, options.excludes);
        assert!(
            scan.scope
                .keeps(Path::new("../shared/.cache/old.ts"))
                .unwrap()
        );
        assert!(
            scan.scope
                .keeps(Path::new("../shared/old.test.ts"))
                .unwrap()
        );
        options.excludes = ["../shared/gen/**", "../**/ok.ts"].map(flag).to_vec();
        let scan = discover(&roots, &options).unwrap();
        assert_eq!(
            scan.files,
            paths(&[
                "../shared/.cache/y.ts",
                "../shared/a.test.ts",
                "../shared/dist/b.ts",
                "in.ts"
            ])
        );
        assert_eq!(scan.unused_excludes, Vec::<ExcludePattern>::new());
        assert!(!scan.scope.keeps(Path::new("../shared/gen/old.ts")).unwrap());
    }
}

fn check_missing_root_failures() {
    let dir = tempdir().unwrap();
    let cwd = dir.path();
    write(cwd, "file.ts", "");
    write(cwd, "deleted.ts", "");
    for use_git in [false, true] {
        if use_git {
            git(cwd, &["init", "-q"]);
            git(cwd, &["add", "deleted.ts"]);
            fs::remove_file(cwd.join("deleted.ts")).unwrap();
        }
        for missing in ["gone.ts", "file.ts/child.ts", "node_modules/gone.ts"] {
            let error = discover(&paths(&[".", missing]), &DiscoveryOptions::new(cwd)).unwrap_err();
            assert_eq!(error.path(), Path::new(missing), "git={use_git}: {error}");
            assert_eq!(error.side(), None);
            assert!(error.to_string().contains(missing), "{error}");
            assert!(error.to_string().contains("path does not exist"), "{error}");
        }
        if use_git {
            let error = discover(&paths(&["deleted.ts"]), &DiscoveryOptions::new(cwd)).unwrap_err();
            assert_eq!(error.path(), Path::new("deleted.ts"));
            assert!(error.to_string().contains("path does not exist"), "{error}");
        }
        let nul_root = Path::new("invalid\0path");
        let nul_error = discover(&[nul_root.to_owned()], &DiscoveryOptions::new(cwd)).unwrap_err();
        assert_eq!(nul_error.path(), nul_root);
        assert!(
            !nul_error.to_string().contains("path does not exist"),
            "{nul_error}"
        );
    }
    let absent_cwd = cwd.join("no-such-dir");
    let cwd_error = discover(&[], &DiscoveryOptions::new(&absent_cwd)).unwrap_err();
    assert_eq!(cwd_error.path(), absent_cwd.as_path());
    assert!(cwd_error.to_string().contains("no-such-dir"), "{cwd_error}");
}

fn check_outside_worktree_failures() {
    let dir = tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let repo = base.join("repo");
    let app = repo.join("app");
    write(&repo, "app/a.ts", "");
    write(&base, "other/b.ts", "");
    write(&base, "repo-other/c.ts", "");
    git(&repo, &["init", "-q"]);
    let repo_text = repo.display().to_string();
    for (cwd, arg) in [
        (&repo, PathBuf::from("../other")),
        (&repo, PathBuf::from("../absent-other")),
        (&app, PathBuf::from("../..")),
        (&app, PathBuf::from("../../repo-other/c.ts")),
        (&app, base.join("repo-other/c.ts")),
    ] {
        let error = discover(std::slice::from_ref(&arg), &DiscoveryOptions::new(cwd)).unwrap_err();
        assert_eq!(error.path(), arg.as_path());
        assert_eq!(error.side(), None);
        let text = error.to_string();
        assert!(text.contains(&arg.display().to_string()), "{text}");
        assert!(text.contains(&repo_text), "{text}");
        assert!(text.contains("outside the repository"), "{text}");
    }
}

fn check_malformed_glob_failures() {
    let dir = tempdir().unwrap();
    let cwd = dir.path();
    let cwd_text = cwd.canonicalize().unwrap().display().to_string();
    for use_git in [false, true] {
        if use_git {
            git(cwd, &["init", "-q"]);
        }
        let mut opts = DiscoveryOptions::new(cwd);
        opts.excludes = vec![flag("src/[")];
        let error = discover(&[], &opts).unwrap_err();
        assert_eq!(error.path(), Path::new(""));
        assert_eq!(error.side(), None);
        let text = error.to_string();
        assert!(text.starts_with("invalid glob src/["), "{text}");
        assert!(!text.contains(&cwd_text), "{text}");

        let missing = discover(&paths(&["gone.ts"]), &opts).unwrap_err();
        assert_eq!(missing.path(), Path::new("gone.ts"));
        assert_eq!(missing.to_string(), "path does not exist: gone.ts");

        let config_path = PathBuf::from("crapts.toml");
        opts.excludes = vec![ExcludePattern {
            pattern: "src/[".to_owned(),
            origin: GlobOrigin::Config(config_path.clone()),
            base_dir: PathBuf::from("."),
        }];
        let config_error = discover(&[], &opts).unwrap_err();
        assert_eq!(config_error.path(), config_path.as_path());
        assert!(
            config_error
                .to_string()
                .starts_with("crapts.toml: invalid glob src/["),
            "{config_error}"
        );
    }
}

fn check_corrupt_index_failures() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]);
    write(root, "src/a.ts", "");
    write(root, ".git/index", "corrupt index bytes");
    for roots in [Vec::new(), paths(&["src"])] {
        let error = discover(&roots, &DiscoveryOptions::new(root)).unwrap_err();
        assert_eq!(error.side(), None);
        assert!(error.to_string().contains("git ls-files"), "{error}");
    }
}

#[test]
fn report_discovery_failures() {
    isolate!();
    check_missing_root_failures();
    check_outside_worktree_failures();
    check_malformed_glob_failures();
    check_corrupt_index_failures();
}

#[cfg(any(unix, windows))]
#[test]
fn explicit_broken_and_cyclic_symlink_roots_follow_metadata_rules() {
    isolate!();
    let dir = tempdir().unwrap();
    let root = dir.path();
    if !link(&root.join("missing.ts"), &root.join("dangling.ts"), false) {
        return;
    }
    let cyclic = root.join("loop");
    assert!(link(&cyclic, &cyclic, true));
    for use_git in [false, true] {
        if use_git {
            git(root, &["init", "-q"]);
        }
        assert_eq!(files(root, &paths(&["dangling.ts"])), Vec::<String>::new());
        let error = discover(&paths(&["loop/x.ts"]), &DiscoveryOptions::new(root)).unwrap_err();
        assert_eq!(error.path(), Path::new("loop/x.ts"));
        assert!(
            !error.to_string().contains("path does not exist"),
            "{error}"
        );
    }
}

#[test]
fn file_and_flag_globs_keep_their_origins_across_a_subdirectory_run() {
    isolate!();
    let key = "CRAPTS_TEST_GLOB_BASES_WITHOUT_GIT";
    if let Some(dir) = std::env::var_os(key) {
        check_glob_bases(Path::new(&dir));
        return;
    }
    let dir = tempdir().unwrap();
    git(dir.path(), &["init", "-q"]);
    check_glob_bases(dir.path());
    let out = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "file_and_flag_globs_keep_their_origins_across_a_subdirectory_run",
            "--nocapture",
        ])
        .env(key, dir.path())
        .env("PATH", dir.path().join("no-git"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn check_glob_bases(repo: &Path) {
    let cwd = repo.join("packages/app");
    for file in ["gen/a.ts", "src/hot.ts", "src/edge.ts", "keep.ts"] {
        write(&cwd, file, "");
    }
    let config = repo.join(".crapts.toml");
    let rule = |pattern: &str, origin, base_dir| ExcludePattern {
        pattern: pattern.to_owned(),
        origin,
        base_dir,
    };
    let mut options = DiscoveryOptions::new(&cwd);
    options.defaults = vec![rule(
        "pack*/app/gen/**",
        GlobOrigin::Config(config.clone()),
        repo.join("missing/.."),
    )];
    let old = rule(
        "pack*/app/old/**",
        GlobOrigin::Config(config.clone()),
        repo.to_owned(),
    );
    let flag = rule("old/**", GlobOrigin::Flag, cwd.clone());
    options.excludes = vec![
        rule("src/hot.ts", GlobOrigin::Flag, cwd.clone()),
        old.clone(),
        rule(
            "pack*/app/src/edge.ts",
            GlobOrigin::Config(config.clone()),
            repo.to_owned(),
        ),
        flag.clone(),
    ];
    let found = discover(&[], &options).unwrap();
    assert_eq!(found.scope.repo_prefix(), Path::new("packages/app"));
    assert_eq!(found.files, paths(&["keep.ts"]));
    assert_eq!(found.unused_excludes, [old.clone(), flag.clone()]);
    assert_eq!(
        found.scope.exclusions().collect::<Vec<_>>(),
        options
            .defaults
            .iter()
            .chain(&options.excludes)
            .collect::<Vec<_>>()
    );
    assert_eq!(
        old.unused_warning(),
        format!(
            "{}: exclude 'pack*/app/old/**' excluded no file; globs are relative to the config directory",
            config.display()
        )
    );
    assert_eq!(
        flag.unused_warning(),
        "--exclude 'old/**' excluded no file; globs are relative to the current directory"
    );
    assert!(!found.scope.keeps(Path::new("gen/missing.ts")).unwrap());
    assert!(!found.scope.keeps(Path::new("old/missing.ts")).unwrap());
    assert!(found.scope.keeps(Path::new("other/missing.ts")).unwrap());
}
#[test]
fn git_free_discovery_uses_the_nearest_worktree_boundary() {
    let key = "CRAPTS_TEST_MARKER_BOUNDARY";
    if let Some(repo) = std::env::var_os(key) {
        let cwd = PathBuf::from(repo).join("pkg");
        let opts = DiscoveryOptions::new(&cwd);
        let found = discover(&[], &opts).unwrap();
        assert_eq!(found.files, paths(&["visible.ts"]));
        assert_eq!(found.scope.repo_prefix(), Path::new("pkg"));
        assert!(
            !found
                .scope
                .keeps(Path::new("node_modules/hidden.ts"))
                .unwrap()
        );
        let err = discover(&paths(&["../../outside.ts"]), &opts)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("../../outside.ts") && err.contains("outside the repository"),
            "{err}"
        );
        return;
    }
    let dir = tempdir().unwrap();
    let repo = dir.path().join("repo");
    write(&repo, "pkg/visible.ts", "");
    write(&repo, "pkg/node_modules/hidden.ts", "");
    write(dir.path(), "outside.ts", "");
    let marker = repo.join(".git");
    fs::create_dir(&marker).unwrap();
    for gitfile in [false, true] {
        if gitfile {
            fs::remove_dir(&marker).unwrap();
            fs::write(&marker, "gitdir: ../metadata").unwrap();
        }
        let out = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "git_free_discovery_uses_the_nearest_worktree_boundary",
                "--nocapture",
            ])
            .env(key, &repo)
            .env("PATH", dir.path().join("no-git"))
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{} {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[cfg(unix)]
#[test]
fn a_failed_git_prefix_lookup_after_a_successful_worktree_probe_is_an_error() {
    use std::os::unix::fs::PermissionsExt;
    let key = "CRAPTS_TEST_FAIL_PREFIX";
    if let Some(cwd) = std::env::var_os(key) {
        let err = discover(&[], &DiscoveryOptions::new(cwd))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("git rev-parse")
                && err.contains("prefix")
                && err.contains("cannot read prefix"),
            "{err}"
        );
        return;
    }
    let dir = tempdir().unwrap();
    let git = dir.path().join("git");
    fs::write(&git,"#!/bin/sh\ncase \"$*\" in\n'rev-parse --show-toplevel') pwd ;;\n'rev-parse --is-inside-work-tree --show-prefix') echo 'cannot read prefix' >&2; exit 9 ;;\n*) exit 1 ;;\nesac\n").unwrap();
    fs::set_permissions(&git, fs::Permissions::from_mode(0o755)).unwrap();
    let o = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "a_failed_git_prefix_lookup_after_a_successful_worktree_probe_is_an_error",
            "--nocapture",
        ])
        .env(key, dir.path())
        .env("PATH", dir.path())
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "{} {}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
}

#[cfg(unix)]
#[test]
fn git_probe_retains_invalid_filename_bytes_in_a_toplevel_error() {
    use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt};
    let key = "CRAPTS_TEST_INVALID_GIT_PATH";
    if let Some(dir) = std::env::var_os(key) {
        let error = discover(&[], &DiscoveryOptions::new(dir)).unwrap_err();
        assert!(error.path().as_os_str().as_bytes().ends_with(&[0xff]));
        assert!(
            error.to_string().contains("git rev-parse --show-toplevel"),
            "{error}"
        );
        return;
    }
    let dir = tempdir().unwrap();
    let git = dir.path().join("git");
    let script = r#"#!/bin/sh
printf '%s/\377\n' "$CRAPTS_TEST_INVALID_GIT_PATH"
"#;
    fs::write(&git, script).unwrap();
    fs::set_permissions(&git, fs::Permissions::from_mode(0o755)).unwrap();
    let out = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "git_probe_retains_invalid_filename_bytes_in_a_toplevel_error",
            "--nocapture",
        ])
        .env(key, dir.path())
        .env("PATH", dir.path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The overrides from `GIT_NAMESPACE` on leave no other trace in the probe,
/// so it reads them from the environment Git hands an alias.
const UNSET_ONLY: &[&str] = common::GIT_ENVIRONMENT_OVERRIDES.split_at(13).1;

/// The lines of `output` that assign one of `names`.
fn assignments(
    output: &str,
    names: &[&str],
) -> String {
    output
        .lines()
        .filter(|line| {
            line.split_once('=')
                .is_some_and(|(name, _)| names.contains(&name))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Every route by which a caller's environment reaches Git, each aimed at
/// something a fixture must not see: a marker key in every config source,
/// a failing signer, a `*.rs` ignore, a `hostile` attribute, repository
/// and attribute-source overrides that do not exist, namespace, pathspec,
/// replace-object, index-version, external-diff, ceiling, shallow and graft settings,
/// and sha256 and reftable defaults for new repositories.
fn hostile_git_env(dir: &Path) -> Vec<(&'static str, OsString)> {
    fs::create_dir_all(dir.join("xdg/git")).expect("xdg dir");
    fs::create_dir_all(dir.join("template")).expect("template dir");
    for source in ["global", "system", "config", "template/config"] {
        let config = format!(
            "[fixture]\n\thostile = {source}\n[commit]\n\tgpgsign = true\n[gpg]\n\tprogram = false\n"
        );
        fs::write(dir.join(source), config).expect("config");
    }
    fs::write(dir.join("xdg/git/ignore"), "*.rs\n").expect("ignore");
    fs::write(dir.join("xdg/git/attributes"), "* hostile\n").expect("attributes");
    let path = |name: &str| dir.join(name).into_os_string();
    vec![
        ("GIT_CONFIG_GLOBAL", path("global")),
        ("GIT_CONFIG_SYSTEM", path("system")),
        ("GIT_CONFIG", path("config")),
        ("XDG_CONFIG_HOME", path("xdg")),
        ("GIT_TEMPLATE_DIR", path("template")),
        ("GIT_DIR", path("elsewhere.git")),
        ("GIT_WORK_TREE", dir.into()),
        ("GIT_INDEX_FILE", path("index")),
        ("GIT_COMMON_DIR", path("common")),
        ("GIT_OBJECT_DIRECTORY", path("objects")),
        ("GIT_ALTERNATE_OBJECT_DIRECTORIES", path("alternates")),
        ("GIT_REFERENCE_BACKEND", "no-such-backend".into()),
        ("GIT_ATTR_SOURCE", "no-such-tree".into()),
        ("GIT_DEFAULT_HASH", "sha256".into()),
        ("GIT_DEFAULT_REF_FORMAT", "reftable".into()),
        ("GIT_NAMESPACE", "hostile".into()),
        ("GIT_LITERAL_PATHSPECS", "1".into()),
        ("GIT_GLOB_PATHSPECS", "1".into()),
        ("GIT_NOGLOB_PATHSPECS", "1".into()),
        ("GIT_ICASE_PATHSPECS", "1".into()),
        ("GIT_NO_REPLACE_OBJECTS", "1".into()),
        ("GIT_INDEX_VERSION", "4".into()),
        ("GIT_EXTERNAL_DIFF", "false".into()),
        ("GIT_CEILING_DIRECTORIES", path("ceiling")),
        ("GIT_SHALLOW_FILE", path("shallow")),
        ("GIT_GRAFT_FILE", path("graft")),
        ("GIT_CONFIG_NOSYSTEM", "0".into()),
        (
            "GIT_CONFIG_PARAMETERS",
            "'fixture.hostile'='parameters' 'commit.gpgsign'='true' 'gpg.program'='false'".into(),
        ),
    ]
}

#[test]
fn fixture_git_sees_nothing_the_callers_environment_sets() {
    let dir = tempdir().unwrap();
    let hostile = hostile_git_env(&dir.path().join("hostile"));
    let probe = dir.path().join("probe");
    fs::create_dir(&probe).expect("probe dir");
    let git = |args: &[&str]| {
        let mut command = Command::new("git");
        command.envs(hostile.iter().cloned());
        let out = common::isolate_git(&mut command)
            .current_dir(&probe)
            .args(args)
            .output()
            .expect("git");
        let mut seen = String::from_utf8_lossy(&out.stdout).into_owned();
        seen.push_str(&String::from_utf8_lossy(&out.stderr));
        seen.trim().to_owned()
    };
    let init = git(&["init", "-q"]);
    fs::write(probe.join("x.rs"), "").expect("x.rs");
    let seen = [
        ("init", init),
        ("config", git(&["config", "--get-all", "fixture.hostile"])),
        ("hash", git(&["rev-parse", "--show-object-format"])),
        ("reftable", probe.join(".git/reftable").exists().to_string()),
        (
            "repository here",
            (probe.join(".git").is_dir() && !dir.path().join("hostile/elsewhere.git").exists())
                .to_string(),
        ),
        // Read from the listing: Git before 2.42 refuses `git var GIT_ATTR_SYSTEM`,
        // and its listing has no such line, so there the row checks nothing.
        (
            "system attributes",
            assignments(&git(&["var", "-l"]), &["GIT_ATTR_SYSTEM"]),
        ),
        (
            "exported",
            assignments(&git(&["-c", "alias.env=!env", "env"]), UNSET_ONLY),
        ),
        ("fsmonitor", git(&["config", "core.fsmonitor"])),
        ("ignored", git(&["check-ignore", "x.rs"])),
        ("attribute", git(&["check-attr", "hostile", "--", "x.rs"])),
        (
            "commit",
            git(&[
                "-c",
                "user.name=f",
                "-c",
                "user.email=f@e",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "probe",
            ]),
        ),
    ];
    let expected = [
        ("init", ""),
        ("config", ""),
        ("hash", "sha1"),
        ("reftable", "false"),
        ("repository here", "true"),
        ("system attributes", ""),
        ("exported", ""),
        ("fsmonitor", "false"),
        ("ignored", ""),
        ("attribute", "x.rs: hostile: unspecified"),
        ("commit", ""),
    ]
    .map(|(name, value)| (name, value.to_owned()));
    assert_eq!(seen, expected);
}

/// The ordinary file-set case writes a SHA-1 gitlink, which a repository its
/// fixture initialized under an inherited sha256 default would reject.
#[test]
fn fixture_repositories_ignore_inherited_defaults_for_new_repositories() {
    let test = "discover_the_ordinary_git_file_set";
    let output = Command::new(std::env::current_exe().expect("test binary"))
        .args([test, "--exact", "--test-threads=1"])
        .env("GIT_DEFAULT_HASH", "sha256")
        .env(
            "GIT_CONFIG_PARAMETERS",
            "'init.defaultObjectFormat'='sha256'",
        )
        .output()
        .expect("re-running the test binary");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("running 1 test"), "{stdout}");
    assert!(
        output.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Discovery lists files behind `--literal-pathspecs` and asks
/// `check-ignore` about former paths. Git refuses glob and icase magic
/// beside the first and every pathspec setting beside the second.
fn discovery_under_ambient_pathspec_magic(
    test: &str,
    variable: &str,
) {
    if !common::isolated(test, &[(variable, "1".into())]) {
        return;
    }
    assert!(std::env::var_os(variable).is_some());
    let dir = tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]);
    write(root, ".gitignore", "src/gen*\n");
    for name in ["src/[x].ts", "src/x.ts", "src/generated.ts"] {
        write(root, name, "");
    }
    let scan = discover(&paths(&["src"]), &DiscoveryOptions::new(root)).unwrap();
    assert_eq!(scan.files, paths(&["src/[x].ts", "src/x.ts"]));
    assert!(scan.scope.keeps(Path::new("src/old.ts")).unwrap());
    assert!(!scan.scope.keeps(Path::new("src/gen-old.ts")).unwrap());
}

#[test]
fn an_ambient_literal_pathspec_setting_changes_nothing_discovery_sees() {
    discovery_under_ambient_pathspec_magic(test_path!(), "GIT_LITERAL_PATHSPECS");
}

#[test]
fn an_ambient_glob_pathspec_setting_changes_nothing_discovery_sees() {
    discovery_under_ambient_pathspec_magic(test_path!(), "GIT_GLOB_PATHSPECS");
}

#[test]
fn an_ambient_noglob_pathspec_setting_changes_nothing_discovery_sees() {
    discovery_under_ambient_pathspec_magic(test_path!(), "GIT_NOGLOB_PATHSPECS");
}

#[test]
fn an_ambient_icase_pathspec_setting_changes_nothing_discovery_sees() {
    discovery_under_ambient_pathspec_magic(test_path!(), "GIT_ICASE_PATHSPECS");
}

/// An unknown reference backend makes every Git command in the worktree
/// fail, which the probe once read as "not a worktree": `.gitignore` then
/// stopped applying while crapts still exited 0.
#[test]
fn an_ambient_reference_backend_cannot_hide_the_worktree_from_discovery() {
    if !common::isolated(
        test_path!(),
        &[("GIT_REFERENCE_BACKEND", "no-such-backend".into())],
    ) {
        return;
    }
    let dir = tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]);
    write(root, ".gitignore", "ignored.ts\n");
    write(root, "kept.ts", "");
    write(root, "ignored.ts", "");
    assert_eq!(files(root, &[]), ["kept.ts"]);
}

/// Outside a repository Git says so and discovery walks the directory, but
/// any other probe failure would silently drop the worktree's ignore rules.
#[test]
fn a_probe_failure_other_than_no_repository_is_an_input_error() {
    isolate!();
    let dir = tempdir().unwrap();
    let root = dir.path();
    write(root, ".git", "gitdir: missing-metadata\n");
    write(root, "a.ts", "");
    let error = discover(&[], &DiscoveryOptions::new(root)).unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("git rev-parse --show-toplevel"),
        "{message}"
    );
    assert!(message.contains("fatal:"), "{message}");
}
