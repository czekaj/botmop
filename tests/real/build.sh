#!/bin/sh
# Build the sample projects with the published tools. Runs inside an image.
set -eu
# Install with npm, then again from its cache. When npm has to wait for a
# download, a package's files can be seconds apart, as if someone had changed
# one. The tests need an install without that.
packages() {
  npm install --no-audit --no-fund "$@"
  rm -rf node_modules
  npm ci --prefer-offline --no-audit --no-fund "$@"
}
cd /real/app
mkdir src/pages
i=0
while [ $i -lt 40 ]; do
  echo "export default 'page $i'" > src/pages/page$i.js
  i=$((i + 1))
done
packages --ignore-scripts
npx vite build
npx vite optimize
npx vitest run
cd /real/docs
packages --ignore-scripts
# A normal install also runs this script, which hard-links esbuild's program.
npm rebuild esbuild
npm run docs:build
cd /real/offline
npm install --ignore-scripts --no-audit --no-fund
npm run build
npm run build:own
# The tests only need the builds.
rm -rf node_modules
# A package that someone is about to patch, in both of Bun's layouts. Yarn has
# no such step, and people edit the package where it is.
cp -a /real/bun /real/bun-isolated
cp -a /real/bun /real/yarn
cd /real/yarn
yarn install --non-interactive
cd /real/bun
bun install --linker hoisted
bun patch is-odd
cd /real/bun-isolated
bun install --linker isolated
bun patch is-odd
# Electron downloads its program the first time it starts. This is the one for
# a Mac, which has links in it. It doesn't run here, but everything is in place
# by then.
cd /real/electron
packages
ELECTRON_INSTALL_PLATFORM=darwin ELECTRON_INSTALL_ARCH=arm64 \
  node node_modules/electron/cli.js --version || true
test -f node_modules/electron/path.txt
node /real/smaller.js
# The same workspace as the next one, installed twice before. The first
# install kept the packages in the store and linked to them there. The next
# ones keep them beside the links, and the last one updates vue. pnpm leaves
# the packages of the earlier installs in place and deletes them about a week
# later.
cp -a /real/pnpm /real/pnpm-earlier
cd /real/pnpm-earlier
cp pnpm-workspace.yaml /tmp/settings
echo 'virtualStoreType: global' >> pnpm-workspace.yaml
sed -i 's/"vue": "3.5.22"/"vue": "3.5.21"/' packages/web/package.json
pnpm install --ignore-scripts --no-frozen-lockfile
mv /tmp/settings pnpm-workspace.yaml
CI=true pnpm install --ignore-scripts --no-frozen-lockfile
sed -i 's/"vue": "3.5.21"/"vue": "3.5.22"/' packages/web/package.json
pnpm install --ignore-scripts --no-frozen-lockfile
# A workspace whose project uses another one, installed with its store kept
# in the install.
cd /real/pnpm
pnpm install --ignore-scripts --no-frozen-lockfile
# pnpm records the scripts it runs across the workspace: one run that
# finished, and one that stopped after the first project's script. It keeps
# only the last run of the same script in the same projects, so the first
# run picks one project.
pnpm --filter @sample/util run check
STOP=1 pnpm --recursive run check || true
# The same workspace in an agent's worktree, as a test places it beside the
# main checkout. Its packages are in one store in the main checkout, which
# every checkout shares.
mkdir -p /real/shared/workers/fix /real/shared/app
cp -a /real/pnpm/node_modules/.pnpm-store /real/shared/app/.pnpm-store
for name in .gitignore package.json packages pnpm-lock.yaml; do
  cp -a "/real/pnpm/$name" /real/shared/workers/fix/
done
cd /real/shared/workers/fix
rm -rf packages/*/node_modules
printf 'packages:\n  - "packages/*"\nvirtualStoreType: global\n' > pnpm-workspace.yaml
pnpm install --ignore-scripts --offline --no-frozen-lockfile \
  --store-dir /real/shared/app/.pnpm-store
