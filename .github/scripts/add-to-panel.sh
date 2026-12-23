#!/usr/bin/env bash
# Copies the extension into a checkout of the panel, where it can be compiled and tested.
set -euo pipefail

panel="$1"
extension="$(cd "$(dirname "$0")/../.." && pwd)"
id="dev_hungernet_serverexperiments"

cp -r "$extension/backend" "$panel/backend-extensions/$id"
cp -r "$extension/frontend" "$panel/frontend/extensions/$id"
mkdir -p "$panel/database/extension-migrations"
cp -r "$extension/migrations" "$panel/database/extension-migrations/$id"
for directory in backend-extensions frontend/extensions; do
  cp "$extension/Metadata.toml" "$panel/$directory/$id/"
done
