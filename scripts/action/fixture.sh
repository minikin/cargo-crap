#!/usr/bin/env bash
# A fixture repository for the Action's scenario jobs: a small tested crate
# committed in `dir`, and, with a change named, a second commit standing for
# a pull request. Prints nothing. The base commit is `HEAD~1` when there is a
# change, `HEAD` otherwise.
#
# Usage: fixture.sh <dir> [change] [subdir]
#   subdir       put the crate in <dir>/<subdir>, with the repository at <dir>
#   regress      the pull request adds untested branches to `shipping`
#   target-dir   the base build records its OUT_DIR in BASE_TARGET_LOG
#   config-link  the head replaces a base config symlink with a regular file
#   steady       the pull request only rewords a comment
#   config-skew  the base commit's config excludes src/lib.rs, the pull
#                request's does not
#   extra        both commits hold src/extra.rs, the pull request changes it
#   lone-copy    the base commit holds a duplicate pair, the pull request
#                deletes one of the two and adds a pair of its own
#   broken-base  the base commit does not compile, the pull request fixes it
#   five-groups  the pull request adds five duplicate pairs, none like another
#   signal       the pull request nests a branch deeper and adds none, so only
#                structural signals rise
#   base-only    the base commit holds src/old.rs, the pull request deletes it
#   key-probe    as steady, with a build script and a test that append `set`
#                or `unset` to the file KEY_PROBE names, for a provider key
#   submodule    the base commit holds a submodule nobody can fetch, the pull
#                request removes it
#   small-edit   the base commit holds the untested, complex `legacy`, the pull
#                request edits the untested `fee` beside it
#   legacy-edit  the base commit holds the untested, complex `legacy`, the pull
#                request edits a literal in it
#   uncover      as small-edit, and the pull request deletes the test that
#                covered `legacy`
#   add-untested the pull request adds the untested, complex `legacy`
#   add-tested   the pull request adds `legacy` with a test covering all of it
set -euo pipefail
# shellcheck source-path=SCRIPTDIR source=isolated-git.sh
source "$(dirname "${BASH_SOURCE[0]}")/isolated-git.sh"
scratch="$(mktemp -d)"
trap 'rm -rf "$scratch"' EXIT
isolate_git "$scratch"
dir="$1"
change="${2:-}"
mkdir -p "$dir/${3:-.}/src"
cd "$dir"
git init -q
cd "${3:-.}"
commit() {
    git -c user.name=fixture -c user.email=fixture@example.com add -A
    git -c user.name=fixture -c user.email=fixture@example.com commit -q -m "$1"
}
cat > Cargo.toml <<'TOML'
[package]
name = "shop"
version = "0.1.0"
edition = "2021"

