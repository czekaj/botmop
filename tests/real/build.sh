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
# A smaller workspace with a patch that someone made and saved, which leaves the
# folder they edited in the install. pnpm 12 keeps its store there too. pnpm 10
# has another kind of list in its store, and gives the store's files another
# name here.
patch_and_save() {
  "$@" patch is-odd
  echo '// patched' >> node_modules/.pnpm_patches/is-odd@3.0.1/index.js
  "$@" patch-commit node_modules/.pnpm_patches/is-odd@3.0.1
}
cp -a /real/pnpm /real/pnpm-patched
cd /real/pnpm-patched
sed -i 's/"vite": "8.4.5"/"is-odd": "3.0.1"/' package.json
sed -i 's/"vite": "8.4.5"/"is-number": "7.0.0"/' packages/web/package.json
for project in pnpm-ten pnpm-ten-yaml pnpm-hoisted; do cp -a . "/real/$project"; done
pnpm install --ignore-scripts --no-frozen-lockfile
patch_and_save pnpm
# Up to 10.28.2, pnpm 10 writes the record of the install in another form.
ten() {
  printf 'packages:\n  - "packages/*"\nstoreDir: /real/pnpm-ten-store\n' > pnpm-workspace.yaml
  printf '%s\n' "$@" >> pnpm-workspace.yaml
}
cd /real/pnpm-ten
ten 'packageImportMethod: hardlink'
pnpm10 install --ignore-scripts --no-frozen-lockfile
patch_and_save pnpm10
cd /real/pnpm-ten-yaml
ten 'packageImportMethod: hardlink'
pnpm1028 install --ignore-scripts --no-frozen-lockfile
patch_and_save pnpm1028
grep -qx 'nodeLinker: isolated' node_modules/.modules.yaml
# The same without links between packages, where one project has another version
# of a package. pnpm 10 copies its files here, so they have the install's date.
cd /real/pnpm-hoisted
echo 'nodeLinker: hoisted' >> pnpm-workspace.yaml
sed -i 's/"is-number": "7.0.0"/"is-odd": "0.1.2"/' packages/web/package.json
for project in pnpm-ten-hoisted pnpm-ten-yaml-hoisted; do cp -a . "/real/$project"; done
pnpm install --ignore-scripts --no-frozen-lockfile
cd /real/pnpm-ten-hoisted
ten 'packageImportMethod: copy' 'nodeLinker: hoisted'
pnpm10 install --ignore-scripts --no-frozen-lockfile
cd /real/pnpm-ten-yaml-hoisted
ten 'packageImportMethod: copy' 'nodeLinker: hoisted'
pnpm1028 install --ignore-scripts --no-frozen-lockfile
test -d /real/pnpm-hoisted/packages/web/node_modules/is-odd
test -d /real/pnpm-ten-hoisted/packages/web/node_modules/is-odd
test -d /real/pnpm-ten-yaml-hoisted/packages/web/node_modules/is-odd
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
