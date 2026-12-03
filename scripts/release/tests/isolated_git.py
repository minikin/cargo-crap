import os
from pathlib import Path

INHERITED = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_REFERENCE_BACKEND",
    "GIT_CONFIG",
    "GIT_CONFIG_PARAMETERS",
    "GIT_ATTR_SOURCE",
    "GIT_DEFAULT_HASH",
    "GIT_DEFAULT_REF_FORMAT",
]


def isolated_git_env(scratch, **extra):
    """This process's environment for a fixture's own git calls: git reads no
    system, global, XDG, template or inherited config, no system or user
    attributes and no user excludes file, and inherited repository,
    attribute-source and new-repository overrides are dropped, so a signing
    key, hook, GIT_DIR or default hash on the machine cannot fail or change a
    fixture. Scripts under test keep the caller's environment. `scratch` must
    be an existing directory that outlives the git calls."""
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
        GIT_CONFIG_COUNT="2",
        GIT_CONFIG_KEY_0="core.excludesFile",
        GIT_CONFIG_VALUE_0=str(absent / "ignore"),
        GIT_CONFIG_KEY_1="core.attributesFile",
        GIT_CONFIG_VALUE_1=str(absent / "attributes"),
    )
    env.update(extra)
    return env
