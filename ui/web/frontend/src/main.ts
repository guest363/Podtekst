import { mount } from 'svelte'
import './app.css'
import App from './app.svelte'
import { initTheme } from './lib/theme.svelte.ts'

initTheme()

const target = document.getElementById('app')
if (!target) throw new Error('Не найден корневой элемент #app')

const app = mount(App, { target })

export default app