[workspace]
TOML
shipping() {
    cat <<'RUST'
/// Shipping in cents by parcel weight in grams.
pub fn shipping(grams: u32) -> u32 {
    if grams > 10_000 {
        900
    } else if grams > 2_000 {
        450
    } else {
        250
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_light_parcel_is_cheap() {
        assert_eq!(super::shipping(500), 250);
    }
}
RUST
}
copy() {
    cat <<RUST
pub fn $1(xs: &[i32]) -> Vec<i32> {
    let mut ys = Vec::new();
    for x in xs {
        if x % 2 == 1 {
            ys.push(x + 1);
        }
    }
    ys
}
RUST
}
tally() {
    cat <<RUST
pub fn $1(a: i32, b: i32) -> i32 {
    let (lo, hi) = if a < b { (a, b) } else { (b, a) };
    let mut acc = 0;
    for v in lo..hi {
        acc += match v % 4 {
            0 => v * 2,
            1 => -v,
            _ => 1,
        };
    }
    acc.max(0)
}
RUST
}
# Cyclomatic complexity 6: above CRAP 30 untested, below it tested.
legacy() {
    cat <<'RUST'
pub fn legacy(n: u32) -> u32 {
    if n > 50 {
        5
    } else if n > 40 {
        4
    } else if n > 30 {
        3
    } else if n > 20 {
        2
    } else if n > 10 {
        1
    } else {
        0
    }
}
RUST
}
legacy_test() {
    cat <<'RUST'
#[cfg(test)]
mod tests {
    #[test]
    fn every_step() {
        for (n, want) in [(60, 5), (50, 4), (40, 3), (30, 2), (20, 1), (10, 0)] {
            assert_eq!(super::legacy(n), want);
        }
    }
}
RUST
}
# Complexity 2: below CRAP 30 whatever its coverage.
fee() {
    printf 'pub fn fee(cents: u32) -> u32 {\n    if cents > 100 {\n        %s\n    } else {\n        0\n    }\n}\n' "$1"
}
# Five functions no two of which look alike, each named with `$1`.
five() {
    cat <<RUST
pub fn odd_$1(xs: &[i32]) -> Vec<i32> {
    let mut ys = Vec::new();
    for x in xs {
        if x % 2 == 1 {
            ys.push(x + 1);
        }
    }
    ys
}
RUST
    tally "range_$1"
    cat <<RUST
pub fn mask_$1(s: &str) -> String {
    let mut out = String::new();
    for ch in s.chars() {
        if ch.is_ascii_digit() {
            out.push('#');
        } else if ch.is_whitespace() {
            continue;
        } else {
            out.push(ch.to_ascii_uppercase());
        }
    }
    out
}
pub fn steps_$1(n: u64) -> u64 {
    let mut steps = 0;
    let mut m = n;
    while m != 1 && m != 0 {
        m = if m % 2 == 0 { m / 2 } else { 3 * m + 1 };
        steps += 1;
        if steps > 1000 {
            break;
        }
    }
    steps
}
pub fn trim_$1(v: &mut Vec<u8>) -> usize {
    let before = v.len();
    v.retain(|b| *b != 0);
    v.sort_unstable();
    v.dedup();
    match v.first() {
        Some(first) if *first > 10 => before - v.len() + 1,
        Some(_) => before - v.len(),
        None => 0,
    }
}
RUST
}
# The statements that append `set` or `unset` to the file KEY_PROBE names,
# for whether a provider key is in the environment.
probe_body() {
    cat <<'RUST'
        if let Ok(path) = std::env::var("KEY_PROBE") {
            let set = std::env::vars_os().any(|(name, _)| {
                let name = name.to_string_lossy();
                name.eq_ignore_ascii_case("TYPESAFE_API_KEY") || name.eq_ignore_ascii_case("OPENAI_API_KEY")
            });
            let line: &[u8] = if set { b"set\n" } else { b"unset\n" };
            let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
            std::io::Write::write_all(&mut file, line).unwrap();
        }
RUST
}
probe() {
    echo "fn main() {"
    echo '    println!("cargo:rerun-if-env-changed=KEY_PROBE");'
    echo '    println!("cargo:rerun-if-env-changed=TYPESAFE_API_KEY");'
    echo '    println!("cargo:rerun-if-env-changed=OPENAI_API_KEY");'
    probe_body
    echo "}"
}
shipping > src/lib.rs
case "$change" in
    target-dir)
        cat > build.rs <<'RUST'
