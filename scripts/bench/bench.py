#!/usr/bin/env python3
"""How much time the coverage plan saves on real, merged pull requests.

    bench.py pulls  <project>   list the pull requests and fetch their commits
    bench.py replay <project>   ask the plan about each of them
    bench.py time   <project>   run the tests and the gate both ways on some
    bench.py report             write the tables from scripts/bench/results/

`just bench <project>` runs the first three. Only `pulls` talks to the GitHub
API (through `gh`), so the token stays away from the steps that run a
project's code. docs/benchmarks.md describes the method.
"""

import argparse
import json
import os
import platform
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
RESULTS = HERE / "results"
PROJECTS = json.loads((HERE / "projects.json").read_text())
THRESHOLDS = (30, 15)
MODES = ("cold", "cached")
# One Rust for every project that does not need a newer one. Later versions of Cargo
# moved the build directory's files, and the tests of older fd and ripgrep
# commits then fail at once, because they cannot find the program they test.
RUST = "1.96.0"
SETUPS = ("own-step", "one-step")
# Never inside this repository: Cargo would take a checkout there for a member
# of this workspace, and cargo-crap would read this project's config.
WORK = Path(os.environ.get("BENCH_DIR") or Path(tempfile.gettempdir()) / "cargo-crap-bench")


def git(repo, *args, check=True):
    done = subprocess.run(
        ["git", "-C", str(repo), *args], capture_output=True, text=True, check=False
    )
    if check and done.returncode:
        raise RuntimeError(f"git {' '.join(args[:3])}: {done.stderr.strip()}")
    return done.stdout.strip() if done.returncode == 0 else None


def save(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, indent=1) + "\n")


# --- pulls -------------------------------------------------------------------


def base_of(pull, first_parent):
    """The commit the pull request was merged onto. The base GitHub records is
    where the branch was opened, so comparing with it can count other people's
    merges. A merge commit that is the head itself was a fast-forward."""
    if first_parent is None or pull["merge_commit_sha"] == pull["head"]["sha"]:
        return pull["base"]["sha"]
    return first_parent


def into_default(base, branch):
    """A pull request keeps the branch name it was merged into, so after a
    rename the older ones still say `master`."""
    return base in (branch, "master", "main")


def pulls(name, work, count):
    slug = PROJECTS[name]["repo"]
    repo = work / name / "repo"
    if not repo.exists():
        repo.parent.mkdir(parents=True, exist_ok=True)
        subprocess.run(
            ["git", "clone", "-q", f"https://github.com/{slug}", str(repo)], check=True
        )
    branch = git(repo, "rev-parse", "--abbrev-ref", "HEAD")
    # One ref the server does not have fails a fetch of all the others.
    served = {line.split("\t")[1] for line in
              git(repo, "ls-remote", "origin", "refs/pull/*/head").splitlines()}
    found = []
    for page in range(1, 21):
        listing = json.loads(
            subprocess.check_output(
                ["gh", "api", "-X", "GET", f"repos/{slug}/pulls", "-f", "state=closed",
                 "-F", "per_page=100", "-F", f"page={page}"]
            )
        )
        merged = [p for p in listing
                  if p["merged_at"] and into_default(p["base"]["ref"], branch)
                  and f"refs/pull/{p['number']}/head" in served]
        if merged:
            refs = [f"refs/pull/{p['number']}/head" for p in merged]
            git(repo, "fetch", "-q", "--no-tags", "origin", *refs)
        for pull in merged:
            head = pull["head"]["sha"]
            parent = git(repo, "rev-parse", "-q", "--verify",
                         f"{pull['merge_commit_sha']}^1", check=False)
            base = base_of(pull, parent)
            changed = git(repo, "diff", "--name-only", f"{base}...{head}", check=False)
            if changed and any(f.endswith(".rs") for f in changed.splitlines()):
                found.append({"number": pull["number"], "head": head, "base": base})
        # A page can hold fewer than it was asked for with more to come.
        if len(found) >= count or not listing:
            break
    save(work / name / "pulls.json", {"repo": slug, "pulls": found[:count]})
    print(f"{name}: {len(found[:count])} merged pull requests that touch Rust files")


# --- replay and time ---------------------------------------------------------


def tool():
    return os.environ.get("CARGO_CRAP", str(ROOT / "target/release/cargo-crap"))


def toolchain(name):
    return PROJECTS[name].get("rust", RUST)


