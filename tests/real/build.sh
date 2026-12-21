#!/bin/sh
# Build the sample projects with the published tools. Runs inside an image.
set -eu
cd /real/app
mkdir src/pages
i=0
while [ $i -lt 40 ]; do
  echo "export default 'page $i'" > src/pages/page$i.js
  i=$((i + 1))
done
npm install --ignore-scripts --no-audit --no-fund
npx vite build
npx vite optimize
npx vitest run
cd /real/docs
npm install --ignore-scripts --no-audit --no-fund
# A normal install also runs this script, which hard-links esbuild's program.
npm rebuild esbuild
npm run docs:build
cd /real/offline
npm install --ignore-scripts --no-audit --no-fund
npm run build
npm run build:own
# The tests only need the builds.
rm -rf node_modules
# A workspace whose project uses another one, installed with its store kept
# in the install.
cd /real/pnpm
pnpm install --ignore-scripts --no-frozen-lockfile
