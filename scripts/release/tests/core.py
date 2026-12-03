import io
import json
import os
import subprocess
import tarfile
import tempfile
import threading
import unittest
import unittest.mock
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from isolated_git import LOCATION, isolated_git_env, script_env

SCRIPTS = Path(__file__).resolve().parents[1]
ROOT = SCRIPTS.parents[1]
CORE = "crates/cargo-crap-core"
TAG = "cargo-crap-core-v0.2.0"
PACKAGES = json.loads((ROOT / "npm/crapts/package.json").read_text())[
    "optionalDependencies"
]


class CoreRelease(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.base = Path(tmp.name)
        self.repo = self.base / "repo"
        self.repo.mkdir()
        self.remote = self.base / "origin.git"
        self.status = 404
        self.archive = b""
        self.uploads = 0
        case = self

        class Registry(BaseHTTPRequestHandler):
            def do_GET(self):
                if not self.headers.get("User-Agent") or not self.path.startswith(
                    "/crates/cargo-crap-core/0.2.0"
                ):
                    self.send_error(400)
                    return
                self.send_response(case.status)
                self.end_headers()
                self.wfile.write(
                    case.archive if self.path.endswith("/download") else b"{}"
                )

            def do_PUT(self):
                case.uploads += 1
                case.status = 200
                self.send_response(200)
                self.end_headers()

            def log_message(self, *_):
                pass

        server = ThreadingHTTPServer(("127.0.0.1", 0), Registry)
        threading.Thread(
            target=server.serve_forever, kwargs={"poll_interval": 0.02}, daemon=True
        ).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        self.api = f"http://127.0.0.1:{server.server_port}"
        self.env = script_env()
        self.git_env = isolated_git_env(self.base)
        self.env["CARGO_NET_OFFLINE"] = "true"
        self.env["TEST_API"] = self.api
        self.env["REAL_CARGO"] = subprocess.check_output(
            ["rustup", "which", "cargo"], text=True
        ).strip()
        self.env["PATH"] = str(self.base) + os.pathsep + self.env["PATH"]
        stub = self.base / "cargo"
        stub.write_text(
            '#!/bin/sh\nif [ "$1" = publish ]; then\n'
            '  curl -fsS -X PUT "$TEST_API/upload" || exit 1\n'
            '  if [ -n "${RACE_COMMIT:-}" ]; then git push origin "$RACE_COMMIT:refs/tags/'
            + TAG
            + '" && exit 1; fi\n'
            '  exit 0\nfi\nexec "$REAL_CARGO" "$@"\n'
        )
        stub.chmod(0o755)
        self.git("init", "--quiet", "--bare", str(self.remote))
        self.git("init", "--quiet", "-b", "main")
        self.git("remote", "add", "origin", str(self.remote))
        author = subprocess.check_output(
            ["git", "-C", str(ROOT), "log", "-1", "--format=%an%n%ae"],
            env=self.git_env,
            text=True,
        ).splitlines()
        self.git("config", "user.name", author[0])
        self.git("config", "user.email", author[1])
        self.git("config", "commit.gpgsign", "false")
        self.git("config", "tag.gpgsign", "false")
        self.write(
            "Cargo.toml",
            '[workspace]\nmembers=["crates/cargo-crap-core"]\nresolver="2"\n'
            '[workspace.package]\nlicense="MIT"\n[workspace.lints.rust]\nunsafe_code="warn"\n'
            '[workspace.dependencies]\nanyhow="1"\nsyn="2"\n',
        )
        self.write(
            CORE + "/Cargo.toml",
            '[package]\nname="cargo-crap-core"\nversion="0.2.0"\nedition="2021"\n'
            "license.workspace=true\n[dependencies]\nanyhow.workspace=true\n[lints]\nworkspace=true\n",
        )
        self.write(CORE + "/src/lib.rs", "pub const VALUE: usize = 7;\n")
        self.write(".gitignore", "/target/\n")
        self.cmd(["cargo", "generate-lockfile", "--offline"])
        self.commit()
        self.initial = self.git("rev-parse", "HEAD").strip()
        self.git("push", "-q", "origin", "main")
        self.git(
            "--git-dir=" + str(self.remote), "symbolic-ref", "HEAD", "refs/heads/main"
        )

    def cmd(self, args, check=True, env=None):
        result = subprocess.run(
            args,
            check=False,
            cwd=self.repo,
            env=self.env if env is None else env,
            capture_output=True,
            text=True,
        )
        if check and result.returncode:
            self.fail(f"{args}: {result.stderr}")
        return result

    def git(self, *args):
        return self.cmd(["git", *args], env=self.git_env).stdout

    def write(self, path, data):
        dest = self.repo / path
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_text(data)

    def commit(self):
        self.git("add", ".")
        self.git("commit", "-qm", "Release fixture")

    def helper(self, name, *args, code=0, message=()):
        res = self.cmd(["bash", str(SCRIPTS / (name + ".sh")), *args], False)
        self.assertEqual(res.returncode, code, (res.stdout, res.stderr))
        if isinstance(message, str):
            message = (message,)
        for part in message:
            self.assertIn(part, res.stderr if code else res.stdout)
        return res.stdout.strip()

    def check(self, **kw):
        return self.helper("check-core", "--api-base", self.api, **kw)

    def publish(self, *args, **kw):
        return self.helper("publish-core", "--api-base", self.api, *args, **kw)

    def tag(self):
        self.git("tag", TAG)
        self.git("push", "-q", "origin", TAG)

    def test_release_scripts_keep_the_callers_git_config_and_fixture_git_does_not(self):
        script = self.cmd(["git", "var", "GIT_CONFIG_GLOBAL"]).stdout
        fixture = self.git("var", "GIT_CONFIG_GLOBAL")
        self.assertNotIn("git-isolation-absent", script)
        self.assertIn("git-isolation-absent", fixture)

    def test_release_scripts_ignore_an_inherited_repository_location_and_pathspec_magic(self):
        elsewhere = self.base / "elsewhere"
        elsewhere.mkdir()
        hostile = {
            "GIT_DIR": str(elsewhere / ".git"),
            "GIT_WORK_TREE": str(elsewhere),
            "GIT_ICASE_PATHSPECS": "1",
            "GIT_SHALLOW_FILE": str(elsewhere / "shallow"),
        }
        with unittest.mock.patch.dict(os.environ, hostile):
            self.setUp()
        self.check(message="unpublished")
        self.tag()
        self.status = 200
        self.check(message="published")

    def test_core_release_check_detects_unpublished_versions_tag_conflicts_and_fails_closed_on_errors(
        self,
    ):
        self.check(message="unpublished")
        self.status = 200
        self.check(code=1, message=(TAG, "--recover-tag"))
        self.status = 404
        self.tag()
        self.check(code=1, message=(TAG, "404"))
        self.publish(code=1, message=(TAG, "404"))
        self.status = 503
        self.check(code=1, message="503")
        self.assertEqual(self.uploads, 0)

    def test_core_diff_check_stops_a_release_when_published_core_has_local_or_inherited_manifest_edits(
        self,
    ):
        member = CORE + "/Cargo.toml"
        self.write(
            member,
            (self.repo / member).read_text()
            + "[dev-dependencies]\nsyn.workspace=true\n"
            "[build-dependencies]\nquote.workspace=true\n"
            "[target.'cfg(unix)'.dependencies]\nlibc.workspace=true\n",
        )
        root = self.repo / "Cargo.toml"
        self.write("Cargo.toml", root.read_text() + 'quote="1"\nlibc="0.2"\n')
        self.commit()
        self.tag()
        self.status = 200
        for path, before, after in [
            (CORE + "/src/lib.rs", "7", "8"),
            ("Cargo.toml", 'anyhow="1"', 'anyhow="1.0"'),
            ("Cargo.toml", 'syn="2"', 'syn="2.0"'),
            ("Cargo.toml", 'quote="1"', 'quote="1.0"'),
            ("Cargo.toml", 'libc="0.2"', 'libc="0.2.0"'),
            ("Cargo.toml", 'license="MIT"', 'license="ISC"'),
            ("Cargo.toml", '"warn"', '"deny"'),
        ]:
            with self.subTest(path=path, before=before):
                current = (self.repo / path).read_text()
                self.write(path, current.replace(before, after))
                self.commit()
                drift = "inherited manifest" if path == "Cargo.toml" else "core tree"
                self.check(code=1, message=(TAG, "0.2.0", drift, "bump"))
                self.write(path, current)
                self.commit()

    def test_core_diff_check_passes_when_the_published_core_matches_its_tag_even_in_a_shallow_checkout(
        self,
    ):
        self.tag()
        self.status = 200
        self.write(
            "Cargo.toml",
            (self.repo / "Cargo.toml").read_text().replace('syn="2"', 'syn="1"'),
        )
        self.write("src/main.rs", "fn main() {}")
        self.commit()
        self.git("push", "-q", "origin", "main")
        self.git("tag", "unrelated")
        self.git("push", "-q", "origin", "unrelated")
        for command in ("check-core", "publish-core"):
            with self.subTest(command=command):
                shallow = self.base / command
                self.git(
                    "clone",
                    "--no-tags",
                    "--depth=1",
                    self.remote.as_uri(),
                    str(shallow),
                )
                self.repo = shallow
                self.assertEqual(self.git("tag"), "")
                self.helper(command, "--api-base", self.api, message="published")
                self.assertEqual(self.git("tag").splitlines(), [TAG])
                self.assertEqual(
                    self.git("rev-parse", TAG + "^{commit}").strip(), self.initial
                )
        self.assertEqual(self.uploads, 0)

    def package(self):
        target = self.base / "package-target"
        self.cmd(
            [
                "cargo",
                "package",
                "--locked",
                "--offline",
                "-p",
                "cargo-crap-core",
                "--target-dir",
                str(target),
            ]
        )
        return (target / "package/cargo-crap-core-0.2.0.crate").read_bytes()

    def test_core_publication_handles_interruption_recovery_and_competing_releases_safely(
        self,
    ):
        archive = self.package()
        self.status = 200
        self.check(code=1, message=(TAG, "--recover-tag"))
        for name, replacement, diagnostic in [
            ("src/lib.rs", b"bad", "packaged contents differ"),
            (
                ".cargo_vcs_info.json",
                b'{"git":{"sha1":"' + b"f" * 40 + b'"}}',
                "f" * 40,
            ),
            (".cargo_vcs_info.json", None, ".cargo_vcs_info.json"),
            (
                ".cargo_vcs_info.json",
                json.dumps({"git": {"sha1": self.initial, "dirty": True}}).encode(),
                "invalid source commit metadata",
            ),
            (
                ".cargo_vcs_info.json",
                b'{"git":{"sha1":"short"}}',
                "invalid source commit metadata",
            ),
        ]:
            dest = io.BytesIO()
            with (
                tarfile.open(fileobj=io.BytesIO(archive)) as old,
                tarfile.open(fileobj=dest, mode="w:gz") as new,
            ):
                for member in old:
                    data = old.extractfile(member).read()
                    if member.name.split("/", 1)[1] == name:
                        if replacement is None:
                            continue
                        data = replacement
                    member.size = len(data)
                    new.addfile(member, io.BytesIO(data))
            self.archive = dest.getvalue()
            self.publish("--recover-tag", code=1, message=diagnostic)
            self.assertEqual(self.git("ls-remote", "--tags", "origin"), "")
        self.archive = archive
        self.write("frontend", "release")
        self.commit()
        self.publish("--recover-tag")
        self.assertEqual(self.git("rev-parse", TAG + "^{commit}").strip(), self.initial)
        self.publish()
        self.assertEqual(self.uploads, 0)

    def test_recovery_requires_publication_and_preserves_an_existing_tag(self):
        self.publish("--recover-tag", code=1, message=(TAG, "unpublished"))
        self.assertEqual(self.git("ls-remote", "--tags", "origin"), "")
        self.tag()
        self.status = 200
        self.publish("--recover-tag", message="published")
        self.assertEqual(
            self.git("ls-remote", "--tags", "origin").split(),
            [self.initial, "refs/tags/" + TAG],
        )
        self.assertEqual(self.uploads, 0)

    def test_recovery_tags_the_verified_source_but_rejects_core_drift_at_head(self):
        self.archive = self.package()
        self.status = 200
        self.write(CORE + "/src/lib.rs", "pub fn changed() {}")
        self.commit()
        self.publish("--recover-tag", code=1, message=(TAG, "core tree", "bump"))
        self.assertEqual(
            self.git("ls-remote", "--tags", "origin").split(),
            [self.initial, "refs/tags/" + TAG],
        )
        self.assertEqual(self.uploads, 0)

    def test_competing_release_rechecks_core_tree_and_inherited_fields_after_upload_race(
        self,
    ):
        self.env["RACE_COMMIT"] = self.initial
        self.write("frontend", "release")
        self.commit()
        self.publish()
        self.assertEqual(self.uploads, 1)
        self.publish()
        self.assertEqual(self.uploads, 1)

    def test_competing_release_with_different_core_fails_closed(self):
        self.env["RACE_COMMIT"] = self.initial
        self.write(CORE + "/src/lib.rs", "pub fn different() {}")
        self.commit()
        self.publish(code=1, message="bump")

    def test_competing_upload_waits_for_tag_publication_without_reupload(self):
        self.status = 200
        worker = threading.Timer(0.5, self.tag)
        worker.start()
        self.addCleanup(worker.join)
        self.publish()
        self.assertEqual(self.uploads, 0)

    def test_unpublished_core_uploads_once_and_tags_head(self):
        self.publish()
        self.check(message="published")
        self.publish()
        self.assertEqual(self.uploads, 1)
        self.assertIn(self.initial, self.git("ls-remote", "--tags", "origin"))

    def test_release_tag_check_enforces_exact_version_agreement_and_classifies_prerelease_and_major_version(
        self,
    ):
        self.write("Cargo.toml", '[package]\nversion="0.9.0"\n')
        self.write("action.yml", 'inputs:\n  version:\n    default: "0.9.0"\n')
        self.helper("check-tag", "cargo-crap", "v0.9.0", message="version=0.9.0")
        self.helper("check-tag", "cargo-crap", "v0.9.1", code=1, message="Cargo.toml")
        self.write("Cargo.toml", '[package]\nversion="0.10.0-rc.1"\n')
        self.helper("check-tag", "cargo-crap", "v0.10.0-rc.1", code=1, message="action.yml: version pin")
        self.write("action.yml", 'inputs:\n  version:\n    default: "0.10.0-rc.1"\n')
        result = self.helper("check-tag", "cargo-crap", "v0.10.0-rc.1")
        self.assertIn("is_prerelease=true", result.splitlines())
        self.write("action.yml", "inputs:\n  other:\n    default: x\n")
        self.helper("check-tag", "cargo-crap", "v0.10.0-rc.1", code=1, message="action.yml: expected one")
        for version in ["0.1.0-rc.1", "0.1.0", "1.0.0", "2.0.0", "1.0.0-alpha-1"]:
            self.write("crates/crapts/Cargo.toml", f'[package]\nversion="{version}"\n')
            pkg = {
                "version": version,
                "optionalDependencies": dict.fromkeys(PACKAGES, version),
            }
            self.write("npm/crapts/package.json", json.dumps(pkg))
            action = 'inputs:\n  version:\n    default: "' + version + '"\n'
            self.write("actions/crapts/action.yml", action)
            output = self.base / "outputs"
            output.write_text("")
            self.env["GITHUB_OUTPUT"] = str(output)
            result = self.helper("check-tag", "crapts", "crapts-v" + version)
            self.assertEqual(
                result.splitlines(),
                [
                    f"version={version}",
                    "major=" + version.split(".")[0],
                    "is_prerelease=" + str("-" in version).lower(),
                ],
            )
            self.assertEqual(output.read_text().strip(), result)
            self.write("actions/crapts/action.yml", action.replace(version, "0.0.9"))
            output.write_text("")
            self.helper("check-tag", "crapts", "crapts-v" + version, code=1, message="actions/crapts/action.yml")
            self.assertEqual(output.read_bytes(), b"")
            self.write("actions/crapts/action.yml", action)
        for tag in [
            "crapts-v1",
            "v1.0.0",
            "crapts-v00.1.0",
            "crapts-v1.0.0+x",
            "crapts-v1.0.0-01",
            "crapts-v1.0.0-a..b",
        ]:
            self.helper("check-tag", "crapts", tag, code=1)
        self.helper(
            "check-tag",
            "crapts",
            "crapts-v1.2.0",
            code=1,
            message="crates/crapts/Cargo.toml",
        )
        pkg["optionalDependencies"].pop(next(iter(PACKAGES)))
        self.write("npm/crapts/package.json", json.dumps(pkg))
        self.helper(
            "check-tag",
            "crapts",
            "crapts-v" + version,
            code=1,
            message="npm/crapts/package.json",
        )


# The variables a fixture's git drops that leave no other trace in the probe,
# so it reads them from the environment git hands an alias.
UNSET_ONLY = set(LOCATION[LOCATION.index("GIT_NAMESPACE"):])


def assignments(output, names):
    """The lines of `output` that assign one of `names`."""
    return "\n".join(line for line in output.splitlines() if line.partition("=")[0] in names)


def hostile_git_env(h):
    """Every route by which a caller's environment reaches git, each aimed at
    something a fixture must not see: a marker key in every config source, a
    failing signer, a `*.rs` ignore, a `hostile` attribute, repository and
    attribute-source overrides that do not exist, namespace, pathspec,
    replace-object, index-version, external-diff, ceiling, shallow and graft settings, and
    sha256 and reftable defaults for new repositories."""
    (h / "xdg/git").mkdir(parents=True)
    (h / "template").mkdir()
    for source in ["global", "system", "config", "template/config"]:
        (h / source).write_text(
            f"[fixture]\n\thostile = {source}\n[commit]\n\tgpgsign = true\n[gpg]\n\tprogram = false\n"
        )
    (h / "xdg/git/ignore").write_text("*.rs\n")
    (h / "xdg/git/attributes").write_text("* hostile\n")
    return {
        "GIT_CONFIG_GLOBAL": str(h / "global"),
        "GIT_CONFIG_SYSTEM": str(h / "system"),
        "GIT_CONFIG": str(h / "config"),
        "XDG_CONFIG_HOME": str(h / "xdg"),
        "GIT_TEMPLATE_DIR": str(h / "template"),
        "GIT_DIR": str(h / "elsewhere.git"),
        "GIT_WORK_TREE": str(h),
        "GIT_INDEX_FILE": str(h / "index"),
        "GIT_COMMON_DIR": str(h / "common"),
        "GIT_OBJECT_DIRECTORY": str(h / "objects"),
        "GIT_ALTERNATE_OBJECT_DIRECTORIES": str(h / "alternates"),
        "GIT_REFERENCE_BACKEND": "no-such-backend",
        "GIT_ATTR_SOURCE": "no-such-tree",
        "GIT_DEFAULT_HASH": "sha256",
        "GIT_DEFAULT_REF_FORMAT": "reftable",
        "GIT_NAMESPACE": "hostile",
        "GIT_LITERAL_PATHSPECS": "1",
        "GIT_GLOB_PATHSPECS": "1",
        "GIT_NOGLOB_PATHSPECS": "1",
        "GIT_ICASE_PATHSPECS": "1",
        "GIT_NO_REPLACE_OBJECTS": "1",
        "GIT_INDEX_VERSION": "4",
        "GIT_EXTERNAL_DIFF": "false",
        "GIT_CEILING_DIRECTORIES": str(h / "ceiling"),
        "GIT_SHALLOW_FILE": str(h / "shallow"),
        "GIT_GRAFT_FILE": str(h / "graft"),
        "GIT_CONFIG_NOSYSTEM": "0",
        "GIT_CONFIG_PARAMETERS": "'fixture.hostile'='parameters' 'commit.gpgsign'='true' 'gpg.program'='false'",
    }


class IsolatedGit(unittest.TestCase):
    def test_fixture_git_sees_nothing_the_callers_environment_sets(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        base = Path(tmp.name).resolve()
        probe = base / "probe"
        with unittest.mock.patch.dict(os.environ, hostile_git_env(base / "hostile")):
            env = isolated_git_env(base)

        def git(*args, cwd=probe):
            result = subprocess.run(["git", *args], cwd=cwd, env=env, capture_output=True, text=True)
            return (result.stdout + result.stderr).strip()

        self.assertEqual(git("init", "-q", str(probe), cwd=base), "")
        (probe / "x.rs").write_text("")
        seen = {
            "config": git("config", "--get-all", "fixture.hostile"),
            "hash": git("rev-parse", "--show-object-format"),
            "reftable": (probe / ".git/reftable").exists(),
            "gitdir": Path(git("rev-parse", "--absolute-git-dir")),
            # Git before 2.42 refuses `git var GIT_ATTR_SYSTEM` and lists no such
            # line, so there this row checks nothing.
            "system-attributes": assignments(git("var", "-l"), {"GIT_ATTR_SYSTEM"}),
            "exported": assignments(git("-c", "alias.env=!env", "env"), UNSET_ONLY),
            "fsmonitor": git("config", "core.fsmonitor"),
            "ignored": git("check-ignore", "x.rs"),
            "attribute": git("check-attr", "hostile", "--", "x.rs"),
            "commit": git("-c", "user.name=f", "-c", "user.email=f@e", "commit", "-q", "--allow-empty", "-m", "probe"),
        }
        self.assertEqual(
            seen,
            {
                "config": "",
                "hash": "sha1",
                "reftable": False,
                "gitdir": probe / ".git",
                "system-attributes": "",
                "exported": "",
                "fsmonitor": "false",
                "ignored": "",
                "attribute": "x.rs: hostile: unspecified",
                "commit": "",
            },
        )


if __name__ == "__main__":
    unittest.main()