def environment(work, name):
    env = {k: v for k, v in os.environ.items() if k not in ("GH_TOKEN", "GITHUB_TOKEN")}
    env.update(
        CARGO_TARGET_DIR=str(work / name / "target"),
        CARGO_INCREMENTAL="0",
        CARGO_TERM_COLOR="never",
        RUSTUP_TOOLCHAIN=toolchain(name),
    )
    return env


def run(cmd, repo, env):
    start = time.monotonic()
    done = subprocess.run(
        cmd, cwd=repo, env=env, text=True, check=False,
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, errors="replace",
    )
    return time.monotonic() - start, done.returncode, done.stdout


def checkout(repo, commit):
    git(repo, "checkout", "-q", "-f", "--detach", commit)


def plan_command(base, threshold):
    return [tool(), "--workspace", "--base", base, "--coverage-plan",
            "--threshold", str(threshold)]


def replay(name, work):
    repo, env = work / name / "repo", environment(work, name)
    listed = json.loads((work / name / "pulls.json").read_text())
    rows = []
    for pull in listed["pulls"]:
        checkout(repo, pull["head"])
        row = dict(pull, seconds=[], decision={})
        for threshold in THRESHOLDS:
            seconds, code, out = run(
                [*plan_command(pull["base"], threshold), "--format", "json"], repo, env
            )
            decision = "error"
            if code in (0, 1):
                report = json.loads(out[out.index("{"):])
                decision = report["decision"]
                row["touched"] = report["counts"]["touched"]
                row["seconds"].append(round(seconds, 3))
            else:
                print(f"{name} #{pull['number']}: {out.strip()[-200:]}")
            row["decision"][str(threshold)] = decision
        rows.append(row)
    save(work / name / "replay.json", {"repo": listed["repo"], "pulls": rows})
    skipped = sum(r["decision"]["30"] == "pass" for r in rows)
    errors = sum(r["decision"]["30"] == "error" for r in rows)
    print(f"{name}: {skipped} of {len(rows)} pull requests need no coverage run, {errors} errors")
    # A few old heads may not resolve any more. More than that is a broken run.
    return 1 if errors * 10 > len(rows) else 0


def failed_tests(output):
    """How many tests failed, over every `test result:` line."""
    total = 0
    for line in output.splitlines():
        if line.startswith("test result: "):
            total += int(line.split(" failed;")[0].split()[-1])
    return total


def errors(output):
    """What went wrong, from its first error on: Cargo's last lines only say
    that something did."""
    lines = output.strip().splitlines()
    first = next((i for i, line in enumerate(lines) if line.startswith("error")), None)
    return "\n".join(lines[-10:] if first is None else lines[first:first + 15])


class Bench:
    def __init__(self, name, work):
        self.repo, self.env = work / name / "repo", environment(work, name)
        # A build directory for each side. Some tests build into it on their
        # own (trybuild), so one side's work must not help the other.
        self.targets = {side: work / name / f"target-{side}" for side in ("always", "planned")}
        self.lcov = work / name / "lcov.info"
        self.args = PROJECTS[name]["args"]

    def coverage(self, pull):
        """The tests under coverage, then the gate."""
        self.lcov.unlink(missing_ok=True)
        # `--tests` on both sides: stable Rust cannot measure doc tests.
        seconds, _, out = run(
            ["cargo", "llvm-cov", *self.args, "--tests", "--ignore-run-fail",
             "--lcov", "--output-path", str(self.lcov)],
            self.repo, self.env)
        if not self.lcov.exists() or not self.lcov.stat().st_size:
            raise RuntimeError(f"no coverage: {errors(out)}")
        gate, code, text = run(
            [tool(), "--workspace", "--lcov", str(self.lcov), "--base", pull["base"],
             "--fail-changed"], self.repo, self.env)
        if code > 1:
            raise RuntimeError(f"gate: {text.strip()[-600:]}")
        return {"seconds": seconds + gate, "failed_tests": failed_tests(out), "verdict": code}

    def tests(self):
        seconds, code, out = run(
            ["cargo", "test", *self.args, "--tests", "--no-fail-fast"], self.repo, self.env)
        failed = failed_tests(out)
        if code and not failed:
            raise RuntimeError(f"tests: {errors(out)}")
        return {"seconds": seconds, "failed_tests": failed, "verdict": 0}

    def planned(self, pull):
        """Ask first, and measure coverage only when it matters."""
        asked, code, text = run(plan_command(pull["base"], 30), self.repo, self.env)
        if code > 1:
            raise RuntimeError(f"plan: {text.strip()[-600:]}")
        row = self.coverage(pull) if code else self.tests()
        return dict(row, seconds=asked + row["seconds"], plan=asked)

    def reset(self, mode, target):
        """Cold: nothing built. Cached: the dependencies are built, and every
        workspace file is newer than its build, as a CI cache leaves it."""
        if mode == "cold":
            shutil.rmtree(target, ignore_errors=True)
            return
        shutil.rmtree(target / "cargo-crap", ignore_errors=True)
        for file in git(self.repo, "ls-files", "-z", "*.rs").split("\0"):
            path = self.repo / file
            if path.is_file() and not path.is_symlink():
                path.touch()

    def measure(self, pull, coverage_first):
        checkout(self.repo, pull["head"])
        # Downloads are no part of either side.
        run(["cargo", "fetch"], self.repo, self.env)
        row = {"number": pull["number"], "decision": pull["decision"]["30"]}
        sides = [("always", self.coverage), ("planned", self.planned)]
        if not coverage_first:
            sides.reverse()
        for mode in MODES:
            row[mode] = {}
            for side, pipeline in sides:
                self.reset(mode, self.targets[side])
                self.env["CARGO_TARGET_DIR"] = str(self.targets[side])
                row[mode][side] = {k: round(v, 2) for k, v in pipeline(pull).items()}
        return row


