import { useLayoutEffect, useMemo, useRef, useState } from 'react'
import type { ReactNode } from 'react'
import { useTranslation } from 'react-i18next'

import { openExternal } from '../../api/client'
import { IconShield } from '../../icons'
import { blockedCount, framePolicy, linkAddress, sealDocument } from '../../lib/sealHtml'
import { tokenize } from '../../lib/tokens'
import type { CopyKind } from '../../lib/tokens'
import { SelectionCopyButton } from '../Copy/SelectionCopy'

/** What was under the pointer on a right click in the message, in window coordinates. */
export interface HtmlMenu {
  x: number
  y: number
  /** The selected text, trimmed; empty when none. */
  selected: string
  /** The link's address, when the click was on a link. */
  link: string | null
  /** The link's own words, when the click was on a link. */
  linkText: string | null
  /** The picture's address, when the click was on one. */
  image: string | null
  /** An address, link or code word under the pointer. */
  word: { text: string; kind: CopyKind } | null
  /** The message's text, as it reads. */
  text: string
  /** Selects the whole message. */
  selectAll: () => void
}

/** The gap kept between a selection and the Copy button above it. */
const GAP = 8

/**
 * What the frame may do. Never open a window, submit a form or move the app's window to another page. The app reaches
 * in to draw the message and to hear clicks, so the frame keeps the app's origin, and no script may ever run in it:
 * Chromium enforces that here, by the sandbox. WebKit then also refuses the app's own listeners inside the frame, so
 * there the frame's content policy (`script-src 'none'`, see `framePolicy`) is what stops scripts.
 */
const SANDBOX = /Chrome\//u.test(navigator.userAgent) ? 'allow-same-origin' : 'allow-same-origin allow-scripts'

/** The app's tokens the message's look uses, handed into the frame, which inherits none. */
const TOKENS = ['--mail-paper', '--mail-ink', '--mail-link', '--mail-edge', '--text-primary', '--text-base', '--brand-text', '--radius-md']

/**
 * The message's own look, inside its frame. A designed message sits on paper (soft in dark mode); a plain one takes the
 * app's colours.
 */
const BASE_CSS = `
body { margin: 0; }
.mail-body { position: relative; padding: 20px; overflow-x: auto; font: 15px/1.55 system-ui, sans-serif; overflow-wrap: anywhere; color: var(--mail-ink); background: var(--mail-paper); border-radius: var(--radius-md); box-shadow: inset 0 0 0 1px var(--mail-edge); }
.mail-body img { max-width: 100%; height: auto; }
.mail-body a { color: var(--mail-link); }
.mail-body > :first-child { margin-top: 0; }
.mail-body > :last-child { margin-bottom: 0; }
html[data-plain] .mail-body { padding: 0; color: var(--text-primary); background: transparent; box-shadow: none; font-size: var(--text-base); }
html[data-plain] .mail-body a { color: var(--brand-text); }
`

