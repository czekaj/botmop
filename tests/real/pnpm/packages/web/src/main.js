import { createApp, h } from 'vue'
import { sum } from '@sample/util'

createApp({ render: () => h('p', sum(1, 2)) }).mount('#app')
