const localeLink = document.querySelector('[data-locale]')
const tabGroups = []

function syncLocation() {
  localeLink.hash = location.hash
  for (const group of tabGroups) {
    const tab = group.tabs.find(link => link.hash === location.hash)
    if (tab && group.select(tab)) {
      document.getElementById(tab.hash.slice(1)).scrollIntoView({ block: 'nearest' })
    }
  }
}

for (const container of document.querySelectorAll('[data-tabs]')) {
  const list = container.querySelector('[data-tab-list]')
  const tabs = Array.from(list.querySelectorAll('a'))
  const panels = tabs.map(tab => document.getElementById(tab.hash.slice(1)))
  list.setAttribute('role', 'tablist')

  function select(active) {
    const changed = active.getAttribute('aria-selected') !== 'true'
    tabs.forEach((tab, index) => {
      const selected = tab === active
      tab.setAttribute('aria-selected', String(selected))
      tab.tabIndex = selected ? 0 : -1
      panels[index].hidden = !selected
    })
    return changed
  }

  function navigate(tab) {
    select(tab)
    history.replaceState(history.state, '', tab.hash)
    localeLink.hash = tab.hash
  }

  tabs.forEach((tab, index) => {
    const panel = panels[index]
    tab.setAttribute('role', 'tab')
    tab.setAttribute('aria-controls', panel.id)
    panel.setAttribute('role', 'tabpanel')
    panel.setAttribute('aria-labelledby', tab.id)
    panel.tabIndex = 0
    tab.addEventListener('click', event => {
      if (event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) return
      event.preventDefault()
      navigate(tab)
    })
    tab.addEventListener('keydown', event => {
      let next
      switch (event.key) {
        case 'ArrowLeft': next = tabs[(index + tabs.length - 1) % tabs.length]; break
        case 'ArrowRight': next = tabs[(index + 1) % tabs.length]; break
        case 'Home': next = tabs[0]; break
        case 'End': next = tabs[tabs.length - 1]; break
        case ' ': next = tab; break
        default: return
      }
      event.preventDefault()
      next.focus()
      navigate(next)
    })
  })

  select(tabs.find(tab => tab.hash === location.hash) ?? tabs[0])
  tabGroups.push({ tabs, select })
}

window.addEventListener('hashchange', syncLocation)
syncLocation()

const toast = document.querySelector('[role="status"]')
let toastTimer
function announce(message) {
  clearTimeout(toastTimer)
  toast.textContent = message
  toastTimer = setTimeout(() => { toast.textContent = '' }, 2400)
}

for (const button of document.querySelectorAll('[data-copy], [data-copy-panel]')) {
  button.addEventListener('click', async () => {
    const code = button.dataset.copy
      ? document.getElementById(button.dataset.copy)
      : button.closest('[data-panel]').querySelector('pre code')
    try {
      await navigator.clipboard.writeText(code.textContent.trim())
      announce(document.body.dataset.copied)
    } catch {
      const range = document.createRange()
      range.selectNodeContents(code)
      const selection = window.getSelection()
      selection.removeAllRanges()
      selection.addRange(range)
      announce(document.body.dataset.copyError)
    }
  })
}

document.documentElement.classList.add('enhanced')
