/**
 * What an address resolves against here, so a relative one can be told from one that names a host. Not a web scheme,
 * or `https:host` would read as relative to it.
 */
const NOWHERE = new URL('ftp://relative.invalid/')

/** The address as the engine will read it, so `https:/host` or a new line inside the scheme hides nothing. Null when it is none. */
function resolve(value: string): URL | null {
  try {
    return new URL(value, NOWHERE)
  } catch {
    return null
  }
}

/** True when drawing this address would reach the internet: it names a host, `//host` included. */
function isRemote(value: string): boolean {
  const url = resolve(value)
  return url !== null && url.host !== '' && url.host !== NOWHERE.host
}

/** Where a link in a message leads, as the engine reads it: a web or mail address, or null for anything else. */
export function linkAddress(link: Element): string | null {
  const value = link.getAttribute('href') ?? link.getAttribute('xlink:href')
  const url = value === null ? null : resolve(value)
  return url !== null && /^(?:https?|mailto):$/u.test(url.protocol) ? url.href : null
}

/**
 * The content policy of the frame a message is drawn in, in force before anything of the message is there. This, not
 * the clean-up below, is what keeps remote pictures from loading and scripts from running: the engine applies it to the
 * address it is about to fetch, however the message spelled it.
 */
export function framePolicy(allowRemote: boolean): string {
  const pictures = allowRemote ? 'data: https: http:' : 'data:'
  return `default-src 'none'; script-src 'none'; style-src 'unsafe-inline'; font-src data:; img-src ${pictures}; form-action 'none'; base-uri 'none'`
}

/** CSS `url(...)` pointing at the internet. */
const REMOTE_CSS = /url\(\s*(['"]?)\s*(https?:)?\/\/[^)]*\)/giu

/** Attributes that fetch something when the page is drawn. */
const FETCHING = ['src', 'srcset', 'background', 'poster', 'data', 'lowsrc', 'dynsrc']

/**
 * A message's HTML with nothing left that could reach the internet when drawn, unless `allowRemote`: remote pictures
 * and styles lose their addresses (kept as `data-blocked-*` for the record), stylesheets and refreshes are removed, and
 * CSS `url()`s to the web are emptied. Scripts, frames and forms go whatever the choice. Parsing happens in a document
 * that loads nothing, so even this step fetches nothing.
 */
export function sealHtml(html: string, allowRemote: boolean): string {
  const page = sealDocument(html, allowRemote)
  const styles = [...page.head.querySelectorAll('style')].map((element) => element.outerHTML).join('')
  return styles + page.body.innerHTML
}

/** CSS `image-set()` with a bare web address, which fetches without `url()`. */
const REMOTE_IMAGE_SET = /(?:-webkit-)?image-set\([^)]*(['"])\s*(https?:)?\/\/[^)]*\)/giu

/** Elements that can never be drawn safely inline: scripts, frames, forms, refreshes, and SVG animation, which can rewrite a link. */
const REMOVED = 'script, iframe, frame, frameset, object, embed, form, base, meta[http-equiv], animate, animateMotion, animateTransform, set, discard'

/** CSS with nothing left that reaches the web. */
function quietCss(css: string): string {
  return css.replace(REMOTE_CSS, 'none').replace(REMOTE_IMAGE_SET, 'none').replace(/@import[^;]+;/giu, '')
}

/**
 * The parsed message, sealed: what [`sealHtml`] returns as text. Its nodes come from a document that loads nothing, so
 * they can be imported into the message's frame without anything running or loading on the way. Links keep only web and
 * mail addresses. The frame's sandbox and policy hold when something here is missed; this keeps the page tidy and
 * marks what was blocked.
 */
export function sealDocument(html: string, allowRemote: boolean): Document {
  const page = new DOMParser().parseFromString(html, 'text/html')
  page.querySelectorAll(REMOVED).forEach((element) => element.remove())
  page.querySelectorAll('*').forEach((element) => {
    // A copy, since removing an attribute changes the live list.
    for (const attribute of Array.from(element.attributes)) {
      if (attribute.name.startsWith('on') || attribute.name === 'popover' || attribute.name === 'popovertarget' || attribute.name === 'ping') element.removeAttribute(attribute.name)
    }
    if (element.localName === 'a' || element.localName === 'area') {
      for (const name of ['href', 'xlink:href']) {
        const link = element.getAttribute(name)
        if (link !== null && !/^\s*(https?:|mailto:|#)/iu.test(link)) element.removeAttribute(name)
      }
    }
  })
  if (!allowRemote) {
    page.querySelectorAll('link').forEach((element) => element.remove())
    page.querySelectorAll('*').forEach((element) => {
      for (const name of FETCHING) {
        const value = element.getAttribute(name)
        if (value !== null && (isRemote(value) || (name === 'srcset' && /https?:|[\\/]{2}/iu.test(value)))) {
          element.setAttribute(`data-blocked-${name}`, value)
          element.removeAttribute(name)
        }
      }
      // SVG pictures and uses fetch through href; only links may keep a web address there.
      if (element.localName !== 'a' && element.localName !== 'area') {
        for (const name of ['href', 'xlink:href']) {
          const value = element.getAttribute(name)
          if (value !== null && isRemote(value)) {
            element.setAttribute(`data-blocked-${name.replace(':', '-')}`, value)
            element.removeAttribute(name)
          }
        }
      }
      const style = element.getAttribute('style')
      if (style !== null) {
        const quiet = quietCss(style)
        if (quiet !== style) element.setAttribute('style', quiet)
      }
    })
    page.querySelectorAll('style').forEach((element) => {
      element.textContent = quietCss(element.textContent ?? '')
    })
  }
  return page
}

/** How many addresses sealing took out of the page, for the note that says so. */
export function blockedCount(page: Document): number {
  return [...page.querySelectorAll('*')].reduce((count, element) => count + element.getAttributeNames().filter((name) => name.startsWith('data-blocked-')).length, 0)
}
