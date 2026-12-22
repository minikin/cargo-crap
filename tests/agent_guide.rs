//! The pages written for coding agents, checked against the binary and the
//! repository: `docs/agent-guide.md`, the README prompt, `AGENTS.md` and
//! `llms.txt`. `scripts/gates/agent-guide.sh` runs the guide's example.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use assert_cmd::Command;

const GUIDE: &str = "docs/agent-guide.md";
const RAW: &str = "https://raw.githubusercontent.com/minikin/cargo-crap/main/";
const BLOB: &str = "https://github.com/minikin/cargo-crap/blob/main/";

fn repo_path(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(relative)
}

/// A file with Unix line endings, whatever the checkout gave it.
fn read(relative: &str) -> String {
    fs::read_to_string(repo_path(relative))
        .unwrap_or_else(|e| panic!("reading {relative}: {e}"))
        .replace("\r\n", "\n")
}

/// The anchor GitHub gives a heading.
fn anchor(heading: &str) -> String {
    heading
        .trim_start_matches('#')
        .trim()
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'))
        .map(|c| if c == ' ' { '-' } else { c })
        .collect()
}

/// Every link target in a page: `](target)` and `<https://target>`.
fn links(text: &str) -> Vec<&str> {
    let inline = text.split("](").skip(1).filter_map(|r| r.split(')').next());
    let bare = text
        .split("<https://")
        .skip(1)
        .filter_map(|r| r.split('>').next());
    inline.chain(bare).collect()
}

/// The code a page tells the reader to run: fenced blocks and inline spans.
fn code(text: &str) -> Vec<&str> {
    let mut spans = Vec::new();
    for (i, part) in text.split("```").enumerate() {
        if i % 2 == 1 {
            spans.extend(part.lines().skip(1));
        } else {
            spans.extend(part.split('`').skip(1).step_by(2));
        }
    }
    spans
}

/// The long flags in the commands that start with `prefix`.
fn flags_after(
    text: &str,
    prefix: &str,
) -> BTreeSet<String> {
    code(text)
        .into_iter()
        .filter_map(|line| line.trim().strip_prefix(prefix))
        .flat_map(|rest| rest.split_whitespace())
        .filter_map(|word| word.strip_prefix("--"))
        .map(|flag| flag.split('=').next().unwrap_or(flag).to_owned())
        .collect()
}

fn help_flags() -> BTreeSet<String> {
    let out = Command::cargo_bin("cargo-crap")
        .expect("the binary is built")
        .arg("--help")
        .output()
        .expect("--help runs");
    String::from_utf8(out.stdout)
        .expect("help is UTF-8")
        .lines()
        // Flags are indented by two or six spaces, descriptions by ten.
        .filter(|l| l.len() - l.trim_start().len() <= 6)
        .filter_map(|l| l.trim_start().strip_prefix('-'))
        .filter_map(|l| l.split_once("--").map(|(_, f)| f).or(l.strip_prefix('-')))
        .filter_map(|f| f.split_whitespace().next())
        .map(str::to_owned)
        .collect()
}

#[test]
fn links_in_the_agent_pages_resolve() {
    for page in [GUIDE, "AGENTS.md", "llms.txt"] {
        let text = read(page);
        let dir = repo_path(page)
            .parent()
            .expect("a page has a directory")
            .to_owned();
        let found = links(&text);
        assert!(!found.is_empty(), "{page} has no links");
        for link in found {
            let full = format!("https://{link}");
            let target = [RAW, BLOB]
                .iter()
                .find_map(|base| link.strip_prefix(base).or(full.strip_prefix(base)));
            let (path, fragment) = match target {
                Some(path) => (repo_path(path.split('#').next().unwrap_or(path)), None),
                None if link.starts_with("http") => panic!("{page}: cannot check {link}"),
                None => {
                    let (file, fragment) = link.split_once('#').unwrap_or((link, ""));
                    let path = if file.is_empty() {
                        repo_path(page)
                    } else {
                        dir.join(file)
                    };
                    (path, Some(fragment).filter(|f| !f.is_empty()))
                },
            };
            let text =
                fs::read_to_string(&path).unwrap_or_else(|e| panic!("{page} links to {link}: {e}"));
            if let Some(fragment) = fragment {
                assert!(
                    text.lines()
                        .any(|l| l.starts_with('#') && anchor(l) == fragment),
                    "{page} links to {link}, which has no such heading"
                );
            }
        }
    }
}

#[test]
fn the_guide_has_no_relative_link_out_of_itself() {
    // It is read as a raw file and from a copy, where `../x.md` goes nowhere.
    for link in links(&read(GUIDE)) {
        assert!(
            link.starts_with('#') || link.starts_with("http") || link.starts_with("github.com/"),
            "{link}"
        );
    }
}

