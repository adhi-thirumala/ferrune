#!/usr/bin/env bash
set -euo pipefail

tag=${1:?Usage: release-notes.sh TAG [COMMIT]}
commit=$(git rev-parse --verify "${2:-HEAD}^{commit}")
if [[ $(git rev-parse --is-shallow-repository) == true ]]; then
  echo 'Release notes need full history. Fetch it with git fetch --unshallow --tags origin.' >&2
  exit 1
fi

# A tag can exist before its release, or survive a failed build.
previous=$(gh api --paginate 'repos/{owner}/{repo}/releases?per_page=100' |
  jq -rs --arg tag "$tag" '[.[][] | select(.draft == false and .tag_name != $tag)] | sort_by(.published_at) | reverse[] | .tag_name')
range=$commit
while IFS= read -r candidate && [[ -n $candidate ]]; do
  if git merge-base --is-ancestor "refs/tags/$candidate" "$commit"; then
    range="refs/tags/$candidate..$commit"
    break
  elif [[ $? != 1 ]]; then
    exit 1
  fi
done <<< "$previous"

git log --reverse --topo-order --no-show-signature --no-notes --no-color --format='### %B' "$range" --
