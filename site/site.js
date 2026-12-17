// These examples mirror the terminal recording. No filesystem access is needed.
const folders = [
  { branch: 'codex/search', path: 'dist', mb: 1040 },
  { branch: 'codex/sidebar', path: 'node_modules/.vite', mb: 220 },
  { branch: 'codex/docs', path: 'dist', mb: 164 },
  { branch: 'claude/mobile', path: 'dist', mb: 386, reason: 'Claude Code open', open: true },
  { branch: 'codex/profile', path: 'dist', mb: 131, reason: 'Local changes' },
  { branch: 'codex/onboarding', path: 'dist', mb: 85, reason: 'Locked in Git' }
]
const formatSize = mb => mb === 0 ? '0 B' : mb < 1000 ? `${mb} MB` : `${(mb / 1000).toFixed(2)} GB`
const sum = items => items.reduce((total, item) => total + item.mb, 0)
const sample = document.querySelector('#sample')
const list = document.querySelector('#files')
const review = document.querySelector('#review')
const screens = ['pick', 'choose', 'done'].map(id => document.getElementById(id))

function show(screen) {
  for (const panel of screens) panel.hidden = panel.id !== screen
  const heading = document.querySelector(`#${screen} h3`)
  heading.focus({ preventScroll: true })
  if (heading.getBoundingClientRect().top < 0) sample.scrollIntoView({ block: 'start' })
}

function node(tag, value, className) {
  const element = document.createElement(tag)
  element.className = className
  element.textContent = value
  return element
}

for (const [index, folder] of folders.entries()) {
  const row = node(folder.reason ? 'div' : 'label', '', 'file')
  const path = node('span', folder.branch, 'path')
  if (folder.reason) {
    row.classList.add('locked')
    const reason = node('span', folder.reason, 'reason')
    if (folder.open) reason.classList.add('pending')
    const icon = document.createElementNS('http://www.w3.org/2000/svg', 'svg')
    const symbol = document.createElementNS(icon.namespaceURI, 'use')
    symbol.setAttribute('href', folder.open ? '#clock' : '#lock')
    icon.setAttribute('aria-hidden', 'true')
    icon.append(symbol)
    row.append(icon)
    row.append(path, reason)
  } else {
    const check = document.createElement('input')
    check.type = 'checkbox'
    check.value = index
    check.defaultChecked = true
    path.append(' ', node('small', folder.path, ''))
    row.append(check, path, node('span', formatSize(folder.mb), 'size'))
  }
  list.append(row)
}

function selected() {
  return Array.from(list.querySelectorAll(':checked'), box => folders[box.value])
}

function estimate() {
  const items = selected()
  const mb = sum(items)
  const open = sum(folders.filter(folder => folder.open))
  const amounts = [mb, open, sum(folders) - open - mb]
  document.querySelectorAll('.meter span').forEach((segment, i) => {
    segment.style.flexGrow = amounts[i]
    segment.hidden = !amounts[i]
  })
  document.querySelector('#estimate').textContent = `${formatSize(mb)} selected`
  document.querySelector('#count').textContent = `${items.length} of ${list.querySelectorAll('input').length} folders`
  review.disabled = items.length === 0
}

const toTrash = () => sample.elements.method.value === 'trash'
function showImpact() {
  document.querySelector('#impact').textContent = toTrash()
    ? 'Space stays in use until you empty Trash.'
    : 'This removes any edits inside the folders. No undo.'
}

review.addEventListener('click', () => {
  const paths = selected().map(item => {
    const line = node('li', `${item.branch}/${item.path}`, '')
    line.append(node('span', formatSize(item.mb), 'size'))
    return line
  })
  document.querySelector('#paths').replaceChildren(...paths)
  showImpact()
  show('choose')
})
list.addEventListener('change', estimate)
document.querySelector('#choose').addEventListener('change', showImpact)
document.querySelector('#back').addEventListener('click', () => show('pick'))
sample.addEventListener('submit', event => {
  event.preventDefault()
  const total = formatSize(sum(selected()))
  document.querySelector('#done h3').textContent = toTrash()
    ? `${total} moved to Trash` : `${total} reclaimed`
  document.querySelector('#done p').textContent = toTrash()
    ? '0 B reclaimed. You can restore the sample folders until Trash is emptied.'
    : 'You kept the worktrees and branches. You’ll need to rebuild the deleted files.'
  show('done')
})
for (const button of sample.querySelectorAll('[data-reset]')) {
  button.addEventListener('click', () => {
    sample.reset()
    estimate()
    show('pick')
  })
}
estimate()
sample.hidden = false

const methods = document.querySelectorAll('.methods [aria-controls]')
const copy = document.querySelector('.copy')
const status = document.querySelector('.methods [role="status"]')
const commands = document.querySelector('#commands')
let feedbackTimer

function clearFeedback() {
  clearTimeout(feedbackTimer)
  status.textContent = ''
  copy.querySelector('use').setAttribute('href', '#copy')
}

function selectMethod(current) {
  clearFeedback()
  for (const option of methods) {
    option.setAttribute('aria-pressed', String(option === current))
    document.getElementById(option.getAttribute('aria-controls')).hidden = option !== current
  }
}

for (const option of methods) {
  option.addEventListener('click', () => selectMethod(option))
  option.hidden = false
}
selectMethod(methods[0])

async function copyCommands() {
  clearFeedback()
  const code = commands.querySelector(':scope > div:not([hidden]) code')
  let copied = false
  try {
    await navigator.clipboard.writeText(code.textContent)
    copied = true
  } catch {
    window.getSelection()?.selectAllChildren(code)
  }
  if (code.closest('[hidden]')) return
  if (copied) copy.querySelector('use').setAttribute('href', '#tick')
  status.textContent = copied ? 'Copied' : 'Copy blocked. Copy the selected text manually.'
  feedbackTimer = setTimeout(clearFeedback, copied ? 2000 : 6000)
}

if ('commandForElement' in HTMLButtonElement.prototype) {
  commands.addEventListener('command', event => {
    if (event.command === '--copy') copyCommands()
  })
} else {
  copy.addEventListener('click', copyCommands)
}
copy.hidden = false