/** True when the message sets no colours or backgrounds of its own, so it can be drawn in the app's colours. */
function isPlain(page: Document): boolean {
  const styled = (text: string | null): boolean => text !== null && /(?:^|[;{\s])(?:background(?:-color|-image)?|color)\s*:/iu.test(text)
  if ([...page.querySelectorAll('style')].some((element) => styled(element.textContent))) return false
  return ![...page.querySelectorAll('*')].some((element) => element.hasAttribute('bgcolor') || element.hasAttribute('background') || element.localName === 'font' || styled(element.getAttribute('style')))
}

/** The message's own CSS with its `body` rules pointed at the box it is drawn in. */
function scopedCss(css: string): string {
  return css.replace(/(^|[\s,>+~}])body(?=[\s,{.:#[>+~])/gu, '$1.mail-body')
}

/** `vh` lengths as a share of the app's window: the frame is as tall as its message, so its own height means nothing. */
function windowHeights(css: string): string {
  return css.replace(/(?<![\w.#-])(\d*\.?\d+)[sld]?vh\b/giu, 'calc($1 * var(--window-vh))')
}

/** A sealed message ready to draw: its styles and content, whether it is plain, and how much was blocked. */
interface SealedPage {
  css: string[]
  body: HTMLElement
  plain: boolean
  blocked: number
}

function preparePage(html: string, allowRemote: boolean): SealedPage {
  const page = sealDocument(html, allowRemote)
  const plain = isPlain(page)
  const styles = [...page.querySelectorAll('style')]
  const css = styles.map((style) => windowHeights(scopedCss(style.textContent ?? '')))
  styles.forEach((style) => style.remove())
  page.querySelectorAll('[style]').forEach((element) => {
    const style = element.getAttribute('style') ?? ''
    if (/vh\b/iu.test(style)) element.setAttribute('style', windowHeights(style))
  })
  return { css, body: page.body, plain, blocked: blockedCount(page) }
}

/** Hands the frame the app's tokens, text size and light or dark scheme, so it matches the page around it. */
function dressFrame(page: Document): void {
  const from = getComputedStyle(document.documentElement)
  const to = page.documentElement.style
  for (const token of TOKENS) to.setProperty(token, from.getPropertyValue(token))
  to.setProperty('--window-vh', `${window.innerHeight / 100}px`)
  to.setProperty('font-size', from.fontSize, 'important')
  // A scheme that differs from the app's would paint the frame's see-through ground solid.
  to.setProperty('color-scheme', from.colorScheme, 'important')
}

/**
 * Draws a sealed message into its frame and returns the box it sits in. The policy is written first and is in force
 * before anything of the message exists there, and the nodes are made in the frame's document, never in the app's.
 */
function drawPage(page: Document, sealed: SealedPage, allowRemote: boolean): HTMLElement {
  page.open()
  page.write(`<!doctype html><html><head><meta http-equiv="Content-Security-Policy" content="${framePolicy(allowRemote)}"><meta http-equiv="x-dns-prefetch-control" content="off"></head><body></body></html>`)
  page.close()
  page.documentElement.toggleAttribute('data-plain', sealed.plain)
  for (const css of [BASE_CSS, ...sealed.css]) {
    const style = page.createElement('style')
    style.textContent = css
    page.head.append(style)
  }
  const box = page.createElement('div')
  box.className = 'mail-body'
  box.append(...[...sealed.body.childNodes].map((node) => page.importNode(node, true)))
  page.body.append(box)
  return box
}

/** Keeps the frame as tall as its message, so the reader scrolls and never the frame. Returns the clean-up. */
function followHeight(frame: HTMLIFrameElement, box: HTMLElement): () => void {
  let width = -1
  // A message whose height follows the frame's would grow for ever: it keeps one height and scrolls inside.
  let chasing = false
  const measure = (): number => Math.ceil(box.getBoundingClientRect().bottom + (frame.contentWindow?.scrollY ?? 0))
  const fit = (): void => {
    if (frame.clientWidth !== width) {
      width = frame.clientWidth
      chasing = false
    }
    if (chasing) return
    const height = measure()
    frame.style.height = `${height}px`
    chasing = measure() > height
  }
  frame.style.height = `${window.innerHeight}px`
  fit()
  if (typeof ResizeObserver === 'undefined') return () => {}
  const observer = new ResizeObserver(fit)
  observer.observe(box)
  return () => observer.disconnect()
}

/** Repeats what happens in the frame on the frame itself, so the app's shortcuts, menus and tips hear it as before. */
function passOn(frame: HTMLIFrameElement, event: KeyboardEvent | PointerEvent | WheelEvent): void {
  const { bubbles, cancelable, composed } = event
  let copy: Event
  if (event.type === 'keydown') {
    const { key, code, ctrlKey, metaKey, altKey, shiftKey, repeat } = event as KeyboardEvent
    // Letters typed into a field the message has are its own.
    if (!ctrlKey && !metaKey && key !== 'Escape' && (event.target as Element).closest('input, textarea, select') !== null) return
    copy = new KeyboardEvent('keydown', { key, code, ctrlKey, metaKey, altKey, shiftKey, repeat, bubbles, cancelable, composed })
  } else {
    copy = new Event(event.type, { bubbles, cancelable: false, composed })
  }
  if (!frame.dispatchEvent(copy)) event.preventDefault()
}

/** The link an event landed on, picture maps and SVG links included. */
function linkOf(event: Event): Element | null {
  return (event.target as Element | null)?.closest?.('a, area') ?? null
}

/** The word under a point in the message, when it is an address, a link or a code. */
function wordAt(page: Document, x: number, y: number): HtmlMenu['word'] {
  const finder = page as Document & { caretPositionFromPoint?: (x: number, y: number) => { offsetNode: Node; offset: number } | null }
  const caret = finder.caretPositionFromPoint?.(x, y)
  const node = caret?.offsetNode
  if (caret == null || node?.nodeType !== Node.TEXT_NODE) return null
  const text = node.textContent ?? ''
  let start = caret.offset
  let end = caret.offset
  while (start > 0 && !/\s/u.test(text.charAt(start - 1))) start -= 1
  while (end < text.length && !/\s/u.test(text.charAt(end))) end += 1
  for (const token of tokenize(text.slice(start, end))) {
    if (token.kind !== 'text') return { text: token.text, kind: token.kind }
  }
  return null
}

interface MessageHtmlProps {
  html: string
  /** How many remote pictures or styles the message asks for. */
  remote: number
  /** The paper grain is on (Settings, General). */
  grain?: boolean
  /** A right click in the message: the reader opens its menu with what was under the pointer. */
  onMenu?: (menu: HtmlMenu) => void
}

/**
 * A message as its sender laid it out, sealed and drawn in a frame of its own, with remote pictures blocked until
 * allowed. Three things hold whatever the message says: the frame's content policy fetches nothing from the web until
 * the person allows it and runs no script, its sandbox cannot move the app's window, and nothing in it can draw outside
 * its box. `sealDocument` cleans the message first, and links open in the browser. The app hears clicks, keys and
 * selections inside the frame, so right click, copy and shortcuts work as everywhere else in the reader.
 * Keyed by message, so each starts blocked.
 */
export function MessageHtml({ html, remote, grain = false, onMenu }: MessageHtmlProps): ReactNode {
  const { t } = useTranslation('mail')
  const host = useRef<HTMLIFrameElement | null>(null)
  const menu = useRef(onMenu)
  const [loadRemote, setLoadRemote] = useState(false)
  const [hover, setHover] = useState<string | null>(null)
  const [spot, setSpot] = useState<{ left: number; top: number; text: string } | null>(null)
  const sealed = useMemo(() => preparePage(html, loadRemote), [html, loadRemote])
  const blocked = Math.max(remote, sealed.blocked)
  useLayoutEffect(() => {
    menu.current = onMenu
  })

  // Draws the message, then listens inside the frame. The frame is a new one for each choice of remote pictures, since
  // a policy once in force cannot be loosened.
  useLayoutEffect(() => {
    const frame = host.current
    const page = frame?.contentDocument
    const inside = frame?.contentWindow
    if (frame == null || page == null || inside == null) return undefined
    const box = drawPage(page, sealed, loadRemote)
    dressFrame(page)
    const unfollow = followHeight(frame, box)
    const themed = new MutationObserver(() => dressFrame(page))
    themed.observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme', 'data-density'] })

    const selected = (): string => inside.getSelection()?.toString().trim() ?? ''
    const clear = (): void => setSpot(null)
    const click = (event: MouseEvent): void => {
      const link = linkOf(event)
      if (link === null) return
      event.preventDefault()
      const address = linkAddress(link)
      if (address !== null) void openExternal(address)
    }
    const over = (event: MouseEvent): void => {
      const link = linkOf(event)
      setHover(link === null ? null : linkAddress(link))
    }
    const leave = (): void => setHover(null)
    const context = (event: MouseEvent): void => {
      const open = menu.current
      event.preventDefault()
      if (open === undefined) return
      clear()
      const target = event.target as Element
      const link = linkOf(event)
      const picture = target.closest('img')
      const at = frame.getBoundingClientRect()
      open({
        x: at.left + event.clientX,
        y: at.top + event.clientY,
        selected: selected(),
        link: link === null ? null : linkAddress(link),
        linkText: link?.textContent?.trim() || null,
        image: picture?.getAttribute('src') ?? picture?.getAttribute('data-blocked-src') ?? null,
        word: wordAt(page, event.clientX, event.clientY),
        text: box.innerText ?? '',
        selectAll: () => {
          // Focus moves into the frame, so the keyboard's Copy takes what is selected there.
          inside.focus()
          inside.getSelection()?.selectAllChildren(box)
        },
      })
    }
    // A selection in the message gets the floating Copy button; it leaves on scroll.
    const select = (): void => {
      const text = selected()
      const selection = inside.getSelection()
      if (text === '' || selection === null || selection.rangeCount === 0) return clear()
      const range = selection.getRangeAt(0).getBoundingClientRect()
      const at = frame.getBoundingClientRect()
      return setSpot({ left: at.left + range.left + range.width / 2, top: Math.max(at.top + range.top - GAP, GAP), text })
    }
    const pass = (event: KeyboardEvent | PointerEvent | WheelEvent): void => passOn(frame, event)

    // Those inside the frame need no removing: they go with the frame, and opening the page to draw again clears them.
    page.addEventListener('click', click)
    page.addEventListener('mouseover', over)
    page.documentElement.addEventListener('mouseleave', leave)
    page.addEventListener('contextmenu', context)
    page.addEventListener('selectionchange', select)
    page.addEventListener('scroll', clear, { capture: true, passive: true })
    page.addEventListener('keydown', pass)
    page.addEventListener('pointerdown', pass)
    page.addEventListener('wheel', pass, { passive: true })
    window.addEventListener('scroll', clear, { capture: true, passive: true })
    return () => {
      window.removeEventListener('scroll', clear, { capture: true })
      unfollow()
      themed.disconnect()
      setHover(null)
      clear()
    }
  }, [sealed, loadRemote])

  return (
    <div className="message-html">
      {blocked > 0 && !loadRemote && (
        <p className="message-html__blocked">
          <IconShield aria-hidden="true" />
          <span>{t('html.remoteBlocked', { count: blocked })}</span>
          <button type="button" onClick={() => setLoadRemote(true)}>
            {t('html.loadRemote')}
          </button>
        </p>
      )}
      <div className="message-html__page" data-plain={sealed.plain || undefined} data-grain={grain || undefined}>
        <iframe key={String(loadRemote)} ref={host} className="message-html__frame" title={t('html.frame')} sandbox={SANDBOX} />
      </div>
      {spot !== null && <SelectionCopyButton spot={spot} label={t('copy.copy')} onDone={() => setSpot(null)} />}
      {hover !== null && (
        <p className="message-html__link" role="status">
          {t('html.linkTo', { url: hover })}
        </p>
      )}
    </div>
  )
}
