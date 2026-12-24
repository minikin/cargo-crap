#!/usr/bin/env bash
# Sourced by the Action's fixtures, never run. `isolate_git <scratch>` makes
# every later git in this shell read no system, global, XDG, template or
# inherited config, no system or user attributes and no user excludes file,
# and drops inherited repository, attribute-source, new-repository,
# namespace, pathspec, replace-object, index-version, external-diff,
# ceiling, shallow and graft overrides, so a signing key, hook, ignore pattern, GIT_DIR or
# default hash on the machine cannot fail or change a fixture. <scratch> must
# be an existing directory that outlives those calls.
isolate_git() {
    # Never created: git reads a missing file as empty, and a stray
    # `git config --global` fails instead of writing there.
    local absent="$1/git-isolation-absent"
    # An empty directory rather than an empty GIT_TEMPLATE_DIR: Windows does
    # not reliably keep an empty environment variable.
    mkdir -p "$1/git-isolation-template" || return 1
    unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_COMMON_DIR GIT_OBJECT_DIRECTORY \
        GIT_ALTERNATE_OBJECT_DIRECTORIES GIT_REFERENCE_BACKEND GIT_CONFIG GIT_CONFIG_PARAMETERS \
        GIT_ATTR_SOURCE GIT_DEFAULT_HASH GIT_DEFAULT_REF_FORMAT \
        GIT_NAMESPACE GIT_LITERAL_PATHSPECS GIT_GLOB_PATHSPECS GIT_NOGLOB_PATHSPECS \
        GIT_ICASE_PATHSPECS GIT_NO_REPLACE_OBJECTS GIT_INDEX_VERSION GIT_EXTERNAL_DIFF GIT_CEILING_DIRECTORIES \
        GIT_SHALLOW_FILE GIT_GRAFT_FILE
    export GIT_CONFIG_GLOBAL="$absent/config" GIT_CONFIG_NOSYSTEM=1 GIT_ATTR_NOSYSTEM=1 \
        GIT_TEMPLATE_DIR="$1/git-isolation-template" \
        GIT_CONFIG_COUNT=3 \
        GIT_CONFIG_KEY_0=core.excludesFile GIT_CONFIG_VALUE_0="$absent/ignore" \
        GIT_CONFIG_KEY_1=core.attributesFile GIT_CONFIG_VALUE_1="$absent/attributes" \
        GIT_CONFIG_KEY_2=core.fsmonitor GIT_CONFIG_VALUE_2=false
}

# One git under isolate_git "$FIXTURE_GIT_SCRATCH", in a subshell: the
# caller's shell, and the scripts under test it runs later, keep the
# caller's Git environment.
fixture_git() (
    isolate_git "${FIXTURE_GIT_SCRATCH:?set FIXTURE_GIT_SCRATCH before fixture_git}" && git "$@"
)
