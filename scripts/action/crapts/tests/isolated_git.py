import os
from pathlib import Path

# Variables that send git to another repository or history, or change how it
# lays out, reads or diffs one. Neither fixtures nor scripts under test keep
# them. From GIT_NAMESPACE on they leave no trace but the environment.
LOCATION = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_REFERENCE_BACKEND",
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
]

# Config the caller injects. Scripts under test keep it, fixtures do not.
INHERITED = LOCATION + ["GIT_CONFIG", "GIT_CONFIG_PARAMETERS"]


def script_env(**extra):
    """This process's environment for a script under test: the caller's git
    config stays, an inherited repository location or pathspec setting does
    not."""
    env = {k: v for k, v in os.environ.items() if k not in LOCATION}
    env.update(extra)
    return env


def isolated_git_env(scratch, **extra):
    """This process's environment for a fixture's own git calls: git reads no
    system, global, XDG, template or inherited config, no system or user
    attributes and no user excludes file, and inherited repository,
    attribute-source, new-repository, namespace, pathspec, replace-object,
    index-version, external-diff, ceiling, shallow and graft overrides are dropped, so a
    signing key, hook, GIT_DIR or default hash on the machine cannot fail or
    change a fixture. Scripts under test keep the caller's environment. `scratch` must
    be an existing directory that outlives the git calls.

    scripts/release/tests/isolated_git.py is the same helper for the release
    tests. This copy stays here because the Action workflow's change filter
    does not watch that one."""
    env = {k: v for k, v in os.environ.items() if k not in INHERITED}
    template = Path(scratch) / "git-isolation-template"
    template.mkdir(exist_ok=True)
    # Never created: git reads a missing file as empty, and a stray
    # `git config --global` fails instead of writing there.
    absent = Path(scratch) / "git-isolation-absent"
    env.update(
        GIT_CONFIG_GLOBAL=str(absent / "config"),
        GIT_CONFIG_NOSYSTEM="1",
        GIT_ATTR_NOSYSTEM="1",
        GIT_TEMPLATE_DIR=str(template),
        GIT_CONFIG_COUNT="3",
        GIT_CONFIG_KEY_0="core.excludesFile",
        GIT_CONFIG_VALUE_0=str(absent / "ignore"),
        GIT_CONFIG_KEY_1="core.attributesFile",
        GIT_CONFIG_VALUE_1=str(absent / "attributes"),
        # A host's file-system monitor would add a round trip to every fixture command.
        GIT_CONFIG_KEY_2="core.fsmonitor",
        GIT_CONFIG_VALUE_2="false",
    )
    env.update(extra)
    return env
