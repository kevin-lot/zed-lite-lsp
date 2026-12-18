# shellcheck shell=bash
# The release version of the server. local:package and local:test-release source this file.

# The folder of the project. The tasks that source this file use it.
# shellcheck disable=SC2034
readonly PROJECT_PATH="${MISE_PROJECT_ROOT:-${PWD}}"

# The sync of Hardening updates this copy, not RELEASE_FORM below.
readonly CREATE_RELEASE_PATH="${PROJECT_PATH}/mise-tasks/generated/hardening/create-release"
# The form of a release tag in generated:hardening:create-release. Another tag (v1.0.0-rc1,
# v1.2.3.4) is not a release.
readonly RELEASE_FORM='^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$'

fail() {
  echo "release: $1" >&2
  exit 1
}

# The highest release tag, or nothing. The arguments are options of git tag. grep fails when there
# is no release tag.
highest_release_tag() {
  local tags
  tags="$(git tag --sort=version:refname "$@")" || return
  { grep --extended-regexp "${RELEASE_FORM}" <<<"${tags}" || true; } | tail --lines=1
}

# Stops when Hardening changed the form of a release tag: the server must print the tag of the
# release.
require_same_release_form() {
  if ! grep --fixed-strings --line-regexp --quiet "readonly RELEASE_FORM='${RELEASE_FORM}'" \
    "${CREATE_RELEASE_PATH}"; then
    fail "RELEASE_FORM is not the same as in ${CREATE_RELEASE_PATH}. Copy it from there."
  fi
}

# The version of the server, without the v. create-release takes the highest release tag of the
# commit: the server prints the same. A commit with no release tag gets the version of the last
# release, with the number of commits after it. The callers run this function in a command
# substitution, where errexit is off: thus each step returns its failure.
server_version() {
  local base described tag
  tag="$(highest_release_tag --points-at=HEAD)" || return
  if [[ -n "${tag}" ]]; then
    echo "${tag#v}"
    return
  fi
  base="$(highest_release_tag --merged=HEAD)" || return
  if [[ -z "${base}" ]]; then
    fail "No release tag in the history of HEAD. The checkout needs fetch-depth: 0."
  fi
  described="$(git describe --match="${base}" --tags)" || return
  echo "${described#v}"
}