#[test]
fn every_flag_in_the_guide_exists() {
    let guide = read(GUIDE);
    let rust = guide
        .split("\n## TypeScript and JavaScript")
        .next()
        .expect("a first part");
    let used = flags_after(rust, "cargo crap ");
    let known = help_flags();
    assert!(used.len() >= 6, "found only {used:?}");
    let unknown: Vec<_> = used.difference(&known).collect();
    assert!(
        unknown.is_empty(),
        "the guide names flags that do not exist: {unknown:?}"
    );
}

#[test]
fn the_guide_fits_one_reading() {
    let words = read(GUIDE).split_whitespace().count();
    assert!(words < 2_500, "the guide has {words} words");
}

#[test]
fn the_readme_prompt_points_at_the_guide() {
    let readme = read("README.md");
    let section = readme
        .split_once("\n## Give this to your coding agent\n")
        .expect("the README has the section")
        .1;
    assert!(
        !readme[..readme.len() - section.len()].contains("\n## Install"),
        "it comes before Install"
    );
    let prompt = section
        .split("```")
        .nth(1)
        .expect("the section has a prompt");
    assert!(prompt.contains(&format!("{RAW}{GUIDE}")));
    assert!(prompt.contains("\nMy task: "));
}

#[test]
fn llms_txt_lists_the_guide_first() {
    let text = read("llms.txt");
    let mut lines = text.lines().filter(|l| !l.is_empty());
    assert!(lines.next().is_some_and(|l| l.starts_with("# ")));
    assert!(lines.next().is_some_and(|l| l.starts_with("> ")));
    assert_eq!(links(&text)[0], format!("{RAW}{GUIDE}"));
}

#[test]
fn every_recipe_agents_md_names_exists() {
    let justfile = read("Justfile");
    let recipes: Vec<_> = code(&read("AGENTS.md"))
        .into_iter()
        .filter_map(|l| l.trim().strip_prefix("just ")?.split_whitespace().next())
        .map(str::to_owned)
        .collect();
    assert!(recipes.len() >= 4, "found only {recipes:?}");
    for recipe in recipes {
        assert!(
            justfile
                .lines()
                .any(|l| l.split([' ', ':']).next() == Some(&recipe) && l.contains(':')),
            "no recipe {recipe}"
        );
    }
}

fn cmd() -> Command {
    Command::cargo_bin("cargo-crap").expect("the binary is built")
}

// Spec 66, "The guide is printed".
#[test]
fn the_guide_is_printed() {
    let dir = tempfile::tempdir().expect("a directory");
    for args in [&["--agent-guide"][..], &["crap", "--agent-guide"]] {
        cmd()
            .current_dir(dir.path())
            .args(args)
            .assert()
            .code(0)
            .stdout(read(GUIDE))
            .stderr("");
    }
}

// Spec 66, "A broken config does not stop it".
#[test]
fn a_broken_config_does_not_stop_the_guide() {
    let dir = tempfile::tempdir().expect("a directory");
    fs::write(dir.path().join(".cargo-crap.toml"), "no-such-key = 1\n").expect("the config");
    // The config does stop a scoring run, so the check below means something.
    cmd().current_dir(dir.path()).assert().code(2);
    cmd()
        .current_dir(dir.path())
        .arg("--agent-guide")
        .assert()
        .code(0)
        .stdout(read(GUIDE));
}

// Spec 66, "Another flag with it is refused".
#[test]
fn another_flag_with_the_guide_is_refused() {
    let own = ["agent-guide", "help", "version"];
    let others: Vec<_> = help_flags()
        .into_iter()
        .filter(|f| !own.contains(&f.as_str()))
        .collect();
    assert!(others.len() > 25, "found only {others:?}");
    for flag in others {
        // Every value parses for at least one of these; a switch takes none.
        let refused = ["1", "json", "skip", "crap"].iter().any(|value| {
            [vec![format!("--{flag}")], vec![format!("--{flag}={value}")]]
                .iter()
                .any(|args| {
                    let out = cmd()
                        .arg("--agent-guide")
                        .args(args)
                        .output()
                        .expect("it runs");
                    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
                    assert_eq!(out.status.code(), Some(2), "--{flag}: {stderr}");
                    assert!(out.stdout.is_empty(), "--{flag} printed something");
                    stderr.contains("cannot be used with")
                        && stderr.contains("--agent-guide")
                        && stderr.contains(&format!("--{flag}"))
                })
        });
        assert!(refused, "--{flag} is not refused by name");
    }
}

// Spec 66, "The published crate holds the guide".
#[test]
fn the_published_crate_holds_the_guide_and_no_other_page() {
    let out = std::process::Command::new(env!("CARGO"))
        .args(["package", "--list", "--allow-dirty", "--offline"])
        .args(["--package", "cargo-crap"])
        .current_dir(repo_path("."))
        .output()
        .expect("cargo runs");
    let listed = String::from_utf8(out.stdout).expect("paths are UTF-8");
    let pages: Vec<_> = listed
        .lines()
        .map(|l| l.replace('\\', "/"))
        .filter(|l| l.starts_with("docs/"))
        .collect();
    assert_eq!(pages, [GUIDE], "{}", String::from_utf8_lossy(&out.stderr));
}
