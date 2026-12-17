import { VitePWA } from 'vite-plugin-pwa'

// The plugin writes the whole service worker, or fills in the project's own.
const own = { strategies: 'injectManifest', srcDir: 'src', filename: 'sw.js' }
export default ({ mode }) => ({
  build: { sourcemap: true },
  plugins: [VitePWA(mode === 'own' ? own : {})],
})
