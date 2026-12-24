import { createApp } from 'vue'
import App from './App.vue'
import { preferredLanguage, setLanguage } from './language'
import './style.css'

// The first screen already shows in the member's language; without its texts the console still works in Korean.
await setLanguage(preferredLanguage()).catch(() => {})
createApp(App).mount('#app')