fn main() {
    std::fs::write(std::env::var_os("BASE_TARGET_LOG").unwrap(), std::env::var("OUT_DIR").unwrap()).unwrap();
}
RUST
        ;;
    config-link) ln -s "$CONFIG_LINK_DIR" .cargo-crap.toml ;;
    broken-base) echo "pub fn broken() -> u32 { missing }" >> src/lib.rs ;;
    config-skew) printf 'exclude = ["src/lib.rs"]\n' > .cargo-crap.toml ;;
    extra) copy extra_one > src/extra.rs && echo "pub mod extra;" >> src/lib.rs ;;
    lone-copy) { copy one; copy two; } > src/copies.rs && echo "pub mod copies;" >> src/lib.rs ;;
    base-only) echo "pub fn old() -> u32 { 1 }" > src/old.rs && echo "pub mod old;" >> src/lib.rs ;;
    key-probe)
        probe > build.rs
        { echo "#[cfg(test)]"; echo "mod probe {"; echo "    #[test]"; echo "    fn key() {"; probe_body; echo "    }"; echo "}"; } >> src/lib.rs
        ;;
    submodule)
        printf '[submodule "vendor/gone"]\n\tpath = vendor/gone\n\turl = https://127.0.0.1:9/gone.git\n' > .gitmodules
        mkdir -p vendor/gone
        git update-index --add --cacheinfo 160000,1111111111111111111111111111111111111111,vendor/gone
        ;;
    small-edit)
        legacy > src/legacy.rs && fee 5 > src/fee.rs
        printf 'pub mod fee;\npub mod legacy;\n' >> src/lib.rs
        ;;
    legacy-edit) legacy > src/legacy.rs && echo "pub mod legacy;" >> src/lib.rs ;;
    uncover)
        { legacy; legacy_test; } > src/legacy.rs && fee 5 > src/fee.rs
        printf 'pub mod fee;\npub mod legacy;\n' >> src/lib.rs
        ;;
esac
commit base
case "$change" in
    "") exit 0 ;;
    target-dir) rm build.rs ;;
    config-link) rm .cargo-crap.toml && echo 'threshold = 12' > .cargo-crap.toml ;;
    regress)
        python3 - <<'PY'
import pathlib
p = pathlib.Path("src/lib.rs"); s = p.read_text()
s = s.replace("    if grams > 10_000 {\n        900\n", "    if grams > 50_000 {\n        2_000\n    } else if grams > 30_000 {\n        1_400\n    } else if grams > 10_000 {\n        900\n", 1)
p.write_text(s)
PY
        ;;
    steady) sed -i.bak 's|/// Shipping in cents by parcel weight in grams.|/// Shipping in cents, by weight in grams.|' src/lib.rs && rm src/lib.rs.bak ;;
    config-skew) rm .cargo-crap.toml ;;
    extra) copy extra_two > src/extra.rs ;;
    lone-copy) { copy one; tally keep_a; tally keep_b; } > src/copies.rs ;;
    broken-base) shipping > src/lib.rs ;;
    five-groups) { five a; five b; } > src/groups.rs && echo "pub mod groups;" >> src/lib.rs ;;
    signal)
        python3 - <<'PY'
import pathlib
p = pathlib.Path("src/lib.rs"); s = p.read_text()
s = s.replace("    } else if grams > 2_000 {\n        450\n    } else {\n        250\n    }\n", "    } else {\n        if grams > 2_000 {\n            450\n        } else {\n            250\n        }\n    }\n", 1)
p.write_text(s)
PY
        ;;
    base-only) rm src/old.rs && sed -i.bak '/^pub mod old;$/d' src/lib.rs && rm src/lib.rs.bak ;;
    key-probe) sed -i.bak 's|/// Shipping in cents by parcel weight in grams.|/// Shipping in cents, by weight in grams.|' src/lib.rs && rm src/lib.rs.bak ;;
    submodule) git rm -q --cached vendor/gone && rm -rf vendor .gitmodules ;;
    small-edit) fee 6 > src/fee.rs ;;
    legacy-edit) legacy | sed 's/^        5$/        7/' > src/legacy.rs ;;
    uncover) fee 6 > src/fee.rs && legacy > src/legacy.rs ;;
    add-untested) legacy > src/legacy.rs && echo "pub mod legacy;" >> src/lib.rs ;;
    add-tested) { legacy; legacy_test; } > src/legacy.rs && echo "pub mod legacy;" >> src/lib.rs ;;
    *) echo "unknown change: $change" >&2 && exit 1 ;;
esac
commit pr
