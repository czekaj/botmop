import { createApp, h } from 'vue'
import './style.css'

// Many lazy pages give the build enough hashes to include a dash.
const pages = import.meta.glob('./pages/*.js')
createApp({ render: () => h('p', Object.keys(pages).length) }).mount('#app')
for (const load of Object.values(pages)) load()
