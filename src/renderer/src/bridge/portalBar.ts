import { invoke as tauriInvoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { getCurrentWindow } from '@tauri-apps/api/window'

const label = getCurrentWindow().label

function $(id: string): HTMLElement | null {
  return document.getElementById(id)
}

if (navigator.userAgent.includes('Mac OS X') || navigator.platform.includes('Mac')) {
  document.body.classList.add('darwin')
}

interface PortalBarState {
  url: string
  title: string
  canGoBack: boolean
  canGoForward: boolean
  loading: boolean
  note?: string
}

const titleEl = $('title') as HTMLDivElement
const urlEl = $('url') as HTMLInputElement
const backBtn = $('back') as HTMLButtonElement
const forwardBtn = $('forward') as HTMLButtonElement
const reloadBtn = $('reload') as HTMLButtonElement
const progressEl = $('progress') as HTMLDivElement
const moreEl = $('more') as HTMLButtonElement

let loading = false
let editing = false

function sendAction(name: string, payload?: string): void {
  void tauriInvoke('portal_bar_action', { windowLabel: label, name, payload })
}

backBtn.onclick = () => sendAction('back')
forwardBtn.onclick = () => sendAction('forward')
reloadBtn.onclick = () => sendAction(loading ? 'stop' : 'reload')

function setMenuOpen(open: boolean): void {
  moreEl.className = open ? 'open' : ''
  moreEl.setAttribute('aria-expanded', open ? 'true' : 'false')
}

moreEl.onclick = () => {
  const r = moreEl.getBoundingClientRect()
  setMenuOpen(true)
  sendAction('menu', JSON.stringify({ x: Math.round(r.left), y: Math.round(r.bottom + 4) }))
}

const go = (): void => {
  const value = urlEl.value.trim()
  if (!value) return
  editing = false
  urlEl.blur()
  sendAction('navigate', value)
}
$('go')!.onclick = go

urlEl.addEventListener('focus', () => {
  editing = true
  urlEl.select()
})
urlEl.addEventListener('blur', () => {
  editing = false
})
urlEl.addEventListener('keydown', (e) => {
  if (e.key === 'Enter') {
    e.preventDefault()
    go()
  } else if (e.key === 'Escape') {
    urlEl.value = urlEl.dataset.current || ''
    urlEl.blur()
  }
})

void listen<PortalBarState>(`portal-bar:state:${label}`, (event) => {
  const s = event.payload
  loading = s.loading
  titleEl.textContent = s.note || (s.loading ? '加载中…' : s.title || s.url || '')
  titleEl.className = s.loading ? 'loading' : ''
  titleEl.title = s.url || ''
  backBtn.disabled = !s.canGoBack
  forwardBtn.disabled = !s.canGoForward
  reloadBtn.title = s.loading ? '停止加载' : '刷新 (⌘/Ctrl + R)'
  progressEl.className = s.loading ? 'on' : ''

  const shown = s.url && !s.url.startsWith('data:') ? s.url : ''
  urlEl.dataset.current = shown
  if (!editing) urlEl.value = shown
})

void listen(`portal-bar:menu-closed:${label}`, () => {
  setMenuOpen(false)
})

// Notify Rust backend that bar webview is ready to receive initial state
void tauriInvoke('portal_bar_ready', { windowLabel: label })
