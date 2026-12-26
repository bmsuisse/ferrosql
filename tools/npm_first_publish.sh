#!/usr/bin/env bash
# Once, by the maintainer: npm only takes a trusted publisher for a package that exists. This makes
# each package exist as an empty 0.0.0; the release workflow publishes the real versions.
# Needs `npm login` with the right to publish in @bmsuisse. See docs/RELEASING.md.
set -euo pipefail

dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT

for suffix in "" -linux-x64-gnu -linux-arm64-gnu -darwin-arm64 -darwin-x64 -win32-x64-msvc; do
  name="@bmsuisse/ferrosql$suffix"
  status=$(curl -s -o /dev/null -w '%{http_code}' "https://registry.npmjs.org/${name/\//%2F}")
  case "$status" in
    200) echo "$name exists" && continue ;;
    404) ;;
    *) echo "npm answered $status for $name" >&2 && exit 1 ;;
  esac
  cat >"$dir/package.json" <<JSON
{
  "name": "$name",
  "version": "0.0.0",
  "description": "Placeholder, the first release follows",
  "license": "MIT",
  "repository": { "type": "git", "url": "git+https://github.com/bmsuisse/ferrosql.git" }
}
JSON
  (cd "$dir" && npm publish --access public)
done
