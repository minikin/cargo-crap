import os
from pathlib import Path
import subprocess
import tempfile
import unittest
import unittest.mock
from isolated_git import LOCATION, isolated_git_env
from support import ActionTest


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


class ScriptEnvironment(ActionTest):
    def test_scripts_under_test_read_no_caller_git_config_by_default(self):
        self.assertIn("git-isolation-absent", self.command(["git", "var", "GIT_CONFIG_GLOBAL"]).stdout)
