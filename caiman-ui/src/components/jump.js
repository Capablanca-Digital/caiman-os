// Going straight to one thing from the search in the top bar: the bar
// says which, and the page that shows it takes it when it is ready.
let wanted = null

export function jumpTo(kind, id) {
  wanted = { kind, id }
  window.dispatchEvent(new Event('caiman:jump'))
}

// What was asked for, if it is of this kind; asked once, taken once.
export function takeJump(kind) {
  if (!wanted || wanted.kind !== kind) return null
  const id = wanted.id
  wanted = null
  return id
}