def machine(name):
    cpu = ""
    if Path("/proc/cpuinfo").exists():
        cpu = next((line.split(":", 1)[1].strip()
                    for line in Path("/proc/cpuinfo").read_text().splitlines()
                    if line.startswith("model name")), "")
    versions = [subprocess.run(c, capture_output=True, text=True, check=False).stdout.strip()
                for c in (["rustc", f"+{toolchain(name)}", "--version"], ["cargo", "llvm-cov", "--version"])]
    return {"system": platform.platform(), "cpu": cpu, "cores": os.cpu_count(),
            "rust": versions[0], "llvm_cov": versions[1]}


def spaced(pulls, count):
    """The pull requests in the order to time them: `count` of them spread over
    the whole list, then the ones after those, in case some do not build."""
    step = max(1, len(pulls) // count)
    return [pull for start in range(step) for pull in pulls[start::step]]


def timing(name, work, count, minutes):
    subprocess.run(["rustup", "toolchain", "install", toolchain(name), "--profile", "minimal",
                    "--component", "llvm-tools"], check=True, capture_output=True)
    listed = json.loads((work / name / "replay.json").read_text())
    usable = [p for p in listed["pulls"] if p["decision"]["30"] != "error"]
    bench, rows, dropped = Bench(name, work), [], []
    deadline = time.monotonic() + minutes * 60
    result = {"repo": listed["repo"], "args": bench.args, "machine": machine(name),
              "runs": rows, "dropped": dropped}
    for pull in spaced(usable, count):
        if len(rows) >= count or len(dropped) >= 2 * count or time.monotonic() > deadline:
            break
        try:
            rows.append(bench.measure(pull, coverage_first=len(rows) % 2 == 0))
            print(name, json.dumps(rows[-1]), flush=True)
        except RuntimeError as error:
            dropped.append({"number": pull["number"], "reason": str(error)[:600]})
            print(f"{name} #{pull['number']} dropped: {error}", flush=True)
        save(work / name / "time.json", result)
    print(f"{name}: timed {len(rows)} pull requests, dropped {len(dropped)}")
    return 0 if rows else 1


# --- report ------------------------------------------------------------------


def seconds(value):
    return f"{value:.0f} s" if value >= 10 else f"{value:.1f} s"


def spread(values):
    return f"{seconds(statistics.mean(values))} ({min(values):.0f}–{max(values):.0f})"


def summary(name, results):
    replayed = json.loads((results / name / "replay.json").read_text())["pulls"]
    timed = json.loads((results / name / "time.json").read_text())
    out = {"name": name, "runs": len(timed["runs"]), "timed": timed}
    for threshold in THRESHOLDS:
        known = [p for p in replayed if p["decision"][str(threshold)] != "error"]
        passed = sum(p["decision"][str(threshold)] == "pass" for p in known)
        out[threshold] = (passed, len(known))
    for mode in MODES:
        always = [r[mode]["always"]["seconds"] for r in timed["runs"]]
        out[mode] = {"always": always,
                     "plan": [r[mode]["planned"]["plan"] for r in timed["runs"]]}
        for setup in SETUPS:
            now = [after(r, mode, setup) for r in timed["runs"]]
            out[mode][setup] = {"now": now, "saved": 1 - sum(now) / sum(always)}
    out["timed_skips"] = sum(r["decision"] == "pass" for r in timed["runs"])
    return out


def after(row, mode, setup):
    """The time with the plan asked first. `own-step`: the tests also run in a
    step of their own, as the Action's guide says, so a skipped coverage run
    costs only the plan. `one-step`: they run plain in its place."""
    planned = row[mode]["planned"]
    if setup == "own-step" and row["decision"] == "pass":
        return planned["plan"]
    return planned["seconds"]


def percent(part, whole):
    return f"{100 * part / whole:.0f}%" if whole else "—"


def tables(results):
    rows = [summary(n, results) for n in PROJECTS if (results / n / "time.json").exists()]
    rows.sort(key=lambda r: -r[30][0] / r[30][1])
    short = ["| Project | Pull requests that skip coverage | Coverage step before "
             "| When skipped | Saved if the tests must run in its place |",
             "|---|---:|---:|---:|---:|"]
    for r in rows:
        before = statistics.mean(r["cached"]["always"])
        plan = statistics.median(r["cached"]["plan"])
        short.append(f"| {r['name']} | {percent(*r[30])} | {seconds(before)} | {seconds(plan)} "
                     f"| {100 * r['cached']['one-step']['saved']:.0f}% |")
    rates = ["| Project | Pull requests | Skipped at 30 | Skipped at 15 |", "|---|---:|---:|---:|"]
    rates += [f"| {r['name']} | {r[30][1]} | {r[30][0]} ({percent(*r[30])}) "
              f"| {r[15][0]} ({percent(*r[15])}) |" for r in rows]
    blocks = {"summary": short, "rates": rates}
    for setup in SETUPS:
        for mode in MODES:
            table = ["| Project | Runs | Skipped | Before | Now | Saved |",
                     "|---|---:|---:|---:|---:|---:|"]
            table += [f"| {r['name']} | {r['runs']} | {r['timed_skips']} "
                      f"| {spread(r[mode]['always'])} | {spread(r[mode][setup]['now'])} "
                      f"| {100 * r[mode][setup]['saved']:.0f}% |" for r in rows]
            blocks[f"{setup}-{mode}"] = table
    return blocks


def fill(text, blocks):
    """Put each block between its `<!-- bench:name -->` markers, if present."""
    for name, lines in blocks.items():
        start, end = f"<!-- bench:{name} -->\n", f"<!-- /bench:{name} -->"
        if start in text:
            before, rest = text.split(start, 1)
            text = before + start + "\n" + "\n".join(lines) + "\n\n" + end + rest.split(end, 1)[1]
    return text


def report(check):
    blocks, stale = tables(RESULTS), []
    for file in (ROOT / "README.md", ROOT / "docs/benchmarks.md"):
        text = file.read_text()
        filled = fill(text, blocks)
        if filled != text:
            stale.append(file.name)
            if not check:
                file.write_text(filled)
    if check and stale:
        print(f"{', '.join(stale)}: not what `just bench-report` writes", file=sys.stderr)
        return 1
    return 0


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("command", choices=("pulls", "replay", "time", "report"))
    parser.add_argument("project", nargs="?", choices=PROJECTS)
    parser.add_argument("--work", type=Path, default=WORK)
    parser.add_argument("--pulls", type=int, default=100, help="pull requests to replay")
    parser.add_argument("--runs", type=int, default=10, help="pull requests to time")
    parser.add_argument("--minutes", type=int, default=300, help="start no run after this")
    parser.add_argument("--check", action="store_true", help="report: fail when a table is stale")
    args = parser.parse_args()
    if args.command == "report":
        return report(args.check)
    if not args.project:
        parser.error("name a project")
    work = args.work.resolve()
    if work.is_relative_to(ROOT):
        parser.error(f"--work must be outside {ROOT}")
    if args.command == "pulls":
        pulls(args.project, work, args.pulls)
    elif args.command == "replay":
        return replay(args.project, work)
    else:
        return timing(args.project, work, args.runs, args.minutes)
    return 0


if __name__ == "__main__":
    sys.exit(main())
